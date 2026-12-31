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

impl Store {
    /// Stage 13: build the `BudgetSnapshot` for a run, if its template declares
    /// a `WorkflowBudget`. Mirrors the enforcement path in `tick_workflow_run`:
    /// usage is computed from observable state (wall + task-started rounds),
    /// and `budget.check()` produces the first breach (if any).
    ///
    /// This reads across runs, steps and messages. As the parent of all three,
    /// this module is the only place that can orchestrate them without making
    /// any one of them depend on another.
    pub(crate) async fn workflow_run_budget_snapshot(
        &self,
        run_id: &str,
    ) -> Result<Option<agentgrid_common::BudgetSnapshot>> {
        let run = match self.get_workflow_run(run_id).await? {
            Some(r) => r,
            None => return Ok(None),
        };
        let tpl = match self.get_workflow_template(&run.template_id).await? {
            Some(t) => t,
            None => return Ok(None),
        };
        let bud = match tpl.budget {
            Some(b) => b,
            None => return Ok(None),
        };
        let steps = self.get_workflow_run_steps(run_id).await?;
        let task_count = steps
            .iter()
            .filter(|s| s.status != WorkflowStepStatus::Pending)
            .count() as u32;
        let created_unix = iso_to_unix(&run.created_at).unwrap_or(0);
        let now = chrono::Utc::now().timestamp();
        let mut usage = agentgrid_common::compute_budget_usage(created_unix, task_count, now);
        usage.messages = self.workflow_message_count(run_id).await.unwrap_or(0);
        // Stage 13: observe bytes + circuit breaker so the snapshot ceiling
        // syncs with the tick enforcement path; 1.4 adds tokens/cost.
        usage.bytes = self.workflow_message_bytes(run_id).await.unwrap_or(0);
        usage.repeated_handoffs = self.workflow_repeated_handoffs(run_id).await.unwrap_or(0);
        (usage.tokens, usage.cost_cents) =
            self.workflow_tokens_cost(run_id).await.unwrap_or((0, 0));
        let breach = bud.check(&usage);
        Ok(Some(agentgrid_common::BudgetSnapshot {
            limits: bud,
            usage,
            breach,
        }))
    }
}

mod messages;
mod misc;
mod query;
mod assembly_plan;
mod conflict_recovery;
mod operator_recovery;
mod route_wait;
mod runs;
mod schedules;
mod series;
mod steps;
mod templates;
mod publication;
mod review_progress;
mod review_repair;
mod output_repair;
