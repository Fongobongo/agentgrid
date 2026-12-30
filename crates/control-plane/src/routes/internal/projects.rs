//! Project selection for chat work, plus creation of a fresh local project.
//!
//!   GET    /v1/projects/selection       — global default project
//!   PUT    /v1/projects/selection       — choose/clear it
//!   GET    /v1/projects/chat/{chat_id}  — per-chat override (gateway)
//!   PUT    /v1/projects/chat/{chat_id}  — set/clear it
//!   POST   /v1/projects/new             — create a local git repo + register it

use std::{path::PathBuf, process::Command, sync::Arc};

use agentgrid_common::{CreateRepositoryRequest, ROLE_ADMIN};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Extension, Json,
};
use serde::Deserialize;
use std::collections::BTreeMap;

use crate::{auth::AuthedUser, AppState};

use agentgrid_common::plans::{valid_paths, ProjectPlans};

pub async fn get_plans(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(repository): Path<String>,
) -> Result<Json<ProjectPlans>, StatusCode> {
    admin(&auth)?;
    state
        .store
        .project_plans(&repository)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map(Json)
        .ok_or(StatusCode::NOT_FOUND)
}

pub async fn set_plans(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(repository): Path<String>,
    Json(plans): Json<ProjectPlans>,
) -> Result<Json<ProjectPlans>, StatusCode> {
    admin(&auth)?;
    if !valid_paths(&plans.manual)
        || plans.scan.as_ref().is_some_and(|s| {
            !valid_paths(&s.paths)
                || !valid_paths(&s.missing)
                || s.missing
                    .iter()
                    .any(|p| !plans.manual.contains(p) || s.paths.contains(p))
                || plans
                    .manual
                    .iter()
                    .any(|p| !s.paths.contains(p) && !s.missing.contains(p))
        })
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    if !state
        .store
        .update_project_plans(&repository, &plans)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    {
        return Err(StatusCode::CONFLICT);
    }
    get_plans(State(state), Extension(auth), Path(repository)).await
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct PushSettings {
    mode: String,
    approval: String,
}

pub async fn get_push_settings(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(repository): Path<String>,
) -> Result<Json<PushSettings>, StatusCode> {
    admin(&auth)?;
    state.store.project_push_settings(&repository).await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map(|(mode, approval)| Json(PushSettings { mode, approval }))
        .ok_or(StatusCode::NOT_FOUND)
}

pub async fn set_push_settings(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(repository): Path<String>,
    Json(settings): Json<PushSettings>,
) -> Result<Json<PushSettings>, StatusCode> {
    admin(&auth)?;
    if !matches!(settings.mode.as_str(), "default" | "branch" | "off")
        || !matches!(settings.approval.as_str(), "automatic" | "verifier" | "manual")
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    if !state.store.set_project_push_settings(&repository, &settings.mode, &settings.approval)
        .await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)? {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(Json(settings))
}

pub async fn get_push_mode(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(repository): Path<String>,
) -> Result<Json<String>, StatusCode> {
    admin(&auth)?;
    state
        .store
        .project_push_mode(&repository)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map(Json)
        .ok_or(StatusCode::NOT_FOUND)
}

pub async fn set_push_mode(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(repository): Path<String>,
    Json(mode): Json<String>,
) -> Result<Json<String>, StatusCode> {
    admin(&auth)?;
    if !matches!(mode.as_str(), "default" | "branch" | "off") {
        return Err(StatusCode::BAD_REQUEST);
    }
    if !state
        .store
        .set_project_push_mode(&repository, &mode)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(Json(mode))
}

#[derive(Debug, Deserialize)]
pub struct ToolchainsRequest {
    pub languages: Vec<String>,
}

/// `GET /v1/projects/{repository}/toolchains` — languages installed on nodes
/// before agents run in this project.
pub async fn get_project_toolchains(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(repository): Path<String>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let languages = state
        .store
        .project_toolchains(&repository)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(
        serde_json::json!({"repository": repository, "languages": languages}),
    ))
}

pub async fn set_project_toolchains(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(repository): Path<String>,
    Json(req): Json<ToolchainsRequest>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    state
        .store
        .set_project_toolchains(&repository, &req.languages)
        .await
        .map_err(|e| {
            tracing::warn!("set_project_toolchains failed: {e}");
            StatusCode::BAD_REQUEST
        })?;
    Ok(Json(
        serde_json::json!({"repository": repository, "languages": req.languages}),
    ))
}

/// `GET /v1/projects/{repository}/models` — explicit model bindings plus the
/// effective id for each agent role (unset roles fall back to the front model).
pub async fn get_project_models(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(repository): Path<String>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let explicit = state
        .store
        .all_project_models(&repository)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mut effective = serde_json::Map::new();
    for role in ["front", "brain", "worker"] {
        if let Ok(Some(id)) = state.store.effective_model_id(&repository, role).await {
            effective.insert(role.into(), serde_json::json!(id));
        }
    }
    Ok(Json(
        serde_json::json!({"repository": repository, "models": explicit, "effective": effective}),
    ))
}

/// `PUT /v1/projects/{repository}/models/{role}` — bind a model to one agent
/// role; `model_id: null` clears the binding.
pub async fn set_project_model(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path((repository, role)): Path<(String, String)>,
    Json(req): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let id = req.get("model_id").and_then(|v| v.as_i64());
    state
        .store
        .set_project_model(&repository, &role, id)
        .await
        .map_err(|e| {
            tracing::warn!("set_project_model failed: {e}");
            StatusCode::BAD_REQUEST
        })?;
    Ok(Json(serde_json::json!({"repository": repository, "role": role, "model_id": id})))
}

/// `GET /v1/projects/{repository}/prompt` — project-specific agent rules.
/// An empty prompt means the CP default profile for the adapter.
pub async fn get_project_prompt(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(repository): Path<String>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let prompt = state
        .store
        .project_prompt(&repository)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(serde_json::json!({"repository": repository, "system_prompt": prompt})))
}

/// `PUT /v1/projects/{repository}/prompt` — set or clear (empty string) the
/// project's system prompt.
pub async fn set_project_prompt(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(repository): Path<String>,
    Json(req): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let prompt = req
        .get("system_prompt")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if prompt.len() > 32_000 {
        return Err(StatusCode::BAD_REQUEST);
    }
    if !state
        .store
        .repository_exists(&repository)
        .await
        .unwrap_or(false)
    {
        return Err(StatusCode::NOT_FOUND);
    }
    state
        .store
        .set_project_prompt(&repository, prompt)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(serde_json::json!({"repository": repository, "system_prompt": prompt})))
}

/// `GET /v1/projects/{repository}/env` — non-secret variables injected into
/// every task in this project. Values are plain text; use adapter-env for
/// credentials.
pub async fn get_project_env(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(repository): Path<String>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let env = state
        .store
        .project_environment(&repository)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(serde_json::json!({"repository": repository, "env": env})))
}

/// `PUT /v1/projects/{repository}/env` — replace the project's environment.
pub async fn set_project_env(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(repository): Path<String>,
    Json(env): Json<BTreeMap<String, String>>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    if !state
        .store
        .repository_exists(&repository)
        .await
        .unwrap_or(false)
    {
        return Err(StatusCode::NOT_FOUND);
    }
    // Never let a project env smuggle credentials past the node's guard.
    if env.keys().any(|k| {
        let upper = k.to_ascii_uppercase();
        ["KEY", "TOKEN", "SECRET", "AUTH", "PASSWORD", "CREDENTIAL"]
            .iter()
            .any(|p| upper.contains(p))
    }) {
        return Err(StatusCode::BAD_REQUEST);
    }
    state
        .store
        .set_project_environment(&repository, &env)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(serde_json::json!({"repository": repository, "env": env})))
}

pub async fn delete_project_env(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(repository): Path<String>,
) -> StatusCode {
    if let Err(code) = admin(&auth) {
        return code;
    }
    match state.store.clear_project_environment(&repository).await {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

#[derive(Debug, Deserialize)]
pub struct SelectionRequest {
    pub repository: String,
}

fn admin(auth: &AuthedUser) -> Result<(), StatusCode> {
    if auth.role != ROLE_ADMIN {
        Err(StatusCode::FORBIDDEN)
    } else {
        Ok(())
    }
}

fn safe_name(name: &str) -> bool {
    let n = name.trim();
    !n.is_empty()
        && n.len() <= 128
        && !n.starts_with('.')
        && !n.contains("..")
        && !n.contains('/')
        && !n.contains('\\')
        && n
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn project_root() -> PathBuf {
    std::env::var("AGENTGRID_PROJECT_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("projects"))
}

pub async fn get_selection(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let repository = state.store.project_selection().await.map_err(|e| {
        tracing::error!("project selection read failed: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok(Json(serde_json::json!({ "repository": repository })))
}

pub async fn set_selection(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Json(req): Json<SelectionRequest>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let repo = req.repository.trim();
    if !repo.is_empty() && !state.store.repository_exists(repo).await.unwrap_or(false) {
        return Err(StatusCode::BAD_REQUEST);
    }
    state
        .store
        .set_project_selection(repo)
        .await
        .map_err(|e| {
            tracing::error!("project selection write failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    Ok(Json(serde_json::json!({ "repository": repo })))
}

pub async fn get_chat_project(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(chat_id): Path<i64>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let repository = state
        .store
        .telegram_chat_project(chat_id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .unwrap_or_default();
    Ok(Json(serde_json::json!({ "repository": repository })))
}

pub async fn set_chat_project(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Path(chat_id): Path<i64>,
    Json(req): Json<SelectionRequest>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    let repo = req.repository.trim();
    if !repo.is_empty() && !state.store.repository_exists(repo).await.unwrap_or(false) {
        return Err(StatusCode::BAD_REQUEST);
    }
    state
        .store
        .set_telegram_chat_project(chat_id, repo)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(serde_json::json!({ "repository": repo })))
}

#[derive(Debug, Deserialize)]
pub struct NewProjectRequest {
    pub name: String,
    /// Optional remote/URL; omitted means a local project directory.
    pub git_url: Option<String>,
}

pub async fn new_project(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Json(req): Json<NewProjectRequest>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    admin(&auth)?;
    if !safe_name(&req.name) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let name = req.name.trim();
    if state.store.repository_exists(name).await.unwrap_or(false) {
        return Err(StatusCode::CONFLICT);
    }
    let root = project_root();
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).map_err(|e| {
        tracing::error!("create project dir {}: {e}", dir.display());
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    // Best effort: a git repo makes branch/artifact workflows work; a plain
    // directory is still usable by tasks as a plain-dir workspace.
    let git_ok = match Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(&dir)
        .status()
    {
        Ok(s) if s.success() => true,
        Ok(s) => {
            tracing::warn!("git init in {} returned {s}", dir.display());
            false
        }
        Err(e) => {
            tracing::warn!("git init unavailable: {e}");
            false
        }
    };
    if git_ok {
        // An empty repo has no branch yet; the node clones `main` by name.
        let _ = Command::new("git")
            .args([
                "-c", "user.name=agentgrid",
                "-c", "user.email=agentgrid@local",
                "commit", "-q", "--allow-empty", "-m", "initial project",
            ])
            .current_dir(&dir)
            .status();
    }
    let git_url = req
        .git_url
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| dir.to_string_lossy().to_string());
    let view = state
        .store
        .create_repository(&CreateRepositoryRequest {
            name: name.to_string(),
            git_url,
            default_branch: "main".into(),
            validation_command: None,
            requirements: None,
        })
        .await
        .map_err(|e| {
            tracing::error!("register project failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    state
        .store
        .set_project_selection(name)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(serde_json::to_value(view).unwrap_or_default()))
}
