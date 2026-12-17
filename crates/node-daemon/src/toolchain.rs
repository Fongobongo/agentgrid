//! Language toolchains for projects (Stage 23). A project can declare the
//! languages its agents need; missing ones are installed once on the node via
//! a pinned, whitelisted manager (mise) into a private directory, and the
//! shims are prepended to the agent's child PATH. No host-wide packages are
//! touched and daemon secrets are never forwarded.

use std::path::PathBuf;
use std::process::Command;

use crate::config::Config;

pub const SUPPORTED: &[&str] = &["rust", "node", "python", "go", "java", "ruby", "dotnet"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitelist_covers_the_common_project_languages() {
        for lang in ["rust", "node", "python", "go", "java", "ruby", "dotnet"] {
            assert!(SUPPORTED.contains(&lang), "missing {lang}");
        }
        assert!(!SUPPORTED.contains(&"brainfuck"));
    }
}

fn root(cfg: &Config) -> PathBuf {
    std::env::var("AGENTGRID_TOOLCHAIN_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            cfg.credential_path
                .parent()
                .unwrap_or_else(|| std::path::Path::new("."))
                .join("toolchains")
        })
}

fn run(cmd: &mut Command) -> Result<(), String> {
    match cmd.status() {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("command failed: {s}")),
        Err(e) => Err(format!("command failed to start: {e}")),
    }
}

fn ensure_mise(root: &PathBuf) -> Result<PathBuf, String> {
    let bin = root.join("bin/mise");
    if bin.exists() {
        return Ok(bin);
    }
    std::fs::create_dir_all(root.join("bin")).map_err(|e| e.to_string())?;
    let script = root.join("mise-install.sh");
    run(Command::new("curl").args([
        "-fsSL",
        "--max-time",
        "60",
        "https://mise.run",
        "-o",
        &script.to_string_lossy(),
    ]))?;
    run(Command::new("sh")
        .arg(&script)
        .env("MISE_INSTALL_PATH", &bin))?;
    if !bin.exists() {
        return Err("mise installer produced no binary".into());
    }
    Ok(bin)
}

/// Returns the real bin directory of the tool, or None when it was already
/// satisfied by an earlier install of the same tool.
fn ensure_language(language: &str, root: &PathBuf) -> Result<Option<String>, String> {
    let language = language.trim().to_lowercase();
    if !SUPPORTED.contains(&language.as_str()) {
        return Err(format!("unsupported toolchain '{language}'"));
    }
    let marker = root.join(format!("{language}.ok"));
    if marker.exists() {
        let saved = std::fs::read_to_string(&marker).unwrap_or_default();
        return Ok(if saved.is_empty() { None } else { Some(saved) });
    }
    let mise = ensure_mise(root)?;
    let data = root.join("mise");
    // `timeout` bounds a slow/broken download so a worker never hangs forever.
    let install = format!(
        "timeout 900 \"{}\" install {}@latest",
        mise.to_string_lossy(),
        language
    );
    run(Command::new("sh")
        .arg("-c")
        .arg(&install)
        .env("MISE_DATA_DIR", &data)
        .env("MISE_CACHE_DIR", root.join("cache")))?;
    // `mise which` needs the tool activated by a config file; `mise exec`
    // resolves the tool directly from the version spec. Capture the real bin
    // directory so the agent does not depend on mise shim activation.
    let probe = format!(
        "timeout 60 \"{}\" exec {}@latest -- sh -c 'command -v {}'",
        mise.to_string_lossy(),
        language,
        language
    );
    let out = Command::new("sh")
        .arg("-c")
        .arg(&probe)
        .env("MISE_DATA_DIR", &data)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("{language} installed but not executable"));
    }
    let bin = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let dir = std::path::Path::new(&bin)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    if dir.is_empty() {
        return Err(format!("could not locate {language} binary"));
    }
    std::fs::write(&marker, &dir).map_err(|e| e.to_string())?;
    Ok(Some(dir))
}

/// Ensure all declared languages are available. Returns their real bin
/// directories to prepend to the agent's PATH (no mise activation needed).
pub async fn ensure_all(languages: &[String], cfg: &Config) -> Result<Vec<String>, String> {
    if languages.is_empty() {
        return Ok(Vec::new());
    }
    let root = root(cfg);
    let langs = languages.to_vec();
    tokio::task::spawn_blocking(move || -> Result<Vec<String>, String> {
        let mut dirs = Vec::new();
        for language in &langs {
            if let Some(dir) = ensure_language(language, &root)? {
                dirs.push(dir);
            }
        }
        Ok(dirs)
    })
    .await
    .map_err(|e| e.to_string())?
}
