//! Top-level orchestration: startup, channel selection and assignment
//! dispatch. This is the only layer that crosses sibling domains; control
//! channels and domain services never call each other across that boundary.

pub(crate) mod dispatch;

pub(crate) use dispatch::{dispatch_batch, graceful_drain};

use std::pin::Pin;
use std::sync::Arc;

use agentgrid_common::Assignment;
use anyhow::Result;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION};
use reqwest::Client;
use tokio::sync::Semaphore;

use crate::channels::{polling, ws};
use crate::config::{Config, SavedCredential, Transport};
use crate::recovery;
use crate::settings::heartbeat;

/// Transport entry point (plan 0.3 2.3): one-time startup (recovery,
/// heartbeat) runs once regardless of transport, then the node runs the
/// selected channel: long polling, WebSocket, or auto (WS with poll fallback).
pub async fn run_transport(cfg: Config, cred: SavedCredential) -> Result<()> {
    let mut headers = HeaderMap::new();
    headers.insert(
        AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {}", cred.credential))?,
    );
    let (client, _) = crate::io::authed_client(headers.clone(), &cfg.proxies)?;
    // Proxy failover hook: rebuild the authed client against the pool's
    // current (next-alive) proxy after a transport failure rotated the pool.
    let mk_client = {
        let pool = cfg.proxies.clone();
        move || {
            crate::io::authed_client(headers.clone(), &pool)
                .map(|(c, _)| c)
                .unwrap_or_else(|_| Client::new())
        }
    };
    if cfg.sandbox == crate::sandbox::SandboxKind::Docker {
        tokio::spawn(crate::sandbox::reap_deleted_projects(cfg.clone(), client.clone()));
    }
    let sem = Arc::new(Semaphore::new(cfg.max_concurrency as usize));

    // Startup recovery: redeliver durable completions, reap orphaned artifact
    // spool entries, and retry staged artifacts from a prior (killed) run.
    // Audit ND-9: this used to be awaited before the first heartbeat, but a
    // slow CP (send_with_retry backs off up to 20 rounds per pending
    // completion) kept the node silent past the 30s offline sweep, flapping
    // it offline during every long recovery. The work is best-effort and its
    // one unsafe interleaving is already guarded (ND-4 redelivers an
    // undelivered completion instead of re-running), so spawn it and let the
    // heartbeat / poll loops start immediately.
    {
        let rcfg = cfg.clone();
        let rclient = mk_client();
        tokio::spawn(async move {
            rcfg.completion_outbox.replenish_reserve();
            recovery::startup_recovery(&rcfg, &rclient).await;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                dispatch::retry_completions(&rcfg, &rclient).await;
                rcfg.completion_outbox.replenish_reserve();
            }
        });
    }

    // Heartbeat loop: publish status/load/capabilities periodically (runs on
    // every transport; the WS channel additionally carries slot heartbeats).
    heartbeat::spawn_heartbeat(
        cfg.clone(),
        client.clone(),
        sem.clone(),
        Some(Arc::new(mk_client.clone())),
    );

    // Proxy health prober: TCP-probes pool entries, revives reachable ones
    // early, keeps unreachable ones quarantined. 0 disables.
    let probe_secs: u64 = std::env::var("AGENTGRID_PROXY_PROBE_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    if probe_secs > 0 {
        let pool = std::sync::Arc::clone(&cfg.proxies);
        tokio::spawn(crate::proxy::probe_loop(
            pool,
            std::time::Duration::from_secs(probe_secs),
        ));
    }

    match cfg.transport {
        Transport::Poll => {
            polling::poll_loop_inner(
                cfg,
                client,
                sem,
                cred.node_id,
                None,
                mk_client,
                dispatcher(),
            )
            .await
        }
        Transport::Ws => ws::ws_loop(cfg, cred, client, sem, mk_client, dispatcher()).await,
        Transport::Auto => ws::auto_loop(cfg, cred, client, sem, mk_client, dispatcher()).await,
    }
}

fn dispatch_boxed<'a>(
    cfg: &'a Config,
    client: &'a Client,
    sem: &'a Arc<Semaphore>,
    batch: Vec<Assignment>,
) -> Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(dispatch_batch(cfg, client, sem, batch))
}

/// The dispatch seam handed to the control channels by `run_transport`.
pub fn dispatcher() -> crate::settings::dispatcher::Dispatcher {
    dispatch_boxed
}
