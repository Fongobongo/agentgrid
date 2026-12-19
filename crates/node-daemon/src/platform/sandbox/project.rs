//! Reusable Docker containers. Each concurrent attempt leases its own project
//! slot, so a stopped container's writable layer survives between attempts.
use super::*;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

static LEASES: LazyLock<Mutex<HashSet<(String, usize)>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

tokio::task_local! {
    static PROJECT: ProjectLease;
}

pub struct ProjectLease {
    id: String,
    slot: usize,
    workspace: PathBuf,
    container: RefCell<Option<String>>,
}

impl Drop for ProjectLease {
    fn drop(&mut self) {
        if let Some(name) = self.container.get_mut().take() {
            let _ = docker().args(["stop", "-t", "1", &name]).output();
        }
        LEASES.lock().unwrap().remove(&(self.id.clone(), self.slot));
    }
}

fn docker() -> std::process::Command {
    std::process::Command::new("docker")
}

async fn project_ids(
    cfg: &crate::config::Config,
    client: &reqwest::Client,
) -> anyhow::Result<BTreeMap<String, String>> {
    Ok(client
        .get(format!("{}/v1/node/project-ids", cfg.base()))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}

pub async fn lease_project(
    cfg: &crate::config::Config,
    client: &reqwest::Client,
    repository: &str,
) -> anyhow::Result<Option<ProjectLease>> {
    let Some(id) = project_ids(cfg, client).await?.remove(repository) else {
        return Ok(None);
    };
    let mut leases = LEASES.lock().unwrap();
    let key = agentgrid_common::sha256_hex(id.as_bytes());
    let slot = (0..)
        .find(|slot| {
            !leases.contains(&(id.clone(), *slot))
                && !cfg
                    .workspace_root
                    .join(format!("project-{key}-{slot}"))
                    .exists()
        })
        .unwrap();
    leases.insert((id.clone(), slot));
    Ok(Some(ProjectLease {
        id,
        slot,
        workspace: cfg.workspace_root.join(format!("project-{key}-{slot}")),
        container: RefCell::new(None),
    }))
}

pub async fn with_project<T>(
    lease: ProjectLease,
    future: impl std::future::Future<Output = T>,
) -> T {
    PROJECT.scope(lease, future).await
}

pub fn project_workspace() -> Option<PathBuf> {
    PROJECT.try_with(|p| p.workspace.clone()).ok()
}

pub fn project_container() -> Option<String> {
    PROJECT
        .try_with(|p| p.container.borrow().clone())
        .ok()
        .flatten()
}

/// Convert the ordinary Docker run configuration into a reusable container
/// with the same mounts, identity, network and resource ceilings. Credentials
/// are injected into the exec process only, never into container metadata.
pub(super) fn project_command(
    head: Vec<String>,
    image: String,
    program: &str,
) -> Option<(String, Vec<String>)> {
    PROJECT
        .try_with(|p| {
            let result = (|| -> anyhow::Result<Vec<String>> {
                let mut create = vec!["create".to_string()];
                let mut exec = vec!["exec".to_string(), "-i".to_string()];
                let mut args = head.into_iter().skip(1);
                while let Some(arg) = args.next() {
                    match arg.as_str() {
                        "--rm" | "-i" => {}
                        "--name" => {
                            args.next();
                        }
                        "--env" => {
                            if let Some(value) = args.next() {
                                exec.extend(["--env".into(), value]);
                            }
                        }
                        "--" => break,
                        _ => create.push(arg),
                    }
                }
                // Policy changes use a different container. The stable slot
                // workspace is mounted afresh each time the container starts.
                let fingerprint = serde_json::to_vec(&(&p.id, p.slot, &create, &image))?;
                let name = format!(
                    "agentgrid-project-{}",
                    &agentgrid_common::sha256_hex(&fingerprint)[..32]
                );
                if let Some(previous) = p.container.borrow_mut().take() {
                    let _ = docker().args(["stop", "-t", "1", &previous]).output();
                }
                if !docker().args(["inspect", &name]).output()?.status.success() {
                    create.extend([
                        "--name".into(),
                        name.clone(),
                        "--label".into(),
                        format!("agentgrid.project={}", p.id),
                        "--".into(),
                        image,
                        "sleep".into(),
                        "infinity".into(),
                    ]);
                    anyhow::ensure!(
                        docker().args(&create).output()?.status.success(),
                        "project container create failed"
                    );
                }
                anyhow::ensure!(
                    docker().args(["start", &name]).output()?.status.success(),
                    "project container start failed"
                );
                *p.container.borrow_mut() = Some(name.clone());
                exec.extend([name, program.into()]);
                Ok(exec)
            })();
            match result {
                Ok(args) => ("docker".into(), args),
                Err(e) => {
                    tracing::error!("project sandbox failed: {e}");
                    ("false".into(), vec![])
                }
            }
        })
        .ok()
}

pub async fn reap_deleted_projects(cfg: crate::config::Config, client: reqwest::Client) {
    loop {
        if let Ok(projects) = project_ids(&cfg, &client).await {
            if let Some(node) = NODE_ID.get() {
                let filter = format!("label=agentgrid.node={node}");
                let result = tokio::process::Command::new("docker")
                    .args([
                        "ps",
                        "-a",
                        "--filter",
                        &filter,
                        "--filter",
                        "label=agentgrid.project",
                        "--format",
                        "{{.ID}} {{.Label \"agentgrid.project\"}}",
                    ])
                    .output()
                    .await;
                if let Ok(result) = result {
                    if result.status.success() {
                        for line in String::from_utf8_lossy(&result.stdout).lines() {
                            let Some((container, project)) = line.split_once(' ') else {
                                continue;
                            };
                            let leased = LEASES.lock().unwrap().iter().any(|(id, _)| id == project);
                            if !projects.values().any(|id| id == project)
                                && !leased
                                && project_ids(&cfg, &client)
                                    .await
                                    .is_ok_and(|fresh| !fresh.values().any(|id| id == project))
                            {
                                let _ = tokio::process::Command::new("docker")
                                    .args(["rm", "-f", container])
                                    .output()
                                    .await;
                            }
                        }
                    }
                }
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    }
}
