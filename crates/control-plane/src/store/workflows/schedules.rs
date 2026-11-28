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
    /// `template_id` every `interval_seconds` under `autonomy`. Fails if the
    /// template doesn't exist.
    pub async fn create_workflow_schedule(
        &self,
        template_id: &str,
        body: &WorkflowScheduleCreate,
    ) -> Result<WorkflowSchedule> {
        let exists: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM workflow_templates WHERE id = ?")
                .bind(template_id)
                .fetch_one(&self.pool)
                .await?;
        if exists == 0 {
            anyhow::bail!("unknown workflow template {template_id}");
        }
        if body.interval_seconds < 1 {
            anyhow::bail!("interval_seconds must be >= 1");
        }
        if parse_autonomy_level(&body.autonomy).is_none() {
            anyhow::bail!("unknown autonomy level: {}", body.autonomy);
        }
        // Stage 13 L4 ratify: a fully-autonomous (l4) schedule may only be
        // created when the template carries a budget — fail-closed so an
        // unbounded loop can never be set on a timer. Non-l4 passes (the
        // lower-autonomy runs still route through the command policy).
        if let Some(tpl) = self.get_workflow_template(template_id).await? {
            if let Err(reason) = agentgrid_common::ratify_l4_schedule(&tpl, &body.autonomy) {
                anyhow::bail!(reason);
            }
        }
        let id = format!("wfsch-{}", Uuid::new_v4());
        let now = now_iso();
        self.write_one(
            sqlx::query(
                "INSERT INTO workflow_schedules \
             (id, template_id, interval_seconds, autonomy, last_run_at, enabled, created_at) \
             VALUES (?, ?, ?, ?, '', ?, ?)",
            )
            .bind(&id)
            .bind(template_id)
            .bind(body.interval_seconds)
            .bind(&body.autonomy)
            .bind(if body.enabled { 1i64 } else { 0 })
            .bind(&now),
        )
        .await?;
        Ok(WorkflowSchedule {
            id,
            template_id: template_id.into(),
            interval_seconds: body.interval_seconds,
            autonomy: body.autonomy.clone(),
            last_run_at: String::new(),
            enabled: body.enabled,
            created_at: now,
        })
    }

    /// List schedules (optionally for one template).
    pub async fn list_workflow_schedules(
        &self,
        template_id: Option<&str>,
        after: Option<(String, String)>,
        limit: Option<u64>,
    ) -> Result<Vec<WorkflowSchedule>> {
        let limit = page_limit(limit);
        let mut sql = String::from(
            "SELECT id, template_id, interval_seconds, autonomy, last_run_at, enabled, created_at \
             FROM workflow_schedules WHERE 1=1",
        );
        if template_id.is_some() {
            sql.push_str(" AND template_id = ?");
        }
        if after.is_some() {
            sql.push_str(KEYSET_PREDICATE);
        }
        sql.push_str(KEYSET_ORDER);
        // audited: clauses are compile-time constants; values are bound
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()));
        if let Some(tid) = template_id {
            q = q.bind(tid);
        }
        if let Some((created_at, id)) = &after {
            q = q.bind(created_at).bind(created_at).bind(id);
        }
        let rows = q.bind(limit).fetch_all(&self.pool).await?;
        Ok(rows.iter().map(schedule_from_row).collect())
    }

    /// Delete a schedule. Returns whether a schedule was deleted.
    pub async fn delete_workflow_schedule(&self, id: &str) -> Result<bool> {
        let affected = self
            .write_one(sqlx::query("DELETE FROM workflow_schedules WHERE id = ?").bind(id))
            .await?
            .rows_affected();
        Ok(affected == 1)
    }

    /// Stage 13: for each enabled schedule whose interval has elapsed since
    /// `last_run_at`, create a new `WorkflowRun` and stamp `last_run_at`.
    /// Returns the created run ids (mostly for tests).
    ///
    /// Race-safe (audit follow-up): the tick is invoked from the maintenance
    /// loop AND from startup reconcile, so two overlapping ticks could both
    /// pass the interval check and double-fire a run. The slot is claimed
    /// first with a CAS on `last_run_at`; the run is only created by the tick
    /// that actually moved the row.
    pub async fn tick_workflow_schedules(&self, now_unix: i64) -> Result<Vec<String>> {
        let schedules = self.list_workflow_schedules(None, None, None).await?;
        let now_iso = unix_to_iso(now_unix);
        let mut created = Vec::new();
        for s in schedules {
            if !s.enabled {
                continue;
            }
            // last_run_at stored as ISO; parse to a unix epoch. Empty = "due now".
            let last = if s.last_run_at.is_empty() {
                0
            } else {
                iso_to_unix(&s.last_run_at).unwrap_or(0)
            };
            if now_unix - last < s.interval_seconds {
                continue;
            }
            // Claim the fire slot atomically: only the tick that moves
            // last_run_at FROM its observed value creates the run. A racing
            // tick's CAS matches 0 rows and skips.
            let claimed = self
            .write_one(
                sqlx::query(
                    "UPDATE workflow_schedules SET last_run_at = ? WHERE id = ? AND last_run_at = ?",
                )
                .bind(&now_iso)
                .bind(&s.id)
                .bind(&s.last_run_at),
            )
            .await?
            .rows_affected();
            if claimed != 1 {
                continue;
            }
            // Create a fresh run; context/repo/commit come from the template
            // defaults only if stored (Stage 13: per-schedule overrides are a
            // follow-up; the MVP runs the template as-is).
            match self
                .create_workflow_run(&s.template_id, None, None, None)
                .await
            {
                Ok(r) => created.push(r.id),
                Err(e) => {
                    tracing::warn!(schedule = %s.id, "tick skipped bad template: {e}");
                    continue;
                }
            }
        }
        Ok(created)
    }
}
