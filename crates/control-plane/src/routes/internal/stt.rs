//! Local speech-to-text model catalog and Telegram voice transcription.
//!
//! Models are never downloaded or run by CP: CP only keeps the catalog and
//! selections, then sends a job to a node over the existing WS control channel.

use std::{sync::Arc, time::Duration};

use agentgrid_common::{
    ws::NodeWsMsg, NodeStatus, ROLE_ADMIN, SttModelSpec,
};
use axum::{extract::{Path, State}, http::StatusCode, Extension, Json};
use serde::Deserialize;
use uuid::Uuid;

use crate::{auth::AuthedUser, AppState};

#[derive(Debug, Deserialize)]
pub struct NewModelRequest {
    pub name: String,
    pub hf_id: String,
    pub engine: Option<String>,
    pub label: Option<String>,
    pub size_hint: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SelectionRequest {
    pub model_id: Option<i64>,
    pub node_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ChatSelectionRequest {
    pub model_id: i64,
}

#[derive(Debug, Deserialize)]
pub struct TranscribeRequest {
    pub chat_id: i64,
    pub audio_b64: String,
    pub filename: Option<String>,
}

fn admin(auth: &AuthedUser) -> Result<(), StatusCode> {
    if auth.role == ROLE_ADMIN {
        Ok(())
    } else {
        Err(StatusCode::FORBIDDEN)
    }
}

pub async fn list_models(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let models = state.store.list_stt_models().await.map_err(|e| {
        tracing::error!("stt model list failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let selection = state.store.stt_selection().await.map_err(|e| {
        tracing::error!("stt selection read failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok(Json(serde_json::json!({
        "items": models.iter().map(|m| m.public_view()).collect::<Vec<_>>(),
        "selection": {"model_id": selection.0, "node_id": selection.1},
    })))
}

pub async fn add_model(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Json(req): Json<NewModelRequest>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let name = req.name.trim();
    let hf = req.hf_id.trim();
    if name.is_empty()
        || name.len() > 64
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let parts: Vec<&str> = hf.split('/').collect();
    if parts.len() != 2 || parts.iter().any(|p| p.is_empty()) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let engine = req.engine.unwrap_or_else(|| "faster-whisper".into());
    if engine != "faster-whisper" && engine != "gigaam" {
        return Err(StatusCode::BAD_REQUEST);
    }
    let model = state
        .store
        .create_stt_model(
            name,
            hf,
            &engine,
            req.label.as_deref().unwrap_or(""),
            req.size_hint.as_deref().unwrap_or(""),
        )
        .await
        .map_err(|_| StatusCode::CONFLICT)?;
    Ok(Json(model.public_view()))
}

pub async fn remove_model(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(id): Path<i64>,
) -> StatusCode {
    if admin(&auth).is_err() {
        return StatusCode::FORBIDDEN;
    }
    match state.store.delete_stt_model(id).await {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(e) => {
            tracing::error!("stt model delete failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

pub async fn get_selection(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let (model_id, node_id) = state.store.stt_selection().await.map_err(|e| {
        tracing::error!("stt selection failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok(Json(serde_json::json!({"model_id": model_id, "node_id": node_id})))
}

pub async fn set_selection(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Json(req): Json<SelectionRequest>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    if let Some(id) = req.model_id {
        if state.store.stt_model(id).await.ok().flatten().is_none() {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    let node_id = req.node_id.unwrap_or_default();
    state
        .store
        .set_stt_selection(req.model_id, &node_id)
        .await
        .map_err(|e| {
            tracing::error!("stt selection write failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    Ok(Json(serde_json::json!({"model_id": req.model_id, "node_id": node_id})))
}

pub async fn get_chat_model(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(chat_id): Path<i64>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let model_id = state.store.chat_stt_model(chat_id).await.map_err(|e| {
        tracing::error!("chat stt read failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok(Json(serde_json::json!({"model_id": model_id})))
}

pub async fn set_chat_model(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(chat_id): Path<i64>,
    Json(req): Json<ChatSelectionRequest>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    if state.store.stt_model(req.model_id).await.ok().flatten().is_none() {
        return Err(StatusCode::BAD_REQUEST);
    }
    state
        .store
        .set_chat_stt_model(chat_id, req.model_id)
        .await
        .map_err(|e| {
            tracing::error!("chat stt write failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    Ok(Json(serde_json::json!({"model_id": req.model_id})))
}

async fn online_nodes(state: &AppState) -> Vec<String> {
    state
        .store
        .list_nodes(None, Some(1000))
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|n| n.status == NodeStatus::Online)
        .map(|n| n.id)
        .collect()
}

async fn spec_for(state: &AppState, chat_id: Option<i64>) -> Result<SttModelSpec, StatusCode> {
    let (global, _) = state.store.stt_selection().await.map_err(|e| {
        tracing::error!("stt selection failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let id = match chat_id {
        Some(chat) => state
            .store
            .chat_stt_model(chat)
            .await
            .ok()
            .flatten()
            .or(global),
        None => global,
    }
    .ok_or(StatusCode::BAD_REQUEST)?;
    state
        .store
        .stt_model(id)
        .await
        .ok()
        .flatten()
        .map(|m| SttModelSpec {
            id: m.id,
            name: m.name,
            hf_id: m.hf_id,
            engine: m.engine,
        })
        .ok_or(StatusCode::BAD_REQUEST)
}

async fn target_node(state: &AppState, preferred: &str) -> Result<String, StatusCode> {
    if !preferred.is_empty() {
        return Ok(preferred.to_string());
    }
    online_nodes(state)
        .await
        .into_iter()
        .next()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)
}

pub async fn setup_model(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let spec = spec_for(&state, None).await?;
    let (_, preferred) = state.store.stt_selection().await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let node = target_node(&state, &preferred).await?;
    let job_id = Uuid::new_v4().to_string();
    if !state
        .ws_registry
        .enqueue_job(
            &node,
            &NodeWsMsg::SttSetup {
                job_id: job_id.clone(),
                model: spec.clone(),
            },
        )
        .await
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(Json(serde_json::json!({"job_id": job_id, "node_id": node, "model": spec.name})))
}

pub async fn transcribe(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Json(req): Json<TranscribeRequest>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    if req.audio_b64.len() > 12_000_000 {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let spec = spec_for(&state, Some(req.chat_id)).await?;
    let (_, preferred) = state.store.stt_selection().await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let node = target_node(&state, &preferred).await?;
    let job_id = Uuid::new_v4().to_string();
    let (tx, rx) = tokio::sync::oneshot::channel();
    state.stt_jobs.lock().await.insert(job_id.clone(), tx);
    if !state
        .ws_registry
        .enqueue_job(
            &node,
            &NodeWsMsg::SttTranscribe {
                job_id: job_id.clone(),
                model: spec,
                audio_b64: req.audio_b64,
                filename: req.filename.unwrap_or_else(|| "voice.ogg".into()),
            },
        )
        .await
    {
        state.stt_jobs.lock().await.remove(&job_id);
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let response = tokio::time::timeout(Duration::from_secs(180), rx).await;
    state.stt_jobs.lock().await.remove(&job_id);
    let result = response
        .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    match result {
        Ok(text) => Ok(Json(serde_json::json!({"text": text}))),
        Err(e) => {
            tracing::warn!("stt job {job_id} failed: {e}");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}
