//! Assignment dispatch: the one place that crosses from "assignments
//! arrived" into attempt execution, completion reporting and recovery.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION};
use reqwest::Client;
use tokio::sync::Semaphore;

use crate::config::Config;
use crate::io::authed_client;
use crate::recovery;

/// Attempts currently dispatched by this daemon. The CP's WS reconnect pull
/// can redeliver an assignment whose ack is still in flight (attempt still
/// `assigned` in the store); dispatching it twice would run two attempt
/// runners for one attempt, interleaving their event streams.
static IN_FLIGHT: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));

/// Audit X-N2: RAII removal of the IN_FLIGHT entry. The entry used to be
/// dropped only at the normal end of the runner task, so the undelivered-
/// completion redelivery branch (which never spawns a runner) and a panicking
/// runner leaked the id forever — every later legitimate redelivery of that
/// attempt was then silently dropped as a "duplicate" until daemon restart.
/// Registration happens in [`InFlightGuard::try_new`], before any await, so
/// cancellation also releases the entry.
struct InFlightGuard(String);

impl InFlightGuard {
    /// Register an attempt. A duplicate must not create a second guard: its
    /// `Drop` would remove the id owned by the first dispatcher.
    fn try_new(id: String) -> Option<Self> {
        if IN_FLIGHT
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id.clone())
        {
            Some(Self(id))
        } else {
            None
        }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        IN_FLIGHT
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.0);
    }
}

/// Wait until every dispatched attempt has finished. Used by graceful
/// shutdown: dropping the transport stops new assignments, while this wait
/// lets running attempts flush their durable event outbox and record their
/// terminal completion before the daemon exits.
pub async fn wait_for_inflight(timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let n = IN_FLIGHT.lock().unwrap_or_else(|p| p.into_inner()).len();
        if n == 0 {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            tracing::warn!(
                in_flight = n,
                "graceful shutdown timed out waiting for attempts"
            );
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Retry reports after the bounded HTTP retries run out. An active runner
/// may have written a provisional record before collecting artifacts, so
/// acquire the same guard as assignment delivery and reread the saved record.
pub(super) async fn retry_completions(cfg: &Config, client: &Client) {
    for line in cfg.completion_outbox.pending().unwrap_or_default() {
        if let Some(_guard) = InFlightGuard::try_new(line.attempt_id.clone()) {
            recovery::redeliver_completion(cfg, client, &line.attempt_id).await;
        }
    }
}

/// Final drain after the transport stops: finish attempts, then redeliver any
/// durable completion records that did not reach the control plane.
pub async fn graceful_drain(cfg: &Config, cred: &crate::config::SavedCredential) {
    if !wait_for_inflight(Duration::from_secs(60)).await {
        // This is exactly when pending completions are most likely: a runner
        // that is still alive cannot report its own completion before exit.
        // Redeliver them anyway; the next boot would do it, but shutdown is
        // supposed to leave nothing behind.
        tracing::warn!("drain timed out; redelivering durable completions anyway");
    }
    let mut headers = HeaderMap::new();
    if let Ok(value) = HeaderValue::from_str(&format!("Bearer {}", cred.credential)) {
        headers.insert(AUTHORIZATION, value);
    }
    let client = match authed_client(headers, &cfg.proxies) {
        Ok((client, _)) => client,
        Err(e) => {
            tracing::warn!("graceful shutdown could not build client: {e}");
            return;
        }
    };
    recovery::startup_recovery(cfg, &client).await;
}

/// Dispatch a batch of assignments: one task per attempt, gated by the
/// concurrency semaphore. Shared by the poll and WS transports (plan 0.3 2.3);
/// waits (never drops) if a slot is briefly busy, so no assignment is lost.
/// Duplicate attempt ids (redelivery) are dropped — delivery is at-least-once,
/// dispatch is idempotent.
pub async fn dispatch_batch(
    cfg: &Config,
    client: &Client,
    sem: &Arc<Semaphore>,
    batch: Vec<agentgrid_common::Assignment>,
) -> Result<()> {
    // Audit ND-4: an attempt with a durable completion still undelivered must
    // not re-run. Once run_attempt returned, the in-flight guard below is
    // gone, so a CP that never saw the completion redelivers the assignment
    // and would start a full second runner (fresh worktree, second agent
    // execution, interleaved event streams). Redeliver the recorded
    // completion instead — complete_attempt is idempotent on the CP side.
    let undelivered: std::collections::HashSet<String> = cfg
        .completion_outbox
        .pending()
        .unwrap_or_default()
        .into_iter()
        .map(|c| c.attempt_id)
        .collect();
    for a in batch {
        // The guard owns the registry entry from here on. It must be created
        // before any `.await`: cancelling a dispatch while it waits for a
        // concurrency permit used to leave the id in IN_FLIGHT forever, so a
        // redelivery was dropped as a duplicate until daemon restart.
        let Some(guard) = InFlightGuard::try_new(a.attempt_id.clone()) else {
            tracing::warn!(
                attempt_id = %a.attempt_id,
                "assignment redelivered while already in flight; dropping duplicate"
            );
            continue;
        };
        if undelivered.contains(&a.attempt_id) {
            tracing::warn!(
                attempt_id = %a.attempt_id,
                "assignment redelivered but its durable completion is still undelivered; \
                 redelivering the completion instead of re-running the agent"
            );
            let cfg2 = cfg.clone();
            let client2 = client.clone();
            let aid = a.attempt_id.clone();
            // The guard releases the slot when the redelivery attempt ends —
            // success or not — so a still-undelivered completion can be
            // redelivered again on the next offer.
            tokio::spawn(async move {
                crate::recovery::redeliver_completion(&cfg2, &client2, &aid).await;
                drop(guard);
            });
            continue;
        }
        let permit = match sem.clone().try_acquire_owned() {
            Ok(p) => p,
            Err(_) => sem.clone().acquire_owned().await?,
        };
        let cfg2 = cfg.clone();
        let client2 = client.clone();
        tokio::spawn(async move {
            // Kept for the failure report below: run_attempt consumes the
            // assignment.
            let aid = a.attempt_id.clone();
            let fence = a.fencing_token.clone();
            use crate::settings::heartbeat::{available_mb, below_floor, critical_floor};
            let low = below_floor(available_mb(&cfg2.workspace_root, &cfg2.outbox_root), critical_floor());
            let result = if low {
                Err(anyhow::anyhow!("disk_low"))
            } else {
                crate::attempt_runner::run_attempt(cfg2.clone(), client2.clone(), a).await
            };
            if let Err(e) = result {
                tracing::error!("attempt error: {e}");
                // The attempt died before it started (workspace prep, mirror
                // clone, upstream landing…): without a terminal completion
                // the CP keeps it "running" until its own lease/timeout
                // sweep — the assemble collector hung here for five
                // minutes. Report the failure terminal; the durable outbox
                // covers a CP outage at this exact moment.
                crate::completion::report_complete(
                    &client2,
                    &cfg2.base(),
                    &aid,
                    1,
                    None,
                    Some(if low { "disk_low".into() } else { crate::git::failure_code(&e) }),
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    vec![],
                    0,
                    &cfg2.completion_outbox,
                    &fence,
                )
                .await;
            }
            drop(guard);
            drop(permit);
        });
    }
    Ok(())
}

#[cfg(test)]
mod drain_tests {
    use super::*;

    #[tokio::test]
    async fn inflight_wait_times_out_while_an_attempt_is_registered() {
        let id = format!("drain-test-{}", uuid::Uuid::new_v4());
        let guard = InFlightGuard::try_new(id.clone()).expect("guard");
        assert!(IN_FLIGHT
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(&id));
        assert!(!wait_for_inflight(Duration::from_millis(30)).await);
        drop(guard);
        assert!(!IN_FLIGHT
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(&id));
    }

    #[test]
    fn a_duplicate_guard_does_not_remove_the_first_owners_entry() {
        let id = format!("guard-test-{}", uuid::Uuid::new_v4());
        let first = InFlightGuard::try_new(id.clone()).expect("first guard");
        assert!(InFlightGuard::try_new(id.clone()).is_none());
        assert!(IN_FLIGHT
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(&id));
        drop(first);
        assert!(!IN_FLIGHT
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(&id));
    }

    #[tokio::test]
    async fn cancelling_a_dispatch_waiting_for_a_permit_releases_its_entry() {
        let id = format!("cancel-test-{}", uuid::Uuid::new_v4());
        let sem = Arc::new(Semaphore::new(0));
        let dispatch_id = id.clone();
        let task = tokio::spawn(async move {
            let guard = InFlightGuard::try_new(dispatch_id).expect("guard");
            let _permit = sem.acquire_owned().await.expect("permit");
            drop(guard);
        });
        tokio::task::yield_now().await;
        assert!(
            IN_FLIGHT
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains(&id),
            "the dispatch must have registered before waiting"
        );
        task.abort();
        let _ = task.await;
        assert!(
            !IN_FLIGHT
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains(&id),
            "cancellation must not strand an id in IN_FLIGHT"
        );
    }
}
