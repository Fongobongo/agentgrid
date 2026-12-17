//! CP-pushed adapter setup: merge provider credentials/model ids into the
//! node's managed adapter env, persist them, and optionally install missing
//! agent CLIs using a fixed allowlist of commands (never arbitrary shell).

use std::{collections::BTreeMap, path::Path, process::Command};

use agentgrid_common::{AdapterEnvEntry, AdapterSetupPayload};

use crate::config::Config;

/// Only these adapter ids are accepted from the control plane.
const ALLOWED: &[&str] = &["mock", "opencode", "dsh", "claude", "codex", "pi", "omp"];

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

/// DSH currently requires Node.js >=24.9. Keep that runtime under AgentGrid's
/// CLI install root instead of changing the node operator's system Node.
fn install_dsh(root: &Path) -> bool {
    const NODE_VERSION: &str = "24.12.0";
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        _ => {
            tracing::warn!(
                arch = std::env::consts::ARCH,
                "DSH install supports Linux x64 and arm64"
            );
            return false;
        }
    };
    let node_root = root.join(format!("node-v{NODE_VERSION}"));
    let _ = std::fs::create_dir_all(root);
    let node = node_root.join("bin/node");
    if !node.is_file() {
        let archive = std::env::temp_dir().join(format!(
            "agentgrid-node-{NODE_VERSION}-{}.tar.xz",
            std::process::id()
        ));
        let url = format!(
            "https://nodejs.org/dist/v{NODE_VERSION}/node-v{NODE_VERSION}-linux-{arch}.tar.xz"
        );
        let downloaded = Command::new("curl")
            .args(["-fsSL", &url, "-o"])
            .arg(&archive)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !downloaded {
            tracing::warn!(%url, "failed to download the DSH Node.js runtime");
            let _ = std::fs::remove_file(&archive);
            return false;
        }
        let staging = root.join(format!(".node-v{NODE_VERSION}-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&staging);
        let extracted = Command::new("tar")
            .args(["-xJf"])
            .arg(&archive)
            .args(["-C"])
            .arg(&staging)
            .args(["--strip-components=1"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        let _ = std::fs::remove_file(&archive);
        if !extracted {
            tracing::warn!(path = %staging.display(), "failed to extract the DSH Node.js runtime");
            let _ = std::fs::remove_dir_all(&staging);
            return false;
        }
        if node_root.exists() {
            let _ = std::fs::remove_dir_all(&staging);
        } else if std::fs::rename(&staging, &node_root).is_err() {
            tracing::warn!(path = %node_root.display(), "failed to install the DSH Node.js runtime");
            let _ = std::fs::remove_dir_all(&staging);
            return false;
        }
    }

    let dsh_root = root.join("dsh");
    let path = format!(
        "{}:{}",
        node_root.join("bin").display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let dsh_cli = dsh_root.join("node_modules/.bin/dsh");
    let installed = dsh_cli.is_file()
        || Command::new(dsh_root.join("bin/npm"))
            .env("PATH", path)
            .args(["install", "--prefix"])
            .arg(&dsh_root)
            .arg("@deepseek-ai/dsh@0.2.1-rc.3")
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
    if !installed {
        tracing::warn!(path = %dsh_root.display(), "failed to install DeepSeek Harness CLI");
        return false;
    }

    let dir = bin_link_dir();
    let _ = std::fs::create_dir_all(&dir);
    let wrapper = dir.join("dsh");
    let node_bin = shell_quote(&node_root.join("bin").display().to_string());
    let dsh_bin = shell_quote(&dsh_cli.display().to_string());
    let script =
        format!("#!/bin/sh\nPATH={node_bin}:\"$PATH\"\nexport PATH\nexec {dsh_bin} \"$@\"\n");
    if std::fs::write(&wrapper, script).is_err() {
        tracing::warn!(path = %wrapper.display(), "failed to write DSH launcher");
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).is_err() {
            return false;
        }
    }
    true
}

/// Install Oh My Pi's prebuilt release. Its upstream installer validates the
/// signed release manifest and binary checksum before replacing the target.
fn install_omp() -> bool {
    let dir = bin_link_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return false;
    }
    let script =
        std::env::temp_dir().join(format!("agentgrid-omp-install-{}.sh", std::process::id()));
    let downloaded = Command::new("curl")
        .args([
            "-fsSL",
            "--connect-timeout",
            "10",
            "--max-time",
            "60",
            "https://omp.sh/install",
            "-o",
        ])
        .arg(&script)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !downloaded {
        let _ = std::fs::remove_file(&script);
        return false;
    }
    let ok = Command::new("sh")
        .arg(&script)
        .args(["--binary"])
        .env("PI_INSTALL_DIR", &dir)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let _ = std::fs::remove_file(&script);
    ok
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
        "omp" => "omp",
        "dsh" => "dsh",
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
        if !ALLOWED.iter().any(|a| a == adapter) {
            continue;
        }
        if adapter != "dsh" && !binary_missing(adapter) {
            continue;
        }
        tracing::info!(adapter = %adapter, "installing missing agent CLI");
        let ok = match adapter.as_str() {
            "claude" => npm_install(&root, "@anthropic-ai/claude-code", "claude"),
            "codex" => npm_install(&root, "@openai/codex", "codex"),
            "pi" => npm_install(&root, "@earendil-works/pi-coding-agent", "pi"),
            "omp" => install_omp(),
            "dsh" => install_dsh(&root),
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
        text.push_str(&format!("{}={}\n", entry.key, shell_quote(&entry.value)));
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
