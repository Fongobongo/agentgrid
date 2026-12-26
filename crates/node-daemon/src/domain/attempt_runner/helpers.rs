#![allow(unused_imports)]

//! Attempt runner: orchestrates a single task attempt end-to-end — workspace
//! preparation, adapter execution (ACP or wrapper), validation, artifact
//! upload, completion reporting, and cleanup.

use std::sync::Arc;
use std::time::Duration;

use agentgrid_adapters::SpawnRequest;
use agentgrid_common::{Assignment, CompleteAttemptRequest, EventKind};
use anyhow::Result;
use reqwest::Client;
use serde_json::json;
use tokio::sync::Mutex;

use crate::artifact_spool;
use crate::capabilities::resolve_adapter_bin;
use crate::completion::{ack_attempt, create_agent_session, report_complete, AckOutcome};
use crate::config::Config;
use crate::evals;
use crate::event_sink::EventSink;
use crate::git;
use crate::io::upload_if_exists;
use crate::outbox;
use crate::process_supervisor;
use crate::profiles::{
    agent_profile, check_adapter_compatibility, fetch_agent_profile, native_projection_files,
    profile_limits, provenance_from_env,
};
use crate::sandbox;
use crate::validation::run_validation;

/// Plan 1.8 (#15): rotate to the next token for the first account whose env
/// var matches `cfg.adapter_env` (or the first account when none match), so
/// `drive_acp_session` re-launches the adapter with the next provider token
/// after a 429. Mutates `cfg.adapter_env` in place (replaces the value for the
/// account's env, or appends it). Returns `false` when the pool is exhausted
/// or empty — the caller must not retry again.
pub(crate) fn rotate_account_token(cfg: &mut Config, index: &mut usize) -> bool {
    let Some(acc) = cfg.accounts.get(*index) else {
        return false; // pool empty or exhausted
    };
    if acc.tokens.len() < 2 {
        return false; // single token: nothing to rotate to
    }
    // Pick the next token (skip the one already in adapter_env, if present).
    let current = cfg
        .adapter_env
        .iter()
        .find(|(k, _)| k == &acc.env)
        .map(|(_, v)| v.clone());
    let next = acc
        .tokens
        .iter()
        .find(|t| Some(t.as_str()) != current.as_deref())
        .cloned()
        .unwrap_or_else(|| acc.tokens[0].clone());
    if let Some(slot) = cfg.adapter_env.iter_mut().find(|(k, _)| k == &acc.env) {
        slot.1 = next;
    } else {
        cfg.adapter_env.push((acc.env.clone(), next));
    }
    *index += 1;
    true
}
/// Plan 1.13 follow-up: spawn `ag index --out .idx.json` on the worktree
/// (gated by `AGENTGRID_REPO_INDEX=1`, default off — runs the walker on every
/// attempt; only opt in when the adapter has no built-in codebase awareness and
/// the per-attempt token price pays for itself). On success the JSON packet
/// lives at `<worktree>/.idx.json`; a digest (top-levels + symbol names) is
/// spliced above the profile text.
///
/// `ag` is resolved from `AGENTGRID_INDEX_BIN` (default `ag`) and must be on
/// PATH. On any failure (binary missing, parse error, non-zero exit) the
/// profile text is returned unchanged — the slow path never blocks the agent.
pub(crate) fn maybe_with_repo_digest(profile_text: &str, worktree: &std::path::Path) -> String {
    if std::env::var("AGENTGRID_REPO_INDEX").ok().as_deref() != Some("1") {
        return profile_text.to_string();
    }
    let bin = std::env::var("AGENTGRID_INDEX_BIN").unwrap_or_else(|_| "ag".into());
    let out = worktree.join(".idx.json");
    // ponytail: synchronous subprocess inside the attempt prep path. The
    // indexer walk on a small repo is ~50 ms; on a huge one the cost is paid
    // once per attempt and only when an operator opts in. Async spawn would
    // add ceremony without saving wall time (we block prep either way).
    let status = match std::process::Command::new(&bin)
        .arg("index")
        .arg(worktree)
        .arg("--out")
        .arg(&out)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    {
        Ok(s) => s,
        Err(_) => return profile_text.to_string(),
    };
    if !status.success() {
        return profile_text.to_string();
    }
    let bytes = match std::fs::read(&out) {
        Ok(b) => b,
        Err(_) => return profile_text.to_string(),
    };
    // Pull just enough of the packet sketch to render a digest; serde_json::Value
    // keeps the helper allocation-light and resilient to packet shape evolution.
    let v: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => return profile_text.to_string(),
    };
    let digest = render_digest(&v);
    format!("{digest}\n---\n\n{profile_text}")
}
/// Render the compact digest spliced above the profile text.
///
/// Two caps, both about token cost: 20 files, and 12 names per file. The
/// packet now includes methods, so a single large module can hold a hundred
/// names — without the per-file cap one file would spend the whole digest.
/// Elided names are counted, not dropped silently: an agent that sees
/// "(+90 more)" knows to open `.idx.json` instead of assuming the list is all.
pub(crate) fn render_digest(v: &serde_json::Value) -> String {
    let commit = v.get("commit").and_then(|x| x.as_str()).unwrap_or("");
    let total_files = v
        .get("summary")
        .and_then(|s| s.get("total_files"))
        .and_then(|x| x.as_u64())
        .unwrap_or(0);
    let total_syms = v
        .get("summary")
        .and_then(|s| s.get("total_symbols"))
        .and_then(|x| x.as_u64())
        .unwrap_or(0);
    let mut digest = format!(
        "## Repo index (commit {commit})\n\
         {total_files} files, {total_syms} symbols.\
         See `.idx.json` for the full packet.\n"
    );
    if let Some(files) = v.get("files").and_then(|f| f.as_array()) {
        for f in files.iter().take(20) {
            let path = f.get("path").and_then(|x| x.as_str()).unwrap_or("");
            if let Some(syms) = f.get("symbols").and_then(|s| s.as_array()) {
                let names: Vec<&str> = syms
                    .iter()
                    .filter_map(|s| s.get("name").and_then(|n| n.as_str()))
                    .take(12)
                    .collect();
                if !names.is_empty() {
                    let more = syms.len().saturating_sub(names.len());
                    let tail = if more > 0 {
                        format!(" (+{more} more)")
                    } else {
                        String::new()
                    };
                    digest.push_str(&format!("\n- `{path}`: {}{tail}\n", names.join(" · ")));
                }
            }
        }
    }
    digest
}
/// Audit ND-3: finalize the workspace without `?`-aborting the attempt. A
/// finalize error used to propagate out of `run_attempt` - no completion was
/// reported (the CP kept the attempt `running` until the reaper) and the
/// worktree leaked until the 24h prune. Returns `(sha, error_code)`; a `None`
/// sha from a successful non-git / no-commit finalize is NOT a failure.
pub(crate) async fn finalize_or_fail(
    ws: git::Workspace,
    node_name: String,
    attempt_id: &str,
) -> (Option<String>, Option<String>) {
    match tokio::task::spawn_blocking(move || git::finalize_workspace(ws, &node_name)).await {
        Ok(Ok(sha)) => (sha, None),
        Ok(Err(e)) => {
            tracing::error!(attempt_id = %attempt_id, "workspace finalize failed: {e:#}");
            (None, Some(git::failure_code(&e)))
        }
        Err(e) => {
            tracing::error!(attempt_id = %attempt_id, "workspace finalize task panicked: {e}");
            (None, Some("infrastructure_failed".into()))
        }
    }
}
