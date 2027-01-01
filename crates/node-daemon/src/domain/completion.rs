//! Attempt completion: reporting, acking, session creation, cancel handling.

use std::time::Duration;

use agentgrid_common::{CancelState, CompleteAttemptRequest, CreateAgentSessionRequest};
use reqwest::Client;
use tokio::sync::Notify;

use crate::io::send_with_retry;
use crate::outbox;

/// Cancel notifiers for in-flight attempts: the WS transport signals a
/// `Cancel` message here so supervisors wake instantly instead of waiting for
/// the next 1s HTTP probe (plan 0.3 2.3 / ADR 0009).
static CANCEL_NOTIFIERS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<Notify>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// RAII guard: registers a cancel notifier for `attempt_id` on creation and
/// removes it on drop. Hold for the lifetime of the attempt.
pub struct CancelGuard {
    attempt_id: String,
}

impl CancelGuard {
    pub fn new(attempt_id: &str) -> Self {
        let n = std::sync::Arc::new(Notify::new());
        CANCEL_NOTIFIERS
            .lock()
            .unwrap()
            .insert(attempt_id.to_string(), n);
        Self {
            attempt_id: attempt_id.to_string(),
        }
    }
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        CANCEL_NOTIFIERS.lock().unwrap().remove(&self.attempt_id);
    }
}

/// Trigger the registered notifier for `attempt_id` (WS Cancel message).
pub async fn notify_cancel(attempt_id: &str) {
    if let Some(n) = CANCEL_NOTIFIERS.lock().unwrap().get(attempt_id) {
        n.notify_waiters();
    }
}

/// Wait for the control plane to request cancellation of this attempt. Wakes
/// early if the WS channel pushes a `Cancel` (notifier), otherwise falls back
/// to the 1s HTTP probe loop (poll transport).
pub async fn wait_for_cancel(attempt_id: &str, client: Client, url: String) {
    let notifier = CANCEL_NOTIFIERS.lock().unwrap().get(attempt_id).cloned();
    // Build the notified() future up front so a Cancel that lands between
    // attempt start and the first HTTP probe is not lost.
    let notified_fut = async {
        match notifier.as_ref() {
            Some(n) => n.notified().await,
            None => std::future::pending().await,
        }
    };
    tokio::pin!(notified_fut);
    loop {
        tokio::select! {
            _ = &mut notified_fut => return,
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
        }
        match client.get(&url).send().await {
            Ok(r) if r.status().is_success() => {
                if let Ok(cs) = r.json::<CancelState>().await {
                    if cs.cancel_requested {
                        return;
                    }
                }
            }
            _ => {}
        }
    }
}

/// SIGTERM the whole process group, then SIGKILL after a 10s grace period —
/// but only if the child is still alive at escalation time. If the child
/// died on SIGTERM and the kernel recycled its pgid, the blind killpg would
/// SIGKILL an unrelated process group.
/// Windows/local-dev: no POSIX process groups — fall back to terminating
/// the direct child only (best effort; the daemon is a Tier-1 Linux
/// deployment, Windows is dev-host convenience).
pub fn terminate_group(pid: u32) {
    if pid == 0 {
        return;
    }
    #[cfg(unix)]
    {
        tokio::spawn(async move {
            unsafe {
                // SAFETY: pid is a valid process-group id from our spawned child; SIGTERM is safe.
                libc::killpg(pid as i32, libc::SIGTERM);
            }
            for _ in 0..10 {
                tokio::time::sleep(Duration::from_secs(1)).await;
                // SAFETY: probing our own child's liveness; WNOHANG never blocks.
                let alive =
                    unsafe { libc::waitpid(pid as i32, std::ptr::null_mut(), libc::WNOHANG) };
                if alive as u32 == pid
                    || (alive == -1
                        && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD))
                {
                    // Reaped by us (or already waited elsewhere): the group is
                    // gone — no SIGKILL escalation needed or safe.
                    return;
                }
            }
            unsafe {
                // SAFETY: the group still belongs to our un-reaped child; SIGKILL after grace is safe.
                libc::killpg(pid as i32, libc::SIGKILL);
            }
        });
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn report_complete(
    client: &Client,
    server: &str,
    attempt_id: &str,
    exit_code: i32,
    commit_sha: Option<String>,
    error_code: Option<String>,
    acp_session_id: Option<String>,
    plan: Option<String>,
    resolved_base_sha: Option<String>,
    remote_head_at_start: Option<String>,
    remote_head_at_finish: Option<String>,
    provenance: Option<agentgrid_common::ProvenanceRecord>,
    pending_artifacts: Vec<String>,
    // Competitor-gap feature (convergence metrics): feedback-loop rounds the
    // node ran for this attempt (0 = single-shot / ACP path).
    validation_rounds: u32,
    completion_outbox: &outbox::CompletionOutbox,
    fence: &str,
) {
    let url = format!("{}/v1/node/attempts/{}/complete", server, attempt_id);
    let req = CompleteAttemptRequest {
        exit_code,
        commit_sha,
        error_code,
        resolved_base_sha,
        remote_head_at_start,
        remote_head_at_finish,
        acp_session_id,
        plan,
        provenance,
        pending_artifacts,
        validation_rounds,
    };
    // Stage 2.1: persist the completion durably so a daemon kill before the CP
    // acks it is redelivered on the next startup (complete_attempt is
    // idempotent on terminal attempts).
    if let Err(e) = completion_outbox.record(attempt_id, &req, fence) {
        tracing::warn!("completion outbox record failed for {attempt_id}: {e}");
    }
    // Completion is terminal and must be delivered; retry transient and 5xx
    // failures with backoff. The durable outbox also covers the daemon-kill gap.
    let mut post = client.post(&url).json(&req);
    if !fence.is_empty() {
        post = post.header(agentgrid_common::FENCING_TOKEN_HEADER, fence);
    }
    match send_with_retry(post, 20).await {
        Ok(s) if s.is_success() => {
            if let Err(e) = completion_outbox.ack(attempt_id) {
                tracing::warn!("completion outbox ack failed for {attempt_id}: {e}");
            }
        }
        // Audit X-B12: a definitive rejection can never succeed on redelivery
        // (fenced-off writer, attempt reaped/cancelled, malformed payload).
        // The record used to stay durable and be re-sent with a doomed token
        // once per restart. Mirror the artifact policy: drop it now.
        Ok(s) if matches!(s.as_u16(), 400 | 401 | 404 | 409 | 412 | 413 | 422) => {
            tracing::error!(
                "complete report got {s} for {attempt_id}; dropping durable record \
                 (definitive rejection)"
            );
            let _ = completion_outbox.ack(attempt_id);
        }
        Ok(s) => tracing::error!("complete report got {s} for {attempt_id}; leaving pending for redelivery"),
        Err(e) => tracing::error!("complete report failed for {attempt_id}: {e}"),
    }
}

/// Audit X-D4: shared bounded-wait core for supervised subprocesses (adapter
/// runs and validation). The three-way select was duplicated verbatim; only
/// the post-exit handling differs. On `Limited`/`Cancelled` the caller owns
/// group-kill + container cleanup, then reaps with a final `child.wait()`.
pub enum BoundedExit {
    Exited(i32),
    Limited(&'static str),
    Cancelled,
}

/// Monitored workers are stopped by the CP's cancellation path. All other
/// attempts and every validation command keep their ordinary deadline.
pub async fn deadline(timeout: Option<std::time::Duration>) {
    match timeout {
        Some(duration) => tokio::time::sleep(duration).await,
        None => std::future::pending::<()>().await,
    }
}

pub async fn wait_bounded(
    child: &mut tokio::process::Child,
    timeout: impl std::future::Future<Output = &'static str>,
    attempt_id: &str,
    cancel_client: reqwest::Client,
    cancel_url: String,
) -> anyhow::Result<BoundedExit> {
    tokio::select! {
        status = child.wait() => {
            let code = status?.code().unwrap_or(-1);
            Ok(BoundedExit::Exited(code))
        }
        reason = timeout => Ok(BoundedExit::Limited(reason)),
        _ = wait_for_cancel(attempt_id, cancel_client, cancel_url) => Ok(BoundedExit::Cancelled),
    }
}

/// Outcome of the assignment ack. `Rejected` means the CP definitively
/// refused the lease (404/409 — reverted by the ack-deadline reaper,
/// cancelled, or fenced off): the assignment must be dropped, never run,
/// or the stale holder would execute the task alongside the new one.
/// `Unreachable` keeps the historical best-effort semantics (network error
/// / 5xx): the ack is lost, the runner proceeds, and the lease race is
/// settled by the reaper plus the redelivery in-flight guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AckOutcome {
    Accepted,
    Rejected,
    Unreachable,
}

/// Plan 6.3 (#534): peak resident set (KiB) of this process's reaped
/// children — the `RUSAGE_CHILDREN` high-water mark. Sampled before spawn
/// and after reap; the growth across an attempt attributes the agent/build
/// subprocess peak. Process-global and monotonic: with `max_concurrency >
/// 1` the peak may belong to a sibling attempt running at the same time
/// (the payload says so via `grew`, not via a false exact attribution).
/// `None` off-unix (Windows has no rusage) or when the syscall fails.
#[cfg(unix)]
pub fn child_peak_rss_kb() -> Option<u64> {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: getrusage with a valid out-pointer never fails for
    // RUSAGE_CHILDREN; rc is still checked.
    let rc = unsafe { libc::getrusage(libc::RUSAGE_CHILDREN, &mut usage) };
    if rc != 0 {
        return None;
    }
    let raw = usage.ru_maxrss.max(0) as u64;
    // Linux reports KiB; macOS reports bytes.
    Some(if cfg!(target_os = "macos") {
        raw / 1024
    } else {
        raw
    })
}

#[cfg(not(unix))]
pub fn child_peak_rss_kb() -> Option<u64> {
    None
}

/// Plan 6.3 (#534): build the `resource_usage` status-event payload from a
/// pre-spawn `child_peak_rss_kb` sample. `None` when unsampled (the caller
/// skips the event — observability must never fail an attempt).
pub fn child_peak_event(before_kb: Option<u64>) -> Option<serde_json::Value> {
    let (before, after) = (before_kb?, child_peak_rss_kb()?);
    Some(serde_json::json!({
        "kind": "resource_usage",
        "child_peak_rss_kb": after,
        "child_peak_grew_kb": after.saturating_sub(before),
        "grew": after > before,
    }))
}

/// Explicit assignment acknowledgement (Stage 1.3): tell the control plane the
/// agent actually started so the assignment is not reverted by the ack deadline.
pub async fn ack_attempt(
    client: &Client,
    server: &str,
    attempt_id: &str,
    fence: &str,
) -> AckOutcome {
    let url = format!("{}/v1/node/attempts/{}/ack", server, attempt_id);
    let mut req = client.post(&url);
    if !fence.is_empty() {
        req = req.header(agentgrid_common::FENCING_TOKEN_HEADER, fence);
    }
    match req.send().await {
        Err(e) => {
            tracing::warn!("ack failed for {attempt_id}: {e}");
            AckOutcome::Unreachable
        }
        Ok(resp) if resp.status().is_success() => AckOutcome::Accepted,
        Ok(resp) => {
            let status = resp.status();
            tracing::warn!("ack rejected for {attempt_id}: HTTP {status}");
            if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::CONFLICT {
                AckOutcome::Rejected
            } else {
                AckOutcome::Unreachable
            }
        }
    }
}

/// Stage 3.2: open an agent session for this attempt (best-effort; a failed
/// CP call only warns, it must not block the attempt).
pub async fn create_agent_session(
    client: &Client,
    server: &str,
    attempt_id: &str,
    adapter: &str,
    fence: &str,
) {
    let url = format!("{}/v1/node/attempts/{}/session", server, attempt_id);
    let body = CreateAgentSessionRequest {
        adapter: adapter.to_string(),
    };
    let mut req = client.post(&url).json(&body);
    if !fence.is_empty() {
        req = req.header(agentgrid_common::FENCING_TOKEN_HEADER, fence);
    }
    if let Err(e) = req.send().await {
        tracing::warn!("agent session create failed for {attempt_id}: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rusage plumbing works: reaping a real child is observable and
    /// the high-water mark never goes backwards.
    #[test]
    fn child_peak_rss_monotonic_across_reaped_child() {
        let before = child_peak_rss_kb();
        #[cfg(unix)]
        {
            let before = before.expect("getrusage works on unix");
            // Reap a real child so RUSAGE_CHILDREN has something to report.
            std::process::Command::new("true")
                .status()
                .expect("true(1) must spawn");
            // `status()` reaps; the mark must not go backwards.
            let after = child_peak_rss_kb().expect("getrusage works on unix");
            assert!(after >= before, "high-water mark monotonic");
        }
        #[cfg(not(unix))]
        {
            assert!(before.is_none(), "no rusage off-unix");
        }
    }
}
