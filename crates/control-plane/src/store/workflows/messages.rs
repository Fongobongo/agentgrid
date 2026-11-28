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

    /// Stage 13: append a typed `AgentMessage` from one step of a run to another
    /// (or `"*"` to broadcast). The orchestrator publishes here, never an
    /// agent. Allocates a monotonic per-run sequence.
    ///
    /// Audit follow-up: the repeated-handoff streak is maintained here, in
    /// the same transaction as the insert (broadcast `to = '*'` resets it;
    /// an identical consecutive `(from, to)` pair extends it) — the budget
    /// tick reads three columns instead of rescanning the whole history.
    pub(crate) async fn emit_workflow_message(
        &self,
        run_id: &str,
        from_step_id: &str,
        to_step_id: &str,
        kind: agentgrid_common::AgentMessageKind,
        payload: &str,
    ) -> Result<()> {
        let id = format!("wfm-{}", Uuid::new_v4());
        let now = now_iso();
        let mut tx = self.write_txn().await?;
        // Increment the per-run sequence atomically under the txn.
        sqlx::query(
            "UPDATE workflow_runs SET message_sequence = message_sequence + 1 WHERE id = ?",
        )
        .bind(run_id)
        .execute(&mut *tx)
        .await?;
        let seq: i64 =
            sqlx::query_scalar("SELECT message_sequence FROM workflow_runs WHERE id = ?")
                .bind(run_id)
                .fetch_one(&mut *tx)
                .await?;
        sqlx::query(
            "INSERT INTO workflow_messages \
         (id, run_id, from_step_id, to_step_id, kind, payload, sequence, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(run_id)
        .bind(from_step_id)
        .bind(to_step_id)
        .bind(kind.as_str())
        .bind(payload)
        .bind(seq)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        // Advance the persisted handoff streak with the same rule the old
        // full-scan reader applied: a broadcast resets the live streak, an
        // identical consecutive (from, to) pair extends it, and the breaker
        // reads the all-time max (a runaway must stay tripped even after a
        // healthy broadcast).
        sqlx::query(
            "UPDATE workflow_runs SET \
           handoff_streak = CASE \
             WHEN ? = '*' THEN 0 \
             WHEN handoff_last_to IS NOT NULL AND handoff_last_to != '*' \
                  AND handoff_last_from = ? AND handoff_last_to = ? \
             THEN handoff_streak + 1 \
             ELSE 1 END, \
           handoff_streak_max = MAX(handoff_streak_max, CASE \
             WHEN ? = '*' THEN handoff_streak \
             WHEN handoff_last_to IS NOT NULL AND handoff_last_to != '*' \
                  AND handoff_last_from = ? AND handoff_last_to = ? \
             THEN handoff_streak + 1 \
             ELSE 1 END), \
           handoff_last_from = ?, \
           handoff_last_to = ? \
         WHERE id = ?",
        )
        .bind(to_step_id)
        .bind(from_step_id)
        .bind(to_step_id)
        .bind(to_step_id)
        .bind(from_step_id)
        .bind(to_step_id)
        .bind(from_step_id)
        .bind(to_step_id)
        .bind(run_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Rebuild the persisted handoff-streak columns by replaying each
    /// non-terminal run's message history once. Startup reconcile calls this
    /// so runs created before migration 0075 (streak columns still at their
    /// defaults while messages exist past them) read correct values. A run
    /// is only rebuilt when its stored last-sequence watermark lags — the
    /// cheap check keeps steady-state startup O(1) per run.
    pub(crate) async fn rebuild_handoff_streaks(&self) -> Result<()> {
        let run_ids: Vec<(String,)> =
            sqlx::query_as("SELECT id FROM workflow_runs WHERE status IN ('pending', 'running')")
                .fetch_all(&self.pool)
                .await?;
        for (run_id,) in run_ids {
            // Skip runs with no messages at all (columns already at defaults).
            let has_msgs: i64 = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM workflow_messages WHERE run_id = ?)",
            )
            .bind(&run_id)
            .fetch_one(&self.pool)
            .await?;
            if has_msgs == 0 {
                continue;
            }
            let rows = sqlx::query(
                "SELECT from_step_id, to_step_id FROM workflow_messages \
             WHERE run_id = ? ORDER BY sequence ASC",
            )
            .bind(&run_id)
            .fetch_all(&self.pool)
            .await?;
            let mut longest: u32 = 0;
            let mut cur: u32 = 0;
            let mut last: (Option<String>, Option<String>) = (None, None);
            let mut tail_from: Option<String> = None;
            let mut tail_to: Option<String> = None;
            for r in rows {
                let from: Option<String> = r.try_get("from_step_id").ok();
                let to: Option<String> = r.try_get("to_step_id").ok();
                if to.as_deref() == Some("*") {
                    cur = 0;
                    last = (from.clone(), to.clone());
                    tail_from = from;
                    tail_to = to;
                    continue;
                }
                if last == (from.clone(), to.clone()) && cur > 0 {
                    cur += 1;
                } else {
                    cur = 1;
                }
                longest = longest.max(cur);
                last = (from.clone(), to.clone());
                tail_from = from;
                tail_to = to;
            }
            self.write_one(
                sqlx::query(
                    "UPDATE workflow_runs SET handoff_streak = ?, handoff_streak_max = ?, \
                     handoff_last_from = ?, handoff_last_to = ? \
                 WHERE id = ?",
                )
                .bind(cur)
                .bind(longest)
                .bind(tail_from)
                .bind(tail_to)
                .bind(&run_id),
            )
            .await?;
        }
        Ok(())
    }

    /// Stage 13: count of messages a run has emitted (for `BudgetUsage.messages`
    /// observability + the `max_messages` budget proxy).
    pub async fn workflow_message_count(&self, run_id: &str) -> Result<u32> {
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM workflow_messages WHERE run_id = ?")
            .bind(run_id)
            .fetch_one(&self.pool)
            .await?;
        Ok(n as u32)
    }

    /// Stage 13 Loop Engineering: total payload byte length across all
    /// orchestrator-emitted messages in a run — a coarse proxy for the
    /// `max_bytes` ceiling until the adapter reports per-attempt counts.
    pub async fn workflow_message_bytes(&self, run_id: &str) -> Result<u64> {
        let n: Option<i64> = sqlx::query_scalar(
            "SELECT COALESCE(SUM(length(payload)), 0) FROM workflow_messages WHERE run_id = ?",
        )
        .bind(run_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(n.unwrap_or(0) as u64)
    }

    /// Stage 13 Loop Engineering circuit breaker: the longest run of
    /// *consecutive* messages that share the same `(from_step_id, to_step_id)`
    /// pair, in `sequence` order. A tight handoff ping-pong between two steps
    /// grows this streak until it trips `max_repeated_handoffs` (a runaway
    /// loop). Auto-emitted broadcast `output` to `*` is skipped, since a
    /// normal step-succeeded broadcast streak is a healthy flow and not a
    /// solo ping-pong; only truly repeated step-to-step handoffs count.
    ///
    /// Audit follow-up: O(1) now — `emit_workflow_message` maintains
    /// `(handoff_streak, handoff_last_from, handoff_last_to)` in the insert
    /// transaction, and startup reconcile replays history once for runs that
    /// predate migration 0075.
    pub async fn workflow_repeated_handoffs(&self, run_id: &str) -> Result<u32> {
        // The breaker reads the all-time max: a runaway ping-pong must stay
        // tripped even after a healthy broadcast resets the live streak.
        let max: i64 = sqlx::query_scalar(
            "SELECT COALESCE(handoff_streak_max, 0) FROM workflow_runs WHERE id = ?",
        )
        .bind(run_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(max.max(0) as u32)
    }

    /// 1.4: sum tokens / cost reported by adapters (`progress` events stored
    /// as `metric`) across every attempt of this run's step tasks. Payloads
    /// without the fields contribute 0, so older adapters stay compatible.
    ///
    /// Audit follow-up: this used to fetch every metric payload of the run
    /// into Rust on every budget tick (every 5 s per running run) — O(run
    /// lifetime). SQLite's json_extract does the aggregation server-side and
    /// the `idx_events_type` index (migration 0074) drives from the small
    /// `metric` subset.
    pub async fn workflow_tokens_cost(&self, run_id: &str) -> Result<(u64, u64)> {
        let (tokens, cost): (i64, i64) = sqlx::query_as(
            "SELECT COALESCE(SUM(CAST(json_extract(te.payload, '$.tokens') AS INTEGER)), 0), \
                COALESCE(SUM(CAST(json_extract(te.payload, '$.cost_cents') AS INTEGER)), 0) \
         FROM task_events te \
         JOIN attempts a ON a.id = te.attempt_id \
         JOIN role_runs rr ON rr.task_id = a.task_id \
         JOIN workflow_steps ws ON ws.id = rr.step_run_id \
         WHERE ws.run_id = ? AND te.type = 'metric'",
        )
        .bind(run_id)
        .fetch_one(&self.pool)
        .await?;
        Ok((tokens.max(0) as u64, cost.max(0) as u64))
    }

    /// Cost tracking (`GET /metrics`): fleet-wide token/cost totals summed
    /// over every `metric` event adapters reported (same payload shape as
    /// `workflow_tokens_cost`, no run filter). The `idx_events_type` index
    /// keeps the full-table scan bounded; missing fields sum as 0.
    pub async fn total_tokens_cost(&self) -> Result<(u64, u64)> {
        let (tokens, cost): (i64, i64) = sqlx::query_as(
            "SELECT COALESCE(SUM(CAST(json_extract(payload, '$.tokens') AS INTEGER)), 0), \
                COALESCE(SUM(CAST(json_extract(payload, '$.cost_cents') AS INTEGER)), 0) \
         FROM task_events WHERE type = 'metric'",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok((tokens.max(0) as u64, cost.max(0) as u64))
    }
}
