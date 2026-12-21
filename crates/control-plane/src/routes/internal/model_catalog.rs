//! Operator UI for the model catalog (paid / free) and role selection.
//!
//!   GET    /v1/model-catalog              — redacted entries + selection
//!   POST   /v1/model-catalog              — add entry
//!   PUT    /v1/model-catalog/{id}          — update entry
//!   DELETE /v1/model-catalog/{id}          — remove entry (clears selection)
//!   PUT    /v1/model-catalog/selection     — choose front/brain/worker entry
//!   POST   /v1/model-catalog/check         — run the free-model availability pass
//!   GET    /v1/model-catalog/check/status  — last run + discovered models
//!   POST   /v1/model-catalog/discovered/{id}/add — promote a discovered model
//!   DELETE /v1/model-catalog/discovered/{id}     — dismiss a discovered model
//!   POST   /v1/model-catalog/{id}/reactivate     — undo a retirement
//!   GET    /v1/model-catalog/check/settings       — per-tier daily check toggles
//!   PUT    /v1/model-catalog/check/settings       — update them
//!   POST   /v1/model-catalog/probe               — manual inference probe
//!   GET    /v1/model-catalog/fallbacks            — per-role fallback chains
//!   PUT    /v1/model-catalog/fallbacks/{role}     — set one role's chain
//!   DELETE /v1/model-catalog/fallbacks/{role}     — clear one role's chain
//!
//! Provider tokens are write-only: the list view exposes only `token_set` and
//! a tail, and they are encrypted at rest under the CP JWT secret.

use std::sync::Arc;

use agentgrid_common::ROLE_ADMIN;
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::Deserialize;

use crate::{
    AppState,
    auth::AuthedUser,
    store::model_catalog::{CatalogEntry, CatalogEntryPatch, CatalogSelection, CheckSettingsPatch},
};

#[derive(Debug, Deserialize)]
pub struct FallbackRequest {
    pub model_ids: Vec<i64>,
}

/// `GET /v1/model-catalog/fallbacks` — every configured per-role chain.
pub async fn list_fallbacks(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let roles = state
        .store
        .all_role_fallbacks()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(serde_json::json!({ "roles": roles })))
}

/// `PUT /v1/model-catalog/fallbacks/{role}` — ordered models to try when the
/// role's current model fails. Applies to every agent running under the role.
pub async fn set_fallbacks(
    State(state): State<Arc<AppState>>,
    Extension(_auth): Extension<AuthedUser>,
    Path(role): Path<String>,
    Json(req): Json<FallbackRequest>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    state
        .store
        .set_role_fallbacks(&role, &req.model_ids)
        .await
        .map_err(|e| {
            tracing::warn!("set_role_fallbacks failed: {e}");
            StatusCode::BAD_REQUEST
        })?;
    Ok(Json(
        serde_json::json!({"role": role, "model_ids": req.model_ids}),
    ))
}

/// `DELETE /v1/model-catalog/fallbacks/{role}` — remove a role's chain.
pub async fn delete_fallbacks(
    State(state): State<Arc<AppState>>,
    Extension(_auth): Extension<AuthedUser>,
    Path(role): Path<String>,
) -> StatusCode {
    match state.store.clear_role_fallbacks(&role).await {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(e) => {
            tracing::warn!("clear_role_fallbacks failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct SelectionRequest {
    pub front_id: Option<i64>,
    pub brain_id: Option<i64>,
    pub worker_id: Option<i64>,
}

fn admin(auth: &AuthedUser) -> Result<(), StatusCode> {
    if auth.role != ROLE_ADMIN {
        Err(StatusCode::FORBIDDEN)
    } else {
        Ok(())
    }
}

fn view(state: &AppState, entry: &CatalogEntry) -> serde_json::Value {
    let token = crate::telegram_secret::open_catalog(&state.jwt_secret, &entry.token).ok();
    entry.public_view(token.as_deref())
}

fn validate(patch: &CatalogEntryPatch) -> Result<(), StatusCode> {
    if let Some(tier) = patch.tier.as_deref() {
        if tier != "paid" && tier != "free" {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    for value in [patch.provider.as_deref(), patch.model.as_deref()]
        .into_iter()
        .flatten()
    {
        let v = value.trim();
        if v.is_empty() || v.len() > 128 || v.chars().any(char::is_whitespace) {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    if let Some(url) = patch.base_url.as_deref() {
        let u = url.trim();
        if u.len() > 512
            || (!u.is_empty() && !(u.starts_with("https://") || u.starts_with("http://")))
        {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    if let Some(tok) = patch.token.as_deref() {
        let t = tok.trim();
        if t.len() > 1024 || t.chars().any(char::is_whitespace) {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    if let Some(label) = patch.label.as_deref() {
        if label.len() > 128 {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    Ok(())
}

pub async fn list_catalog(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let items = state.store.list_model_catalog().await.map_err(|e| {
        tracing::error!("model catalog list failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let selections = state.store.model_catalog_selection().await.map_err(|e| {
        tracing::error!("model catalog selection read failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let views: Vec<_> = items.iter().map(|e| view(&state, e)).collect();
    Ok(Json(serde_json::json!({
        "items": views,
        "selection": selections,
    })))
}

/// Project a catalog token into the existing sealed adapter-env channel
/// (`adapter = "*"`), so nodes receive it through the same WS/poll path as
/// manually managed credentials. Credentials can never ride in a task's
/// `adapter_env_overrides` — the validator deliberately rejects them.
async fn sync_token(
    state: &AppState,
    entry: &CatalogEntry,
    plaintext: Option<&str>,
) -> Result<(), StatusCode> {
    let (key, base_url_key, _) = entry.env_keys();
    match plaintext {
        Some(token) if !token.trim().is_empty() => {
            // Adapters such as DSH build their OpenAI-compatible provider
            // route per attempt. Keep the selected provider endpoint beside
            // its sealed key so a stale global *_BASE_URL cannot redirect it.
            let provider = entry.provider.trim().to_ascii_lowercase();
            let has_conventional_base = matches!(
                provider.as_str(),
                "anthropic"
                    | "openai"
                    | "openrouter"
                    | "azure"
                    | "deepseek"
                    | "google"
                    | "gemini"
            );
            if !has_conventional_base && !entry.base_url.trim().is_empty() {
                state
                    .store
                    .upsert_adapter_env("*", &base_url_key, entry.base_url.trim(), None)
                    .await
                    .map_err(|e| {
                        tracing::error!("catalog base URL delivery failed: {e}");
                        StatusCode::INTERNAL_SERVER_ERROR
                    })?;
            }
            state
                .store
                .upsert_adapter_env("*", &key, token.trim(), None)
                .await
                .map_err(|e| {
                    tracing::error!("catalog token delivery failed: {e}");
                    StatusCode::INTERNAL_SERVER_ERROR
                })?;
            // Claude Code can use OpenRouter's Anthropic-compatible endpoint.
            // Keep this credential scoped to the Claude adapter so other
            // adapters continue to receive only their normal provider keys.
            if entry.provider.eq_ignore_ascii_case("openrouter") {
                for (env_key, value) in [
                    ("ANTHROPIC_AUTH_TOKEN", token.trim()),
                    ("ANTHROPIC_BASE_URL", "https://openrouter.ai/api"),
                    ("ANTHROPIC_API_KEY", ""),
                ] {
                    state
                        .store
                        .upsert_adapter_env("claude", env_key, value, None)
                        .await
                        .map_err(|e| {
                            tracing::error!("Claude/OpenRouter credential delivery failed: {e}");
                            StatusCode::INTERNAL_SERVER_ERROR
                        })?;
                }
            }
        }
        Some(_) => {
            state
                .store
                .remove_adapter_env_by_key("*", &key)
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            if entry.provider.eq_ignore_ascii_case("openrouter") {
                for env_key in [
                    "ANTHROPIC_AUTH_TOKEN",
                    "ANTHROPIC_BASE_URL",
                    "ANTHROPIC_API_KEY",
                ] {
                    state
                        .store
                        .remove_adapter_env_by_key("claude", env_key)
                        .await
                        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
                }
            }
        }
        None => return Ok(()),
    }
    state.ws_registry.push_adapter_env(&state.store).await;
    Ok(())
}

async fn encrypt_token(
    state: &AppState,
    patch: CatalogEntryPatch,
) -> Result<CatalogEntryPatch, StatusCode> {
    let mut patch = patch;
    if let Some(tok) = patch.token.as_deref() {
        patch.token = Some(
            crate::telegram_secret::seal_catalog(&state.jwt_secret, tok.trim()).map_err(|e| {
                tracing::error!("catalog token encryption failed: {e}");
                StatusCode::INTERNAL_SERVER_ERROR
            })?,
        );
    }
    Ok(patch)
}

pub async fn create_entry(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Json(req): Json<CatalogEntryPatch>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    validate(&req)?;
    if req.tier.is_none() || req.provider.is_none() || req.model.is_none() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let plaintext = req.token.as_deref().map(|s| s.trim().to_string());
    let patch = encrypt_token(&state, req).await?;
    let id = state
        .store
        .upsert_model_catalog(None, patch)
        .await
        .map_err(|e| {
            tracing::error!("catalog create failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    let entry = state
        .store
        .model_catalog_entry(id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
    sync_token(&state, &entry, plaintext.as_deref()).await?;
    Ok(Json(view(&state, &entry)))
}

pub async fn update_entry(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(id): Path<i64>,
    Json(req): Json<CatalogEntryPatch>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    validate(&req)?;
    let old = state
        .store
        .model_catalog_entry(id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let plaintext = req.token.as_deref().map(|s| s.trim().to_string());
    let patch = encrypt_token(&state, req).await?;
    state
        .store
        .upsert_model_catalog(Some(id), patch)
        .await
        .map_err(|e| {
            if e.to_string().contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                tracing::error!("catalog update failed: {e}");
                StatusCode::INTERNAL_SERVER_ERROR
            }
        })?;
    let entry = state
        .store
        .model_catalog_entry(id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    // Drop the previous chat credential on rotation or changes to its
    // endpoint. A newly verified route will be sealed on its first turn.
    if let Some(scope) = old.opencode_chat_override().catalog_scope() {
        if state
            .store
            .remove_adapter_env_by_key(&scope, "AGENTGRID_CATALOG_API_KEY")
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            > 0
        {
            state.ws_registry.push_adapter_env(&state.store).await;
        }
    }
    if old.provider != entry.provider {
        // Moving to another provider changes the env key the token rides on.
        let carried = plaintext
            .or_else(|| crate::telegram_secret::open_catalog(&state.jwt_secret, &entry.token).ok());
        sync_token(&state, &entry, carried.as_deref()).await?;
        state
            .store
            .remove_adapter_env_by_key("*", &old.env_keys().0)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        state.ws_registry.push_adapter_env(&state.store).await;
    } else {
        sync_token(&state, &entry, plaintext.as_deref()).await?;
    }
    Ok(Json(view(&state, &entry)))
}

pub async fn delete_entry(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(id): Path<i64>,
) -> StatusCode {
    if admin(&auth).is_err() {
        return StatusCode::FORBIDDEN;
    }
    if let Ok(Some(entry)) = state.store.model_catalog_entry(id).await {
        if let Some(scope) = entry.opencode_chat_override().catalog_scope() {
            if state
                .store
                .remove_adapter_env_by_key(&scope, "AGENTGRID_CATALOG_API_KEY")
                .await
                .is_err()
            {
                return StatusCode::INTERNAL_SERVER_ERROR;
            }
        }
        let _ = state
            .store
            .remove_adapter_env_by_key("*", &entry.env_keys().0)
            .await;
        state.ws_registry.push_adapter_env(&state.store).await;
    }
    match state.store.delete_model_catalog(id).await {
        Ok(true) => StatusCode::NO_CONTENT,
        Ok(false) => StatusCode::NOT_FOUND,
        Err(e) => {
            tracing::error!("catalog delete failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

pub async fn select_models(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Json(req): Json<SelectionRequest>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    for id in [req.front_id, req.brain_id, req.worker_id]
        .into_iter()
        .flatten()
    {
        let entry = state
            .store
            .model_catalog_entry(id)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            .ok_or(StatusCode::BAD_REQUEST)?;
        if !entry.enabled {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    let sel = CatalogSelection {
        front_id: req.front_id,
        brain_id: req.brain_id,
        worker_id: req.worker_id,
    };
    state
        .store
        .set_model_catalog_selection(&sel)
        .await
        .map_err(|e| {
            tracing::error!("catalog selection failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    // Keep the generic adapter credential in sync with the chosen role model.
    for id in [sel.front_id, sel.worker_id].into_iter().flatten() {
        if let Ok(Some(entry)) = state.store.model_catalog_entry(id).await {
            if let Ok(token) = crate::telegram_secret::open_catalog(&state.jwt_secret, &entry.token)
            {
                let _ = sync_token(&state, &entry, Some(&token)).await;
            }
        }
    }
    Ok(Json(serde_json::to_value(sel).unwrap_or_default()))
}

pub async fn run_check(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let settings = state.store.check_settings().await.map_err(|e| {
        tracing::error!("model check settings read failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let options = crate::model_check::CheckOptions {
        free: settings.check_free,
        paid: settings.check_paid,
        probe: settings.probe_daily,
    };
    let summary = crate::model_check::check_models(&state, options)
        .await
        .map_err(|e| {
            tracing::error!("model catalog check failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    Ok(Json(serde_json::to_value(summary).unwrap_or_default()))
}

pub async fn check_status(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let last_run = state.store.last_check_run().await.map_err(|e| {
        tracing::error!("model check status failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let discovered = state.store.list_discovered().await.map_err(|e| {
        tracing::error!("discovered models read failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    // A busy provider can advertise thousands of models; show the most recent
    // page and keep the exact total for the operator.
    let total = discovered.len();
    let views: Vec<_> = discovered
        .iter()
        .take(200)
        .map(|d| {
            let token = crate::telegram_secret::open_catalog(&state.jwt_secret, &d.token).ok();
            d.public_view(token.as_deref())
        })
        .collect();
    Ok(Json(serde_json::json!({
        "last_run": last_run,
        "discovered_total": total,
        "discovered": views,
    })))
}

pub async fn add_discovered(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let d = state
        .store
        .discovered_entry(id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let patch = CatalogEntryPatch {
        tier: Some("free".into()),
        provider: Some(d.provider.clone()),
        base_url: Some(d.base_url.clone()),
        // Already encrypted with the same catalog AEAD.
        token: Some(d.token.clone()),
        model: Some(d.model_id.clone()),
        label: Some(format!("discovered {}", d.first_seen_at)),
        enabled: Some(true),
    };
    let new_id = state
        .store
        .upsert_model_catalog(None, patch)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    state
        .store
        .delete_discovered(id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let entry = state
        .store
        .model_catalog_entry(new_id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
    let plaintext = crate::telegram_secret::open_catalog(&state.jwt_secret, &entry.token).ok();
    sync_token(&state, &entry, plaintext.as_deref()).await?;
    Ok(Json(view(&state, &entry)))
}

pub async fn dismiss_discovered(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(id): Path<i64>,
) -> StatusCode {
    if admin(&auth).is_err() {
        return StatusCode::FORBIDDEN;
    }
    match state.store.delete_discovered(id).await {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(e) => {
            tracing::error!("discovered delete failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

/// Probe-verified entries offered to chat gateways / UI selectors.
pub async fn probe_ok_models(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let items = state.store.list_model_catalog().await.map_err(|e| {
        tracing::error!("model catalog list failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let views: Vec<_> = items
        .iter()
        .filter(|e| e.enabled && e.probe_status == "ok")
        .map(|e| {
            serde_json::json!({
                "id": e.id,
                "tier": e.tier,
                "provider": e.provider,
                "model": e.model,
                "base_url": e.base_url,
                "label": e.label,
            })
        })
        .collect();
    Ok(Json(serde_json::json!({ "items": views })))
}

/// The entry currently selected for a role (front/brain/worker), for clients
/// such as the Telegram gateway that need the adapter/model to start a chat.
pub async fn role_model(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(role): Path<String>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let entry = state
        .store
        .selected_model(&role)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(serde_json::json!({
        "id": entry.id,
        "tier": entry.tier,
        "provider": entry.provider,
        "model": entry.model,
        "base_url": entry.base_url,
        "label": entry.label,
    })))
}

pub async fn get_check_settings(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let settings = state.store.check_settings().await.map_err(|e| {
        tracing::error!("check settings read failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok(Json(serde_json::to_value(settings).unwrap_or_default()))
}

pub async fn update_check_settings(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Json(req): Json<CheckSettingsPatch>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let settings = state.store.set_check_settings(req).await.map_err(|e| {
        tracing::error!("check settings write failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok(Json(serde_json::to_value(settings).unwrap_or_default()))
}

#[derive(Debug, Default, Deserialize)]
pub struct ProbeRequest {
    /// Empty or omitted = probe every enabled catalog entry.
    pub ids: Option<Vec<i64>>,
}

pub async fn probe_models(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Json(req): Json<ProbeRequest>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let summary = crate::model_check::probe_catalog(&state, req.ids)
        .await
        .map_err(|e| {
            tracing::error!("inference probe failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    Ok(Json(serde_json::to_value(summary).unwrap_or_default()))
}

/// Project an entry's credential into the generic adapter-env keys so the
/// opencode adapter can use it for that model (used by /model and the UI).
pub async fn activate_entry(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let entry = state
        .store
        .model_catalog_entry(id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    // Probe status is only a point-in-time availability signal. Providers may
    // return 429 during a probe while the configured model and credential are
    // still valid; selecting that model must remain possible. Disabled entries
    // are still blocked here.
    if !entry.enabled {
        return Err(StatusCode::BAD_REQUEST);
    }
    let plaintext = crate::telegram_secret::open_catalog(&state.jwt_secret, &entry.token)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    sync_token(&state, &entry, Some(&plaintext)).await?;
    Ok(Json(view(&state, &entry)))
}

/// `GET /v1/model-catalog/route-health` — real-task health per
/// adapter/provider/model/base_url, with a bounded error history per route.
pub async fn list_route_health(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let routes = state
        .store
        .list_route_health()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mut out = Vec::new();
    for route in routes {
        let errors = state
            .store
            .route_health_errors(route.id, 5)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let mut value = serde_json::to_value(route).unwrap_or_default();
        value["errors"] = serde_json::json!(errors);
        out.push(value);
    }
    Ok(Json(serde_json::json!({"routes": out})))
}

#[derive(Debug, Deserialize)]
pub struct CooldownRequest {
    pub secs: i64,
}

/// `POST /v1/model-catalog/route-health/{id}/cooldown` — operator override of
/// the block period used after the next provider failure.
pub async fn set_route_cooldown(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(id): Path<i64>,
    Json(req): Json<CooldownRequest>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    if !state
        .store
        .set_route_cooldown(id, req.secs)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(Json(serde_json::json!({"cooldown_secs": req.secs.clamp(30, 86400)})))
}

/// `POST /v1/model-catalog/route-health/{id}/recheck` — drop the temporary
/// block so the next task rechecks this exact adapter/provider/model route.
pub async fn recheck_route(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    if !state
        .store
        .recheck_route(id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(Json(serde_json::json!({"rechecked": true})))
}

pub async fn reactivate_model(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    state
        .store
        .reactivate_model(id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let entry = state
        .store
        .model_catalog_entry(id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(view(&state, &entry)))
}
