//! Stage 20: specialized agent-role routes. Roles are the unit of agent
//! specialization (prompt, skills, MCP subset, tool guard, network policy)
//! and are attached to tasks created by the planner.

use std::sync::Arc;

use agentgrid_common::{AgentRole, AgentRoleCreate, AgentRolePatch};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    Json,
};

use crate::auth::AuthedUser;
use crate::AppState;

fn actor_of(auth: &Option<Extension<AuthedUser>>) -> &str {
    auth.as_ref()
        .map(|e| e.0.username.as_str())
        .unwrap_or("system")
}

/// `POST /v1/agent-roles` — register a specialized role.
pub async fn create_role(
    State(state): State<Arc<AppState>>,
    auth: Option<Extension<AuthedUser>>,
    Json(req): Json<AgentRoleCreate>,
) -> Result<(StatusCode, Json<AgentRole>), StatusCode> {
    let actor = actor_of(&auth).to_string();
    match state.store.create_role(&req).await {
        Ok(role) => {
            let _ = state
                .store
                .audit(
                    &actor,
                    None,
                    "agent_role.create",
                    Some(&format!("{}/{}", role.id, role.name)),
                    None,
                )
                .await;
            Ok((StatusCode::CREATED, Json(role)))
        }
        Err(e) => {
            tracing::warn!("create_role failed: {e}");
            Err(StatusCode::BAD_REQUEST)
        }
    }
}

/// `GET /v1/agent-roles` — the role catalogue (admin + operator read).
pub async fn list_roles(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<AgentRole>>, StatusCode> {
    state
        .store
        .list_roles()
        .await
        .map(Json)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

/// `GET /v1/agent-roles/{id}` — one role.
pub async fn get_role(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<AgentRole>, StatusCode> {
    match state.store.get_role(id).await {
        Ok(Some(role)) => Ok(Json(role)),
        Ok(None) => Err(StatusCode::NOT_FOUND),
        Err(e) => {
            tracing::warn!("get_role failed: {e}");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

/// `PATCH /v1/agent-roles/{id}` — update a role's config in place. Active
/// tasks keep their already-embedded config; new tasks see the new one.
pub async fn update_role(
    State(state): State<Arc<AppState>>,
    auth: Option<Extension<AuthedUser>>,
    Path(id): Path<i64>,
    Json(patch): Json<AgentRolePatch>,
) -> Result<Json<AgentRole>, StatusCode> {
    let actor = actor_of(&auth).to_string();
    match state.store.update_role(id, &patch).await {
        Ok(Some(role)) => {
            let _ = state
                .store
                .audit(
                    &actor,
                    None,
                    "agent_role.update",
                    Some(&format!("{}", role.id)),
                    None,
                )
                .await;
            Ok(Json(role))
        }
        Ok(None) => Err(StatusCode::NOT_FOUND),
        Err(e) => {
            tracing::warn!("update_role failed: {e}");
            Err(StatusCode::BAD_REQUEST)
        }
    }
}

/// `DELETE /v1/agent-roles/{id}` — retire a role. Seeded defaults are
/// restored on restart, so use `enabled=false` to keep one permanently off.
pub async fn delete_role(
    State(state): State<Arc<AppState>>,
    auth: Option<Extension<AuthedUser>>,
    Path(id): Path<i64>,
) -> StatusCode {
    let actor = actor_of(&auth).to_string();
    match state.store.delete_role(id).await {
        Ok(true) => {
            let _ = state
                .store
                .audit(&actor, None, "agent_role.delete", Some(&id.to_string()), None)
                .await;
            StatusCode::NO_CONTENT
        }
        Ok(false) => StatusCode::NOT_FOUND,
        Err(e) => {
            tracing::warn!("delete_role failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}
