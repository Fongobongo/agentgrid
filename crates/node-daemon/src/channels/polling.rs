//! Long-poll control channel. Turns control-plane poll responses into
//! assignments, then hands them to the dispatcher supplied by the coordinator.
//! It owns no attempt/completion logic.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;

use agentgrid_common::{PollRequest, PollResponse};
use reqwest::Client;
use tokio::sync::Semaphore;

use crate::config::Config;
use crate::settings::dispatcher::Dispatcher;

/// Long-poll for assignments until cancelled or (if `max_duration` is set)
/// the deadline elapses. The deadline is used by auto transport to bound the
/// poll fallback before retrying the WebSocket channel.
pub async fn poll_loop_inner(
    cfg: Config,
    mut client: Client,
    sem: Arc<Semaphore>,
    node_id: String,
    max_duration: Option<Duration>,
    mk_client: impl Fn() -> Client,
    dispatcher: Dispatcher,
) -> Result<()> {
    let deadline = max_duration.map(|d| tokio::time::Instant::now() + d);
    // Consecutive poll failures back off exponentially (3s, 6s, 12s, 24s cap)
    // so a down/unreachable CP is not hammered by every node every 3s.
    let mut fail_streak: u32 = 0;
    let backoff = |streak: u32| Duration::from_secs(3 * (1 << streak.min(3)));
    // Proxy the client is actually built against. Transport errors mark
    // THIS url dead (not whatever current() happens to return at that
    // instant — the prober may have rotated the pool meanwhile).
    let mut built_against: Option<String> = cfg.proxies.current();

    loop {
        if let Some(d) = deadline {
            if tokio::time::Instant::now() >= d {
                tracing::info!("poll fallback window elapsed; retrying WebSocket transport");
                return Ok(());
            }
        }
        let poll_req = PollRequest {
            node_id: node_id.clone(),
            name: cfg.node_name.clone(),
            adapters: cfg.adapters.iter().map(|s| s.id.clone()).collect(),
            repositories: cfg.repositories.clone(),
            max_concurrency: cfg.max_concurrency,
            protocol_version: Some(agentgrid_common::NODE_PROTOCOL_VERSION.into()),
        };
        // Captured once per request: the gateway branch below rotates the
        // endpoint, and `cfg.base()` read afterwards would name the endpoint we
        // just moved *to* — "3 gateway errors in a row from <the new one>" is a
        // log line that sends the next reader hunting for the wrong host.
        let endpoint = cfg.base();
        let resp = client
            .post(format!("{endpoint}/v1/node/poll"))
            .header("x-agentgrid-max-batch", cfg.max_concurrency.to_string())
            .json(&poll_req)
            .send()
            .await;

        match resp {
            Ok(r) if r.status().is_success() => {
                let pr: PollResponse = match r.json().await {
                    Ok(v) => v,
                    Err(e) => {
                        tracing::warn!("bad poll response: {e}");
                        let wait = backoff(fail_streak);
                        fail_streak = fail_streak.saturating_add(1);
                        tokio::time::sleep(wait).await;
                        continue;
                    }
                };
                fail_streak = 0;
                // The endpoint reaches the control plane, so any run of
                // gateway errors against it is over.
                cfg.endpoints.note_success();
                // CP-managed proxy list (env AGENTGRID_PROXY_URLS wins if set).
                // `complete` is what makes `ag proxy rm` of the *last* URL
                // reach a running node; a pre-0.9 CP omits it and keeps the
                // old "empty = nothing to say" behaviour.
                cfg.proxies
                    .update_from_cp(pr.proxy_urls.clone(), pr.proxy_urls_complete);
                // Rebuild the client whenever the effective proxy changes:
                // first list delivery, failover AND recovery back to a
                // higher-priority revived proxy (prober/TTL revive).
                if let Some(now) = cfg.proxies.current() {
                    if built_against.as_deref() != Some(now.as_str()) {
                        tracing::info!("active egress proxy -> {now}");
                        client = mk_client();
                        built_against = Some(now);
                    }
                }
                // Plan 0.3 1.2: consume the whole batch; legacy CPs only fill
                // `assignment` (N/N-1 compat).
                // Audit X-N1b: Empty = keep current (the field is `[]` on
                // every legacy poll) — never wipe managed env on an empty
                // delivery.
                //
                // ADR 0028: a protocol-2 CP sets `adapter_env_complete`, which
                // makes an empty list mean "this node has none" instead of
                // "nothing to say". That is what lets `ag adapter-env rm`
                // revoke a value on a *running* node rather than at its next
                // restart.
                let complete = pr.adapter_env_complete;
                if complete || !pr.adapter_env.is_empty() {
                    // The values arrive sealed to this node's key. Opening
                    // them here keeps the plaintext out of every struct that
                    // gets logged or serialized; `apply` owns the
                    // revoke-vs-keep-last-good decision so the WS transport
                    // cannot drift from this one.
                    if let Some(cred) = crate::config::process_credential() {
                        crate::sealed_env::apply(
                            &cfg.managed_adapter_env,
                            &cred.node_id,
                            cred.key_secret.as_deref(),
                            &pr.adapter_env,
                            complete,
                        );
                    }
                }
                if let Some(setup) = pr.adapter_setup {
                    let count = crate::setup_adapters::apply(setup, &cfg).await;
                    tracing::info!(entries = count, "adapter setup from poll applied");
                }
                let mut batch = pr.assignments;
                if batch.is_empty() {
                    if let Some(a) = pr.assignment {
                        batch.push(a);
                    }
                }
                if batch.is_empty() {
                    // No assignment: pace the loop instead of hammering the CP.
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
                dispatcher(&cfg, &client, &sem, batch).await?;
            }
            Ok(r) => {
                let status = r.status();
                let hint = r
                    .headers()
                    .get("x-agentgrid-leader")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let followed = cfg.endpoints.follow_hint(hint.as_deref());
                if !followed && status == reqwest::StatusCode::SERVICE_UNAVAILABLE {
                    cfg.endpoints.advance();
                }
                if status == reqwest::StatusCode::SERVICE_UNAVAILABLE {
                    // Standby: failover is in progress, retry quickly against
                    // the hinted leader instead of backing off for seconds.
                    tracing::warn!(
                        "poll: control plane is not the leader; retrying at {}",
                        cfg.base()
                    );
                    fail_streak = 0;
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    continue;
                }
                // 502/504: the endpoint answered, and *its* upstream did not.
                // That is a relay that lost its own route to the control plane,
                // or any egress proxy in front of a dead one — it looks like a
                // healthy endpoint to `is_connect()`, so this is the only place
                // that can decide to leave. Not on the first one: see
                // `GATEWAY_FAILURES_BEFORE_ROTATING`.
                if crate::config::is_gateway_status(status.as_u16()) {
                    // The threshold in force, not the constant: an operator who
                    // set the env var must not be told "3 gateway errors" by a
                    // node that rotated on 2.
                    let threshold = cfg.endpoints.gateway_threshold();
                    match cfg.endpoints.note_gateway_failure() {
                        crate::config::GatewayOutcome::Rotated(next) => {
                            tracing::warn!(
                                "poll: {} gateway errors in a row from {endpoint}; rotating \
                                 control-plane endpoint to {next}",
                                threshold
                            );
                            // The new endpoint deserves a prompt attempt, not
                            // the backoff accumulated against the old one.
                            fail_streak = 0;
                            tokio::time::sleep(Duration::from_millis(300)).await;
                            continue;
                        }
                        crate::config::GatewayOutcome::Counted(seen) => tracing::warn!(
                            "poll: control plane answered {status} — gateway failure {seen}/{}; \
                             the endpoint is up but cannot reach its own upstream",
                            threshold
                        ),
                        crate::config::GatewayOutcome::Nowhere => tracing::warn!(
                            "poll: control plane answered {status} and no other endpoint is \
                             configured; staying put"
                        ),
                    }
                }
                let wait = backoff(fail_streak);
                fail_streak = fail_streak.saturating_add(1);
                tracing::warn!("poll returned status {status}; retrying in {wait:?}");
                tokio::time::sleep(wait).await;
            }
            Err(e) => {
                let wait = backoff(fail_streak);
                fail_streak = fail_streak.saturating_add(1);
                tracing::warn!("poll failed: {e}; retrying in {wait:?}");
                // HA: rotate to the next configured control-plane replica.
                if (e.is_connect() || e.is_timeout()) && cfg.endpoints.urls().len() > 1 {
                    let next = cfg.endpoints.advance();
                    tracing::warn!("poll: rotating control-plane endpoint to {next}");
                }
                // Proxy failover: a connect/timeout error may be the egress
                // proxy dying (the CP being down produces the same symptom;
                // marking a healthy-direct pool empty is a no-op). Rotate to
                // the next alive proxy and rebuild the client.
                if e.is_connect() || e.is_timeout() {
                    if let Some(p) = built_against.clone() {
                        tracing::warn!("egress proxy {p} failed; rotating to next");
                        cfg.proxies.mark_dead(&p);
                        client = mk_client();
                        built_against = cfg.proxies.current();
                    }
                }
                tokio::time::sleep(wait).await;
            }
        }
    }
}

#[cfg(test)]
mod gateway_tests {
    //! A `502`/`504` never surfaces as a transport error, so nothing in the
    //! connect/timeout path can see it: the endpoint answered. This drives the
    //! *real* poll loop against an endpoint that answers `502` and a real
    //! control plane behind the next one, and requires the rotation to happen —
    //! after the threshold, not on the first answer.
    //!
    //! Before this, a node pointed at a relay whose own route died sat on it
    //! forever, backing off, while a working endpoint sat unused in
    //! `AGENTGRID_SERVERS`.

    use super::*;
    use crate::config::{Endpoints, SavedCredential, Transport, GATEWAY_FAILURES_BEFORE_ROTATING};
    use crate::test_support::{authed_client, cfg as test_cfg, enroll, login, wait_until};
    use agentgrid_control_plane::{build_router, AppState};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// An endpoint that is up and answers `502` to everything — the shape of a
    /// relay whose own route to the control plane died.
    async fn broken_endpoint() -> (String, Arc<AtomicUsize>) {
        let hits = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&hits);
        let app = axum::Router::new().fallback(move || {
            let seen = Arc::clone(&seen);
            async move {
                seen.fetch_add(1, Ordering::Relaxed);
                (
                    axum::http::StatusCode::BAD_GATEWAY,
                    "control-plane unreachable",
                )
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), hits)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn poll_leaves_an_endpoint_that_answers_502() {
        poll_leaves_a_502_endpoint_after(GATEWAY_FAILURES_BEFORE_ROTATING).await;
    }

    /// The same loop with the threshold configured to 2 — the env override in
    /// `AGENTGRID_GATEWAY_FAILURES_BEFORE_ROTATING` has to reach the counter the
    /// loops actually use, not just the parser. Two hits, not three.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn poll_honours_a_configured_gateway_threshold() {
        poll_leaves_a_502_endpoint_after(2).await;
    }

    async fn poll_leaves_a_502_endpoint_after(threshold: usize) {
        let state = AppState::open_temp().await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let st = state.clone();
        let _cp = tokio::spawn(async move {
            let _ = axum::serve(listener, build_router(st)).await;
        });
        let base = format!("http://{addr}");
        let token = login(&base).await;
        let (node_id, credential) = enroll(&base, &token, "gateway-node").await;

        let (broken, hits) = broken_endpoint().await;
        let dir = std::env::temp_dir().join(format!(
            "ag-gw-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let mut cfg = test_cfg(&base, &dir);
        // Broken first, so the loop starts on it and has to move.
        cfg.endpoints = Endpoints::with_threshold(vec![broken.clone(), base.clone()], threshold);
        cfg.transport = Transport::Poll;
        // The poll request carries this name, and the assertion below looks for
        // it in `/v1/nodes`: keep the two in step instead of relying on the
        // fixture's default.
        cfg.node_name = "gateway-node".into();
        let cred = SavedCredential {
            node_id,
            credential,
            key_secret: None,
        };
        let sem = Arc::new(Semaphore::new(1));
        let node_id = cred.node_id.clone();
        let poller = tokio::spawn(poll_loop_inner(
            cfg.clone(),
            authed_client(&cred),
            sem,
            node_id,
            None,
            Client::new,
            crate::coordinator::dispatcher(),
        ));

        wait_until(
            "the poll loop to leave the 502 endpoint",
            Duration::from_secs(60),
            || async { cfg.endpoints.current() == base },
        )
        .await;

        // Exactly the threshold. Not one — a single bad gateway must not move a
        // node (that is a compile-time assertion next to the constant). And not
        // "as many as fitted in the wait", which is what a counter that never
        // resets would produce.
        assert_eq!(
            hits.load(Ordering::Relaxed),
            threshold,
            "the loop should hit the broken endpoint exactly {threshold} \
             times before rotating"
        );

        // Rotating is only half of it: the loop has to *work* on the new
        // endpoint, or the node would be off the broken relay and still not
        // registered anywhere.
        let http = reqwest::Client::new();
        wait_until(
            "the node to poll the real control plane",
            Duration::from_secs(30),
            || {
                let http = http.clone();
                let base = base.clone();
                let token = token.clone();
                async move {
                    let Ok(r) = http
                        .get(format!("{base}/v1/nodes"))
                        .header("authorization", format!("Bearer {token}"))
                        .send()
                        .await
                    else {
                        return false;
                    };
                    r.text()
                        .await
                        .unwrap_or_default()
                        .contains("\"gateway-node\"")
                }
            },
        )
        .await;

        poller.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
