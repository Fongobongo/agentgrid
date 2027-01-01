//! Reusable Docker containers. Each concurrent attempt leases its own project
//! slot, so a stopped container's writable layer survives between attempts.
use super::*;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

static LEASES: LazyLock<Mutex<HashSet<(String, usize)>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

// Serialize assignment of new slots with removal of stopped containers.
// Running attempts never need this lock to finish or send a heartbeat.
static ALLOCATION: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

tokio::task_local! {
    static PROJECT: ProjectLease;
}

pub struct ProjectLease {
    id: String,
    slot: usize,
    workspace: PathBuf,
    container: RefCell<Option<String>>,
    scratch: RefCell<Option<tempfile::TempDir>>,
}

impl Drop for ProjectLease {
    fn drop(&mut self) {
        if let Some(name) = self.container.get_mut().take() {
            let _ = docker().args(["stop", "-t", "1", &name]).output();
        }
        // Detach before releasing the slot. Large Rust targets can take seconds
        // to unlink, so never block the heartbeat or a new lease on that work.
        if let Some(dir) = self.scratch.get_mut().take() {
            let trash = dir
                .path()
                .with_file_name(format!(".scratch-{}", uuid::Uuid::new_v4()));
            if std::fs::rename(dir.path(), &trash).is_ok() {
                let _ = dir.keep();
                let clean = move || {
                    if let Err(error) = std::fs::remove_dir_all(&trash) {
                        tracing::warn!(?trash, %error, "project scratch cleanup failed");
                    }
                };
                if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                    runtime.spawn_blocking(clean);
                } else {
                    clean();
                }
            }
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
    let _allocation = ALLOCATION.lock().await;
    let mut leases = LEASES.lock().unwrap();
    let key = agentgrid_common::sha256_hex(id.as_bytes());
    let slot = (0..)
        .find(|slot| {
            !leases.contains(&(id.clone(), *slot))
                && !cfg
                    .workspace_root
                    .join(format!("project-{key}-{slot}"))
                    .exists()
                && !cfg
                    .workspace_root
                    .join(format!("project-{key}-{slot}.tmp"))
                    .exists()
        })
        .unwrap();
    leases.insert((id.clone(), slot));
    Ok(Some(ProjectLease {
        id,
        slot,
        workspace: cfg.workspace_root.join(format!("project-{key}-{slot}")),
        container: RefCell::new(None),
        scratch: RefCell::new(None),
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

// Keep Docker's bind source stable across leases, but give each lease a
// fresh directory. Only package archives are shared between equivalent slots.
fn mount_scratch(p: &ProjectLease, create: &mut Vec<String>, image: &str) -> anyhow::Result<()> {
    if create.iter().any(|a| a == "--read-only") {
        return Ok(()); // Already has a per-start /tmp tmpfs.
    }
    #[cfg(unix)]
    {
        // A different sandbox uid cannot use a node-owned private directory.
        // Preserve the existing isolation for custom run-as configurations.
        let uid = unsafe { libc::geteuid() }.to_string();
        if !create
            .windows(2)
            .any(|w| w[0] == "--user" && w[1].split(':').next() == Some(&uid))
        {
            return Ok(());
        }
    }
    let root = p
        .workspace
        .parent()
        .ok_or_else(|| anyhow::anyhow!("missing workspace root"))?;
    let tmp = p.workspace.with_extension("tmp");
    let mut scratch = p.scratch.borrow_mut();
    if scratch.is_none() {
        let dir = tempfile::Builder::new()
            .prefix(tmp.file_name().unwrap())
            .rand_bytes(0)
            .tempdir_in(root)?;
        for path in [
            "cargo/registry/cache",
            ".cargo/registry/cache",
            ".npm/_cacache",
        ] {
            std::fs::create_dir_all(dir.path().join(path))?;
        }
        *scratch = Some(dir);
    }
    // Normalize only the slot-specific worktree mounts. Network, identity,
    // image, read-only policy and other project settings remain in the key.
    let workspace = p.workspace.file_name().unwrap().to_string_lossy();
    let policy: Vec<_> = create
        .iter()
        .map(|arg| arg.replace(workspace.as_ref(), "$WORKTREE"))
        .collect();
    let scope = agentgrid_common::sha256_hex(&serde_json::to_vec(&(&p.id, image, policy))?);
    create.extend(["-v".into(), format!("{}:/tmp", tmp.display())]);
    for (name, destination) in [
        ("cargo", "cargo/registry/cache"),
        ("cargo", ".cargo/registry/cache"),
        ("npm", ".npm/_cacache"),
    ] {
        let cache = root.join(format!(".downloads-{scope}-{name}"));
        std::fs::create_dir_all(&cache)?;
        anyhow::ensure!(cache.symlink_metadata()?.is_dir(), "invalid download cache");
        create.extend([
            "-v".into(),
            format!("{}:/tmp/{destination}", cache.display()),
        ]);
    }
    Ok(())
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
                mount_scratch(p, &mut create, &image)?;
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
                        "--label".into(),
                        format!("agentgrid.slot={}", p.slot),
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

fn under_pressure(root: &std::path::Path, floor: u64) -> bool {
    let free = crate::settings::heartbeat::read_free_disk_mb(root);
    crate::settings::heartbeat::below_floor(free, floor)
}

fn leased(project: &str, slot: Option<usize>) -> bool {
    LEASES
        .lock()
        .unwrap()
        .iter()
        .any(|(id, n)| id == project && slot.is_none_or(|slot| slot == *n))
}

fn download_dir(name: &str) -> bool {
    name.strip_prefix(".downloads-")
        .and_then(|s| s.split_once('-'))
        .is_some_and(|(key, kind)| {
            key.len() == 64
                && key.bytes().all(|c| c.is_ascii_hexdigit())
                && matches!(kind, "cargo" | "npm")
        })
}

// Cache roots are direct children owned by this daemon. Detach under the
// allocation lock, then unlink outside it. Never traverse a cache symlink.
async fn reclaim_downloads(root: &std::path::Path, floor: u64) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        if !download_dir(&entry.file_name().to_string_lossy())
            || !entry.file_type().is_ok_and(|t| t.is_dir())
        {
            continue;
        }
        let trash = root.join(format!(".scratch-{}", uuid::Uuid::new_v4()));
        {
            let _allocation = ALLOCATION.lock().await;
            if !LEASES.lock().unwrap().is_empty() || !under_pressure(root, floor) {
                return;
            }
            if std::fs::rename(entry.path(), &trash).is_err() {
                continue;
            }
        }
        if let Err(error) = tokio::fs::remove_dir_all(&trash).await {
            tracing::warn!(?trash, %error, "download cache cleanup failed");
        }
    }
}

pub async fn reap_deleted_projects(cfg: crate::config::Config, client: reqwest::Client) {
    let floor = std::env::var("AGENTGRID_MIN_FREE_DISK_MB")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(5120)
        .saturating_add(2048);
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
    loop {
        interval.tick().await;
        let Some(node) = NODE_ID.get() else { continue };
        let Ok(projects) = project_ids(&cfg, &client).await else {
            continue;
        };
        let result = tokio::process::Command::new("docker")
            .args([
                "ps",
                "-a",
                "--no-trunc",
                "--filter",
                &format!("label=agentgrid.node={node}"),
                "--filter",
                "label=agentgrid.project",
                "--format",
                r#"{{.ID}} {{.State}} {{.Label "agentgrid.project"}} {{.Label "agentgrid.slot"}}"#,
            ])
            .output()
            .await;
        let Ok(output) = result else { continue };
        if !output.status.success() {
            continue;
        }
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let mut fields = line.split_whitespace();
            let (Some(container), Some(state), Some(project)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let slot = fields.next().and_then(|s| s.parse().ok());
            let deleted = !projects.values().any(|id| id == project)
                && project_ids(&cfg, &client)
                    .await
                    .is_ok_and(|fresh| !fresh.values().any(|id| id == project));
            if !deleted && (state != "exited" || !under_pressure(&cfg.workspace_root, floor)) {
                continue;
            }
            let _allocation = ALLOCATION.lock().await;
            if leased(project, if deleted { None } else { slot }) {
                continue;
            }
            let mut cmd = tokio::process::Command::new("docker");
            cmd.arg("rm");
            if deleted {
                cmd.arg("-f");
            }
            if cmd
                .arg(container)
                .output()
                .await
                .is_ok_and(|o| o.status.success())
            {
                tracing::info!(container, project, deleted, "removed project container");
            }
        }
        if under_pressure(&cfg.workspace_root, floor) {
            reclaim_downloads(&cfg.workspace_root, floor).await;
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::path::Path;

    fn lease(root: &Path, id: &str, slot: usize) -> ProjectLease {
        ProjectLease {
            id: id.into(),
            slot,
            workspace: root.join(format!("project-{id}-{slot}")),
            container: RefCell::new(None),
            scratch: RefCell::new(None),
        }
    }

    fn mounts(p: &ProjectLease, access: &str) -> Vec<String> {
        let mut args = vec![
            "--user".into(),
            unsafe { libc::geteuid() }.to_string(),
            "-v".into(),
            format!("{}:/ag{access}", p.workspace.display()),
        ];
        mount_scratch(p, &mut args, "runtime").unwrap();
        args
    }

    #[test]
    fn scratch_lasts_one_lease_and_downloads_are_scoped() {
        let root = tempfile::tempdir().unwrap();
        let lease1 = lease(root.path(), "a", 0);
        let first = mounts(&lease1, "");
        let scratch = lease1.workspace.with_extension("tmp");
        std::fs::write(scratch.join("private"), b"one").unwrap();
        assert_eq!(mounts(&lease1, ""), first);
        assert!(scratch.join("private").exists());
        let other = lease(root.path(), "a", 1);
        let second = mounts(&other, "");
        assert_ne!(first[5], second[5]);
        assert_eq!(first[6..], second[6..]);
        assert_ne!(first[6..], mounts(&other, ":ro")[6..]);
        assert_ne!(first[6..], mounts(&lease(root.path(), "b", 0), "")[6..]);
        drop(lease1);
        assert!(!scratch.exists());
        let next = lease(root.path(), "a", 0);
        assert_eq!(first, mounts(&next, ""));
        assert!(!scratch.join("private").exists());
    }

    #[tokio::test]
    async fn pressure_reclaims_only_managed_downloads() {
        let root = tempfile::tempdir().unwrap();
        let cache = root
            .path()
            .join(format!(".downloads-{}-cargo", "a".repeat(64)));
        let unrelated = root.path().join(".downloads-not-managed");
        for path in [&cache, &unrelated] {
            std::fs::create_dir(path).unwrap();
        }
        reclaim_downloads(root.path(), 0).await;
        assert!(cache.exists());
        let owner = "busy".to_string();
        LEASES.lock().unwrap().insert((owner.clone(), 1));
        assert!(leased(&owner, Some(1)) && leased(&owner, None));
        assert!(!leased(&owner, Some(2)));
        reclaim_downloads(root.path(), u64::MAX).await;
        LEASES.lock().unwrap().remove(&(owner, 1));
        assert!(cache.exists());
        reclaim_downloads(root.path(), u64::MAX).await;
        assert!(!cache.exists() && unrelated.exists());
    }

    #[tokio::test]
    async fn docker_reuses_container_without_previous_build_tree() {
        if std::env::var("AG_RUST_TEST_DOCKER").as_deref() != Ok("1") {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let mut previous_id = None;
        let mut last = String::new();
        for script in [
            "test ! -e /tmp/old && touch /tmp/old /tmp/cargo/registry/cache/archive /tmp/.npm/_cacache/pkg",
            "test ! -e /tmp/old && test -f /tmp/cargo/registry/cache/archive && test -f /tmp/.npm/_cacache/pkg",
        ] {
            let p = lease(root.path(), &id, 0);
            let name = with_project(p, async {
                let args = vec!["run".into(), "--network".into(), "none".into(),
                    "--entrypoint".into(), "".into(), "--user".into(), unsafe { libc::geteuid() }.to_string()];
                let (bin, mut argv) = project_command(args, "agentgrid-agent-runtime:local".into(), "sh").unwrap();
                argv.extend(["-ec".into(),script.into()]);
                let result = std::process::Command::new(bin).args(argv).status().unwrap();
                assert!(result.success());
                project_container().unwrap()
            }).await;
            let inspect = docker().args(["inspect", "--format", "{{.Id}}", &name]).output().unwrap();
            assert!(inspect.status.success());
            if let Some(id) = previous_id.replace(inspect.stdout.clone()) {
                assert_eq!(id, inspect.stdout);
            }
            last = name;
        }
        assert!(docker().args(["rm", &last]).status().unwrap().success());
    }
}
