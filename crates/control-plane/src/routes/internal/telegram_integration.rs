//! Web-UI-configurable Telegram integration.
//!
//!   GET    /v1/integrations/telegram            — redacted settings (admin)
//!   PUT    /v1/integrations/telegram            — partial update (admin)
//!   GET    /v1/integrations/telegram/client     — full config for the gateway (admin)
//!   POST   /v1/integrations/telegram/start      — start the gateway process (admin)
//!   POST   /v1/integrations/telegram/stop       — stop it (admin)
//!   GET    /v1/integrations/telegram/status     — process status (admin)
//!   GET    /v1/integrations/telegram/logs       — tail of the child's log (admin)
//!
//! The gateway polls `/client`, so saving in the UI takes effect without a
//! restart. The bot token is never returned by the settings GET; only a tail
//! for recognition, like the adapter-env fingerprints.

use std::sync::Arc;

use axum::{extract::{Query, State}, http::StatusCode, Extension, Json};
use serde::Deserialize;

use crate::{
    auth::AuthedUser,
    store::telegram_integration::TelegramIntegrationPatch,
    AppState,
};

#[derive(Debug, Default, Deserialize)]
pub struct UpdateTelegramRequest {
    pub enabled: Option<bool>,
    pub bot_token: Option<String>,
    pub api_base: Option<String>,
    pub admin_chat_ids: Option<Vec<i64>>,
    pub autostart: Option<bool>,
}

fn admin(auth: &AuthedUser) -> Result<(), StatusCode> {
    if auth.role != agentgrid_common::ROLE_ADMIN {
        Err(StatusCode::FORBIDDEN)
    } else {
        Ok(())
    }
}

pub async fn get_integration(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let cfg = state
        .store
        .telegram_integration()
        .await
        .map_err(|e| {
            tracing::error!("telegram_integration read failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    let opened = crate::telegram_secret::open(&state.jwt_secret, &cfg.bot_token);
    if let Err(e) = &opened {
        tracing::warn!("telegram token cannot be opened for the UI: {e}");
    }
    let opened = opened.ok();
    Ok(Json(cfg.public_view_with(opened.as_deref())))
}

pub async fn update_integration(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Json(req): Json<UpdateTelegramRequest>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    if let Some(tok) = req.bot_token.as_deref() {
        let tok = tok.trim();
        // Keep validation light: a wrong token is rejected by Telegram itself
        // on the first getUpdates call. Reject only shapes that could break the
        // Bot API URL (whitespace, absurd length) — the e2e mock uses a fake
        // token without the usual `<id>:<secret>` form.
        if tok.len() > 512 || tok.chars().any(char::is_whitespace) {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    if let Some(base) = req.api_base.as_deref() {
        let b = base.trim();
        if !b.is_empty() && !(b.starts_with("https://") || b.starts_with("http://")) {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    if let Some(ids) = req.admin_chat_ids.as_ref() {
        if ids.len() > 100 || ids.iter().any(|id| *id <= 0) {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    // Encrypt before it hits SQLite. An explicit empty token clears the row;
    // `None` leaves the existing ciphertext untouched.
    let bot_token = match req.bot_token.as_deref() {
        Some(t) => Some(
            crate::telegram_secret::seal(&state.jwt_secret, t.trim()).map_err(|e| {
                tracing::error!("telegram token encryption failed: {e}");
                StatusCode::INTERNAL_SERVER_ERROR
            })?,
        ),
        None => None,
    };
    let patch = TelegramIntegrationPatch {
        enabled: req.enabled,
        bot_token,
        api_base: req.api_base,
        admin_chat_ids: req.admin_chat_ids,
        autostart: req.autostart,
    };
    let cfg = state
        .store
        .set_telegram_integration(patch)
        .await
        .map_err(|e| {
            tracing::error!("telegram_integration write failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    tracing::info!(
        "telegram integration updated: enabled={} admins={}",
        cfg.enabled,
        cfg.admin_chat_ids.len()
    );
    let opened = crate::telegram_secret::open(&state.jwt_secret, &cfg.bot_token).ok();
    Ok(Json(cfg.public_view_with(opened.as_deref())))
}

/// Gateway-only view: carries the token and is therefore admin-only and
/// deliberately absent from the UI's redacted GET.
pub async fn client_config(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let cfg = state
        .store
        .telegram_integration()
        .await
        .map_err(|e| {
            tracing::error!("telegram client config read failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    let opened = crate::telegram_secret::open(&state.jwt_secret, &cfg.bot_token);
    if let Err(e) = &opened {
        tracing::warn!("telegram token cannot be opened for the gateway: {e}");
    }
    let opened = opened.ok();
    Ok(Json(cfg.client_view_with(opened.as_deref())))
}

pub async fn start_gateway(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let status = state.start_gateway().await.map_err(|e| {
        tracing::error!("gateway start failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok(Json(serde_json::to_value(status).unwrap_or_default()))
}

pub async fn stop_gateway(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let status = state.gateway.stop().await.map_err(|e| {
        tracing::error!("gateway stop failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok(Json(serde_json::to_value(status).unwrap_or_default()))
}

pub async fn gateway_status(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    Ok(Json(
        serde_json::to_value(state.gateway.status().await).unwrap_or_default(),
    ))
}

#[derive(Deserialize)]
pub struct LogQuery {
    #[serde(default = "default_log_lines")]
    lines: usize,
}

fn default_log_lines() -> usize {
    100
}

pub async fn gateway_logs(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Query(q): Query<LogQuery>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    Ok(Json(
        serde_json::json!({ "lines": state.gateway.tail(q.lines.min(1000)) }),
    ))
}
