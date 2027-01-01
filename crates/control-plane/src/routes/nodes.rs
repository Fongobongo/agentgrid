//! Node routes: list/enroll/heartbeat/revoke/drain.

use std::sync::Arc;

use agentgrid_common::{
    contracts::RELAY_HOPS_HEADER, ws::NodeWsMsg, EnrollRequest, EnrollResponse,
    EnrollTokenResponse, HeartbeatRequest, ListResponse, NodeView,
};
use axum::{
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    Json,
};

use crate::auth::AuthedNode;
use crate::routes::WorkflowRunsQuery;
use crate::AppState;

/// Relay hops this request crossed, per the header a relay stamped.
///
/// Absent or unparseable means `0`: a request that did not come through a
/// relay-aware forwarder is direct as far as we can tell, and a hand-edited
/// header must not be able to make a node look relayed *or* hide that it was
/// (the relay replaces the value, so a lower count cannot be forged; this
/// only decides what a nonsense value reads as).
fn relay_hops_from(headers: &axum::http::HeaderMap) -> u32 {
    headers
        .get(RELAY_HOPS_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u32>().ok())
        .unwrap_or(0)
}

pub async fn list_nodes(
    State(state): State<Arc<AppState>>,
    Query(q): Query<WorkflowRunsQuery>,
) -> Result<Json<ListResponse<NodeView>>, StatusCode> {
    // Hardening P2 item 19: never return an empty list on a DB error — that
    // would read as "no nodes" to the client. Surface storage outage as 503.
    let after = match (&q.after_created_at, &q.after_id) {
        (Some(c), Some(i)) if !c.is_empty() && !i.is_empty() => Some((c.clone(), i.clone())),
        _ => None,
    };
    match state.store.list_nodes(after, q.limit).await {
        Ok(items) => {
            let next_cursor = if items.len() == q.limit.unwrap_or(100).min(1000) as usize {
                items.last().map(|n| format!("{},{}", n.created_at, n.id))
            } else {
                None
            };
            Ok(Json(ListResponse::new(items, next_cursor)))
        }
        Err(e) => {
            tracing::error!("list_nodes failed: {e}");
            Err(StatusCode::SERVICE_UNAVAILABLE)
        }
    }
}

/// `GET /v1/nodes/{id}` — the control plane's view of one node. Read by
/// `ag node doctor` (report-only diagnostics). The route had shipped
/// DELETE-only, so the CLI's GET got a 405.
pub async fn get_node(
    State(state): State<Arc<AppState>>,
    Extension(_auth): Extension<crate::auth::AuthedUser>,
    Path(id): Path<String>,
) -> Result<Json<NodeView>, StatusCode> {
    match state.store.get_node(&id).await {
        Ok(Some(n)) => Ok(Json(n)),
        Ok(None) => Err(StatusCode::NOT_FOUND),
        Err(e) => {
            tracing::error!("get_node failed: {e}");
            Err(StatusCode::SERVICE_UNAVAILABLE)
        }
    }
}

/// Query for `GET /v1/audit` (plan 3.4): optional action filter + row cap.
/// Keyset cursor `before_created_at` + `before_id` (both required together)
/// pages further back through the newest-first trail.
#[derive(Debug, Default, serde::Deserialize)]
pub struct AuditQuery {
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub before_created_at: Option<String>,
    #[serde(default)]
    pub before_id: Option<String>,
}

/// Newest-first audit trail (plan 3.4): who decided what, with an optional
/// action filter. Storage outage surfaces as 503, never an empty list.
/// The response carries a `next_cursor` while more history remains.
pub async fn list_audit_handler(
    State(state): State<Arc<AppState>>,
    Query(q): Query<AuditQuery>,
) -> Result<Json<ListResponse<crate::store::AuditEvent>>, StatusCode> {
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let action = q.action.as_deref().filter(|a| !a.is_empty());
    let before = match (&q.before_created_at, &q.before_id) {
        (Some(c), Some(i)) if !c.is_empty() && !i.is_empty() => Some((c.clone(), i.clone())),
        _ => None,
    };
    match state.store.list_audit(action, before, limit).await {
        Ok(items) => {
            // Same convention as tasks/nodes: emit a cursor while the page
            // came back full — the client can keep paging back in time.
            let next_cursor = if items.len() == limit as usize {
                items.last().map(|e| format!("{},{}", e.created_at, e.id))
            } else {
                None
            };
            Ok(Json(ListResponse::new(items, next_cursor)))
        }
        Err(e) => {
            tracing::error!("list_audit failed: {e}");
            Err(StatusCode::SERVICE_UNAVAILABLE)
        }
    }
}

/// Optional body of `POST /v1/nodes/enrollment-token`.
///
/// A host that was installed from an operator's laptop or from the install
/// script never touches `/v1/node-installs`, so the control plane used to learn
/// nothing about it: the token went out and that was the end of it. Naming the
/// host here turns the mint into a record — an `issued` install row that the
/// panel can show, and that a restart no longer erases.
#[derive(serde::Deserialize)]
pub struct EnrollTokenRequest {
    /// `user@host` or `user@host:port`, as the installer sees it.
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

pub async fn create_enrollment_token(
    State(state): State<Arc<AppState>>,
    body: axum::body::Bytes,
) -> Result<Json<EnrollTokenResponse>, StatusCode> {
    let out = state
        .store
        .create_enrollment_token()
        .await
        .map(|(token, expires_at)| Json(EnrollTokenResponse { token, expires_at }))
        .map_err(|e| {
            tracing::error!("create_enrollment_token failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    // The body is advisory metadata, parsed by hand rather than extracted: a
    // token mint that failed because a proxy added a `content-type` header, or
    // because an older client sent no body at all, would be a worse outcome
    // than a missing host record. Nothing here is trusted for authorization.
    if let Ok(req) = serde_json::from_slice::<EnrollTokenRequest>(&body) {
        state
            .provisioning
            .record_intent(req.host.as_deref(), req.name.as_deref())
            .await;
    }
    Ok(out)
}

/// Mint a one-time **re-key** token for an existing node (admin).
///
/// Unlike `/v1/nodes/enrollment-token`, the token is bound to a node: spending
/// it replaces that node's credential and keeps its id, history and sealing
/// key. 404 rather than 202 for an unknown node — a token nobody can spend
/// reads as "the re-key worked" until the node never comes back.
pub async fn create_rekey_token(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<EnrollTokenResponse>, StatusCode> {
    match state.store.create_rekey_token(&id).await {
        Ok(Some((token, expires_at))) => Ok(Json(EnrollTokenResponse { token, expires_at })),
        Ok(None) => Err(StatusCode::NOT_FOUND),
        Err(e) => {
            tracing::error!("create_rekey_token failed: {e}");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

pub async fn enroll(
    State(state): State<Arc<AppState>>,
    Json(req): Json<EnrollRequest>,
) -> (StatusCode, Json<Option<EnrollResponse>>) {
    match state.store.enroll_node(&req).await {
        Ok(Some(r)) => {
            if agentgrid_common::is_incompatible_protocol(&req.protocol_version) {
                let _ = state.store.set_node_degraded(&r.node_id).await;
            }
            // ADR 0028: the key a node seals its secrets to is part of its
            // identity from the first request, so enrollment stores it before
            // any adapter-env entry can be aimed at this node.
            if let Some(public_key) = req.public_key.as_deref() {
                if let Err(e) = state
                    .store
                    .set_node_public_key(&r.node_id, public_key)
                    .await
                {
                    tracing::warn!(node = %r.node_id, "could not store the node's public key: {e}");
                }
            }
            // The token that was minted for this host has now been spent by a
            // node that is talking to us: close the `issued` install row it
            // left behind, or the list keeps every successful install open
            // forever.
            state.provisioning.mark_enrolled(&req.name, &r.node_id);
            (StatusCode::OK, Json(Some(r)))
        }
        Ok(None) => (StatusCode::BAD_REQUEST, Json(None)),
        Err(e) => {
            tracing::error!("enroll failed: {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, Json(None))
        }
    }
}

#[derive(serde::Deserialize)]
pub struct UpdatePause {
    owner: String,
    pause: bool,
}

pub async fn update_pause(
    State(state): State<Arc<AppState>>,
    auth: Option<Extension<crate::auth::AuthedUser>>,
    Json(req): Json<UpdatePause>,
) -> StatusCode {
    if uuid::Uuid::parse_str(&req.owner).is_err() {
        return StatusCode::BAD_REQUEST;
    }
    match state.store.update_pause(&req.owner, req.pause).await {
        Ok(true) => {
            if !req.pause {
                state.assignment_notify.notify_waiters();
            }
            let _ = state
                .store
                .audit(
                    "user",
                    auth.as_ref().map(|e| e.0.username.as_str()),
                    if req.pause {
                        "update.pause"
                    } else {
                        "update.resume"
                    },
                    Some(&req.owner),
                    None,
                )
                .await;
            StatusCode::OK
        }
        Ok(false) => StatusCode::CONFLICT,
        Err(e) => {
            tracing::error!("update pause failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

pub async fn heartbeat(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedNode>,
    headers: axum::http::HeaderMap,
    Json(mut req): Json<HeartbeatRequest>,
) -> impl axum::response::IntoResponse {
    // ADR 0026: a relay stamps how many relays this request has crossed. The
    // node cannot fake a *lower* number (every relay replaces the header with
    // its own count), so this is the one place that can answer "is this node
    // connected directly?" — a node cannot tell a relay from a control plane.
    req.relay_hops = Some(relay_hops_from(&headers));
    if agentgrid_common::is_incompatible_protocol(&req.protocol_version) {
        let _ = state.store.set_node_degraded(&auth.node_id).await;
        // Audit X-C1: the heartbeat UPDATE keeps only 'revoked' sticky — it
        // would overwrite the degraded we just set with the daemon-reported
        // status (default online), letting an incompatible node show online
        // and stay schedulable. Pin this beat's reported status too; the node
        // recovers naturally once it reports a compatible protocol again.
        req.status = Some(agentgrid_common::NodeStatus::Degraded);
    }
    // ADR 0028: a node that enrolled before this existed announces its key on
    // its next heartbeat. Cheap no-op once stored — the store compares first.
    if let Some(public_key) = req.public_key.as_deref() {
        if let Err(e) = state
            .store
            .set_node_public_key(&auth.node_id, public_key)
            .await
        {
            tracing::warn!(node = %auth.node_id, "could not store the node's public key: {e}");
        }
    }
    let status = match state.store.heartbeat(&auth.node_id, &req).await {
        Ok(true) => {
            // Plan 1.8 (#15): stash per-account usage for the usage endpoint
            // (memory-only; survives only while the CP runs).
            if !req.account_usage.is_empty() {
                state
                    .account_usage
                    .lock()
                    .await
                    .insert(auth.node_id.clone(), req.account_usage.clone());
            }
            // Stage 9.2: auto-fill the trust ledger from heartbeat discovery.
            // Upsert is idempotent and never overwrites an operator decision.
            let discovered: Vec<(String, String)> = req
                .discovered_skills
                .iter()
                .map(|s| (s.name.clone(), s.source.clone()))
                .collect();
            if !discovered.is_empty() {
                if let Err(e) = state.store.upsert_discovered_skills(&discovered).await {
                    // Discovery is best-effort; never fail the heartbeat on it.
                    tracing::warn!("skill discovery upsert failed: {e}");
                }
            }
            // Opencode-config drift auto-heal: the store side already wrote
            // the audit row; here we push a ConfigUpdate over the ws channel
            // so the node converges on the assigned hash.
            if let Some(applied) = &req.applied_opencode_hash {
                if let Ok(Some(profile_row)) =
                    state.store.node_opencode_profile(&auth.node_id).await
                {
                    if applied != &profile_row.hash {
                        state
                            .ws_registry
                            .send(
                                &auth.node_id,
                                &NodeWsMsg::ConfigUpdate {
                                    profile_id: Some(profile_row.id.clone()),
                                    hash: Some(profile_row.hash.clone()),
                                },
                            )
                            .await;
                        tracing::info!(
                            node_id = %auth.node_id,
                            profile_id = %profile_row.id,
                            "auto-heal push for opencode drift"
                        );
                    }
                }
            }
            StatusCode::OK
        }
        Ok(false) => StatusCode::NOT_FOUND,
        Err(e) => {
            tracing::error!("heartbeat failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    let mut headers = axum::http::HeaderMap::new();
    if status == StatusCode::OK && state.store.update_pending().await.unwrap_or(false) {
        headers.insert(
            "x-agentgrid-update-pending",
            axum::http::HeaderValue::from_static("1"),
        );
    }
    (status, headers)
}

pub async fn revoke_node(
    State(state): State<Arc<AppState>>,
    auth: Option<Extension<crate::auth::AuthedUser>>,
    Path(id): Path<String>,
) -> StatusCode {
    match state.store.revoke_node(&id).await {
        Ok(true) => {
            // The credential is only checked when the socket is upgraded, so a
            // revoked node would keep its live session (acking assignments,
            // receiving broadcasts) until it disconnected on its own. Drop the
            // socket here; its reconnect gets a 401 from `require_node_auth`.
            state
                .ws_registry
                .close(
                    &id,
                    agentgrid_common::ws::WS_CLOSE_UNAUTHORIZED,
                    "node credential revoked",
                )
                .await;
            // Hardening P2 item 35: audit the security-sensitive mutation.
            let _ = state
                .store
                .audit(
                    "user",
                    auth.as_ref().map(|e| e.0.username.as_str()),
                    "node.revoke",
                    Some(&id),
                    None,
                )
                .await;
            StatusCode::OK
        }
        Ok(false) => StatusCode::NOT_FOUND,
        Err(e) => {
            tracing::error!("revoke_node failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

/// Hardening P2 item 37: drain (or undrain) a node for maintenance. A drained
/// node stops receiving NEW assignments while its in-flight attempts run to
/// completion; the heartbeat keeps it online.
#[derive(serde::Deserialize)]
pub(crate) struct NodeDrainQuery {
    #[serde(default)]
    drain: Option<bool>,
}

/// Plan 1.8 (#15): per-account usage for a node (reported via heartbeat).
/// In-memory; empty list when the node never reported usage.
pub async fn node_account_usage(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Vec<agentgrid_common::AccountUsage>>, StatusCode> {
    Ok(Json(
        state
            .account_usage
            .lock()
            .await
            .get(&id)
            .cloned()
            .unwrap_or_default(),
    ))
}

pub async fn drain_node_handler(
    State(state): State<Arc<AppState>>,
    auth: Option<Extension<crate::auth::AuthedUser>>,
    Path(id): Path<String>,
    Query(q): Query<NodeDrainQuery>,
) -> StatusCode {
    let drained = q.drain.unwrap_or(true);
    match state.store.set_node_drained(&id, drained).await {
        Ok(true) => {
            let _ = state
                .store
                .audit(
                    "user",
                    auth.as_ref().map(|e| e.0.username.as_str()),
                    if drained {
                        "node.drain"
                    } else {
                        "node.undrain"
                    },
                    Some(&id),
                    None,
                )
                .await;
            if !drained {
                // Undrain must wake parked schedulers/push loops at once:
                // without this, tasks queued while the node was drained sit
                // until the next incidental notify (or a poll timeout).
                state.assignment_notify.notify_waiters();
            }
            StatusCode::OK
        }
        Ok(false) => StatusCode::NOT_FOUND,
        Err(e) => {
            tracing::error!("set_node_drained failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}
