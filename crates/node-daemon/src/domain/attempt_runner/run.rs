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

use super::phase::PhaseClock;
use super::{
    finalize_or_fail, github_writeback, maybe_with_repo_digest, record_session_note,
    rotate_account_token,
};
use crate::artifact_spool;
use crate::capabilities::resolve_adapter_bin;
use crate::completion::{ack_attempt, create_agent_session, report_complete, AckOutcome};
use crate::config::Config;
use crate::evals;
use crate::event_sink::EventSink;
use crate::git;
use crate::io::upload_if_exists;
use crate::outbox;

/// Parse a role's CSV guard list. Empty/whitespace entries are dropped so a
/// blank role guard cleanly falls back to the node-wide policy.
fn parse_guard_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}
use crate::process_supervisor;
use crate::profiles::{
    agent_profile, check_adapter_compatibility, fetch_agent_profile, native_projection_files,
    profile_limits, provenance_from_env,
};
use crate::sandbox;
use crate::validation::run_validation;

/// Retry policy for provider 429s. These are daemon-wide env settings, so the
/// same policy applies to every ACP adapter regardless of provider.
fn provider_429_retry_policy() -> (u32, bool, u64) {
    let max_retries = std::env::var("AGENTGRID_429_MAX_RETRIES")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(100);
    let exponential = std::env::var("AGENTGRID_429_BACKOFF")
        .ok()
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("exponential"));
    let max_backoff_secs = std::env::var("AGENTGRID_429_BACKOFF_MAX_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(300);
    (max_retries, exponential, max_backoff_secs)
}

/// `retry` is 1-based. Linear waits 1, 2, 3… seconds; exponential waits
/// 1, 2, 4… seconds and is capped to keep a long retry budget bounded.
fn provider_429_backoff(retry: u32, exponential: bool, max_secs: u64) -> Duration {
    let secs = if exponential {
        1u64.checked_shl(retry.saturating_sub(1))
            .unwrap_or(u64::MAX)
    } else {
        u64::from(retry)
    };
    Duration::from_secs(secs.min(max_secs))
}

pub async fn run_attempt(cfg: Config, client: Client, assignment: Assignment) -> Result<()> {
    if cfg.sandbox == sandbox::SandboxKind::Docker {
        if let Some(lease) = sandbox::lease_project(&cfg, &client, &assignment.repository).await? {
            return sandbox::with_project(lease, run_attempt_inner(cfg, client, assignment)).await;
        }
    }
    run_attempt_inner(cfg, client, assignment).await
}

async fn run_attempt_inner(cfg: Config, client: Client, mut assignment: Assignment) -> Result<()> {
    /// Reclaim the worktree + branch on an early exit AFTER prepare_workspace
    /// but BEFORE the normal finalize path (ack-rejected / adapter-missing).
    /// Without this those paths leaked the worktree dir/gitlink to the 24 h
    /// prune and the `agent/<task>/<n>` branch forever.
    pub(crate) async fn drop_workspace_early(ws: &crate::git::Workspace, attempt_id: &str) {
        let path = ws.path.clone();
        let repo = ws.repo_dir.clone();
        let branch =
            (ws.is_git && ws.branch.is_some()).then(|| ws.branch.clone().unwrap_or_default());
        tokio::task::spawn_blocking(move || {
            crate::git::cleanup_workspace(&path, repo.as_deref(), branch.as_deref());
        })
        .await
        .ok();
        tracing::info!(attempt_id, "reclaimed workspace on early exit");
    }

    // WS Cancel messages wake the supervisor via this notifier (plan 0.3 2.3);
    // unregistered automatically when the attempt finishes.
    let _cancel_guard = crate::completion::CancelGuard::new(&assignment.attempt_id);
    // ADR 0025: phase timings; the workspace phase closes before a sink exists.
    let mut clock = PhaseClock::new();
    let repo_root = cfg.repository_root.clone();
    let ws_root = cfg.workspace_root.clone();
    let prep_assignment = assignment.clone();
    let upstream = assignment.upstream_commits.clone();
    let upstream_task_ids = assignment.upstream_task_ids.clone();
    // Stage 8 / line 257: distributed workflow without a shared Git remote —
    // fetch each upstream worker's `changes.patch` artifact from the CP up
    // front so `prepare_workspace` can `git apply` it when the commit SHA is
    // not reachable via `git fetch origin <sha>`. Parallel indices.
    let mut upstream_patches: Vec<(String, Vec<u8>)> = Vec::new();
    for (sha, task_id) in upstream.iter().zip(upstream_task_ids.iter()) {
        if task_id.is_empty() {
            continue;
        }
        let url = format!(
            "{}/v1/node/tasks/{}/artifacts/changes.patch",
            cfg.base(),
            task_id
        );
        match client.get(&url).send().await {
            Ok(r) if r.status().is_success() => match r.bytes().await {
                Ok(b) => {
                    let mut patch = b.to_vec();
                    // Older nodes stripped the final newline from git diff.
                    // Restore it for previously published patch artifacts.
                    if !patch.is_empty() && patch.last() != Some(&b'\n') {
                        patch.push(b'\n');
                    }
                    upstream_patches.push((sha.clone(), patch));
                }
                Err(e) => tracing::warn!("upstream {sha} changes.patch read failed: {e}"),
            },
            Ok(r) => tracing::warn!(
                "upstream {sha} changes.patch fetch status {}; will rely on git fetch",
                r.status()
            ),
            Err(e) => tracing::warn!("upstream {sha} changes.patch fetch error: {e}"),
        }
    }
    let workspace_override = sandbox::project_workspace();
    let docker = cfg.sandbox == sandbox::SandboxKind::Docker;
    let (ws, _git_view, reviewed) = tokio::task::spawn_blocking(move || -> Result<_> {
        let ws = if workspace_override.is_some() {
            git::prepare_workspace_at(
                &repo_root,
                &ws_root,
                &prep_assignment,
                &upstream,
                &upstream_patches,
                workspace_override,
            )
        } else {
            git::prepare_workspace(
                &repo_root,
                &ws_root,
                &prep_assignment,
                &upstream,
                &upstream_patches,
            )
        }?;
        let view = if docker {
            match git::prepare_git_view(&ws) {
                Ok(view) => view,
                Err(error) => {
                    git::cleanup_workspace(&ws.path, ws.repo_dir.as_deref(), ws.branch.as_deref());
                    return Err(error.context("prepare sandbox Git history"));
                }
            }
        } else {
            None
        };
        let reviewed =
            if prep_assignment.publication.is_some() && prep_assignment.read_only && !prep_assignment.git_url.is_empty() {
                Some(git::workspace_head(&ws)?)
            } else {
                None
            };
        Ok((ws, view, reviewed))
    })
    .await??;
    tracing::info!(attempt_id = %assignment.attempt_id, git = ws.is_git, "starting attempt");
    clock.close("workspace");
    if let Some(instructions) = ws.conflict_prompt() {
        assignment.prompt.insert_str(0, &instructions);
    }

    // Hardening P1 item 32 / audit X-B9: capture the remote HEAD at attempt
    // *start* — the capture used to sit after the agent finished, making it
    // identical to the finish value and voiding the start→finish drift audit
    // field. Best-effort — None on any git failure; never blocks the attempt.
    let remote_head_at_start = if ws.is_git {
        let repo_dir = ws.repo_dir.clone();
        tokio::task::spawn_blocking(move || repo_dir.as_deref().and_then(git::remote_head_at))
            .await
            .ok()
            .flatten()
    } else {
        None
    };

    // Stage 2.1: a durable event outbox for this attempt, so a daemon kill no
    // longer drops the in-flight event tail (redelivered on next startup;
    // CP ingest is idempotent on (attempt_id, sequence)).
    let outbox = Arc::new(outbox::EventOutbox::open(
        &cfg.outbox_root,
        &assignment.attempt_id,
    )?);
    // If a prior run left undelivered events for this attempt, re-queue them
    // into the sink once it exists so they go out before new ones (sequence
    // order preserved by pending()).
    let pending = outbox.pending().unwrap_or_default();
    if !pending.is_empty() {
        tracing::info!(attempt_id = %assignment.attempt_id, count = pending.len(), "requeueing undelivered outbox events");
    }

    let plan_scan = if assignment.read_only
        && ws.is_git
        && assignment
            .prompt
            .contains(agentgrid_common::plans::SCAN_PREFIX)
    {
        super::plans::prepare(&ws.path, &mut assignment.prompt).await
    } else {
        None
    };

    // Agent profile (idea 6): an optional system prompt for this adapter,
    // projected into the worktree as AGENTS.md before the agent runs. Sourced
    // from AGENTGRID_AGENT_PROFILE_<ID> (a path to a .md file, or inline text).
    // Stage 13: prefer the control-plane active profile (full: prompt +
    // autonomy + resource limits); fall back to env for the system prompt
    // (env sources are text-only, no autonomy/limits).
    let cp_profile = fetch_agent_profile(&client, &cfg.base(), &assignment.adapter).await;
    // Stage 20: a specialized role's prompt wins over the adapter profile.
    let prompt_text: Option<String> = assignment
        .role
        .as_ref()
        .map(|r| r.effective_system_prompt())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            // Stage 22: project rules override the CP default profile; a
            // specialized role still wins over both.
            assignment.project_prompt.clone().filter(|s| !s.is_empty())
        })
        .or_else(|| {
            cp_profile
                .as_ref()
                .map(|p| p.system_prompt.clone())
                .filter(|s| !s.is_empty())
                .or_else(|| agent_profile(&assignment.adapter))
        });
    if let Some(text) = &prompt_text {
        // Plan 1.13 follow-up: inject a top-level symbol digest from a
        // `ag index --out <path>` run on the worktree into the system prompt,
        // cost-gated by `AGENTGRID_REPO_INDEX=1` (default off — every attempt
        // spins the indexer, so the token price every run). The digest lands
        // above the profile text as a `## Repo index (commit …)` section,
        // giving agents without built-in codebase awareness a map of fn/type
        // entry points before they start writing. `--out` writes the JSON
        // packet to `<worktree>/.idx.json` so a future cache layer can hash.
        let text = maybe_with_repo_digest(text, &ws.path);
        let p = ws.path.join("AGENTS.md");
        let _ = tokio::fs::write(&p, &text).await;
        for rel in native_projection_files(&assignment.adapter) {
            let f = ws.path.join(rel);
            if let Some(parent) = f.parent() {
                let _ = tokio::fs::create_dir_all(parent).await;
            }
            let _ = tokio::fs::write(&f, &text).await;
        }
    }

    // Plan 2.5 (#22b): on a retry the CP ships `eval_cases` on the assignment.
    // Materialise them into `<worktree>/.agentgrid/evals/` *before* the agent
    // starts so the agent sees the obligation list when reading the worktree
    // (the verifier reads, not writes), and so the post-agent probe can just
    // shell-probe every `*.yaml` under the dir.
    let mut pinned_eval_cases: Vec<evals::EvalCase> = Vec::new();
    if !assignment.eval_cases.is_empty() && !assignment.read_only {
        pinned_eval_cases = evals::materialize_eval_cases(
            &ws.path,
            &assignment.task_id,
            &assignment.eval_cases,
            &cfg.base(),
            &assignment.fencing_token,
            &client,
        )
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(attempt_id = %assignment.attempt_id, "eval-case materialize failed: {e}");
            Vec::new()
        });
        if !pinned_eval_cases.is_empty() {
            tracing::info!(
                attempt_id = %assignment.attempt_id,
                n = pinned_eval_cases.len(),
                "materialised eval suite into worktree (commands hash-pinned in daemon memory)"
            );
        }
    }

    if cfg
        .adapters
        .iter()
        .find(|s| s.id == assignment.adapter)
        .map(|s| s.protocol)
        == Some(crate::config::AdapterProtocol::Acp)
    {
        let sink = EventSink::new(
            assignment.attempt_id.clone(),
            client.clone(),
            cfg.base(),
            assignment.fencing_token.clone(),
            outbox.clone(),
        );
        sink.watch_disk(&ws.path, &cfg.outbox_root, crate::settings::heartbeat::critical_floor());
        sink.requeue(pending).await;
        if let Some(scan) = &plan_scan {
            sink.push(
                agentgrid_common::EventType::Status,
                json!({"kind":"project_plans","scan":scan}),
            )
            .await;
        }
        // Per-task cost ceilings ride the sink: the ACP select loop kills
        // the session when the accumulated adapter usage passes either one.
        sink.set_budget(assignment.max_tokens, assignment.max_cost_cents);
        if matches!(
            ack_attempt(
                &client,
                &cfg.base(),
                &assignment.attempt_id,
                &assignment.fencing_token,
            )
            .await,
            AckOutcome::Rejected
        ) {
            tracing::warn!(
                attempt_id = %assignment.attempt_id,
                "ack rejected: lease reverted or cancelled on the CP; dropping assignment \
                 before spawning the agent"
            );
            drop_workspace_early(&ws, &assignment.attempt_id).await;
            return Ok(());
        }
        create_agent_session(
            &client,
            &cfg.base(),
            &assignment.attempt_id,
            &assignment.adapter,
            &assignment.fencing_token,
        )
        .await;
        // On a provider 429 (surfaced as a rate-limit error event by the
        // adapter), rotate credentials when configured, then re-drive the ACP
        // session with a configurable backoff. The worktree is preserved.
        let mut cfg = cfg.clone();
        let mut account_index = 0usize;
        // Defaults: 100 retries, linear 1-second increments. Operators can
        // switch to exponential backoff through AGENTGRID_429_BACKOFF.
        let (max_rate_limit_retries, exponential_backoff, max_backoff_secs) =
            provider_429_retry_policy();
        let mut rate_limit_retries = 0u32;
        let res = loop {
            let session =
                crate::drive_acp_session(&cfg, &client, &assignment, &ws.path, sink.clone()).await;
            // The ACP process has exited at this point; remove its named
            // sandbox for successes, failures, retries, and infrastructure
            // errors alike. The worktree remains available for finalization.
            crate::sandbox::remove_sandbox_container(&assignment.attempt_id).await;
            let res = session?;
            if !res.rate_limited || rate_limit_retries >= max_rate_limit_retries {
                break res;
            }
            rate_limit_retries += 1;
            let rotated = rotate_account_token(&mut cfg, &mut account_index);
            let backoff =
                provider_429_backoff(rate_limit_retries, exponential_backoff, max_backoff_secs);
            tracing::warn!(
                attempt_id = %assignment.attempt_id,
                account_index,
                retry = rate_limit_retries,
                backoff_secs = backoff.as_secs(),
                account_rotated = rotated,
                "provider 429; backing off and retrying attempt"
            );
            // Plan 1.8 (#15): record the rotation for the heartbeat usage
            // endpoint.
            if rotated {
                if let Some(acc) = cfg.accounts.get(account_index.saturating_sub(1)) {
                    crate::account_usage::note_rate_limited(&acc.env);
                }
            }
            sink.push(
                EventKind::Log.to_event_type(),
                json!({ "kind": "feedback", "account_rotated": rotated, "round": rate_limit_retries }),
            )
            .await;
            tokio::time::sleep(backoff).await;
        };
        // Plan 1.8 (#15): record the attempt against the account env backing
        // this adapter (first account entry whose env is set in adapter_env,
        // or none).
        if let Some(acc) = cfg.accounts.first() {
            crate::account_usage::note_attempt(&acc.env);
        }
        // Stage 2.3: keep the per-attempt repo_dir/branch for cleanup after finalize takes ws.
        let workdir = ws.path.clone();
        let cleanup_repo = ws.repo_dir.clone();
        let cleanup_branch =
            (ws.is_git && ws.branch.is_some()).then(|| ws.branch.clone().unwrap_or_default());
        let cleanup_path = ws.path.clone();
        // Wrapper parity: capture the resolved base before `ws` moves into
        // finalize, and the finish-side remote HEAD after the agent ran —
        // the ACP completion used to hardcode both to None (plus drop the
        // captured plan), voiding the X-B9 drift audit on every ACP attempt
        // and silently disabling the Stage-13 PlanReady pause.
        let resolved_base_sha = ws.base_commit.clone();
        let (commit_sha, finalize_failed) =
            finalize_or_fail(ws, cfg.node_name.clone(), &assignment.attempt_id).await;
        let remote_head_at_finish = {
            let repo_dir = cleanup_repo.clone();
            tokio::task::spawn_blocking(move || {
                repo_dir.as_deref().and_then(crate::git::remote_head_at)
            })
            .await
            .ok()
            .flatten()
        };
        // Run the optional validation command — the ACP path used to skip it,
        // silently leaving validation_command unenforced for ACP agents. The
        // diff is already committed so it survives a validation failure.
        // Stage 11.4.
        let mut exit_code = if res.success { 0 } else { 1 };
        let mut error_code = res.error_code;
        if sink.spool_full() {
            exit_code = 1;
            error_code = Some("spool_full".into());
        }
        if let Some(reason) = finalize_failed {
            exit_code = 1;
            error_code = Some(reason);
        }
        if exit_code == 0 {
            if let Some(cmd) = &assignment.validation_command {
                let vto = std::time::Duration::from_secs(
                    assignment.validation_timeout_secs.unwrap_or(300),
                );
                let cancel_url = format!(
                    "{}/v1/node/attempts/{}/cancel",
                    cfg.base(),
                    assignment.attempt_id
                );
                match run_validation(
                    &workdir,
                    cmd,
                    vto,
                    cancel_url,
                    client.clone(),
                    &cfg.base(),
                    &assignment.attempt_id,
                    &assignment.fencing_token,
                    &sink,
                    &cfg.effective_secrets(),
                )
                .await
                {
                    Ok(o) if o.disk_low => {
                        exit_code = 1;
                        error_code = Some("disk_low".into());
                    }
                    Ok(o) if o.timed_out => {
                        exit_code = o.code.max(1);
                        error_code = Some("validation_timeout".into());
                    }
                    Ok(o) if o.cancelled => {
                        exit_code = o.code.max(1);
                        error_code = Some("validation_cancelled".into());
                    }
                    Ok(o) if o.code != 0 => {
                        exit_code = o.code;
                        error_code = Some("validation_failed".into());
                    }
                    Err(e) => {
                        tracing::error!("ACP validation failed to run: {e}");
                        error_code = Some("validation_failed".into());
                    }
                    _ => {}
                }
            }
        }
        // Plan 2.5 (#22b): eval suite probe for retry attempts (cases were
        // materialised into the worktree at attempt start). Runs after the
        // ACP-loop validation so a passing fix must also re-prove every
        // accumulated eval case.
        if exit_code == 0 && !assignment.eval_cases.is_empty() {
            match evals::probe_evals(&workdir, &pinned_eval_cases, evals::EVAL_TIMEOUT).await {
                Ok(o) if o.ok => {}
                Ok(o) => {
                    sink.push(
                        EventKind::Log.to_event_type(),
                        json!({ "kind": "eval_fail", "log": o.log }),
                    )
                    .await;
                    exit_code = 1;
                    error_code = Some("eval_failed".into());
                }
                Err(e) => {
                    sink.push(
                        EventKind::Log.to_event_type(),
                        json!({ "kind": "eval_fail", "log": format!("eval probe error: {e}") }),
                    )
                    .await;
                    exit_code = 1;
                    error_code = Some("eval_failed".into());
                }
            }
        }
        // Feature "opencode profiles": error-threshold self-heal. On a
        // successful attempt reset the streak; on a config-class error
        // (invalid model, provider deny, missing credentials) count it and
        // trigger a pulled refresh when the streak crosses the threshold.
        // The pull itself is best-effort: a CP outage leaves the daemon
        // running under its on-disk config.
        let config_err_payload = serde_json::json!({
            "exit_code": exit_code,
            "error_code": error_code.as_deref().unwrap_or(""),
            "adapter": assignment.adapter,
        });
        // Wrapper-branch parity (audit ND-1/ND-2): upload the produced
        // artifacts and drain the durable outbox BEFORE the completion, so
        // the CP sees the full event stream and the patch while the attempt
        // is still live. The ACP flusher died with drive_acp_session, so
        // this disk-ground-truth drain is the only delivery path left —
        // without it the eval/validation events written above would strand
        // on disk forever (startup recovery never replays event outboxes of
        // terminal attempts) and changes.patch would be destroyed by the
        // cleanup below without ever reaching the CP.
        let spool_root = cfg.artifact_spool_root.clone();
        if commit_sha.is_some() {
            upload_if_exists(
                &client,
                &cfg.base(),
                &assignment.attempt_id,
                "changes.patch",
                &workdir.join("changes.patch"),
                &assignment.fencing_token,
                &spool_root,
                cfg.max_artifact_size,
            )
            .await;
        }
        upload_if_exists(
            &client,
            &cfg.base(),
            &assignment.attempt_id,
            "validation.log",
            &workdir.join("validation.log"),
            &assignment.fencing_token,
            &spool_root,
            cfg.max_artifact_size,
        )
        .await;

        if exit_code == 0 && error_code.is_none() {
            if let Err(e) = super::finish_assembly(
                &cfg,
                &assignment,
                &sink,
                cleanup_repo.as_deref(),
                reviewed.as_deref(),
                commit_sha.as_deref(),
            )
            .await
            {
                tracing::warn!("assembly finalization failed: {e}");
                exit_code = 1;
                error_code = Some(if assignment.publication.is_some() && assignment.read_only && !sink.review_approved() {
                    "verification_rejected".into()
                } else {
                    "assembly_verification_failed".into()
                });
            }
        }
        // Competitor-gap feature (GitHub write-back), ACP parity: same
        // best-effort semantics as the wrapper path — before cleanup, after
        // a clean finish.
        if assignment.github_push && exit_code == 0 && error_code.is_none() && commit_sha.is_some()
        {
            github_writeback(&cfg, &assignment, &sink, &cleanup_repo, &cleanup_branch).await;
        }

        sink.drain_outbox(tokio::time::Instant::now() + Duration::from_secs(60))
            .await;
        // Hardening P1 item 11 (wrapper parity): report which artifacts are
        // still owed so operators see the outstanding set.
        let pending_artifacts: Vec<String> = artifact_spool::pending(&cfg.artifact_spool_root)
            .ok()
            .map(|p| {
                p.iter()
                    .filter(|(aid, _, _)| aid == &assignment.attempt_id)
                    .map(|(_, name, _)| name.clone())
                    .collect()
            })
            .unwrap_or_default();
        report_complete(
            &client,
            &cfg.base(),
            &assignment.attempt_id,
            exit_code,
            commit_sha,
            error_code,
            res.session_id.clone(),
            // Wrapper parity (audit follow-up): ship the captured Stage-13
            // plan, the resolved base and the finish-side remote head — all
            // three were hardcoded None on this path.
            sink.take_plan(),
            resolved_base_sha,
            // Audit X-B9: the start-side capture is now taken at attempt
            // start (shared above), so the ACP completion carries real drift
            // data instead of a hardcoded None.
            remote_head_at_start.clone(),
            remote_head_at_finish,
            assignment.provenance.clone().or_else(provenance_from_env),
            pending_artifacts,
            // ACP path is single-shot (no feedback loop) — always 0 rounds.
            0,
            &cfg.completion_outbox,
            &assignment.fencing_token,
        )
        .await;
        // Wrapper parity: post-completion ground-truth redelivery — events
        // still on disk after the pre-drain (CP flapped mid-drain) are
        // delivered now while the CP is known-up.
        sink.drain_outbox(tokio::time::Instant::now() + Duration::from_secs(15))
            .await;
        // Audit X-N1: terminal attempt — drop the drained spool file so it
        // stops counting against the global outbox quota.
        outbox.discard();
        if exit_code == 0 {
            crate::config_error::note_attempt_succeeded();
        } else {
            if crate::config_error::note_config_error(&config_err_payload) {
                let cfg_cl = cfg.clone();
                let client_cl = client.clone();
                if let Some(cred_cl) = crate::config::process_credential() {
                    tokio::spawn(async move {
                        if let Err(e) = crate::opencode_config::pull_and_apply(
                            &cfg_cl,
                            &client_cl,
                            &cred_cl,
                            "error_threshold",
                            None,
                        )
                        .await
                        {
                            tracing::warn!("error-triggered opencode-config pull failed: {e}");
                        }
                    });
                }
            }
        }
        // Stage 2.3: reclaim the per-attempt worktree and branch now the attempt
        // is terminal (prevents long-lived worktree/branch retention leaking disk).
        tokio::task::spawn_blocking(move || {
            git::cleanup_workspace(
                &cleanup_path,
                cleanup_repo.as_deref(),
                cleanup_branch.as_deref(),
            )
        })
        .await
        .ok();
        return Ok(());
    }

    // Raw adapter output is mirrored to disk as a safety net against CLI
    // output-format changes (Stage 3.1): the structured events may be lossy,
    // but the raw log is always preserved as an artifact. The worktree is
    // agent-writable, so the file is created without following a link there.
    let raw_path = ws.path.join("agent-raw-output.log");
    let raw_file = crate::artifact_spool::create_owned(&raw_path, true)
        .await
        .ok()
        .map(|f| Arc::new(Mutex::new(f)));

    // Stage 2.4: run strictly the adapter the control plane assigned; an
    // unknown or missing adapter binary is an infrastructure failure, not a
    // silent fallback to whatever binary happens to be configured.
    // Stage 10: `zeroshot` is a cluster executor, not a wrapper binary — it
    // resolves to the executor CLI (`AGENTGRID_ZEROSHOT_BIN`, default
    // `zeroshot`), and a missing binary reports the reserved
    // `zeroshot_unavailable` detail (ADR 0014).
    let is_zeroshot = assignment.adapter == "zeroshot";
    let bin = if is_zeroshot {
        match crate::zeroshot::resolve_zeroshot_bin() {
            Some(b) => b,
            None => {
                tracing::error!(
                    attempt_id = %assignment.attempt_id,
                    "zeroshot executor binary not found; reporting infrastructure_failed:zeroshot_unavailable"
                );
                report_complete(
                    &client,
                    &cfg.base(),
                    &assignment.attempt_id,
                    127,
                    None,
                    Some("infrastructure_failed:zeroshot_unavailable".into()),
                    None,
                    None,
                    None,
                    None,
                    None,
                    assignment.provenance.clone().or_else(provenance_from_env),
                    vec![],
                    0,
                    &cfg.completion_outbox,
                    &assignment.fencing_token,
                )
                .await;
                drop_workspace_early(&ws, &assignment.attempt_id).await;
                return Ok(());
            }
        }
    } else {
        match resolve_adapter_bin(&assignment.adapter) {
            Some(b) => b,
            None => {
                tracing::error!(
                    attempt_id = %assignment.attempt_id,
                    adapter = %assignment.adapter,
                    "adapter binary not found; reporting infrastructure_failed"
                );
                report_complete(
                    &client,
                    &cfg.base(),
                    &assignment.attempt_id,
                    127,
                    None,
                    Some("infrastructure_failed".into()),
                    None,
                    None,
                    None,
                    None,
                    None,
                    assignment.provenance.clone().or_else(provenance_from_env),
                    vec![],
                    0,
                    &cfg.completion_outbox,
                    &assignment.fencing_token,
                )
                .await;
                drop_workspace_early(&ws, &assignment.attempt_id).await;
                return Ok(());
            }
        }
    };
    // Stage 10: the host-side executor binary for post-run kill/export — the
    // per-round `sb_program` may be a sandbox router, but kill/export always
    // run on the host, never inside the sandbox.
    let zs_host_bin: Option<String> = if is_zeroshot { Some(bin.clone()) } else { None };
    // Stage 3.2: spawn through the ExecutionBackend contract (native process).
    // Stage 11.2 / line 358: the legacy wrapper path is now sandboxed too via
    // `sandbox_prefix` -> `SpawnRequest::sandbox_prefix_args` (matches the ACP
    // path's `sandbox_command`); `AGENTGRID_SANDBOX=docker` pulls the adapter
    // runs inside the configured image. Default `none` is passthrough.
    //
    // Feedback loop (Stage 11.4): when a validation_command is configured and
    // the agent exits 0 but validation fails, re-spawn the agent with the
    // validation error appended to the prompt (same worktree) so it can fix
    // its own output. Bounded by AGENTGRID_FEEDBACK_RETRIES (default 0 = off,
    // backward compatible). Each round reuses the same sink/flusher so all
    // events stay under one attempt; the worktree accumulates the agent's
    // fixes and is committed once at the end.
    let retries: usize = std::env::var("AGENTGRID_FEEDBACK_RETRIES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let cancel_url = format!(
        "{}/v1/node/attempts/{}/cancel",
        cfg.base(),
        assignment.attempt_id
    );
    // ADR 0029 option F/inject: one capability per `NAME@gateway=<route>` entry
    // for the whole attempt, minted once and reused by every feedback round.
    // Refused rather than downgraded — an entry that cannot be honoured must
    // not quietly become "no credential" three layers down.
    //
    // Deliberately before the sink/flusher: an early return after `run_flusher`
    // has been spawned would leave that task holding a sink clone for an
    // attempt that is already over.
    let mut gateway_pairs: Vec<(String, String)> = Vec::new();
    // One fallible step for both halves: building the client can fail (a
    // configured CA that is not a readable PEM), and so can the mint. Both are
    // the same answer — the attempt has no credential, so it does not run.
    let gateway = async {
        let http = crate::cred_gateway::client()?;
        let tokens = crate::cred_gateway::apply(
            &cfg,
            &http,
            &assignment.attempt_id,
            assignment.network_mode.as_deref(),
            &mut gateway_pairs,
        )
        .await?;
        Ok::<_, anyhow::Error>((http, tokens))
    }
    .await;
    let (gw_http, capabilities) = match gateway {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(
                attempt_id = %assignment.attempt_id,
                error = %e,
                "gateway-delivered credential refused; failing the attempt"
            );
            report_complete(
                &client,
                &cfg.base(),
                &assignment.attempt_id,
                1,
                None,
                Some("infrastructure_failed".into()),
                None,
                None,
                None,
                None,
                None,
                assignment.provenance.clone().or_else(provenance_from_env),
                vec![],
                0,
                &cfg.completion_outbox,
                &assignment.fencing_token,
            )
            .await;
            drop_workspace_early(&ws, &assignment.attempt_id).await;
            return Ok(());
        }
    };
    let _revoke = crate::cred_gateway::RevokeOnDrop::new(gw_http, capabilities);
    let sink = EventSink::new(
        assignment.attempt_id.clone(),
        client.clone(),
        cfg.base(),
        assignment.fencing_token.clone(),
        outbox.clone(),
    );
    sink.watch_disk(&ws.path, &cfg.outbox_root, crate::settings::heartbeat::critical_floor());
    sink.requeue(pending).await;
    if let Some(scan) = &plan_scan {
        sink.push(
            agentgrid_common::EventType::Status,
            json!({"kind":"project_plans","scan":scan}),
        )
        .await;
    }
    // Per-task cost ceilings ride the sink: the supervisor races the run
    // against a budget poll and kills with `budget_exceeded` on breach.
    sink.set_budget(assignment.max_tokens, assignment.max_cost_cents);
    clock.flush(&sink).await;
    let workdir = ws.path.clone();
    let validation_log = workdir.join("validation.log");
    let mut prompt = assignment.prompt.clone();
    // Competitor-gap feature (project brain): append the repo's persistent
    // project memory (AGENTS-BRAIN.md) when present in the worktree — same
    // block as the ACP path, so both transports get the brain. Kept in a
    // separate binding (audit X-N8): the validation-feedback retry below
    // rebuilds the prompt and used to drop the brain from round 1 on.
    let brain = crate::skills::compose_brain_block(&workdir).await;
    prompt.push_str(&brain);
    let mut last_code: i32;
    let mut last_kill_reason: Option<String> = None;
    // Hardening P0 item 12: distinct validation verdicts (timeout/cancel) are
    // captured here so the post-loop error_code mapping preserves them instead
    // of collapsing into `validation_failed`.
    let mut validation_verdict: Option<&'static str> = None;

    // Ack once; the attempt is `running` for its whole (multi-round) lifetime.
    if matches!(
        ack_attempt(
            &client,
            &cfg.base(),
            &assignment.attempt_id,
            &assignment.fencing_token,
        )
        .await,
        AckOutcome::Rejected
    ) {
        tracing::warn!(
            attempt_id = %assignment.attempt_id,
            "ack rejected: lease reverted or cancelled on the CP; dropping assignment \
             before spawning the agent"
        );
        drop_workspace_early(&ws, &assignment.attempt_id).await;
        return Ok(());
    }
    create_agent_session(
        &client,
        &cfg.base(),
        &assignment.attempt_id,
        &assignment.adapter,
        &assignment.fencing_token,
    )
    .await;
    let flusher = tokio::spawn(sink.clone().run_flusher());

    // Stage 10: mark the cluster creation in the event trail (cluster id =
    // attempt id by contract, so no executor round-trip is needed to know it).
    if is_zeroshot {
        sink.push(
            EventKind::Log.to_event_type(),
            crate::zeroshot::cluster_created_payload(
                &assignment.attempt_id,
                crate::zeroshot::zeroshot_side(assignment.workflow_role.as_deref()),
            ),
        )
        .await;
    }

    // Stage 13 capability check (legacy raw path): the profile's declared
    // adapter_version is checked against the cached probe. On mismatch we only
    // warn here — the ACP path enforces hard fail-closed; raw-path hard
    // refuse would need plumbing a terminal exit through this loop, deferred.
    if check_adapter_compatibility(
        cp_profile.as_ref(),
        cfg.adapter_versions
            .get(&assignment.adapter)
            .and_then(|v| v.as_deref()),
    )
    .is_some()
    {
        tracing::warn!(
            attempt_id = %assignment.attempt_id,
            "raw path: profile/adapter version mismatch (ACP path enforces fail-closed)"
        );
    }

    let mut round = 0usize;
    // Hardening P2 item 659: the task network_mode reaches the sandbox below.
    // Plan §27: egress audit — log the effective isolation applied to this
    // attempt (task mode + resolved docker network) so operators can verify
    // the deployed network policy from the daemon logs.
    tracing::info!(
        attempt_id = %assignment.attempt_id,
        task_network_mode = ?assignment.network_mode,
        resolved_network = sandbox::resolved_network_mode(
            assignment.network_mode.as_deref().unwrap_or("none")
        ),
        sandbox = ?cfg.sandbox,
        "attempt egress policy"
    );
    // Hardening P0/P1 item 5: never let the agent run unsafe-unattended in an
    // unsandboxed environment unless the operator explicitly opted in.
    let env_remove = sandbox::unsafe_env_guard(cfg.sandbox);
    // Last round's full spawn env, for post-loop host-side calls (zeroshot
    // export runs after the validation loop ends). The initializer only
    // satisfies definite-assignment: every path to a read overwrites it in
    // the loop first (as the unused_assignments lint itself verifies).
    #[allow(unused_assignments)]
    let mut last_spawn_env: Vec<(String, String)> = Vec::new();

    // Keep the same slot for repair rounds. Drop releases it on every exit.
    let mut worker_key = None;
    let shared_roles = std::env::var("AGENTGRID_NVIDIA_WORKER_KEY_ROLES").unwrap_or_default();
    let mut validation_passed = loop {
        // Hardening P1 item 27: forward profile-declared secrets explicitly —
        // ProcessBackend env_clears the child, so daemon-env secrets must be
        // allowlisted here.
        let mut spawn_env = cfg.adapter_env.clone();
        // ADR 0029: the capability, not the key — `gateway_pairs` holds what the
        // gateway minted for this attempt.
        spawn_env.extend(gateway_pairs.iter().cloned());
        // Egress proxy (pool with failover): route adapter/LLM traffic of the
        // attempt through it. Without any pool nothing is injected; operators
        // can still override per-node via AGENTGRID_PROXY_URLS.
        if let Some(proxy) = cfg.proxies.current() {
            for k in [
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "ALL_PROXY",
                "http_proxy",
                "https_proxy",
                "all_proxy",
            ] {
                spawn_env.push((k.to_string(), proxy.clone()));
            }
        }
        // CP-managed adapter env (adapter env endpoints/keys, e.g. point
        // claude at a custom base URL). Local AGENTGRID_ADAPTER_ENV wins:
        // only inject keys the operator hasn't set locally.
        for e in cfg.managed_adapter_env.lock().unwrap().iter() {
            let matches = e.adapter == "*"
                || assignment.adapter == e.adapter
                || assignment.adapter.starts_with(&format!("{}:", e.adapter));
            // Role-specific provider keys are sealed in this same store, but
            // are projected to the adapter's standard key name only after
            // matching the assignment role below. Never expose the full key
            // pool to an agent process.
            if e.key.contains("_API_KEY_") {
                continue;
            }
            if matches && !spawn_env.iter().any(|(k, _)| k == &e.key) {
                spawn_env.push((e.key.clone(), e.value.clone()));
            }
        }
        if let Some(p) = &cp_profile {
            for req in &p.secret_requirements {
                if let Some(v) = std::env::var_os(&req.env) {
                    spawn_env.push((req.env.clone(), v.to_string_lossy().to_string()));
                }
            }
        }
        // Per-task model/provider overrides work for ANY adapter. The CP
        // validates keys at create time; the node repeats the credential
        // guard so a malformed assignment can never smuggle a secret through.
        for (k, v) in &assignment.adapter_env_overrides {
            let upper = k.to_ascii_uppercase();
            if ["KEY", "TOKEN", "SECRET", "AUTH", "PASSWORD", "CREDENTIAL"]
                .iter()
                .any(|p| upper.contains(p))
            {
                tracing::warn!(key = %k, "refusing credential env override on attempt");
                continue;
            }
            spawn_env.retain(|(ek, _)| ek != k);
            spawn_env.push((k.clone(), v.clone()));
        }
        // Expose the CP-selected catalog route in a stable form to every
        // adapter. Credentials are resolved only from the node's sealed
        // adapter-env store; they never come from the task payload.
        let selected_route = assignment
            .adapter_env_overrides
            .iter()
            .find(|(k, v)| (k.as_str() == "MODEL" || k.ends_with("_MODEL")) && v.contains('/'))
            .map(|(_, v)| v.as_str());
        if let Some(route) = selected_route {
            let (raw_provider, _) = route.split_once('/').unwrap_or(("", ""));
            let provider = raw_provider.strip_prefix("ag-").unwrap_or(raw_provider);
            let stem: String = provider
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() {
                        c.to_ascii_uppercase()
                    } else {
                        '_'
                    }
                })
                .collect();
            let (key_name, base_name) = match provider.to_ascii_lowercase().as_str() {
                "anthropic" => (
                    "ANTHROPIC_API_KEY".to_string(),
                    "ANTHROPIC_BASE_URL".to_string(),
                ),
                "openai" | "openrouter" | "azure" => {
                    ("OPENAI_API_KEY".to_string(), "OPENAI_BASE_URL".to_string())
                }
                "deepseek" => (
                    "DEEPSEEK_API_KEY".to_string(),
                    "DEEPSEEK_BASE_URL".to_string(),
                ),
                "google" | "gemini" => {
                    ("GEMINI_API_KEY".to_string(), "GEMINI_BASE_URL".to_string())
                }
                "nvidia" => ("NVIDIA_API_KEY".to_string(), "NVIDIA_BASE_URL".to_string()),
                _ => (format!("{stem}_API_KEY"), format!("{stem}_BASE_URL")),
            };
            let managed = cfg
                .managed_adapter_env
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let role_key_name = assignment.role.as_ref().map(|role| {
                let suffix: String = role
                    .name
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() {
                            c.to_ascii_uppercase()
                        } else {
                            '_'
                        }
                    })
                    .collect();
                format!("{key_name}_{suffix}")
            });
            let pooled = provider.eq_ignore_ascii_case("nvidia")
                && assignment.adapter == "omp"
                && matches!(assignment.workflow_role.as_deref(), Some("worker" | "integrator" | "collector"))
                && !shared_roles.is_empty()
                && managed.iter().any(|e| {
                    e.key == base_name && (e.adapter == "*" || e.adapter == assignment.adapter)
                        && assignment.adapter_env_overrides.get(&base_name)
                            .is_none_or(|url| url.trim_end_matches('/') == e.value.trim_end_matches('/'))
                });
            if pooled && worker_key.is_none() {
                if let Some(preferred) = role_key_name.as_deref() {
                    worker_key = super::worker_keys::Lease::acquire(
                        &shared_roles, preferred, &assignment.adapter, &managed,
                    );
                }
            }
            let role_key_name = worker_key.as_ref().filter(|_| pooled)
                .map(|lease| lease.name()).or(role_key_name.as_deref());
            let role_key = role_key_name.and_then(|role_key_name| {
                managed
                    .iter()
                    .find(|entry| {
                        entry.key == role_key_name
                            && (entry.adapter == "*" || entry.adapter == assignment.adapter)
                    })
                    .map(|entry| entry.value.clone())
            });
            let selected_key = role_key.or_else(|| {
                managed
                    .iter()
                    .find(|entry| {
                        entry.key == key_name
                            && (entry.adapter == "*" || entry.adapter == assignment.adapter)
                    })
                    .map(|entry| entry.value.clone())
            });
            let selected_base = assignment
                .adapter_env_overrides
                .get(&base_name)
                .cloned()
                .or_else(|| {
                    managed
                        .iter()
                        .find(|entry| entry.key == base_name)
                        .map(|entry| entry.value.clone())
                });
            for (key, value) in [
                ("AGENTGRID_PROVIDER", Some(provider.to_string())),
                ("AGENTGRID_SELECTED_MODEL", Some(route.to_string())),
                ("AGENTGRID_PROVIDER_BASE_URL", selected_base.clone()),
                ("AGENTGRID_PROVIDER_API_KEY", selected_key.clone()),
            ] {
                if let Some(value) = value {
                    spawn_env.retain(|(existing, _)| existing != key);
                    spawn_env.push((key.to_string(), value));
                }
            }
            if let Some(key) = selected_key.clone() {
                // A role-specific CP secret uses `<PROVIDER>_API_KEY_<ROLE>`;
                // expose it under the provider's standard env name only in
                // this task process.
                spawn_env.retain(|(existing, _)| existing != &key_name);
                spawn_env.push((key_name, key));
            }
            if assignment.adapter == "dsh" {
                if let Some(base) = selected_base.clone() {
                    spawn_env.retain(|(existing, _)| existing != "AGENTGRID_DSH_BASE_URL");
                    spawn_env.push(("AGENTGRID_DSH_BASE_URL".into(), base));
                }
            }
            // These CLIs speak the OpenAI-compatible protocol for catalog
            // providers; map the selected sealed credential only inside this
            // attempt instead of changing node-wide credentials.
            if matches!(assignment.adapter.as_str(), "codex" | "aider") {
                if let Some(key) = selected_key {
                    spawn_env.retain(|(existing, _)| existing != "OPENAI_API_KEY");
                    spawn_env.push(("OPENAI_API_KEY".into(), key));
                }
                if let Some(base) = selected_base {
                    spawn_env.retain(|(existing, _)| {
                        existing != "OPENAI_BASE_URL" && existing != "OPENAI_API_BASE"
                    });
                    spawn_env.push(("OPENAI_BASE_URL".into(), base.clone()));
                    spawn_env.push(("OPENAI_API_BASE".into(), base));
                }
            }
            drop(managed);
        }
        // A catalog-selected OpenRouter model for the Claude Code adapter
        // requires its adapter-scoped Anthropic endpoint and credential to
        // override the node's generic local Anthropic/TokenHarbor settings.
        // Keep this override limited to Claude tasks with an OpenRouter model.
        let claude_openrouter_model = assignment.adapter == "claude"
            && assignment
                .adapter_env_overrides
                .get("ANTHROPIC_MODEL")
                .is_some_and(|model| model.contains('/'));
        if claude_openrouter_model {
            let scoped = cfg
                .managed_adapter_env
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let route = scoped.iter().any(|entry| {
                entry.adapter == "claude"
                    && entry.key == "ANTHROPIC_BASE_URL"
                    && entry.value.starts_with("https://openrouter.ai/")
            });
            if route {
                for key in [
                    "ANTHROPIC_AUTH_TOKEN",
                    "ANTHROPIC_BASE_URL",
                    "ANTHROPIC_API_KEY",
                ] {
                    if let Some(entry) = scoped
                        .iter()
                        .find(|entry| entry.adapter == "claude" && entry.key == key)
                    {
                        spawn_env.retain(|(k, _)| k != key);
                        spawn_env.push((key.to_string(), entry.value.clone()));
                    }
                }
            }
        }
        // Stage 24: if this task's model points at AgentRouter, make the
        // adapter's HTTP client present the RooCode identity it requires.
        // Only env keys the adapter understands are added; no credentials.
        let base_url = spawn_env
            .iter()
            .find(|(k, _)| k.to_ascii_uppercase().contains("BASE_URL"))
            .map(|(_, v)| v.as_str());
        for (k, v) in agentgrid_common::roo_identity_for_base_url(base_url) {
            if !spawn_env.iter().any(|(ek, _)| ek == &k) {
                spawn_env.push((k, v));
            }
        }
        // Feature "opencode profiles": per-attempt override merged over the
        // node's on-disk profile and injected via OPENCODE_CONFIG_CONTENT
        // (env-only; the variable dies with the child process so it cannot
        // leak into later attempts on the same node).
        crate::opencode_config::apply_override_env(
            &assignment.adapter,
            assignment.opencode_override.as_ref(),
            &cfg.managed_adapter_env,
            &mut spawn_env,
        )
        .await;
        // Stage 23: ensure the project's language toolchains exist on this
        // node and put their shims first in the child PATH. A failed install
        // fails the attempt rather than running an agent without its tools.
        if !assignment.toolchains.is_empty() {
            match crate::toolchain::ensure_all(&assignment.toolchains, &cfg).await {
                Ok(dirs) if !dirs.is_empty() => {
                    let base = spawn_env
                        .iter()
                        .find(|(k, _)| k == "PATH")
                        .map(|(_, v)| v.clone())
                        .unwrap_or_else(|| std::env::var("PATH").unwrap_or_default());
                    spawn_env.retain(|(k, _)| k != "PATH");
                    spawn_env.push(("PATH".into(), format!("{}:{}", dirs.join(":"), base)));
                }
                Ok(_) => {}
                Err(e) => anyhow::bail!("project toolchain setup failed: {e}"),
            }
        }
        // Snapshot for post-loop host-side calls (zeroshot export): same env
        // the run saw, including per-round proxy failover.
        last_spawn_env = spawn_env.clone();
        // Audit X-N3b: Stage 11.2 routes the wrapper-binary spawn through the
        // configured sandbox; the prefix is rebuilt per round because the
        // container env above can change between rounds (proxy failover).
        // `sandbox_prefix` splits the program from the prefix args because
        // ProcessBackend appends its own `--prompt <prompt>` after the prefix.
        // Stage 12: the per-attempt profile limits ride in SpawnRequest.limits
        // and the sandbox prefix both — the sandbox applies them as
        // --memory/--cpus/--pids-limit, SpawnRequest keeps the contract honest.
        let limits = profile_limits(cp_profile.as_ref());
        // Stage 10: a zeroshot run is driven as
        // `<bin> run --id … --workdir … [--role …] --prompt <prompt>` with
        // full argv control (`raw_args`), so the backend appends nothing.
        let (zs_raw_args, zs_extra_args) = if is_zeroshot {
            let side = crate::zeroshot::zeroshot_side(assignment.workflow_role.as_deref());
            (
                true,
                crate::zeroshot::run_extra_args(&assignment.attempt_id, &ws.path, side, &prompt),
            )
        } else {
            (false, Vec::new())
        };
        let (sb_program, sb_prefix) = sandbox::sandbox_prefix(
            cfg.sandbox,
            &ws.path,
            &bin,
            assignment.network_mode.as_deref(),
            assignment.read_only,
            Some(&sandbox::container_name(&assignment.attempt_id)),
            &spawn_env,
            Some(&limits),
        );
        let req = SpawnRequest {
            bin: sb_program,
            sandbox_prefix_args: sb_prefix,
            prompt: prompt.clone(),
            extra_args: zs_extra_args,
            raw_args: zs_raw_args,
            workdir: ws.path.clone(),
            attempt_id: assignment.attempt_id.clone(),
            timeout: Duration::from_secs(assignment.timeout_secs.max(1)),
            env: spawn_env,
            env_remove: env_remove.clone(),
            limits,
        };
        let run = match process_supervisor::supervise_adapter(
            req,
            assignment.monitor_managed,
            assignment.timeout_on_idle,
            cancel_url.clone(),
            client.clone(),
            sink.clone(),
            cfg.effective_secrets(),
            raw_file.clone(),
            &assignment.attempt_id,
            // Plan 1.2 (#4): command guard derived from the daemon's config.
            // A single Arc is shared for the whole attempt; the same instance
            // enforces the policy on every tool_call line.
            std::sync::Arc::new(crate::command_guard::CommandGuard::new(
                assignment
                    .role
                    .as_ref()
                    .map(|r| parse_guard_list(&r.guard_deny))
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| cfg.guard_deny.clone()),
                assignment
                    .role
                    .as_ref()
                    .map(|r| parse_guard_list(&r.guard_allow))
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| cfg.guard_allow.clone()),
            )),
        )
        .await
        {
            Ok(r) => r,
            Err(e) => {
                tracing::error!("failed to spawn adapter: {e}");
                last_code = 127;
                break false;
            }
        };
        let code = run.code;
        let kill_reason = run.kill_reason;
        // Stage 10 / ADR 0002 cancel-total: a cut-short (cancel/timeout/
        // resource-limit) or failed cluster run must not survive the attempt
        // — kill the cluster (idempotent, bounded 15s, best-effort). Success
        // keeps it: a validation-feedback round re-attaches by the same --id.
        if is_zeroshot && (kill_reason.is_some() || code != 0) {
            if let Some(host) = zs_host_bin.as_deref() {
                // spawn_env moved into the SpawnRequest above; last_spawn_env
                // is this round's identical snapshot.
                crate::zeroshot::kill_cluster(host, &assignment.attempt_id, &last_spawn_env).await;
            }
        }
        // Stage 2.1 / audit X-N6: record the terminal completion BEFORE the
        // post-adapter sends so a daemon kill during the (possibly blocking)
        // flush/upload window still redelivers a terminal outcome on the next
        // startup. At this point the exit code is known but the
        // validation/eval verdict is NOT — persisting a provisional success
        // when those stages exist let a crash after a failed validation
        // redeliver a false `succeeded` (ND-4 redelivery wins over
        // re-running, so the wrong terminal state would stand). So: failures
        // always record; a success records only when no later stage can flip
        // the verdict. Losing an unverdicted success is safe — the CP reaper
        // fails the attempt and the task retries.
        let verdict_already_final = assignment.validation_command.is_none()
                && assignment.eval_cases.is_empty()
                && !matches!(assignment.workflow_role.as_deref(), Some("collector" | "integrator" | "verifier"));
        if code != 0 || (code == 0 && verdict_already_final) {
            let early_req = CompleteAttemptRequest {
                exit_code: code,
                commit_sha: None,
                error_code: kill_reason.clone(),
                resolved_base_sha: None,
                remote_head_at_start: None,
                remote_head_at_finish: None,
                acp_session_id: None,
                plan: None,
                provenance: assignment.provenance.clone().or_else(provenance_from_env),
                pending_artifacts: vec![],
                validation_rounds: round as u32,
            };
            if let Err(e) = cfg.completion_outbox.record(
                &assignment.attempt_id,
                &early_req,
                &assignment.fencing_token,
            ) {
                tracing::warn!(
                    attempt_id = %assignment.attempt_id,
                    "early completion record failed: {e}"
                );
            }
        }
        // Single-shot drain: don't block for tens of seconds on a down CP; the
        // flusher loop + durable outbox cover redelivery.
        sink.flush_quick().await;
        if code == 0 && sink.adapter_event_count() == 0 {
            tracing::warn!(
                attempt_id = %assignment.attempt_id,
                "adapter exited 0 but produced no stdout/stderr events; task output may be empty (silent agent?)"
            );
        }
        last_code = code;
        last_kill_reason = kill_reason;

        // A budget kill is terminal whatever the exit code: the post-exit path
        // in `supervise_adapter` reports the breach with code 0, and a
        // validation round (or its feedback retry) would keep spending against
        // a ceiling already declared breached. A guard kill is terminal for the
        // same reason — and doubly so: the block is latched, so a fresh adapter
        // spawned by a validation retry would be killed on its first tool call.
        if matches!(
            last_kill_reason.as_deref(),
            Some("budget_exceeded") | Some("guard_blocked") | Some("disk_low")
        ) {
            break false;
        }
        // Agent failed (non-zero exit): no fixable validation to feed back; stop.
        if code != 0 {
            break false;
        }
        // Validate; if it passes we're done. If it fails and a retry is left,
        // feed the validation error back into the prompt and re-spawn.
        // ADR 0025: everything since the last mark (or the loop start) is the
        // agent's turn; the validation run below is measured separately.
        clock.close("agent");
        clock.flush(&sink).await;
        if let Some(cmd) = &assignment.validation_command {
            let vto =
                std::time::Duration::from_secs(assignment.validation_timeout_secs.unwrap_or(300));
            let cancel_url = format!(
                "{}/v1/node/attempts/{}/cancel",
                cfg.base(),
                assignment.attempt_id
            );
            let v = run_validation(
                &workdir,
                cmd,
                vto,
                cancel_url,
                client.clone(),
                &cfg.base(),
                &assignment.attempt_id,
                &assignment.fencing_token,
                &sink,
                &cfg.effective_secrets(),
            )
            .await;
            clock.close("validation");
            clock.flush(&sink).await;
            let fail = match &v {
                Ok(o) => {
                    // Timeout/cancel are terminal — no feedback retry loop.
                    if o.disk_low {
                        validation_verdict = Some("disk_low");
                        last_code = 1;
                        break false;
                    }
                    if o.timed_out {
                        validation_verdict = Some("validation_timeout");
                        break false;
                    }
                    if o.cancelled {
                        validation_verdict = Some("validation_cancelled");
                        break false;
                    }
                    o.code != 0
                }
                Err(e) => {
                    tracing::error!("validation failed to run: {e}");
                    true
                }
            };
            if fail {
                if round < retries {
                    let log = tokio::fs::read_to_string(&validation_log)
                        .await
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| "(no validation output)".into());
                    tracing::info!(attempt_id = %assignment.attempt_id, round, "validation failed; feeding error back to agent");
                    sink.push(
                        EventKind::Log.to_event_type(),
                        json!({ "kind": "feedback", "round": round, "retrying": true }),
                    )
                    .await;
                    prompt = format!(
                        "{base}{brain}\n\nValidation failed (round {round}):\n```\n{log}\n```\nFix the code so the validation passes.",
                        base = assignment.prompt,
                        brain = brain.as_str()
                    );
                    round += 1;
                    continue;
                }
                break false;
            }
        }
        break true;
    };
    // ponytail: flusher kept alive through finalize/artifacts/report_complete so
    // events buffered during a CP outage keep being retried and are delivered
    // once the CP recovers (the durable outbox also retains them). Aborted
    // after report_complete so a terminal attempt doesn't leak the task.
    // (was: flusher.abort() here, before the post-adapter sends.)

    // Plan 2.5 (#22b): when this retry carries an accumulated eval suite
    // (fetched at attempt start), probe every case after the agent +
    // validation_command pass. A failing eval flips the terminal outcome:
    // we report exit=1 with error_code `eval_failed` so the CP marks the
    // task failed (and the retry loop has the eval log in events).
    if validation_passed && !assignment.eval_cases.is_empty() {
        match evals::probe_evals(&workdir, &pinned_eval_cases, evals::EVAL_TIMEOUT).await {
            Ok(o) if o.ok => {}
            Ok(o) => {
                sink.push(
                    EventKind::Log.to_event_type(),
                    json!({ "kind": "eval_fail", "log": o.log }),
                )
                .await;
                tracing::warn!(
                    attempt_id = %assignment.attempt_id,
                    "eval suite failed on retry; reporting failure"
                );
                last_code = 1;
                validation_verdict = Some("eval_failed");
                // Force validation_passed off so the terminal code path
                // treats this as a failure, not a clean pass.
                validation_passed = false;
            }
            Err(e) => {
                sink.push(
                    EventKind::Log.to_event_type(),
                    json!({ "kind": "eval_fail", "log": format!("eval probe error: {e}") }),
                )
                .await;
                last_code = 1;
                validation_verdict = Some("eval_failed");
                validation_passed = false;
            }
        }
    }
    let _ = validation_passed;

    // events buffered during a CP outage keep being retried and are delivered
    // once the CP recovers (the durable outbox also retains them). Aborted
    // after report_complete so a terminal attempt doesn't leak the task.
    // (was: flusher.abort() here, before the post-adapter sends.)

    let patch_path = workdir.join("changes.patch");
    // Stage 10: materialize the cluster's result files into the worktree so
    // finalize (diff/commit) and the artifact uploads below see them. Only on
    // a natural exit (no cut-short — the cluster is already killed then);
    // best-effort, never fails the attempt.
    if is_zeroshot && last_kill_reason.is_none() {
        if let Some(host) = zs_host_bin.as_deref() {
            crate::zeroshot::export_results(
                host,
                &assignment.attempt_id,
                &workdir,
                &last_spawn_env,
            )
            .await;
        }
    }
    // Stage 2.3: keep the per-attempt repo_dir/branch so the worktree and its
    // ref can be reclaimed after the attempt is terminal (finalize takes ws).
    let cleanup_repo = ws.repo_dir.clone();
    let cleanup_branch =
        (ws.is_git && ws.branch.is_some()).then(|| ws.branch.clone().unwrap_or_default());
    let cleanup_path = ws.path.clone();
    // Hardening P2 item 32-5: capture the resolved base before `ws` is moved
    // into `finalize_workspace`, so the completion can persist it.
    let resolved_base_sha = ws.base_commit.clone();
    // Audit ND-3 (wrapper branch, same as the ACP one): a finalize failure
    // used to `?`-abort run_attempt with no completion report and no
    // worktree cleanup, stranding the attempt `running` until the reaper.
    let (commit_sha, finalize_failed) =
        finalize_or_fail(ws, cfg.node_name.clone(), &assignment.attempt_id).await;

    let mut code = last_code;
    let mut error_code: Option<String> = if let Some(v) = validation_verdict {
        // Hardening P0 item 12: timeout/cancel are distinct from a plain
        // validation failure and must not collapse into `validation_failed`.
        Some(v.into())
    } else if sink.spool_full() {
        Some("spool_full".into())
    } else if last_kill_reason.as_deref() == Some("budget_exceeded") {
        // Outranks both the exit code and the validation verdict: the spend
        // already breached the declared ceiling, so the attempt is over budget
        // whatever else happened (the loop above stops before validating).
        Some("budget_exceeded".into())
    } else if last_kill_reason.as_deref() == Some("guard_blocked") {
        // Same precedence, and for a sharper reason: the adapter may have
        // exited 0 in the window between the refused command and the kill
        // (the exit code is read after `terminate_group`). Reporting a
        // guard-blocked run as a success would hand the operator a worktree
        // whose contents nobody vouched for.
        Some("guard_blocked".into())
    } else if code == 0 {
        if validation_passed {
            None
        } else {
            Some("validation_failed".into())
        }
    } else {
        Some(last_kill_reason.unwrap_or_else(|| "agent_failed".to_string()))
    };
    // Audit ND-3: the finalize verdict outranks agent/validation outcomes —
    // without a finalized worktree there is no deliverable result even when
    // the agent itself exited 0.
    if let Some(reason) = finalize_failed {
        code = code.max(1);
        error_code = Some(reason);
    }

    // Upload produced artifacts (changes.patch for git tasks; validation.log;
    // raw adapter output as a format-change safety net, Stage 3.1). Each is
    // staged into the durable spool first (Hardening P1 item 11).
    let spool_root = cfg.artifact_spool_root.clone();
    if commit_sha.is_some() {
        upload_if_exists(
            &client,
            &cfg.base(),
            &assignment.attempt_id,
            "changes.patch",
            &patch_path,
            &assignment.fencing_token,
            &spool_root,
            cfg.max_artifact_size,
        )
        .await;
    }
    upload_if_exists(
        &client,
        &cfg.base(),
        &assignment.attempt_id,
        "validation.log",
        &validation_log,
        &assignment.fencing_token,
        &spool_root,
        cfg.max_artifact_size,
    )
    .await;
    upload_if_exists(
        &client,
        &cfg.base(),
        &assignment.attempt_id,
        "agent-raw-output.log",
        &raw_path,
        &assignment.fencing_token,
        &spool_root,
        cfg.max_artifact_size,
    )
    .await;
    // Stage 10: the cluster's exported result manifest (written by
    // `zeroshot export` above; absent for wrapper adapters — skipped then).
    if is_zeroshot {
        upload_if_exists(
            &client,
            &cfg.base(),
            &assignment.attempt_id,
            "zeroshot-result.json",
            &workdir.join("zeroshot-result.json"),
            &assignment.fencing_token,
            &spool_root,
            cfg.max_artifact_size,
        )
        .await;
    }

    if code == 0 && error_code.is_none() {
        if let Err(e) = super::finish_assembly(
            &cfg,
            &assignment,
            &sink,
            cleanup_repo.as_deref(),
            reviewed.as_deref(),
            commit_sha.as_deref(),
        )
        .await
        {
            tracing::warn!("assembly finalization failed: {e}");
            code = 1;
            error_code = Some(if assignment.publication.is_some() && assignment.read_only && !sink.review_approved() {
                "verification_rejected".into()
            } else {
                "assembly_verification_failed".into()
            });
        }
    }
    // Competitor-gap feature (GitHub write-back): on a successful git task
    // flagged `github_push`, push the agent branch, open a PR and comment on
    // the linked issue — BEFORE `cleanup_workspace` deletes the branch.
    // Best-effort: any failure is emitted as a log event, never fails the
    // task. The token is only used here; it is not logged or forwarded.
    if assignment.github_push && code == 0 && error_code.is_none() && commit_sha.is_some() {
        github_writeback(&cfg, &assignment, &sink, &cleanup_repo, &cleanup_branch).await;
    }

    // Backlog item 9: the transcript travels with the code. Runs for any git
    // task (not only `github_push`) and is a no-op unless AGENTGRID_NOTES is set.
    record_session_note(
        &cfg,
        &assignment,
        &sink,
        &cleanup_repo,
        &commit_sha,
        code,
        error_code.as_deref(),
        validation_passed,
    )
    .await;

    // ADR 0025: artifact upload + GitHub write-back are the last phase.
    clock.close("publish");
    clock.flush(&sink).await;
    tracing::info!(attempt_id = %assignment.attempt_id, exit_code = code, "attempt finished");
    // Stage 2.1: drain all pending events from the durable outbox BEFORE the
    // completion so the CP sees the full event stream before marking the task
    // terminal. Read from disk (ground truth), not RAM — an aborted flusher's
    // in-flight batch is gone from RAM but still on disk here.
    sink.drain_outbox(tokio::time::Instant::now() + Duration::from_secs(60))
        .await;
    // Hardening P1 item 32: capture the remote HEAD at attempt *finish*
    // (after the agent ran). Best-effort — None on any git failure or when
    // not a git task; audit data must never block the completion.
    let remote_head_at_finish = {
        let repo_dir = cleanup_repo.clone();
        tokio::task::spawn_blocking(move || repo_dir.as_deref().and_then(git::remote_head_at))
            .await
            .ok()
            .flatten()
    };
    // Hardening P1 item 11: report which artifacts are still owed (staged in
    // the durable spool but not yet acked by the CP) so operators can see the
    // outstanding set and the startup retry knows what to deliver.
    let pending_artifacts: Vec<String> = artifact_spool::pending(&cfg.artifact_spool_root)
        .ok()
        .map(|p| {
            p.iter()
                .filter(|(aid, _, _)| aid == &assignment.attempt_id)
                .map(|(_, name, _)| name.clone())
                .collect()
        })
        .unwrap_or_default();
    report_complete(
        &client,
        &cfg.base(),
        &assignment.attempt_id,
        code,
        commit_sha,
        error_code,
        None,
        sink.take_plan(),
        resolved_base_sha,
        remote_head_at_start,
        remote_head_at_finish,
        assignment.provenance.clone().or_else(provenance_from_env),
        pending_artifacts,
        // Competitor-gap feature (convergence metrics): how many feedback-loop
        // rounds this attempt needed before converging.
        round as u32,
        &cfg.completion_outbox,
        &assignment.fencing_token,
    )
    .await;
    // Ground-truth redelivery: any events still on disk (e.g. the CP flapped
    // again, or the pre-completion drain couldn't send) are delivered now.
    // The CP is up (report_complete succeeded).
    sink.drain_outbox(tokio::time::Instant::now() + Duration::from_secs(15))
        .await;
    flusher.abort();
    // Audit X-N1: terminal attempt — drop the drained spool file so it stops
    // counting against the global outbox quota.
    outbox.discard();
    // Stage 2.3: reclaim the per-attempt worktree and branch now the attempt
    // is terminal. Best-effort in a spawn_blocking so a stuck worktree never
    // turns a successful attempt terminal.
    tokio::task::spawn_blocking(move || {
        git::cleanup_workspace(
            &cleanup_path,
            cleanup_repo.as_deref(),
            cleanup_branch.as_deref(),
        )
    })
    .await
    .ok();
    Ok(())
}
