#![allow(unused_imports)]

//! Workflow schedules, runs, step projections, and the background ticker
//! (Stage 6 / 8 / 14). Extracted from `store.rs`.

use super::{
    from_snake, iso_to_unix, now_iso, page_limit, parse_autonomy_level, role_str_status,
    schedule_from_row, unix_to_iso, workflow_budget_from_col, KEYSET_ORDER, KEYSET_PREDICATE,
};
use crate::store::events::latest_result_text;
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
    pub async fn get_workflow_run_steps(&self, run_id: &str) -> Result<Vec<WorkflowStepRun>> {
        let rows = sqlx::query(
        "SELECT id, run_id, step_id, prompt, depends_on, role, adapter, requested_node_id, base_commit, retryable, max_attempts, attempts, status, created_at, expandable, started_at, finished_at, triage_task_id, repair_round, monitor_task_id, last_monitored_at \
         FROM workflow_steps WHERE run_id = ? ORDER BY created_at ASC",
    )
    .bind(run_id)
    .fetch_all(&self.pool)
    .await?;
        Ok(rows
            .iter()
            .map(|r| WorkflowStepRun {
                id: r.try_get("id").unwrap_or_default(),
                run_id: r.try_get("run_id").unwrap_or_default(),
                step_id: r.try_get("step_id").unwrap_or_default(),
                prompt: r.try_get("prompt").unwrap_or_default(),
                depends_on: serde_json::from_str(
                    &r.try_get::<String, _>("depends_on").unwrap_or_default(),
                )
                .unwrap_or_default(),
                role: from_snake(&r.try_get::<String, _>("role").unwrap_or_default())
                    .unwrap_or(WorkflowRole::Worker),
                adapter: r.try_get("adapter").ok(),
                // Normalize both NULL and empty-string to `None` so an
                // unpinned step never becomes `Some("")` (which would break
                // the `try_assign` `requested_node_id IS NULL` filter).
                requested_node_id: r
                    .try_get::<Option<String>, _>("requested_node_id")
                    .ok()
                    .flatten()
                    .filter(|s| !s.is_empty()),
                base_commit: r
                    .try_get::<Option<String>, _>("base_commit")
                    .ok()
                    .flatten()
                    .filter(|s| !s.is_empty()),
                retryable: r
                    .try_get::<Option<i64>, _>("retryable")
                    .ok()
                    .flatten()
                    .map(|v| v != 0),
                max_attempts: r
                    .try_get::<Option<i64>, _>("max_attempts")
                    .ok()
                    .flatten()
                    .map(|v| v as u32),
                attempts: r.try_get::<i64, _>("attempts").unwrap_or(0) as u32,
                status: from_snake(&r.try_get::<String, _>("status").unwrap_or_default())
                    .unwrap_or(agentgrid_common::WorkflowStepStatus::Pending),
                expandable: r
                    .try_get::<Option<i64>, _>("expandable")
                    .ok()
                    .flatten()
                    .map(|v| v != 0),
                created_at: r.try_get("created_at").unwrap_or_default(),
                started_at: r
                    .try_get::<Option<String>, _>("started_at")
                    .ok()
                    .flatten()
                    .filter(|s| !s.is_empty()),
                finished_at: r
                    .try_get::<Option<String>, _>("finished_at")
                    .ok()
                    .flatten()
                    .filter(|s| !s.is_empty()),
                triage_task_id: r.try_get("triage_task_id").ok().flatten(),
                repair_round: r
                    .try_get::<i64, _>("repair_round")
                    .unwrap_or_default()
                    .max(0) as u32,
                monitor_task_id: r.try_get("monitor_task_id").ok().flatten(),
                last_monitored_at: r.try_get("last_monitored_at").ok().flatten(),
            })
            .collect())
    }

    /// Plan 536: single-store-call read of a run plus its steps so handlers
    /// don't coordinate two reads (run + steps) that can race each other.
    pub async fn get_workflow_run_with_steps(
        &self,
        run_id: &str,
    ) -> Result<Option<(WorkflowRun, Vec<WorkflowStepRun>)>> {
        let run = match self.get_workflow_run(run_id).await? {
            Some(r) => r,
            None => return Ok(None),
        };
        let steps = self.get_workflow_run_steps(run_id).await?;
        Ok(Some((run, steps)))
    }

    /// Stage 8 ACP plan projection: the live view of a run's roles, steps,
    /// placement, spawned tasks, assigned nodes and latest verdicts.
    ///
    /// Audit follow-up: the per-step lookups are batched — role_runs and the
    /// latest attempt per task come from two bulk queries (window-function
    /// `MAX(number)` for "latest"), so the endpoint is O(1) queries instead
    /// of ~4 × steps. The UI polls this view.
    pub async fn get_workflow_run_projection(
        &self,
        run_id: &str,
    ) -> Result<Option<agentgrid_common::WorkflowProjection>> {
        let run = match self.get_workflow_run(run_id).await? {
            Some(r) => r,
            None => return Ok(None),
        };
        let steps = self.get_workflow_run_steps(run_id).await?;
        // Bulk: step_run_id -> task_id for every step of the run. Rows with a
        // NULL task_id are pending claims (set_role_run_task links later) —
        // skipped so an unlinked row never shadows a linked one.
        let mut rr_sql = String::from(
        "SELECT step_run_id, task_id FROM role_runs WHERE task_id IS NOT NULL AND step_run_id IN (",
    );
        for i in 0..steps.len() {
            if i > 0 {
                rr_sql.push(',');
            }
            rr_sql.push('?');
        }
        rr_sql.push(')');
        let mut q = sqlx::query(sqlx::AssertSqlSafe(rr_sql.as_str()));
        for s in &steps {
            q = q.bind(&s.id);
        }
        let mut task_by_step: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        // Audit X-C3: a run with no steps must not build `step_run_id IN ()`
        // (SQLite syntax error) — the old per-step loop returned [] here.
        let rows = if steps.is_empty() {
            Vec::new()
        } else {
            q.fetch_all(&self.pool).await?
        };
        for r in rows {
            let sid: String = r.try_get("step_run_id")?;
            let tid: String = r.try_get("task_id")?;
            task_by_step.insert(sid, tid);
        }

        // Bulk: latest attempt per task (window function picks MAX(number)).
        let task_ids: Vec<&String> = task_by_step.values().collect();
        struct AttRow {
            id: String,
            has_patch: bool,
            node_id: Option<String>,
            error_code: Option<String>,
            commit_sha: Option<String>,
        }
        let mut atts: std::collections::HashMap<String, AttRow> = std::collections::HashMap::new();
        if !task_ids.is_empty() {
            let mut att_sql = String::from(
                "SELECT id, task_id, node_id, error_code, commit_sha, \
                EXISTS(SELECT 1 FROM artifacts ar WHERE ar.attempt_id=latest.id \
                AND ar.name='changes.patch' AND ar.size_bytes>0) AS has_patch FROM (\
                SELECT id, task_id, node_id, error_code, commit_sha, \
                       ROW_NUMBER() OVER (PARTITION BY task_id ORDER BY number DESC) AS rn \
                FROM attempts WHERE task_id IN (",
            );
            for i in 0..task_ids.len() {
                if i > 0 {
                    att_sql.push(',');
                }
                att_sql.push('?');
            }
            att_sql.push_str(")) AS latest WHERE rn = 1");
            let mut q = sqlx::query(sqlx::AssertSqlSafe(att_sql.as_str()));
            for tid in &task_ids {
                q = q.bind(tid);
            }
            for r in q.fetch_all(&self.pool).await? {
                let tid: String = r.try_get("task_id")?;
                atts.insert(
                    tid,
                    AttRow {
                        id: r.try_get("id")?,
                        has_patch: r.try_get("has_patch")?,
                        node_id: r.try_get::<Option<String>, _>("node_id").ok().flatten(),
                        error_code: r.try_get::<Option<String>, _>("error_code").ok().flatten(),
                        commit_sha: r.try_get::<Option<String>, _>("commit_sha").ok().flatten(),
                    },
                );
            }
        }

        let mut out = Vec::with_capacity(steps.len());
        for s in &steps {
            let task_id = task_by_step.get(&s.id).cloned();
            let (node_id, verdict, error_code, commit_sha, result, publication, has_patch) =
                match &task_id {
                    Some(tid) => {
                        let ts = self
                            .get_task_status(tid)
                            .await?
                            .unwrap_or(agentgrid_common::TaskStatus::Queued);
                        let att = atts.get(tid);
                        let node_id = att.and_then(|a| a.node_id.clone());
                        let error_code = att.and_then(|a| a.error_code.clone());
                        let commit_sha = att.and_then(|a| a.commit_sha.clone());
                        // Latest adapter `result` event of the newest attempt =
                        // the step's outcome text (plan 3.3). Capped inside the
                        // helper so a verbose agent cannot bloat the projection.
                        let (result, publication) = if let Some(att) = att {
                            let outcome = latest_result_text(&self.pool, &att.id).await?;
                            let published: Option<String> = sqlx::query_scalar(
                            "SELECT payload FROM decoded_task_events WHERE attempt_id=? AND type='status' \
                             AND json_extract(payload,'$.kind')='assembly_publish' ORDER BY sequence DESC LIMIT 1",
                        )
                        .bind(&att.id)
                        .fetch_optional(&self.pool)
                        .await?;
                            (
                                outcome,
                                published.and_then(|p| serde_json::from_str(&p).ok()),
                            )
                        } else {
                            (None, None)
                        };
                        let verdict = match ts {
                            agentgrid_common::TaskStatus::Succeeded => "succeeded",
                            agentgrid_common::TaskStatus::Failed => "failed",
                            agentgrid_common::TaskStatus::Validating
                            | agentgrid_common::TaskStatus::Running
                            | agentgrid_common::TaskStatus::Assigned => "running",
                            _ => "pending",
                        };
                        (
                            node_id,
                            verdict.to_string(),
                            error_code,
                            commit_sha,
                            result,
                            publication,
                            att.is_some_and(|a| a.has_patch),
                        )
                    }
                    None if s.role == WorkflowRole::Verifier && s.status == WorkflowStepStatus::Pending
                        && sqlx::query_scalar::<_, bool>(
                            "SELECT EXISTS(SELECT 1 FROM approvals WHERE scope='assembly_publish'
                             AND step_run_id=? AND status='pending')"
                        ).bind(&s.id).fetch_one(&self.pool).await? =>
                        (None, "awaiting_publication_approval".into(), None, None, None, None, false),
                    None => (None, "pending".to_string(), None, None, None, None, false),
                };
            let route_wait = if s.status == WorkflowStepStatus::Blocked
                && run.status == agentgrid_common::WorkflowRunStatus::Running {
                sqlx::query_as::<_, (i64, i64, u32)>(
                    "SELECT rounds,due,COALESCE((SELECT route_retry_limit FROM model_catalog_check_settings WHERE id=1),0)
                     FROM workflow_route_wait WHERE step=? AND task=? AND due IS NOT NULL"
                ).bind(&s.id).bind(&task_id).fetch_optional(&self.pool).await?
                    .map(|(rounds, due, limit)| agentgrid_common::workflow::RouteWait { rounds, due, limit })
            } else { None };
            out.push(agentgrid_common::StepProjection {
                route_wait,
                step_id: s.step_id.clone(),
                role: s.role,
                status: s.status,
                depends_on: s.depends_on.clone(),
                requested_node_id: s.requested_node_id.clone(),
                attempts: s.attempts,
                task_id,
                node_id,
                verdict,
                error_code,
                started_at: s.started_at.clone(),
                finished_at: s.finished_at.clone(),
                prompt: Some(s.prompt.clone()),
                commit_sha,
                publication,
                has_patch,
                result,
            });
        }
        let pending_plan = if run.status == agentgrid_common::WorkflowRunStatus::PlanReady {
            self.get_workflow_run_plan(run_id).await?
        } else {
            None
        };
        Ok(Some(agentgrid_common::WorkflowProjection {
            run,
            steps: out,
            budget: self.workflow_run_budget_snapshot(run_id).await?,
            pending_plan,
        }))
    }

    pub(crate) async fn set_step_status(
        &self,
        step_run_id: &str,
        status: WorkflowStepStatus,
    ) -> Result<()> {
        // Stage 11.6: record timing so the web UI can render a span waterfall
        // (timeline by time, not just dependency depth). `started_at` lands
        // when the step leaves pending for running; `finished_at` lands on a
        // terminal transition.
        let now = now_iso();
        match status {
            WorkflowStepStatus::Running => {
                self.write_one(
                sqlx::query(
                    "UPDATE workflow_steps SET status = ?, started_at = COALESCE(started_at, ?) WHERE id = ?",
                )
                .bind(role_str_status(status))
                .bind(&now)
                .bind(step_run_id),
            )
            .await?;
            }
            WorkflowStepStatus::Succeeded
            | WorkflowStepStatus::Failed
            | WorkflowStepStatus::Blocked
            | WorkflowStepStatus::Skipped
            | WorkflowStepStatus::Cancelled => {
                self.write_one(
                sqlx::query(
                    "UPDATE workflow_steps SET status = ?, finished_at = COALESCE(finished_at, ?) WHERE id = ?",
                )
                .bind(role_str_status(status))
                .bind(&now)
                .bind(step_run_id),
            )
            .await?;
            }
            WorkflowStepStatus::Pending => {
                self.write_one(
                    sqlx::query("UPDATE workflow_steps SET status = ? WHERE id = ?")
                        .bind(role_str_status(status))
                        .bind(step_run_id),
                )
                .await?;
            }
        }
        Ok(())
    }

    /// Stage 8: bump the attempt counter used by the lost-step retry policy.
    pub(crate) async fn set_step_attempts(&self, step_run_id: &str, attempts: u32) -> Result<()> {
        self.write_one(
            sqlx::query("UPDATE workflow_steps SET attempts = ? WHERE id = ?")
                .bind(attempts as i64)
                .bind(step_run_id),
        )
        .await?;
        Ok(())
    }

    /// Hybrid watchdog: park a step on a cheap front-model verdict task.
    pub(crate) async fn set_step_triage(&self, step_run_id: &str, task_id: &str) -> Result<()> {
        self.write_one(
            sqlx::query("UPDATE workflow_steps SET triage_task_id = ? WHERE id = ?")
                .bind(task_id)
                .bind(step_run_id),
        )
        .await?;
        Ok(())
    }

    /// Proactive monitor: atomically claim a step for one health check so
    /// concurrent ticker rounds cannot spawn duplicate front-model tasks.
    pub(crate) async fn claim_step_monitor(
        &self,
        step_run_id: &str,
        task_id: &str,
        now: &str,
    ) -> Result<bool> {
        Ok(self
            .write_one(
                sqlx::query(
                    "UPDATE workflow_steps SET monitor_task_id = ?, last_monitored_at = ? \
                     WHERE id = ? AND status = 'running' AND monitor_task_id IS NULL \
                     AND triage_task_id IS NULL AND EXISTS (SELECT 1 FROM role_runs rr \
                     JOIN tasks t ON t.id = rr.task_id WHERE rr.step_run_id = workflow_steps.id \
                     AND t.status = 'running')",
                )
                .bind(task_id)
                .bind(now)
                .bind(step_run_id),
            )
            .await?
            .rows_affected()
            > 0)
    }

    /// Claim a live worker and request cancellation in the same transaction.
    /// Retry through ordinary pending activation to preserve model, role,
    /// dependencies and handoff, even after a scheduler restart.
    pub(crate) async fn apply_monitor_decision(
        &self,
        step: &agentgrid_common::WorkflowStepRun,
        monitor: &str,
        corrected: Option<&str>,
    ) -> Result<()> {
        let mut tx = self.write_txn().await?;
        let retry = corrected.filter(|_| step.max_attempts.is_none_or(|m| step.attempts + 1 < m));
        let status = if retry.is_some() {
            "pending"
        } else {
            "blocked"
        };
        let row: Option<String> = sqlx::query_scalar(
            "SELECT rr.task_id FROM role_runs rr JOIN workflow_steps s ON s.id=rr.step_run_id \
             JOIN tasks t ON t.id=rr.task_id WHERE s.id=? AND s.monitor_task_id=? \
             AND s.status='running' AND t.status='running'",
        )
        .bind(&step.id)
        .bind(monitor)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(task) = row else { return Ok(()) };
        // A monitor can take minutes to answer. Discard its snapshot if the
        // worker resumed in the meantime, even if it is idle again by now.
        // Check under the same write lock as the cancellation request.
        let resumed: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM workflow_steps s JOIN attempts a ON a.task_id=? \
             JOIN decoded_task_events e ON e.attempt_id=a.id WHERE s.id=? AND a.status='running' \
             AND e.type IN ('tool','stdout','result') \
             AND julianday(e.created_at) >= julianday(s.last_monitored_at))",
        )
        .bind(&task)
        .bind(&step.id)
        .fetch_one(&mut *tx)
        .await?;
        if resumed {
            sqlx::query("UPDATE workflow_steps SET monitor_task_id=NULL WHERE id=? AND monitor_task_id=?")
                .bind(&step.id)
                .bind(monitor)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            tracing::info!(step = %step.step_id, %monitor, "discarded stale monitor verdict after worker activity");
            return Ok(());
        }
        sqlx::query("UPDATE attempts SET cancel_requested=1 WHERE task_id=? AND status='running'")
            .bind(task)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE workflow_steps SET status=?, monitor_task_id=NULL, \
             attempts=attempts+?, prompt=COALESCE(?,prompt), last_monitored_at=NULL, \
             started_at=CASE WHEN ? THEN NULL ELSE started_at END, finished_at=? WHERE id=?",
        )
        .bind(status)
        .bind(retry.is_some())
        .bind(retry)
        .bind(retry.is_some())
        .bind(retry.is_none().then(now_iso))
        .bind(&step.id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE role_runs SET status=?, task_id=CASE WHEN ? THEN NULL ELSE task_id END WHERE step_run_id=?")
            .bind(status).bind(retry.is_some()).bind(&step.id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn clear_step_monitor(
        &self,
        step_run_id: &str,
        monitor_id: &str,
    ) -> Result<()> {
        self.write_one(
            sqlx::query("UPDATE workflow_steps SET monitor_task_id = NULL WHERE id = ? AND monitor_task_id = ?")
                .bind(step_run_id)
                .bind(monitor_id),
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn clear_step_triage(&self, step_run_id: &str) -> Result<()> {
        self.write_one(
            sqlx::query("UPDATE workflow_steps SET triage_task_id = NULL WHERE id = ?")
                .bind(step_run_id),
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn set_role_run_status_by_step(
        &self,
        step_run_id: &str,
        status: WorkflowStepStatus,
    ) -> Result<()> {
        self.write_one(
            sqlx::query("UPDATE role_runs SET status = ? WHERE step_run_id = ?")
                .bind(role_str_status(status))
                .bind(step_run_id),
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn step_task_id(&self, step_run_id: &str) -> Result<Option<String>> {
        let row = sqlx::query("SELECT task_id FROM role_runs WHERE step_run_id = ?")
            .bind(step_run_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.and_then(|r| r.try_get::<Option<String>, _>("task_id").ok().flatten()))
    }

    /// Plan 1.5 (#16): the role of the workflow step a task belongs to, so a
    /// test driver can tell a worker attempt from a verifier attempt without
    /// the node knowing. Returns `None` for plain (non-workflow) tasks.
    pub async fn step_role_for_attempt(&self, attempt_task_id: &str) -> Result<Option<String>> {
        let row = sqlx::query(
            "SELECT ws.role FROM role_runs rr \
         JOIN workflow_steps ws ON ws.id = rr.step_run_id \
         WHERE rr.task_id = ? LIMIT 1",
        )
        .bind(attempt_task_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.and_then(|r| r.try_get::<Option<String>, _>("role").ok().flatten()))
    }

    /// Stage 13: the most recent attempt's emitted plan (if any) for a task.
    /// Used to copy an architect's plan onto the run row when the step
    /// succeeds.
    pub(crate) async fn attempt_plan_for_task(&self, task_id: &str) -> Result<Option<String>> {
        let row =
            sqlx::query("SELECT plan FROM attempts WHERE task_id = ? ORDER BY number DESC LIMIT 1")
                .bind(task_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row
            .and_then(|r| r.try_get::<Option<String>, _>("plan").ok().flatten())
            .filter(|s| !s.is_empty()))
    }

    /// Stage 13: the commit SHA the winning attempt produced (a handoff
    /// reference), if it ran in a git worktree. Compact info-only reference —
    /// never carries a transcript (ADR: handoffs reference commits, not logs).
    pub(crate) async fn attempt_commit_for_task(&self, task_id: &str) -> Result<Option<String>> {
        let row = sqlx::query(
            "SELECT commit_sha FROM attempts WHERE task_id = ? ORDER BY number DESC LIMIT 1",
        )
        .bind(task_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row
            .and_then(|r| r.try_get::<Option<String>, _>("commit_sha").ok().flatten())
            .filter(|s| !s.is_empty()))
    }

    /// Stage 8 / line 239: for an Integrator workflow step's task, resolve the
    /// winning commit SHAs of its upstream dependency steps, so the node can
    /// land them into the integrator's worktree as an integration branch.
    /// Returns `[]` for plain (non-workflow) tasks and for steps without any
    /// succeeded dependency. Best-effort: a missing commit SHA is skipped
    /// (the integrator still runs, but with one fewer merged worker).
    /// Stage 8 / line 239: for an Integrator (or Verifier) workflow step's
    /// task, resolve the winning `(commit_sha, task_id)` pairs of its
    /// upstream dependency steps, so the node can land them into the worktree
    /// before the agent runs. The `task_id` lets the node fetch each worker's
    /// `changes.patch` artifact from the CP as a fallback when the commit SHA
    /// is not reachable via the shared Git remote (Stage 8 / line 257:
    /// distributed workflow without a shared remote). Returns `[]` for plain
    /// (non-workflow) tasks and for steps without any succeeded dependency.
    /// Best-effort: a missing commit SHA is skipped (the integrator still
    /// runs, but with one fewer merged worker).
    pub(crate) async fn upstream_refs_for_task(
        &self,
        task_id: &str,
    ) -> Result<Vec<(String, String)>> {
        // 1. task_id -> role_runs.step_run_id (the integrator step run).
        let this_step_run: Option<String> =
            sqlx::query_scalar("SELECT step_run_id FROM role_runs WHERE task_id = ? LIMIT 1")
                .bind(task_id)
                .fetch_optional(&self.pool)
                .await?;
        let Some(step_run_id) = this_step_run else {
            return Ok(Vec::new()); // plain (non-workflow) task
        };

        // 2. step_run_id -> workflow_steps row (depends_on JSON + role).
        let step_row = sqlx::query("SELECT depends_on, role, resume_attempt_id FROM workflow_steps WHERE id = ?")
            .bind(&step_run_id)
            .fetch_optional(&self.pool)
            .await?;
        let Some(step_row) = step_row else {
            return Ok(Vec::new());
        };
        // Workers with dependencies, integrators, collectors and verifiers
        // all need the upstream changes in their worktree. Architects only
        // consume the front model's text handoff.
        let role: String = step_row.try_get("role").unwrap_or_default();
        if !matches!(role.as_str(), "worker" | "integrator" | "verifier" | "collector") {
            // An architect with dependencies consumes the front model's
            // *prompt* handoff, not its worktree. Cherry-picking that upstream
            // commit would try to merge a no-op base commit and fail.
            return Ok(Vec::new());
        }
        // A timeout snapshot already contains the merged prerequisites. Reapplying
        // their patches on a different node can conflict with the unfinished edits.
        if let Some(attempt) = step_row.try_get::<Option<String>, _>("resume_attempt_id")? {
            let snapshot = sqlx::query_as::<_, (String, String)>(
                "SELECT commit_sha, task_id FROM attempts WHERE id=? AND status='failed'",
            )
            .bind(attempt)
            .fetch_one(&self.pool)
            .await?;
            return Ok(vec![snapshot]);
        }
        let deps_json: String = step_row
            .try_get::<String, _>("depends_on")
            .unwrap_or_default();
        let deps: Vec<String> = serde_json::from_str(&deps_json).unwrap_or_default();
        if deps.is_empty() {
            return Ok(Vec::new());
        }

        // 3. For each dependency step_id -> find its run's task -> winning commit.
        // `workflow_steps.step_id` is the template id (shared within the run),
        // so resolve it via the same run as the integrator.
        let run_id: String = sqlx::query_scalar("SELECT run_id FROM workflow_steps WHERE id = ?")
            .bind(&step_run_id)
            .fetch_one(&self.pool)
            .await?;
        let mut out = Vec::new();
        for dep_step_id in deps {
            // step run id for this dependency within the same run.
            let dep_step_run: Option<String> = sqlx::query_scalar(
                "SELECT id FROM workflow_steps WHERE run_id = ? AND step_id = ? LIMIT 1",
            )
            .bind(&run_id)
            .bind(&dep_step_id)
            .fetch_optional(&self.pool)
            .await?;
            let Some(dep_step_run) = dep_step_run else {
                continue;
            };
            // A merge review is an ordering gate only. Consume the integrator's
            // exact commit, never a second checkout produced by the reviewer.
            if dep_step_run.starts_with("wfv-") {
                continue;
            }
            // task bound to that step run.
            let dep_task: Option<String> =
                sqlx::query_scalar("SELECT task_id FROM role_runs WHERE step_run_id = ? LIMIT 1")
                    .bind(&dep_step_run)
                    .fetch_optional(&self.pool)
                    .await?;
            let Some(dep_task) = dep_task else { continue };
            if let Some(sha) = self.attempt_commit_for_task(&dep_task).await? {
                out.push((sha, dep_task));
            }
        }
        Ok(out)
    }

    pub async fn can_read_resume_patch(&self, node: &str, producer: &str) -> Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM attempts src
             JOIN workflow_steps s ON s.resume_attempt_id=src.id
             JOIN role_runs r ON r.step_run_id=s.id
             JOIN attempts dst ON dst.task_id=r.task_id
             WHERE src.task_id=? AND src.status='failed' AND s.status='running'
             AND NOT EXISTS(SELECT 1 FROM attempts newer
                 WHERE newer.task_id=src.task_id AND newer.number>src.number)
             AND dst.node_id=? AND dst.status IN ('assigned','running','validating')
             AND NOT EXISTS(SELECT 1 FROM attempts newer
                 WHERE newer.task_id=dst.task_id AND newer.number>dst.number))",
        )
        .bind(producer)
        .bind(node)
        .fetch_one(&self.pool)
        .await?)
    }

    /// Authorize a node to read an upstream producer task's artifact
    /// (hardening P0): the caller node must hold an in-flight attempt for a
    /// consumer task whose workflow step depends on the producer task's step.
    /// Non-workflow tasks have no upstream consumers, so arbitrary nodes may
    /// not read their artifacts through `/v1/node/tasks/.../artifacts/...`.
    pub async fn can_node_read_upstream_artifact(
        &self,
        node_id: &str,
        producer_task_id: &str,
    ) -> Result<bool> {
        // Producer task's step run (None for plain tasks -> not readable here).
        let producer_step_run: Option<String> =
            sqlx::query_scalar("SELECT step_run_id FROM role_runs WHERE task_id = ? LIMIT 1")
                .bind(producer_task_id)
                .fetch_optional(&self.pool)
                .await?;
        let Some(producer_step_run) = producer_step_run else {
            return Ok(false);
        };
        let producer_step_id: String =
            sqlx::query_scalar("SELECT step_id FROM workflow_steps WHERE id = ?")
                .bind(&producer_step_run)
                .fetch_one(&self.pool)
                .await?;
        let run_id: String = sqlx::query_scalar("SELECT run_id FROM workflow_steps WHERE id = ?")
            .bind(&producer_step_run)
            .fetch_one(&self.pool)
            .await?;
        // Any consumer step in the same run whose depends_on contains the
        // producer step_id, whose task is assigned to an attempt owned by node.
        let consumer_steps =
            sqlx::query("SELECT id, depends_on FROM workflow_steps WHERE run_id = ? AND id != ?")
                .bind(&run_id)
                .bind(&producer_step_run)
                .fetch_all(&self.pool)
                .await?;
        for row in consumer_steps {
            let deps_json: String = row.try_get::<String, _>("depends_on").unwrap_or_default();
            let deps: Vec<String> = serde_json::from_str(&deps_json).unwrap_or_default();
            if !deps.iter().any(|d| d == &producer_step_id) {
                continue;
            }
            let consumer_step_run: String = row.try_get("id")?;
            let consumer_task: Option<String> =
                sqlx::query_scalar("SELECT task_id FROM role_runs WHERE step_run_id = ? LIMIT 1")
                    .bind(&consumer_step_run)
                    .fetch_optional(&self.pool)
                    .await?;
            let Some(consumer_task) = consumer_task else {
                continue;
            };
            // Latest attempt only, and a failed/lost/cancelled attempt must
            // not keep granting upstream artifact reads to its node.
            let owner: Option<(String, String)> = sqlx::query(
                "SELECT node_id, status FROM attempts WHERE task_id = ? \
             ORDER BY number DESC LIMIT 1",
            )
            .bind(&consumer_task)
            .fetch_optional(&self.pool)
            .await?
            .map(|r| {
                (
                    r.try_get::<String, _>("node_id").unwrap_or_default(),
                    r.try_get::<String, _>("status").unwrap_or_default(),
                )
            });
            if let Some((node, status)) = owner {
                let eligible = matches!(
                    status.as_str(),
                    "assigned" | "running" | "validating" | "succeeded"
                );
                if eligible && node == node_id {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Stage 13: the typed messages a specific consuming step should see at
    /// activation — the senders that produced an output and target this step
    /// or broadcast (`"*"`). Ordered by the per-run sequence the emitter
    /// stamped.
    pub(crate) async fn messages_for_step(
        &self,
        run_id: &str,
        step_id: &str,
    ) -> Result<Vec<agentgrid_common::AgentMessage>> {
        let rows = sqlx::query(
            "SELECT from_step_id, to_step_id, kind, payload \
         FROM workflow_messages WHERE run_id = ? AND (to_step_id = ? OR to_step_id = '*') \
         ORDER BY sequence ASC",
        )
        .bind(run_id)
        .bind(step_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .filter_map(|r| {
                let kind: agentgrid_common::AgentMessageKind =
                    r.try_get::<String, _>("kind").ok()?.parse().ok()?;
                Some(agentgrid_common::AgentMessage {
                    from_step_id: r.try_get("from_step_id").unwrap_or_default(),
                    to_step_id: r.try_get("to_step_id").unwrap_or_default(),
                    kind,
                    payload: r.try_get("payload").unwrap_or_default(),
                })
            })
            .collect())
    }
}
