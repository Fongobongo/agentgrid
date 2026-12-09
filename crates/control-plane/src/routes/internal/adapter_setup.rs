//! Remote adapter setup: push provider credentials/model ids from the catalog
//! to nodes, and optionally install missing agent CLIs. Only fixed, known
//! install commands are allowed — this is not a general remote shell.

use std::{collections::BTreeMap, sync::Arc};

use agentgrid_common::{ws::NodeWsMsg, AdapterSetupPayload, NodeStatus, ROLE_ADMIN};
use axum::{extract::State, http::StatusCode, Extension, Json};
use serde::Deserialize;
use uuid::Uuid;

use crate::{auth::AuthedUser, AppState};

#[derive(Debug, Deserialize)]
pub struct SetupRequest {
    /// Empty/omitted = all registered online nodes.
    pub node_id: Option<String>,
    pub install: Option<bool>,
    /// Adapters to install/configure. Empty = every supported adapter.
    pub adapters: Option<Vec<String>>,
}

/// Aider is deliberately excluded: its Python packaging is brittle and the
/// chat model catalog provides OpenAI-compatible adapters instead.
pub const SETUP_ADAPTERS: &[&str] = &["mock", "opencode", "dsh", "claude", "codex", "pi"];

pub async fn setup_adapters(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Json(req): Json<SetupRequest>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    if auth.role != ROLE_ADMIN {
        return Err(StatusCode::FORBIDDEN);
    }
    let entries = state.store.list_model_catalog().await.map_err(|e| {
        tracing::error!("catalog read failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let verified: Vec<_> = entries
        .iter()
        .filter(|e| e.enabled && e.probe_status == "ok")
        .collect();
    let chosen = state
        .store
        .selected_model("front")
        .await
        .ok()
        .flatten()
        .filter(|e| e.probe_status == "ok")
        .or_else(|| verified.first().map(|e| (*e).clone()));
    let Some(entry) = chosen else {
        return Err(StatusCode::BAD_REQUEST);
    };
    let token = crate::telegram_secret::open_catalog(&state.jwt_secret, &entry.token)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let mut env = BTreeMap::new();
    for key in ["OPENAI_API_KEY", "ANTHROPIC_API_KEY"] {
        env.insert(key.to_string(), token.clone());
    }
    for key in ["OPENAI_BASE_URL", "ANTHROPIC_BASE_URL"] {
        env.insert(key.to_string(), entry.base_url.clone());
    }
    for key in [
        "OPENAI_MODEL",
        "ANTHROPIC_MODEL",
        "CODEX_MODEL",
        "AIDER_MODEL",
        "AGENTGRID_PI_MODEL",
    ] {
        env.insert(key.to_string(), entry.model.clone());
    }

    let nodes = state.store.list_nodes(None, Some(1000)).await.map_err(|e| {
        tracing::error!("node list failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let targets: Vec<String> = nodes
        .into_iter()
        .filter(|n| n.status == NodeStatus::Online)
        .filter(|n| req.node_id.as_ref().is_none_or(|id| id == &n.id))
        .map(|n| n.id)
        .collect();

    let adapters: Vec<String> = req
        .adapters
        .unwrap_or_else(|| SETUP_ADAPTERS.iter().map(|s| s.to_string()).collect())
        .into_iter()
        .filter(|a| SETUP_ADAPTERS.iter().any(|allowed| allowed == a))
        .collect();
    let payload = AdapterSetupPayload {
        job_id: Uuid::new_v4().to_string(),
        adapters,
        env,
        install: req.install.unwrap_or(false),
    };
    let mut sent = 0usize;
    for node_id in &targets {
        // Poll transport picks the job up on its next /v1/node/poll.
        state
            .pending_node_setup
            .lock()
            .await
            .insert(node_id.clone(), payload.clone());
        state
            .ws_registry
            .send(
                node_id,
                &NodeWsMsg::AdapterSetup {
                    job_id: payload.job_id.clone(),
                    adapters: payload.adapters.clone(),
                    env: payload.env.clone(),
                    install: payload.install,
                },
            )
            .await;
        sent += 1;
        state.pending_node_setup.lock().await.remove(node_id);
    }
    Ok(Json(serde_json::json!({
        "job_id": payload.job_id,
        "targets": targets.len(),
        "ws_sent": sent,
        "model": entry.model,
        "install": payload.install,
    })))
}
