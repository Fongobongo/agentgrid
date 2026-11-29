//! HTTP client construction and bounded retry for control-plane requests.
//!
//! Deep transport primitive: callers supply a request builder and an attempt
//! bound; this module owns backoff, timeouts and proxy routing. It knows
//! nothing about assignments, attempts or events.

use std::time::Duration;

use anyhow::Result;
use reqwest::header::HeaderMap;
use reqwest::{Client, StatusCode};

/// The daemon-wide HTTP client: bounded connect (10 s) + total-request
/// (120 s) timeouts. reqwest defaults to NO timeout, so a connection that
/// accepts but never answers parked the poll loop / heartbeat / event
/// flusher forever and `send_with_retry`'s attempt-count bound never fired.
/// Production paths build through this; tests keep their own plain clients
/// against dummy servers.
pub fn daemon_http_client() -> Result<Client> {
    Ok(Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .build()?)
}

/// Authed client routed through the proxy pool's current egress proxy, if
/// any pool entry is alive. When the current proxy later fails, callers
/// rebuild via this helper after `pool.mark_dead(url)` (failover).
pub fn authed_client(
    headers: HeaderMap,
    pool: &crate::proxy::ProxyPool,
) -> Result<(Client, Option<String>)> {
    let mut b = Client::builder()
        .default_headers(headers)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120));
    let via = pool.current();
    if let Some(p) = &via {
        b = b.proxy(reqwest::Proxy::all(p)?);
    }
    Ok((b.build()?, via))
}

/// Whether an HTTP status from the control plane is worth retrying from the
/// node: transient server errors and rate limiting. Client errors (4xx) are
/// not retried (Stage 2.1).
fn is_retryable_status(s: StatusCode) -> bool {
    s.is_server_error() || s == StatusCode::TOO_MANY_REQUESTS
}

/// Send a request, retrying on transport errors and retryable HTTP statuses
/// with exponential backoff (capped at 5s). Returns the final status, or the
/// last transport error. Bounded by `max_attempts` so a permanently
/// unavailable control plane cannot block the daemon forever (Stage 2.1).
pub async fn send_with_retry(
    builder: reqwest::RequestBuilder,
    max_attempts: usize,
) -> Result<StatusCode, reqwest::Error> {
    let mut backoff = Duration::from_millis(200);
    let mut attempt = 0;
    loop {
        attempt += 1;
        let send = match builder.try_clone() {
            Some(b) => b,
            None => return builder.send().await.map(|r| r.status()),
        };
        match send.send().await {
            Ok(r) => {
                let s = r.status();
                if attempt < max_attempts && is_retryable_status(s) {
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(5));
                    continue;
                }
                return Ok(s);
            }
            Err(e) => {
                if attempt < max_attempts && (e.is_connect() || e.is_timeout() || e.is_request()) {
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(5));
                    continue;
                }
                return Err(e);
            }
        }
    }
}
