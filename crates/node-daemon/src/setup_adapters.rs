//! CP-pushed adapter setup: merge provider credentials/model ids into the
//! node's managed adapter env, persist them, and optionally install missing
//! agent CLIs using a fixed allowlist of commands (never arbitrary shell).

use std::{collections::BTreeMap, path::Path, process::Command};

use agentgrid_common::{AdapterEnvEntry, AdapterSetupPayload};

use crate::config::Config;

/// Only these adapter ids are accepted from the control plane.
const ALLOWED: &[&str] = &["mock", "opencode", "dsh", "claude", "codex", "pi"];

fn shell_quote(value: &str) -> String {
    if value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | ':' | '-'))
    {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

fn install_root(cfg: &Config) -> std::path::PathBuf {
    std::env::var("AGENTGRID_CLI_INSTALL_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            cfg.credential_path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("agent-clis")
        })
}

/// A writable directory already on the node's PATH. The adapter binaries are
/// spawned by bare name, so installing under a private npm prefix is not
/// enough — the executable must also be reachable here.
fn bin_link_dir() -> std::path::PathBuf {
    std::env::var("AGENTGRID_CLI_BIN_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default())
                .join(".opencode/bin")
        })
}

fn npm_install(root: &Path, package: &str, bin: &str) -> bool {
    let _ = std::fs::create_dir_all(root);
    let ok = Command::new("npm")
        .args(["install", "--prefix"])
        .arg(root)
        .arg(package)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        return false;
    }
    link_bin(&root.join("node_modules/.bin").join(bin), bin)
}

fn link_bin(source: &Path, bin: &str) -> bool {
    let dir = bin_link_dir();
    if dir.join(bin).exists() {
        return true;
    }
    let _ = std::fs::create_dir_all(&dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        match symlink(source, dir.join(bin)) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(error = %e, bin = %bin, "cannot link installed CLI");
                false
            }
        }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

fn binary_missing(adapter: &str) -> bool {
    let probe = match adapter {
        "claude" => "claude",
        "codex" => "codex",
        "pi" => "pi",
        _ => return false,
    };
    !Command::new("sh")
        .args(["-c", &format!("command -v {probe} >/dev/null 2>&1")])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn install_missing(adapters: &[String], cfg: &Config) {
    let root = install_root(cfg);
    for adapter in adapters {
        if !ALLOWED.iter().any(|a| a == adapter) || !binary_missing(adapter) {
            continue;
        }
        tracing::info!(adapter = %adapter, "installing missing agent CLI");
        let ok = match adapter.as_str() {
            "claude" => npm_install(&root, "@anthropic-ai/claude-code", "claude"),
            "codex" => npm_install(&root, "@openai/codex", "codex"),
            "pi" => npm_install(&root, "@earendil-works/pi-coding-agent", "pi"),
            _ => continue,
        };
        if ok {
            tracing::info!(adapter = %adapter, "agent CLI installed");
        } else {
            tracing::warn!(adapter = %adapter, "agent CLI install failed");
        }
    }
}

/// Apply a CP setup job. Returns the number of env entries now managed.
pub async fn apply(payload: AdapterSetupPayload, cfg: &Config) -> usize {
    let adapters: Vec<String> = payload
        .adapters
        .into_iter()
        .filter(|a| ALLOWED.iter().any(|x| x == a))
        .collect();
    let mut entries: Vec<AdapterEnvEntry> = Vec::new();
    for (key, value) in payload.env {
        entries.push(AdapterEnvEntry {
            adapter: "*".into(),
            key,
            value,
        });
    }
    {
        let mut managed = cfg
            .managed_adapter_env
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for entry in entries.iter().cloned() {
            if let Some(existing) = managed
                .iter_mut()
                .find(|e| e.adapter == entry.adapter && e.key == entry.key)
            {
                existing.value = entry.value;
            } else {
                managed.push(entry);
            }
        }
    }
    // Persist for the next restart; the running daemon uses the in-memory
    // managed env immediately (AGENTGRID_ENV_FILE is only read by systemd).
    let dir = cfg
        .credential_path
        .parent()
        .unwrap_or_else(|| Path::new("."));
    let path = dir.join("adapter-setup.env");
    let mut text = String::new();
    for entry in &entries {
        text.push_str(&format!(
            "{}={}\n",
            entry.key,
            shell_quote(&entry.value)
        ));
    }
    if let Err(e) = std::fs::write(&path, text) {
        tracing::warn!(path = %path.display(), error = %e, "cannot persist adapter setup env");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    let count = entries.len();
    if payload.install {
        let job_id = payload.job_id.clone();
        let adapters = adapters.clone();
        let cfg = cfg.clone();
        tokio::task::spawn_blocking(move || {
            tracing::info!(job_id = %job_id, "adapter setup install phase started");
            install_missing(&adapters, &cfg);
        });
    }
    tracing::info!(job_id = %payload.job_id, entries = count, "adapter setup applied");
    count
}

/// Helper for the poll transport: build a payload from a raw BTreeMap.
pub fn from_parts(
    job_id: String,
    adapters: Vec<String>,
    env: BTreeMap<String, String>,
    install: bool,
) -> AdapterSetupPayload {
    AdapterSetupPayload {
        job_id,
        adapters,
        env,
        install,
    }
}
