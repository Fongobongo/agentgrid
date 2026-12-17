//! Conversation routes: stateful multi-turn chat routed to an agent.

use std::sync::Arc;

use agentgrid_common::{
    AppendMessageRequest, Conversation, ConversationMessage, CreateConversationRequest,
    CreateTaskRequest, ListResponse,
};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct ConversationModelRequest {
    pub catalog_id: Option<i64>,
}

/// `PUT /v1/conversations/{id}/model` — switch the model of an existing chat.
/// Telegram's `/model` used to affect only future conversations, so a user who
/// picked a free model mid-chat kept running the old (rate-limited) one.
pub async fn set_conversation_model(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<ConversationModelRequest>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    if let Some(catalog_id) = req.catalog_id {
        let usable = state
            .store
            .model_catalog_entry(catalog_id)
            .await
            .ok()
            .flatten()
            .is_some_and(|e| e.tier == "free" && e.enabled && e.probe_status == "ok");
        if !usable {
            return Err(StatusCode::BAD_REQUEST);
        }
        state
            .store
            .set_conversation_catalog(&id, catalog_id)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    } else {
        // Explicit null clears the binding so the adapter default applies.
        state
            .store
            .clear_conversation_catalog(&id)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    }
    Ok(Json(serde_json::json!({"id": id, "catalog_id": req.catalog_id})))
}

use crate::AppState;

/// `GET /v1/conversations/chat/{chat_id}` — the session a Telegram chat is
/// currently continuing (survives gateway restarts).
pub async fn get_chat_conversation(
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let id = state
        .store
        .chat_conversation(chat_id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(serde_json::json!({"chat_id": chat_id, "conversation_id": id})))
}

pub async fn set_chat_conversation(
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    Json(req): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let id = req
        .get("conversation_id")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !id.is_empty()
        && state
            .store
            .get_conversation(id)
            .await
            .ok()
            .flatten()
            .is_none()
    {
        return Err(StatusCode::NOT_FOUND);
    }
    if id.is_empty() {
        state
            .store
            .clear_chat_conversation(chat_id)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    } else {
        state
            .store
            .set_chat_conversation(chat_id, id)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    }
    Ok(Json(serde_json::json!({"chat_id": chat_id, "conversation_id": id})))
}

/// `DELETE /v1/conversations/{id}` — delete a session and its messages.
pub async fn delete_conversation(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> StatusCode {
    match state.store.delete_conversation(&id).await {
        Ok(true) => StatusCode::NO_CONTENT,
        Ok(false) => StatusCode::NOT_FOUND,
        Err(e) => {
            tracing::warn!("delete_conversation failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

/// `GET /v1/conversations` — list all conversations, newest-first.
pub async fn list_conversations(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<Conversation>>, StatusCode> {
    state
        .store
        .list_conversations()
        .await
        .map(Json)
        .map_err(|e| {
            tracing::error!("list_conversations failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        })
}

pub async fn create_conversation(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateConversationRequest>,
) -> (StatusCode, Json<Conversation>) {
    if let Some(id) = req.catalog_id {
        let usable = state
            .store
            .model_catalog_entry(id)
            .await
            .ok()
            .flatten()
            .is_some_and(|e| e.tier == "free" && e.enabled && e.probe_status == "ok");
        if !usable {
            return (
                StatusCode::BAD_REQUEST,
                Json(Conversation {
                    id: String::new(),
                    adapter: String::new(),
                    repository: String::new(),
                    created_at: String::new(),
                }),
            );
        }
    }
    match state
        .store
        .create_conversation(&req.adapter, &req.repository)
        .await
    {
        Ok(c) => {
            if let Some(id) = req.catalog_id {
                if let Err(e) = state.store.set_conversation_catalog(&c.id, id).await {
                    tracing::warn!("bind conversation model failed: {e}");
                }
            }
            (StatusCode::CREATED, Json(c))
        }
        Err(e) => {
            tracing::error!("create_conversation failed: {e}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(Conversation {
                    id: String::new(),
                    adapter: String::new(),
                    repository: String::new(),
                    created_at: String::new(),
                }),
            )
        }
    }
}

pub async fn show_conversation(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Conversation>, StatusCode> {
    state
        .store
        .get_conversation(&id)
        .await
        .map_err(|e| {
            tracing::error!("get_conversation failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?
        .map(Json)
        .ok_or(StatusCode::NOT_FOUND)
}

/// Compose the conversation history into a prompt the agent receives, so any
/// node picking the task up sees the full shared context. Format is a simple
/// transcript: `user:` / `assistant:` lines.
fn compose_conversation_prompt(messages: &[ConversationMessage], new_user: &str) -> String {
    let mut s = String::new();
    for m in messages {
        s.push_str(m.role.as_str());
        s.push_str(": ");
        s.push_str(&m.content);
        s.push('\n');
    }
    s.push_str("user: ");
    s.push_str(new_user);
    s
}

/// Append a user message and create a task carrying the composed conversation
/// prompt. The task is assigned by the scheduler to any node serving
/// `adapter`+`repository`. Returns the task id so the gateway can stream the
/// answer.
pub async fn append_conversation_message(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<AppendMessageRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), StatusCode> {
    let conv = state
        .store
        .get_conversation(&id)
        .await
        .map_err(|e| {
            tracing::error!("get_conversation failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?
        .ok_or(StatusCode::NOT_FOUND)?;
    let history = state
        .store
        .list_conversation_messages(&id, 0, 1000)
        .await
        .map_err(|e| {
            tracing::error!("list_conversation_messages failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    let prompt = compose_conversation_prompt(&history, &req.content);
    // Stage 11.5: if a prior turn finished an ACP session, resume it so the
    // agent does not re-process the transcript from scratch.
    let parent_acp_session_id = state
        .store
        .last_conversation_acp_session(&id)
        .await
        .map_err(|e| {
            tracing::warn!("last_conversation_acp_session failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    let mut task_req = CreateTaskRequest {
        role_id: None,
        fallback_role: Some("front".into()),
        parent_acp_session_id,
        ..CreateTaskRequest::new(prompt, conv.repository.clone(), conv.adapter.clone())
    };
    // A Telegram/UI-chosen catalog model wins over the global worker default.
    if let Ok(Some(catalog_id)) = state.store.conversation_catalog(&id).await {
        if let Ok(Some(entry)) = state.store.model_catalog_entry(catalog_id).await {
            if entry.probe_status == "ok" && entry.enabled {
                if let Err(e) = state.store.apply_catalog_entry(&entry, &mut task_req).await {
                    tracing::warn!("apply conversation model failed: {e}");
                }
            }
        }
    }
    // Audit X-C6: persist the user turn FIRST, then create the task, then
    // link the two. The old order (create_task → append) meant a failed
    // message INSERT left a live task running on a turn that was never
    // logged — every later prompt composed from history silently omitted
    // what the agent had answered.
    let msg_seq = state
        .store
        .append_conversation_message(&id, &req.role, &req.content, None)
        .await
        .map_err(|e| {
            tracing::error!("append user message failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    let task = state.store.create_task(&task_req).await.map_err(|e| {
        tracing::error!("create_task for conversation failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    if let Err(e) = state
        .store
        .set_conversation_message_task(&id, msg_seq, Some(&task.id))
        .await
    {
        // The turn is logged and the task is live; a failed link leaves the
        // row with a NULL task_id (degraded metadata), which beats losing
        // either side.
        tracing::error!("link conversation message to task failed: {e}");
    }
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({"task_id": task.id, "conversation_id": id})),
    ))
}

pub async fn list_conversation_messages(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Result<Json<ListResponse<ConversationMessage>>, StatusCode> {
    let after_seq = params
        .get("after_seq")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let limit = params
        .get("limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1000);
    match state
        .store
        .list_conversation_messages(&id, after_seq, limit)
        .await
    {
        Ok(items) => {
            // Audit X-C5: the store clamps limit to 1000 — compare against
            // the effective page size so an over-large request still gets a
            // cursor instead of silently dropping the tail.
            let next_cursor = if items.len() == limit.clamp(1, 1000) as usize {
                items.last().map(|m| m.seq.to_string())
            } else {
                None
            };
            Ok(Json(ListResponse::new(items, next_cursor)))
        }
        Err(e) => {
            tracing::error!("list_conversation_messages failed: {e}");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}
