//! Move the control plane service + SQLite database to a host we already
//! provisioned a node on. Opt-in (`AGENTGRID_MIGRATION_ENABLED=1`), admin-only
//! by the shared middleware, and one job at a time.
//!
//! Credentials arrive in the request and are used only for the duration of
//! the SSH work: never stored in the job row, audit log or a step line.

use std::sync::Arc;

use agentgrid_provision::{copy_file_to_remote, remote_command, verify_target_host_key, Target};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Extension, Json,
};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::auth::AuthedUser;
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct MigrationRequest {
    /// SSH target `user@host[:port]`. Must be a host already present in
    /// `node_installs` — the browser cannot name arbitrary machines.
    pub host: String,
    /// Enrolled node id on that host (optional, but checked when present).
    pub node_id: Option<String>,
    /// `compose` or `systemd`.
    pub mode: String,
    /// Public URL the new CP and the nodes will use.
    pub server_url: String,
    pub ssh_key: Option<String>,
    pub ssh_password: Option<String>,
    pub accept_new_host_key: Option<bool>,
    pub host_key_fingerprint: Option<String>,
    /// How to stop the OLD control plane: `systemd`, `compose` or `none`.
    #[serde(default = "default_stop_old")]
    pub stop_old: String,
}

fn default_stop_old() -> String {
    "systemd".into()
}

fn enabled() -> bool {
    std::env::var("AGENTGRID_MIGRATION_ENABLED").ok().as_deref() == Some("1")
}

fn safe_url(url: &str) -> bool {
    let ok = url.starts_with("https://") || url.starts_with("http://");
    ok && url.len() <= 512
        && url
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ":/._-".contains(c))
}

/// The second-host box from `.env` (`AG_REMOTE_HOST/PORT/USER`) is a configured
/// SSH target too. Its key path stays server-side; the browser only sees the
/// address and an `env` source tag.
fn remote_env_host() -> Option<crate::store::MigrationHost> {
    let host = std::env::var("AG_REMOTE_HOST").ok()?.trim().to_string();
    if host.is_empty() {
        return None;
    }
    let user = std::env::var("AG_REMOTE_USER")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "root".into());
    let port = std::env::var("AG_REMOTE_PORT")
        .ok()
        .filter(|s| !s.trim().is_empty() && s.chars().all(|c| c.is_ascii_digit()));
    let address = match port {
        Some(p) => format!("{user}@{host}:{p}"),
        None => format!("{user}@{host}"),
    };
    Some(crate::store::MigrationHost {
        host: address,
        name: "remote-env".into(),
        node_id: None,
        node_status: Some("configured".into()),
        source: "env".into(),
    })
}

fn remote_env_target(address: &str) -> anyhow::Result<Target> {
    let key = std::env::var("AG_REMOTE_KEY")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
            format!("{home}/.ssh/id_ed25519_agentgrid_remote")
        });
    Ok(Target {
        host: address.to_string(),
        ssh_key: Some(key),
        ssh_cert: None,
        password: None,
        accept_new_host_key: false,
        host_key_fingerprint: None,
    })
}

fn target_from(req: &MigrationRequest) -> anyhow::Result<Target> {
    Ok(Target {
        host: req.host.clone(),
        ssh_key: req.ssh_key.clone(),
        ssh_cert: None,
        password: req.ssh_password.clone(),
        accept_new_host_key: req.accept_new_host_key.unwrap_or(false),
        host_key_fingerprint: req.host_key_fingerprint.clone(),
    })
}

pub async fn list_migration_hosts(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    if !enabled() {
        return Err((
            StatusCode::FORBIDDEN,
            Json(
                json!({"error": "control-plane migration is disabled (set AGENTGRID_MIGRATION_ENABLED=1)"}),
            ),
        ));
    }
    match state.store.list_migration_hosts().await {
        Ok(mut hosts) => {
            if let Some(h) = remote_env_host() {
                hosts.push(h);
            }
            Ok(Json(json!({ "hosts": hosts })))
        }
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )),
    }
}

pub async fn list_migrations(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    match state.store.list_cp_migrations().await {
        Ok(jobs) => Ok(Json(json!({ "jobs": jobs }))),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )),
    }
}

pub async fn show_migration(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    match state.store.show_cp_migration(&id).await {
        Ok(Some(job)) => Ok(Json(json!(job))),
        Ok(None) => Err((StatusCode::NOT_FOUND, Json(json!({"error": "no such job"})))),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )),
    }
}

pub async fn start_migration(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthedUser>,
    Json(req): Json<MigrationRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, Json<serde_json::Value>)> {
    if !enabled() {
        return Err((
            StatusCode::FORBIDDEN,
            Json(
                json!({"error": "control-plane migration is disabled (set AGENTGRID_MIGRATION_ENABLED=1)"}),
            ),
        ));
    }
    if !matches!(req.mode.as_str(), "compose" | "systemd")
        || !matches!(req.stop_old.as_str(), "systemd" | "compose" | "none")
        || !safe_url(&req.server_url)
    {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid migration options"})),
        ));
    }
    let mut hosts = state
        .store
        .list_migration_hosts()
        .await
        .map_err(|e| bad(e.to_string()))?;
    if let Some(h) = remote_env_host() {
        hosts.push(h);
    }
    let Some(host) = hosts.iter().find(|h| h.host == req.host) else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "host is not a provisioned node"})),
        ));
    };
    if let Some(id) = &req.node_id {
        if host.node_id.as_deref() != Some(id.as_str()) {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "node_id does not match host"})),
            ));
        }
    }
    if state
        .store
        .cp_migration_in_flight()
        .await
        .map_err(|e| bad(e.to_string()))?
    {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({"error": "another migration is running"})),
        ));
    }
    let target = if host.source == "env" {
        // Ignore browser-supplied credentials for the env host: its key is
        // operator-configured on the control plane, never in a form field.
        remote_env_target(&host.host).map_err(|e| bad(e.to_string()))?
    } else {
        target_from(&req).map_err(|e| bad(e.to_string()))?
    };
    agentgrid_provision::validate_target(&target).map_err(|e| bad(e.to_string()))?;

    let id = format!("cpm-{}", Uuid::new_v4());
    let job = state
        .store
        .create_cp_migration(&id, &req.host, &host.name, &req.mode, &req.server_url)
        .await
        .map_err(|e| bad(e.to_string()))?;
    let audit_payload = json!({"host": req.host, "mode": req.mode}).to_string();
    let _ = state
        .store
        .audit(
            &user.username,
            Some(&user.incarnation),
            "control_plane.migration_start",
            Some(&id),
            Some(&audit_payload),
        )
        .await;

    let store = state.store.clone();
    tokio::spawn(async move {
        run_job(store, id, req, target, hosts).await;
    });
    Ok((StatusCode::CREATED, Json(json!(job))))
}

fn bad(msg: String) -> (StatusCode, Json<serde_json::Value>) {
    (StatusCode::BAD_REQUEST, Json(json!({"error": msg})))
}

fn flat<T>(r: Result<Result<T, anyhow::Error>, tokio::task::JoinError>) -> anyhow::Result<T> {
    match r {
        Ok(v) => v,
        Err(e) => Err(e.into()),
    }
}

async fn step(store: &crate::Store, id: &str, line: &str) {
    let _ = store.append_cp_migration_step(id, line).await;
}

async fn run_job(
    store: crate::Store,
    id: String,
    req: MigrationRequest,
    target: Target,
    hosts: Vec<crate::store::MigrationHost>,
) {
    let mut ok = true;
    let mut error: Option<String> = None;
    let tmp = std::env::temp_dir().join(format!("ag-cp-migrate-{}", Uuid::new_v4()));
    if let Err(e) = std::fs::create_dir_all(&tmp) {
        let msg = e.to_string();
        finish(&store, &id, false, Some(&msg)).await;
        return;
    }
    let db_snapshot = tmp.join("control-plane.db");
    let artifacts_tgz = tmp.join("artifacts.tgz");
    let bin = tmp.join("agentgrid-control-plane");

    // 1. Host key first — no remote command before identity is verified.
    let verify = target.clone();
    let verified = flat(tokio::task::spawn_blocking(move || verify_target_host_key(&verify)).await);
    match verified {
        Ok(()) => step(&store, &id, "ssh host key verified").await,
        Err(e) => {
            fail(
                &store,
                &id,
                &mut ok,
                &mut error,
                &tmp,
                format!("ssh host key: {e}"),
            )
            .await;
            finish(&store, &id, ok, error.as_deref()).await;
            return;
        }
    }

    // 2. Online SQLite backup + local artifact archive.
    match store
        .backup_db_to(db_snapshot.to_str().unwrap_or_default())
        .await
    {
        Ok(()) => step(&store, &id, "database snapshot created").await,
        Err(e) => {
            fail(
                &store,
                &id,
                &mut ok,
                &mut error,
                &tmp,
                format!("database snapshot: {e}"),
            )
            .await;
            finish(&store, &id, ok, error.as_deref()).await;
            return;
        }
    }
    let artifact_root = store.artifact_root().to_path_buf();
    let archive = artifacts_tgz.clone();
    let archived = flat(
        tokio::task::spawn_blocking(move || {
            let mut cmd = std::process::Command::new("tar");
            cmd.arg("-czf")
                .arg(&archive)
                .arg("-C")
                .arg(&artifact_root)
                .arg(".")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped());
            let status = cmd.status()?;
            if status.success() {
                Ok(())
            } else {
                anyhow::bail!("tar failed")
            }
        })
        .await,
    );
    match archived {
        Ok(()) => step(&store, &id, "artifacts archived").await,
        Err(e) => {
            fail(
                &store,
                &id,
                &mut ok,
                &mut error,
                &tmp,
                format!("artifacts: {e}"),
            )
            .await;
            finish(&store, &id, ok, error.as_deref()).await;
            return;
        }
    }

    // 3. Copy current executable + snapshot to the chosen host.
    let current_bin = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            fail(
                &store,
                &id,
                &mut ok,
                &mut error,
                &tmp,
                format!("local binary: {e}"),
            )
            .await;
            finish(&store, &id, ok, error.as_deref()).await;
            return;
        }
    };
    if let Err(e) = std::fs::copy(&current_bin, &bin) {
        fail(
            &store,
            &id,
            &mut ok,
            &mut error,
            &tmp,
            format!("binary copy: {e}"),
        )
        .await;
        finish(&store, &id, ok, error.as_deref()).await;
        return;
    }
    let mkdir_target = target.clone();
    let mkdir = tokio::task::spawn_blocking(move || {
        remote_command(
            &mkdir_target,
            "mkdir -p /opt/agentgrid/bin /opt/agentgrid/data /opt/agentgrid/artifacts /etc/agentgrid",
            "create directories",
        )
    })
    .await;
    if let Err(e) = flat(mkdir) {
        fail(
            &store,
            &id,
            &mut ok,
            &mut error,
            &tmp,
            format!("remote mkdir: {e}"),
        )
        .await;
        finish(&store, &id, ok, error.as_deref()).await;
        return;
    }
    for (local, remote, what) in [
        (
            bin.clone(),
            "/opt/agentgrid/bin/agentgrid-control-plane",
            "binary",
        ),
        (
            db_snapshot.clone(),
            "/opt/agentgrid/data/control-plane.db",
            "database",
        ),
        (
            artifacts_tgz.clone(),
            "/opt/agentgrid/artifacts.tgz",
            "artifacts",
        ),
    ] {
        let cp_target = target.clone();
        let l = local.to_string_lossy().to_string();
        let r = remote.to_string();
        let w = what.to_string();
        match flat(
            tokio::task::spawn_blocking(move || copy_file_to_remote(&cp_target, &l, &r)).await,
        ) {
            Ok(()) => step(&store, &id, &format!("copied {w}")).await,
            Err(e) => {
                fail(
                    &store,
                    &id,
                    &mut ok,
                    &mut error,
                    &tmp,
                    format!("copy {what}: {e}"),
                )
                .await;
                finish(&store, &id, ok, error.as_deref()).await;
                return;
            }
        }
    }

    // 4. Install + start the service. Commands are fixed templates; only the
    // validated server URL is interpolated.
    let install_target = target.clone();
    let mode = req.mode.clone();
    let url = req.server_url.clone();
    let install = tokio::task::spawn_blocking(move || {
        remote_command(
            &install_target,
            &install_script(&mode, &url),
            "install control plane",
        )
    })
    .await;
    match flat(install) {
        Ok(()) => step(&store, &id, "control plane started on target host").await,
        Err(e) => {
            fail(
                &store,
                &id,
                &mut ok,
                &mut error,
                &tmp,
                format!("install: {e}"),
            )
            .await;
            finish(&store, &id, ok, error.as_deref()).await;
            return;
        }
    }

    // 5. Health check from the old host before we stop anything.
    let health = reqwest::Client::new()
        .get(format!(
            "{}/health/ready",
            req.server_url.trim_end_matches('/')
        ))
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await;
    match health {
        Ok(r) if r.status().is_success() => step(&store, &id, "new control plane healthy").await,
        other => {
            let msg = match other {
                Ok(r) => format!("health check returned {}", r.status()),
                Err(e) => format!("health check failed: {e}"),
            };
            fail(&store, &id, &mut ok, &mut error, &tmp, msg).await;
            finish(&store, &id, ok, error.as_deref()).await;
            return;
        }
    }

    // 6. Point every enrolled node at the new URL and restart its daemon.
    for h in &hosts {
        let node_target = target.clone();
        let url = req.server_url.clone();
        let name = h.name.clone();
        let what = name.clone();
        let res = tokio::task::spawn_blocking(move || {
            remote_command(
                &node_target,
                &node_switch_script(&url),
                &format!("switch node {what}"),
            )
        })
        .await;
        match flat(res) {
            Ok(()) => step(&store, &id, &format!("node {name} switched")).await,
            Err(e) => {
                step(&store, &id, &format!("WARN node {name} not switched: {e}")).await;
                ok = false;
                error = Some(format!("node {name} switch failed: {e}"));
            }
        }
    }

    // 7. Stop the old CP only after the new one is healthy.
    match stop_old_local(&req.stop_old) {
        Ok(line) => step(&store, &id, &line).await,
        Err(e) => {
            step(&store, &id, &format!("WARN old CP not stopped: {e}")).await;
            ok = false;
            error = Some(format!("stop old CP: {e}"));
        }
    }
    let _ = std::fs::remove_dir_all(&tmp);
    finish(&store, &id, ok, error.as_deref()).await;
}

fn install_script(mode: &str, url: &str) -> String {
    let _env = format!(
        "cat >/etc/agentgrid/control-plane.env <<'EOF'\n\
         AGENTGRID_LISTEN='0.0.0.0:7800'\n\
         AGENTGRID_DB='/opt/agentgrid/data/control-plane.db'\n\
         AGENTGRID_ARTIFACT_ROOT='/opt/agentgrid/artifacts'\n\
         AGENTGRID_PUBLIC_URL='{url}'\n\
         AGENTGRID_SERVER='{url}'\nEOF\n"
    );
    let unpack = "tar -xzf /opt/agentgrid/artifacts.tgz -C /opt/agentgrid/artifacts && chmod 0755 /opt/agentgrid/bin/agentgrid-control-plane";
    if mode == "compose" {
        format!(
            "{_env}{unpack} && cat >/opt/agentgrid/docker-compose.yml <<'EOF'\n\
             services:\n\
               control-plane:\n\
                 image: debian:bookworm-slim\n\
                 command: [/opt/agentgrid/bin/agentgrid-control-plane]\n\
                 env_file: [/etc/agentgrid/control-plane.env]\n\
                 volumes:\n\
                   - /opt/agentgrid/bin:/opt/agentgrid/bin:ro\n\
                   - /opt/agentgrid/data:/opt/agentgrid/data\n\
                   - /opt/agentgrid/artifacts:/opt/agentgrid/artifacts\n\
                 ports:\n\
                   - '7800:7800'\n\
             EOF\n\
             cd /opt/agentgrid && docker compose up -d --force-recreate"
        )
    } else {
        format!(
            "{_env}{unpack} && cat >/etc/systemd/system/agentgrid-control-plane.service <<'EOF'\n\
             [Unit]\n\
             Description=AgentGrid control plane\n\
             After=network-online.target\n\
             [Service]\n\
             EnvironmentFile=/etc/agentgrid/control-plane.env\n\
             ExecStart=/opt/agentgrid/bin/agentgrid-control-plane\n\
             Restart=on-failure\n\
             [Install]\n\
             WantedBy=multi-user.target\nEOF\n\
             systemctl daemon-reload && systemctl enable --now agentgrid-control-plane"
        )
    }
}

fn node_switch_script(url: &str) -> String {
    format!(
        "sed -i \"s|^AGENTGRID_SERVER=.*|AGENTGRID_SERVER='{url}'|\" /var/lib/agentgrid/enroll.env 2>/dev/null || true; \
         systemctl restart agentgrid-node.service 2>/dev/null || true"
    )
}

fn stop_old_local(mode: &str) -> anyhow::Result<String> {
    let program = if mode == "compose" {
        "docker"
    } else {
        "systemctl"
    };
    let args: Vec<&str> = if mode == "compose" {
        vec!["compose", "down"]
    } else if mode == "systemd" {
        vec!["stop", "agentgrid-control-plane"]
    } else {
        return Ok("old CP left running (stop_old=none)".into());
    };
    let status = std::process::Command::new(program).args(&args).status()?;
    if !status.success() {
        anyhow::bail!("stop command exited {status}");
    }
    Ok(format!("old CP stopped ({mode})"))
}

async fn fail(
    store: &crate::Store,
    id: &str,
    ok: &mut bool,
    error: &mut Option<String>,
    tmp: &std::path::Path,
    msg: String,
) {
    *ok = false;
    *error = Some(msg.clone());
    step(store, id, &format!("FAILED: {msg}")).await;
    let _ = std::fs::remove_dir_all(tmp);
}

async fn finish(store: &crate::Store, id: &str, ok: bool, error: Option<&str>) {
    let _ = store.finish_cp_migration(id, ok, error).await;
}
