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

use crate::{auth::AuthedUser, AppState};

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
