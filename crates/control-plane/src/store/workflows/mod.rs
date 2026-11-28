#![allow(unused_imports)]

//! Workflow schedules, runs, step projections, and the background ticker
//! (Stage 6 / 8 / 14). Extracted from `store.rs`.

use super::{
    from_snake, iso_to_unix, now_iso, page_limit, parse_autonomy_level, role_str_status,
    schedule_from_row, unix_to_iso, workflow_budget_from_col, KEYSET_ORDER, KEYSET_PREDICATE,
};
use crate::Store;
use agentgrid_common::{
    CreateTaskRequest, TaskStatus, WorkflowBudget, WorkflowRole, WorkflowRun, WorkflowRunStatus,
    WorkflowSchedule, WorkflowScheduleCreate, WorkflowStep, WorkflowStepRun, WorkflowStepStatus,
    WorkflowTemplate,
};
use anyhow::Result;
use sqlx::Row;
use uuid::Uuid;

mod messages;
mod misc;
mod runs;
mod schedules;
mod steps;
mod templates;

/// Newest `result` event text of an attempt, truncated to 2000 chars
/// (plan 3.3 step outcome). Adapter result payloads are JSON with a `text`
/// field; fall back to the raw payload if that shape changes.
pub(crate) async fn latest_result_text(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    attempt_id: &str,
) -> Result<Option<String>> {
    let row = sqlx::query(
        "SELECT payload FROM task_events WHERE attempt_id = ? AND type = 'result' \
         ORDER BY sequence DESC LIMIT 1",
    )
    .bind(attempt_id)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let payload: String = row.try_get("payload").unwrap_or_default();
    let text = serde_json::from_str::<serde_json::Value>(&payload)
        .ok()
        .and_then(|v| v.get("text").and_then(|t| t.as_str()).map(str::to_string))
        .unwrap_or(payload);
    let trimmed: String = text.chars().take(2000).collect();
    Ok(Some(trimmed))
}
