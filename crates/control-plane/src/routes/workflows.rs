//! Workflow routes: templates, runs, schedules, projection, tick.

use std::sync::Arc;

use agentgrid_common::{
    AssemblyRequest, CreateWorkflowRequest, CreateWorkflowRunRequest, ListResponse,
    WorkflowProjection, WorkflowRun, WorkflowRunWithSteps, WorkflowSchedule,
    WorkflowScheduleCreate, WorkflowTemplate,
};
use axum::{
    body::Bytes,
    extract::{Extension, Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};

use crate::auth::AuthedUser;
use crate::routes::WorkflowRunsQuery;
use crate::AppState;

pub async fn create_workflow(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<WorkflowTemplate>), StatusCode> {
    let is_yaml = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.contains("yaml") || v.contains("yml"))
        .unwrap_or(false);
    let req: CreateWorkflowRequest = if is_yaml {
        let text = String::from_utf8_lossy(&body);
        let t = WorkflowTemplate::from_yaml(&text).map_err(|e| {
            tracing::error!("workflow yaml parse failed: {e}");
            StatusCode::BAD_REQUEST
        })?;
        t.validate_dag().map_err(|e| {
            tracing::warn!("workflow DAG invalid: {e}");
            StatusCode::BAD_REQUEST
        })?;
        CreateWorkflowRequest {
            name: t.name,
            steps: t.steps,
            context: None,
            budget: t.budget,
        }
    } else {
        serde_json::from_slice(&body).map_err(|e| {
            tracing::error!("workflow json parse failed: {e}");
            StatusCode::BAD_REQUEST
        })?
    };
    // Validate the graph (ADR 0004) on the JSON path too: YAML is checked above,
    // JSON-built templates go through the same invariant so a malformed graph
    // never reaches the scheduler.
    WorkflowTemplate {
        id: String::new(),
        name: req.name.clone(),
        steps: req.steps.clone(),
        budget: req.budget.clone(),
        created_at: String::new(),
    }
    .validate_dag()
    .map_err(|e| {
        tracing::warn!("workflow DAG invalid: {e}");
        StatusCode::BAD_REQUEST
    })?;
    state
        .store
        .create_workflow_template(&req.name, &req.steps, &req.budget)
        .await
        .map(|t| (StatusCode::CREATED, Json(t)))
        .map_err(|e| {
            tracing::error!("create_workflow failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        })
}

pub async fn list_workflows(
    State(state): State<Arc<AppState>>,
    Query(q): Query<WorkflowRunsQuery>,
) -> Result<Json<ListResponse<WorkflowTemplate>>, StatusCode> {
    // Hardening P2 item 19: never return an empty list on a DB error — surface
    // storage outage as 503 so the client does not read it as "no workflows".
    let after = match (&q.after_created_at, &q.after_id) {
        (Some(c), Some(i)) if !c.is_empty() && !i.is_empty() => Some((c.clone(), i.clone())),
        _ => None,
    };
    match state.store.list_workflow_templates(after, q.limit).await {
        Ok(items) => {
            let next_cursor = if items.len() == q.limit.unwrap_or(100).min(1000) as usize {
                items.last().map(|t| format!("{},{}", t.created_at, t.id))
            } else {
                None
            };
            Ok(Json(ListResponse::new(items, next_cursor)))
        }
        Err(e) => {
            tracing::error!("list_workflows failed: {e}");
            Err(StatusCode::SERVICE_UNAVAILABLE)
        }
    }
}

pub async fn show_workflow(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<WorkflowTemplate>, StatusCode> {
    match state.store.get_workflow_template(&id).await {
        Ok(Some(t)) => Ok(Json(t)),
        Ok(None) => Err(StatusCode::NOT_FOUND),
        Err(e) => {
            tracing::error!("show_workflow failed: {e}");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

pub async fn create_workflow_run(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<CreateWorkflowRunRequest>,
) -> Result<(StatusCode, Json<WorkflowRun>), StatusCode> {
    state
        .store
        .create_workflow_run_full(&id, &req)
        .await
        .map(|r| (StatusCode::CREATED, Json(r)))
        .map_err(|e| {
            tracing::error!("create_workflow_run failed: {e}");
            StatusCode::BAD_REQUEST
        })
}

/// One-button assembly (`POST /v1/assembly`): goal + options in, ephemeral
/// architect template + marked run out. Empty goals and malformed GitHub
/// targets are 400 (like task create); oversized goals are 413. Admin-only
/// by middleware (an unattended run spends agent budget and can push to
/// GitHub — operators keep view + approve).
pub async fn create_assembly_run(
    State(state): State<Arc<AppState>>,
    auth: Option<Extension<AuthedUser>>,
    Json(req): Json<AssemblyRequest>,
) -> Result<(StatusCode, Json<WorkflowRun>), StatusCode> {
    if req.goal.len() > state.limits.prompt {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    // Operator-owned catalog defaults: an explicit front/brain model in the
    // request always wins. The catalog never silently substitutes a model.
    let mut req = req;
    assembly_defaults(&state, &mut req).await?;
    match state
        .store
        .create_assembly_run(&req, state.limits.prompt)
        .await
    {
        Ok(run) => {
            state.assignment_notify.notify_waiters();
            let _ = state
                .store
                .audit(
                    "user",
                    auth.as_ref().map(|e| e.0.username.as_str()),
                    "workflow.assembly_create",
                    Some(&run.id),
                    None,
                )
                .await;
            Ok((StatusCode::CREATED, Json(run)))
        }
        Err(e) => {
            tracing::error!("create_assembly_run failed: {e}");
            Err(StatusCode::BAD_REQUEST)
        }
    }
}

async fn assembly_defaults(state: &AppState, req: &mut AssemblyRequest) -> Result<(), StatusCode> {
    for (role, model) in [
        ("front", &mut req.front_model),
        ("brain", &mut req.brain_model),
    ] {
        if model.is_none() {
            *model = state
                .store
                .selected_model(role)
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
                .map(|e| e.model);
        }
    }
    Ok(())
}

#[derive(serde::Deserialize)]
pub struct StartSeries {
    chat_id: i64,
    message_id: i64,
    conversation_id: String,
    goals: Vec<String>,
    request: AssemblyRequest,
}

#[derive(serde::Deserialize)]
pub struct SeriesKey {
    chat_id: i64,
    message_id: i64,
}

pub async fn lookup_series(
    State(state): State<Arc<AppState>>,
    Query(key): Query<SeriesKey>,
) -> Result<Json<Option<serde_json::Value>>, StatusCode> {
    state
        .store
        .lookup_series(key.chat_id, key.message_id)
        .await
        .map(Json)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

pub async fn start_series(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthedUser>,
    Json(mut input): Json<StartSeries>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    assembly_defaults(&state, &mut input.request).await?;
    let id = state
        .store
        .start_assembly_series(
            input.chat_id,
            input.message_id,
            &input.conversation_id,
            &input.goals,
            input.request,
            state.limits.prompt,
        )
        .await
        .map_err(|e| {
            tracing::warn!("series registration failed: {e}");
            StatusCode::CONFLICT
        })?;
    let _ = state
        .store
        .audit(
            "user",
            Some(&auth.username),
            "workflow.series",
            Some(&id),
            None,
        )
        .await;
    state.assignment_notify.notify_waiters();
    state
        .store
        .lookup_series(input.chat_id, input.message_id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map(Json)
        .ok_or(StatusCode::NOT_FOUND)
}

/// One snapshot for all assembly notifications, including ordinary runs outside
/// ordered series. Keep runs without workers visible during planning and merge.
pub async fn assembly_workers(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    type WorkerRow = (String, Option<i64>, Option<String>, Option<String>, Option<String>);
    let rows: Vec<WorkerRow> = sqlx::query_as(
        "WITH busy AS (
            SELECT s.run_id, s.step_id, t.id AS task_id, a.started_at,
                   CASE WHEN s.prompt GLOB 'Task: *' THEN substr(s.prompt,1,80) END AS title
            FROM tasks t
            JOIN attempts a ON a.id=t.assigned_attempt_id AND a.status IN ('assigned','running','validating')
            JOIN role_runs r ON r.task_id=t.id
            JOIN workflow_steps s ON s.id=r.step_run_id
            WHERE t.status IN ('assigned','running','validating') AND s.role='worker' AND s.status='running'
        )
        SELECT w.id, series.chat_id, b.task_id, b.step_id, b.title
        FROM workflow_runs w
        LEFT JOIN busy b ON b.run_id=w.id
        LEFT JOIN assembly_series series ON series.run_id=w.id AND series.status='running'
        WHERE w.assembly=1 AND w.status IN ('running','pending')
        ORDER BY b.started_at, w.id, b.task_id",
    )
    .fetch_all(state.store.pool())
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Json(serde_json::Value::Array(
        rows.into_iter()
            .map(|(run, chat, task, step, title)| {
                let title = title.as_deref().and_then(|s| s.lines().next());
                serde_json::json!({"run":run,"chat":chat,"task":task,"step":step,"title":title})
            })
            .collect(),
    )))
}

pub async fn series_reports(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let reports = state
        .store
        .series_reports()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let active: Vec<(i64, String)> =
        sqlx::query_as("SELECT chat_id,run_id FROM assembly_series WHERE status='running'")
            .fetch_all(state.store.pool())
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(serde_json::json!({"reports":reports,"active":active})))
}

pub async fn ack_series_report(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, StatusCode> {
    state
        .store
        .ack_series_report(&id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Stage 13: create a scheduled trigger for a workflow template.
pub async fn create_workflow_schedule(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<WorkflowScheduleCreate>,
) -> Result<(StatusCode, Json<WorkflowSchedule>), StatusCode> {
    state
        .store
        .create_workflow_schedule(&id, &req)
        .await
        .map(|s| (StatusCode::CREATED, Json(s)))
        .map_err(|e| {
            tracing::warn!("create_workflow_schedule failed: {e}");
            StatusCode::BAD_REQUEST
        })
}

pub async fn list_workflow_schedules(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<WorkflowRunsQuery>,
) -> Result<Json<ListResponse<WorkflowSchedule>>, StatusCode> {
    // Hardening P2 item 19: never return an empty list on a DB error — surface
    // storage outage as 503 so the client does not read it as "no schedules".
    let after = match (&q.after_created_at, &q.after_id) {
        (Some(c), Some(i)) if !c.is_empty() && !i.is_empty() => Some((c.clone(), i.clone())),
        _ => None,
    };
    match state
        .store
        .list_workflow_schedules(Some(&id), after, q.limit)
        .await
    {
        Ok(items) => {
            let next_cursor = if items.len() == q.limit.unwrap_or(100).min(1000) as usize {
                items.last().map(|s| format!("{},{}", s.created_at, s.id))
            } else {
                None
            };
            Ok(Json(ListResponse::new(items, next_cursor)))
        }
        Err(e) => {
            tracing::error!("list_workflow_schedules failed: {e}");
            Err(StatusCode::SERVICE_UNAVAILABLE)
        }
    }
}

pub async fn delete_workflow_schedule(
    State(state): State<Arc<AppState>>,
    Path((_id, sid)): Path<(String, String)>,
) -> StatusCode {
    match state.store.delete_workflow_schedule(&sid).await {
        Ok(true) => StatusCode::NO_CONTENT,
        Ok(false) => StatusCode::NOT_FOUND,
        Err(e) => {
            tracing::error!("delete_workflow_schedule failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

pub async fn list_workflow_runs(
    State(state): State<Arc<AppState>>,
    Query(q): Query<WorkflowRunsQuery>,
) -> Result<Json<ListResponse<WorkflowRun>>, StatusCode> {
    // Hardening P2 item 19: never return an empty list on a DB error — surface
    // storage outage as 503 so the client does not read it as "no runs".
    let after = match (&q.after_created_at, &q.after_id) {
        (Some(c), Some(i)) if !c.is_empty() && !i.is_empty() => Some((c.clone(), i.clone())),
        _ => None,
    };
    match state.store.list_workflow_runs(after, q.limit).await {
        Ok(items) => {
            let next_cursor = if items.len() == q.limit.unwrap_or(100).min(1000) as usize {
                items.last().map(|r| format!("{},{}", r.created_at, r.id))
            } else {
                None
            };
            Ok(Json(ListResponse::new(items, next_cursor)))
        }
        Err(e) => {
            tracing::error!("list_workflow_runs failed: {e}");
            Err(StatusCode::SERVICE_UNAVAILABLE)
        }
    }
}

pub async fn show_workflow_run(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<WorkflowRunWithSteps>, StatusCode> {
    // Plan 536: single store call — run + steps read together, no handler
    // coordination of two reads.
    match state.store.get_workflow_run_with_steps(&id).await {
        Ok(Some((r, s))) => Ok(Json(WorkflowRunWithSteps { run: r, steps: s })),
        Ok(None) => Err(StatusCode::NOT_FOUND),
        _ => {
            tracing::error!("show_workflow_run failed");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

/// Stage 8 ACP plan projection: live roles/steps/nodes/verdicts for a run.
pub async fn workflow_run_projection(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<WorkflowProjection>, StatusCode> {
    match state.store.get_workflow_run_projection(&id).await {
        Ok(Some(p)) => Ok(Json(p)),
        Ok(None) => Err(StatusCode::NOT_FOUND),
        Err(e) => {
            tracing::error!("workflow_run_projection failed: {e}");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

pub async fn tick_workflow_run(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<WorkflowRunWithSteps>, StatusCode> {
    if state.store.resume_merge_conflict(&id).await.is_err() {
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    if state.store.tick_workflow_run(&id).await.is_err() {
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    // Wake the scheduler so freshly-created step tasks get assigned promptly.
    state.assignment_notify.notify_waiters();
    match state.store.get_workflow_run_with_steps(&id).await {
        Ok(Some((r, steps))) => Ok(Json(WorkflowRunWithSteps { run: r, steps })),
        Ok(None) => Err(StatusCode::NOT_FOUND),
        Err(_) => Err(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

pub async fn workflow_run_plan(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<WorkflowProjection>, StatusCode> {
    // Stage 13: exposes the pending plan on a `PlanReady` run (the projection
    // already carries `run.status`); the bare plan text is the architect's
    // emitted YAML/JSON — read-only so an operator can inspect before approving.
    match state.store.get_workflow_run_projection(&id).await {
        Ok(Some(p)) => Ok(Json(p)),
        // 404 if the run doesn't exist; the plan field lives on the projection.
        Ok(None) => Err(StatusCode::NOT_FOUND),
        Err(e) => {
            tracing::error!("workflow_run_plan failed: {e}");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

pub async fn approve_workflow_plan_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<WorkflowRunWithSteps>, StatusCode> {
    match state.store.approve_workflow_plan(&id).await {
        Ok(()) => {
            // Wake the scheduler so the freshly-expanded steps assign.
            state.assignment_notify.notify_waiters();
            // Plan 536: single store call for the fresh run + steps.
            match state.store.get_workflow_run_with_steps(&id).await {
                Ok(Some((r, steps))) => Ok(Json(WorkflowRunWithSteps { run: r, steps })),
                Ok(None) => Err(StatusCode::NOT_FOUND),
                Err(_) => Err(StatusCode::INTERNAL_SERVER_ERROR),
            }
        }
        Err(e) => {
            tracing::warn!("approve_workflow_plan failed for {id}: {e}");
            // Wrong-state / bad-plan => 409, missing run => 404, other => 500.
            let msg = e.to_string();
            if msg.contains("unknown workflow run") || msg.contains("no plan to approve") {
                Err(StatusCode::NOT_FOUND)
            } else if msg.contains("is not awaiting plan approval") || msg.contains("plan") {
                Err(StatusCode::CONFLICT)
            } else {
                Err(StatusCode::INTERNAL_SERVER_ERROR)
            }
        }
    }
}

pub async fn cancel_workflow_run_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> StatusCode {
    match state.store.cancel_workflow_run(&id).await {
        Ok(true) => StatusCode::OK,
        Ok(false) => StatusCode::NOT_FOUND,
        Err(e) => {
            tracing::error!("cancel_workflow_run failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

#[derive(serde::Deserialize)]
pub struct RecoveryRequest {
    task: String,
    action: String,
    chat: i64,
    #[serde(default)]
    guidance: String,
}

// Keep SQL, provider responses and untrusted model text out of the API.
fn recovery_conflict(error: anyhow::Error) -> (StatusCode, &'static str) {
    let code = match error.to_string().as_str() {
        "missing progress citation" | "progress evidence required" => "missing_citation",
        "repeated progress evidence" => "repeated_evidence",
        "cited blocker still present" => "unresolved_blocker",
        "unrelated progress evidence" => "unrelated_evidence",
        "invalid repair boundaries" | "repair boundary outside report" | "empty repair group" => {
            "invalid_boundary"
        }
        "delivery pending" => "delivery_pending",
        "unsafe or exhausted recovery" | "not safe to replay" => "policy",
        "workflow budget exhausted" => "budget",
        _ if error.is::<serde_json::Error>() => "invalid_plan",
        _ => "conflict",
    };
    (StatusCode::CONFLICT, code)
}

pub async fn recover_assembly(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthedUser>,
    Path(id): Path<String>,
    Json(req): Json<RecoveryRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, &'static str)> {
    if user.role != "admin" {
        return Err((StatusCode::FORBIDDEN, "forbidden"));
    }
    let result = state.store.operator_recovery(&id, &req.task, &req.action, &req.guidance, req.chat)
        .await.map_err(recovery_conflict)?;
    if req.action == "refresh" {
        let ids: Vec<i64> = serde_json::from_value(result["probe_ids"].clone())
            .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "probe_failed"))?;
        if !ids.is_empty() {
            crate::model_check::probe_free_fallbacks(&state, &ids).await
                .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "probe_failed"))?;
            return state.store.operator_recovery(&id, &req.task, "options", "", req.chat)
                .await.map(Json).map_err(recovery_conflict);
        }
    } else if !matches!(req.action.as_str(), "lookup" | "options") {
        let _ = state.store.audit("user", Some(&user.username), "workflow.recovery", Some(&id), Some(&format!("{} {}", req.action, req.task))).await;
        state.assignment_notify.notify_waiters();
    }
    Ok(Json(result))
}
