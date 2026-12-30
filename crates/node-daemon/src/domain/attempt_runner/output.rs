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

/// Keep the assembled commit reachable even when push is unavailable. The
/// optional verifier must approve the exact commit the node prepared.
pub(super) async fn finish_assembly(
    cfg: &Config,
    assignment: &Assignment,
    sink: &EventSink,
    repo: Option<&std::path::Path>,
    reviewed: Option<&str>,
    commit: Option<&str>,
) -> Result<()> {
    let publish = assignment.publication.as_ref();
    if publish.is_none()
        && !matches!(
            assignment.workflow_role.as_deref(),
            Some("collector" | "integrator")
        )
    {
        return Ok(());
    }
    if publish.is_some() {
        anyhow::ensure!(
            publication_allowed(assignment.workflow_role.as_deref(), assignment.read_only,
                sink.review_approved(), reviewed, commit),
            "missing approval or changed review tree"
        );
    }
    let (Some(repo), Some(sha)) = (repo, commit) else {
        return Ok(());
    };
    if assignment.git_url.is_empty() {
        return Ok(());
    }
    let mirror = repo.to_owned();
    let task = assignment.task_id.clone();
    let id = sha.to_owned();
    tokio::task::spawn_blocking(move || git::retain_result(&mirror, &task, &id)).await??;
    let Some(policy) = publish else { return Ok(()) };
    let branch = if policy.separate_branch {
        format!("assembly/{}", policy.run_id)
    } else {
        assignment.default_branch.clone()
    };
    let slug = crate::github::project_slug(&assignment.git_url);
    let status = if let Some(slug) = slug {
        let mirror = repo.to_owned();
        let target = branch.clone();
        let repo = slug.to_owned();
        let id = sha.to_owned();
        let token = cfg.github_token.clone();
        let pushed = tokio::task::spawn_blocking(move || {
            crate::github::push_reviewed(&mirror, &repo, &id, &target, token.as_deref())
        })
        .await?;
        if pushed.is_ok() {
            "pushed"
        } else {
            "failed"
        }
    } else {
        "unsupported"
    };
    sink.push(
        agentgrid_common::EventType::Status,
        json!({
            "kind":"assembly_publish", "status":status, "branch":branch, "repository":slug,
            "sha":sha
        }),
    )
    .await;
    Ok(())
}

/// Backlog item 9 (sessions in git): attach the attempt's transcript to the
/// commit it produced, as a git note.
///
/// Best-effort in every direction: `AGENTGRID_NOTES` defaults to `off`, a git
/// failure is logged and nothing else happens, and the push (only in `push`
/// mode, only when the task already has `github_push`) never fails the
/// attempt. The note lives in the node's repo mirror, so it survives the
/// worktree cleanup. It does **not** keep the commit reachable once the
/// attempt branch is deleted — a note path is a tree entry, not a reference —
/// which is exactly why the sha is repeated inside the note's own text.
#[allow(clippy::too_many_arguments)] // cfg + assignment + sink are the ambient three
pub(crate) async fn record_session_note(
    cfg: &Config,
    assignment: &Assignment,
    sink: &EventSink,
    repo_dir: &Option<std::path::PathBuf>,
    commit_sha: &Option<String>,
    code: i32,
    error_code: Option<&str>,
    validation_passed: bool,
) {
    let log = |kind: &'static str, text: String| async move {
        sink.push(
            EventKind::Log.to_event_type(),
            json!({ "kind": kind.to_string(), "text": text }),
        )
        .await;
    };
    let mode = crate::notes::NotesMode::from_env();
    if !mode.is_enabled() {
        return;
    }
    let (Some(repo_dir), Some(commit)) = (repo_dir.as_deref(), commit_sha.as_deref()) else {
        // Plain-directory task: no commit, no note.
        return;
    };
    let status = match error_code {
        None => "succeeded",
        Some("validation_cancelled") => "cancelled",
        Some(_) => "failed",
    };
    let validation = assignment.validation_command.as_deref().map(|cmd| {
        if validation_passed {
            format!("passed — {cmd}")
        } else {
            format!("failed — {cmd}")
        }
    });
    let text = crate::notes::render(&crate::notes::NoteMeta {
        task_id: &assignment.task_id,
        attempt_id: &assignment.attempt_id,
        commit,
        repository: &assignment.repository,
        adapter: &assignment.adapter,
        prompt: &assignment.prompt,
        status,
        exit_code: code,
        error_code,
        validation: validation.as_deref(),
        budget_breach: sink.budget_breach(),
        control_plane: &cfg.base(),
    });
    let (dir, sha) = (repo_dir.to_path_buf(), commit.to_string());
    let written = tokio::task::spawn_blocking(move || crate::notes::attach(&dir, &sha, &text))
        .await
        .map_err(|e| format!("note task join failed: {e}"))
        .and_then(|r| r.map_err(|e| format!("{e}")));
    match written {
        Ok(()) => log("session_note", format!("note attached to {commit}")).await,
        Err(e) => log("session_note_failed", e).await,
    }

    // Pushing a note writes to the operator's repository, so it needs the same
    // opt-in as the branch itself: `push` mode *and* `github_push` on the task.
    if mode != crate::notes::NotesMode::Push || !assignment.github_push {
        return;
    }
    let (Some(token), Some(repo)) = (
        cfg.github_token.as_deref(),
        assignment.github_repo.as_deref(),
    ) else {
        return;
    };
    let url = format!("https://github.com/{repo}.git");
    let dir = repo_dir.to_path_buf();
    let token = token.to_string();
    let pushed = tokio::task::spawn_blocking(move || {
        crate::github::push_ref(&dir, &url, "refs/notes/agentgrid", &token)
    })
    .await
    .map_err(|e| format!("note push task join failed: {e}"))
    .and_then(|r| r.map_err(|e| format!("{e}")));
    match pushed {
        // Non-fast-forward is the expected outcome when another node pushed a
        // note first; the note is still on this node, so it is a log line, not
        // an error worth escalating.
        Ok(()) => {
            log(
                "session_note_pushed",
                format!("refs/notes/agentgrid -> {repo}"),
            )
            .await
        }
        Err(e) => log("session_note_push_failed", e).await,
    }
}
/// Competitor-gap feature (GitHub write-back): push the agent branch, open a
/// PR and comment on the linked issue. Best-effort — a failure is emitted as
/// a log event with the reason, never fails the attempt (the task is already
/// successful). Runs before the caller reclaims the worktree.
pub(crate) async fn github_writeback(
    cfg: &Config,
    assignment: &Assignment,
    sink: &EventSink,
    cleanup_repo: &Option<std::path::PathBuf>,
    cleanup_branch: &Option<String>,
) {
    let log = |kind: &'static str, text: String| async move {
        sink.push(
            EventKind::Log.to_event_type(),
            json!({ "kind": kind.to_string(), "text": text }),
        )
        .await;
    };

    let Some(token) = cfg.github_token.as_deref() else {
        log(
            "github_writeback_skipped",
            "AGENTGRID_GITHUB_TOKEN not set on the node; write-back skipped".into(),
        )
        .await;
        return;
    };
    let Some(repo) = assignment.github_repo.as_deref() else {
        log(
            "github_writeback_skipped",
            "task has github_push but no github_repo".into(),
        )
        .await;
        return;
    };
    let (Some(repo_dir), Some(branch)) = (cleanup_repo.as_deref(), cleanup_branch.as_deref())
    else {
        log(
            "github_writeback_skipped",
            "no git worktree/branch to push (plain-dir task)".into(),
        )
        .await;
        return;
    };

    // Project assembly: create the remote when asked and missing. `GET`
    // first — a 404 creates (private, no auto-init), anything else ambiguous
    // fails closed (no duplicate-attempt against a repo we cannot see).
    // `repo_created` also drives the PR skip below: a fresh remote has no
    // base branch to target.
    let mut repo_created = false;
    if assignment.github_create {
        match crate::github::repo_exists(repo, token, cfg.proxies.current().as_deref()).await {
            Ok(true) => {
                log("github_repo_exists", format!("remote {repo} exists")).await;
            }
            Ok(false) => {
                match crate::github::create_repository(
                    repo,
                    token,
                    cfg.proxies.current().as_deref(),
                )
                .await
                {
                    Ok(()) => {
                        repo_created = true;
                        log(
                            "github_repo_created",
                            format!("remote {repo} created (private)"),
                        )
                        .await;
                    }
                    Err(e) => {
                        log("github_repo_create_failed", format!("create failed: {e}")).await;
                        return;
                    }
                }
            }
            Err(e) => {
                log(
                    "github_repo_create_failed",
                    format!("remote lookup failed, refusing to create: {e}"),
                )
                .await;
                return;
            }
        }
    }

    // Push first — a PR referencing a non-existent branch is pointless.
    match tokio::task::spawn_blocking({
        let repo_dir = repo_dir.to_path_buf();
        let repo = repo.to_string();
        let branch = branch.to_string();
        let token = token.to_string();
        move || crate::github::push_branch(&repo_dir, &repo, &branch, &token)
    })
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            log("github_push_failed", format!("push failed: {e}")).await;
            return;
        }
        Err(e) => {
            log("github_push_failed", format!("push task join failed: {e}")).await;
            return;
        }
    }

    let base = assignment
        .github_base_ref
        .clone()
        .unwrap_or_else(|| assignment.default_branch.clone());
    // A just-created remote has exactly one branch (the pushed attempt
    // branch) and no base to target — opening a PR would fail confusingly.
    // Push is the deliverable; the operator opens the PR from the pushed
    // branch. Still comment the linked issue so the report lands somewhere.
    if repo_created && assignment.github_base_ref.is_none() {
        log(
            "github_pr_skipped",
            format!(
                "remote {repo} is fresh (no {base} branch yet); pushed {branch}, PR left to the operator"
            ),
        )
        .await;
    } else {
        match crate::github::create_pull_request(
            repo,
            branch,
            &base,
            &assignment.task_id,
            &assignment.attempt_id,
            token,
            cfg.proxies.current().as_deref(),
        )
        .await
        {
            Ok(url) => log("github_pr_created", format!("PR opened: {url}")).await,
            Err(e) => {
                log("github_pr_failed", format!("PR create failed: {e}")).await;
                return;
            }
        }
    }

    if let Some(issue) = assignment.github_issue {
        let comment = if repo_created {
            format!(
                "Resolved by agentgrid — assembled project pushed to `{repo}` branch `{branch}` (fresh remote, no PR yet)."
            )
        } else {
            format!(
                "Resolved by agentgrid — see the linked PR (`agent/{}`).",
                assignment.task_id
            )
        };
        match crate::github::comment_issue(
            repo,
            issue,
            &comment,
            token,
            cfg.proxies.current().as_deref(),
        )
        .await
        {
            Ok(url) => {
                log("github_issue_commented", format!("issue comment: {url}")).await;
            }
            Err(e) => {
                log(
                    "github_issue_comment_failed",
                    format!("comment failed: {e}"),
                )
                .await
            }
        }
    }
}

// CP grants publication only to the last step after all prerequisites.
// Both runner paths reach this point only after successful validation.
fn publication_allowed(role: Option<&str>, read_only: bool, approved: bool, reviewed: Option<&str>, commit: Option<&str>) -> bool {
    match role {
        Some("collector") => !read_only && commit.is_some(),
        Some("verifier") => read_only && approved && reviewed.is_some() && reviewed == commit,
        _ => false,
    }
}

#[test]
fn publication_respects_role_and_review_tree() {
    let sha = Some("a");
    assert!(publication_allowed(Some("collector"), false, false, None, sha));
    assert!(publication_allowed(Some("verifier"), true, true, sha, sha));
    assert!(!publication_allowed(Some("verifier"), true, false, sha, sha));
    assert!(!publication_allowed(Some("verifier"), true, true, sha, Some("b")));
    assert!(!publication_allowed(Some("worker"), false, true, sha, sha));
    assert!(!publication_allowed(Some("integrator"), false, true, sha, sha));
}
