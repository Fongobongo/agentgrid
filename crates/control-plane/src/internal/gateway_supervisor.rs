//! Supervision of the separate `agentgrid-gateway` process.
//!
//! The CP does not need a chat provider of its own: the gateway is a separate
//! binary that reads its config from CP. But an operator who configured the
//! integration in the UI should not have to open a shell to start it, so the
//! CP can spawn and stop that binary, expose its status/tail and (optionally)
//! start it at boot.
//!
//! The child gets a short-lived admin JWT via env (never on the command line),
//! `--from-control-plane`, and on Unix a `PR_SET_PDEATHSIG` so it cannot be
//! orphaned if the CP is killed. `kill_on_drop` covers the graceful path.

use std::{
    fs::OpenOptions,
    path::{Path, PathBuf},
    process::Stdio,
};

use anyhow::{bail, Context, Result};
use chrono::Utc;
use serde::Serialize;
use tokio::{process::Child, sync::Mutex};

#[derive(Debug, Clone, Serialize)]
pub struct GatewayStatus {
    pub running: bool,
    pub pid: Option<u32>,
    pub started_at: Option<String>,
    pub bin: String,
    pub log: String,
    pub server: String,
    pub last_exit: Option<String>,
}

struct Running {
    child: Child,
    started_at: String,
}

pub struct GatewaySupervisor {
    inner: Mutex<Option<Running>>,
    last_exit: Mutex<Option<String>>,
    bin: PathBuf,
    log: PathBuf,
    server: String,
}

fn server_from_env() -> String {
    // The gateway talks to the CP over loopback — the same host — so even a
    // CP bound to 0.0.0.0 or a public interface needs only 127.0.0.1 here.
    let port = std::env::var("AGENTGRID_LISTEN")
        .ok()
        .and_then(|s| s.rsplit_once(':').map(|(_, p)| p.to_string()))
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(7800);
    std::env::var("AGENTGRID_GATEWAY_SERVER")
        .unwrap_or_else(|_| format!("http://127.0.0.1:{port}"))
}

impl GatewaySupervisor {
    pub fn from_env(db_path: &str) -> Self {
        let bin = std::env::var("AGENTGRID_GATEWAY_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(|d| d.join("agentgrid-gateway")))
                    .unwrap_or_else(|| PathBuf::from("agentgrid-gateway"))
            });
        let log = std::env::var("AGENTGRID_GATEWAY_LOG")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                Path::new(db_path)
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .join("gateway.log")
            });
        Self {
            inner: Mutex::new(None),
            last_exit: Mutex::new(None),
            bin,
            log,
            server: server_from_env(),
        }
    }

    async fn status_locked(&self, guard: &mut Option<Running>) -> GatewayStatus {
        let mut running = false;
        let mut pid = None;
        let mut started_at = None;
        if let Some(r) = guard.as_mut() {
            if let Ok(Some(exit)) = r.child.try_wait() {
                *self.last_exit.lock().await = Some(exit.to_string());
                guard.take();
            } else {
                running = true;
                pid = r.child.id();
                started_at = Some(r.started_at.clone());
            }
        }
        GatewayStatus {
            running,
            pid,
            started_at,
            bin: self.bin.display().to_string(),
            log: self.log.display().to_string(),
            server: self.server.clone(),
            last_exit: self.last_exit.lock().await.clone(),
        }
    }

    /// Start the gateway unless it is already running. `token` is an admin
    /// JWT minted by the CP for this child process.
    pub async fn start(&self, token: &str) -> Result<GatewayStatus> {
        let mut guard = self.inner.lock().await;
        if let Some(r) = guard.as_mut() {
            if r.child.try_wait()?.is_none() {
                return Ok(self.status_locked(&mut guard).await);
            }
            *self.last_exit.lock().await = Some("exited".into());
            guard.take();
        }
        if !self.bin.is_file() {
            bail!(
                "gateway binary not found at {} (set AGENTGRID_GATEWAY_BIN)",
                self.bin.display()
            );
        }
        if let Some(parent) = self.log.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let stdout = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log)
            .with_context(|| format!("open gateway log {}", self.log.display()))?;
        let stderr = stdout.try_clone()?;

        let mut cmd = tokio::process::Command::new(&self.bin);
        cmd.arg("run")
            .arg("--control-plane")
            .arg(&self.server)
            .arg("--from-control-plane")
            .env("AGENTGRID_GATEWAY_TOKEN", token)
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr))
            .kill_on_drop(true);
        #[cfg(unix)]
        {
            unsafe {
                cmd.pre_exec(|| {
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        let child = cmd
            .spawn()
            .with_context(|| format!("spawn gateway {}", self.bin.display()))?;
        let started = Utc::now().to_rfc3339();
        *self.last_exit.lock().await = None;
        let status = GatewayStatus {
            running: true,
            pid: child.id(),
            started_at: Some(started.clone()),
            bin: self.bin.display().to_string(),
            log: self.log.display().to_string(),
            server: self.server.clone(),
            last_exit: None,
        };
        *guard = Some(Running { child, started_at: started });
        Ok(status)
    }

    pub async fn stop(&self) -> Result<GatewayStatus> {
        let mut guard = self.inner.lock().await;
        if let Some(mut r) = guard.take() {
            let _ = r.child.kill().await;
            let _ = r.child.wait().await;
            *self.last_exit.lock().await = Some("stopped by operator".into());
        }
        Ok(self.status_locked(&mut guard).await)
    }

    pub async fn status(&self) -> GatewayStatus {
        let mut guard = self.inner.lock().await;
        self.status_locked(&mut guard).await
    }

    /// Last `lines` lines of the child's stdout/stderr (both go to one file).
    pub fn tail(&self, lines: usize) -> String {
        let text = std::fs::read_to_string(&self.log).unwrap_or_default();
        let all: Vec<&str> = text.lines().collect();
        let from = all.len().saturating_sub(lines.max(1));
        all[from..].join("\n")
    }
}
