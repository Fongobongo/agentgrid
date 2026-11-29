//! Shared CLI primitives: response envelopes, uniform API errors, credentials
//! and the one HTTP helper used by more than one command family.
//!
//! This module sits *below* every command family (`commands`, `nodes`,
//! `registry`, `workflow`, `tui`, …). It knows nothing about handlers or clap
//! arguments, so the dependency arrow never points back up at them.

use agentgrid_common::LoginResponse;
use anyhow::{Context, Result};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

/// Extract `items` from the control plane's ListResponse envelope
/// (`{"items":[...],"next_cursor":...}`); list endpoints no longer return a
/// bare array.
pub(crate) fn list_items(v: &serde_json::Value) -> Vec<serde_json::Value> {
    v.get("items")
        .and_then(|i| i.as_array())
        .cloned()
        .unwrap_or_default()
}

/// Unified API error format (plan 6.1): one consistent message shape for
/// non-2xx responses, with an actionable hint where the cause is obvious
/// (401/403 = missing/expired session -> `ag login`).
pub(crate) fn api_error(status: reqwest::StatusCode, what: &str) -> anyhow::Error {
    use reqwest::StatusCode as S;
    match status {
        S::UNAUTHORIZED | S::FORBIDDEN => {
            anyhow::anyhow!("{what} failed ({status}): not authenticated — run `ag login` first")
        }
        S::NOT_FOUND => anyhow::anyhow!("{what}: not found"),
        s => anyhow::anyhow!("{what} failed ({s})"),
    }
}

/// Uniform non-2xx gate: every CLI command funnels through `api_error` so
/// 401/403 always get the login hint and 404 reads "not found".
pub(crate) fn err_if_fail(status: reqwest::StatusCode, what: &str) -> Result<()> {
    if status.is_success() {
        Ok(())
    } else {
        Err(api_error(status, what))
    }
}

/// Mint a one-time enrollment token via the control-plane API.
///
/// `host`/`name` are optional and exist for one reason: the token mint is the
/// only thing every install path has in common, so naming the host here is what
/// lets the control plane record "a token went out for this host" even when the
/// install itself runs on the operator's laptop and never touches
/// `/v1/node-installs`. `ag token create` passes neither — it is a bare token
/// for a host the operator enrolls by hand.
pub(crate) async fn create_enrollment_token(
    client: &reqwest::Client,
    base: &str,
    host: Option<&str>,
    name: Option<&str>,
) -> Result<String> {
    let mut rb = client.post(format!("{base}/v1/nodes/enrollment-token"));
    if let Some(host) = host {
        rb = rb.json(&serde_json::json!({ "host": host, "name": name }));
    }
    let resp = rb.send().await.context("enrollment-token request failed")?;
    if !resp.status().is_success() {
        anyhow::bail!(
            "token creation failed ({}): are you logged in? (ag login)",
            resp.status()
        );
    }
    let body: serde_json::Value = resp.json().await?;
    body.get("token")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .context("enrollment-token response missing 'token'")
}

fn dirs_config() -> std::path::PathBuf {
    std::env::var("XDG_CONFIG_HOME")
        .ok()
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|h| std::path::PathBuf::from(h).join(".config"))
        })
        .unwrap_or_else(|| std::path::PathBuf::from(".config"))
}

fn credential_path() -> std::path::PathBuf {
    let mut dir = dirs_config();
    dir.push("agentgrid");
    dir.push("credentials");
    dir
}

/// Load a previously stored session token, if present.
pub(crate) fn load_token() -> Option<String> {
    let content = std::fs::read_to_string(credential_path()).ok()?;
    serde_json::from_str::<LoginResponse>(&content)
        .ok()
        .map(|r| r.token)
}

/// Persist a session token with 0600 perms (Stage 4.1). Returns the path
/// written so callers can report it without reaching back into this module.
pub(crate) fn save_token(token: &str) -> Result<std::path::PathBuf> {
    let path = credential_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(
        &path,
        serde_json::to_string(&LoginResponse {
            token: token.to_string(),
        })?,
    )?;
    #[cfg(unix)]
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    Ok(path)
}
