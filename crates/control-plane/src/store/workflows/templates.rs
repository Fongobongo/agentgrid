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
    /// Create a workflow template. Validates the DAG up front so a broken
    /// template can never be persisted.
    pub async fn create_workflow_template(
        &self,
        name: &str,
        steps: &[WorkflowStep],
        budget: &Option<WorkflowBudget>,
    ) -> Result<WorkflowTemplate> {
        let mut tx = self.write_txn().await?;
        let template = Self::insert_template(&mut tx, name, steps, budget).await?;
        tx.commit().await?;
        Ok(template)
    }

    pub(super) async fn insert_template(
        tx: &mut sqlx::SqliteConnection,
        name: &str,
        steps: &[WorkflowStep],
        budget: &Option<WorkflowBudget>,
    ) -> Result<WorkflowTemplate> {
        crate::workflow::validate_workflow_dag(steps)
            .map_err(|e| anyhow::anyhow!("invalid workflow DAG: {e:?}"))?;
        let id = format!("wft-{}", Uuid::new_v4());
        let created_at = now_iso();
        let steps_json = serde_json::to_string(steps)?;
        let budget_json = match budget {
            Some(b) => Some(serde_json::to_string(b)?),
            None => None,
        };
        sqlx::query(
            "INSERT INTO workflow_templates (id, name, steps_json, budget_json, created_at) \
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(name)
        .bind(&steps_json)
        .bind(&budget_json)
        .bind(&created_at)
        .execute(tx)
        .await?;
        Ok(WorkflowTemplate {
            id,
            name: name.to_string(),
            steps: steps.to_vec(),
            budget: budget.clone(),
            created_at,
        })
    }

    pub async fn get_workflow_template(&self, id: &str) -> Result<Option<WorkflowTemplate>> {
        let row = sqlx::query(
        "SELECT id, name, steps_json, budget_json, created_at FROM workflow_templates WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(&self.pool)
    .await?;
        Ok(row.map(|r| WorkflowTemplate {
            id: r.try_get("id").unwrap_or_default(),
            name: r.try_get("name").unwrap_or_default(),
            steps: serde_json::from_str(&r.try_get::<String, _>("steps_json").unwrap_or_default())
                .unwrap_or_default(),
            budget: workflow_budget_from_col("budget_json", &r),
            created_at: r.try_get("created_at").unwrap_or_default(),
        }))
    }

    pub async fn list_workflow_templates(
        &self,
        after: Option<(String, String)>,
        limit: Option<u64>,
    ) -> Result<Vec<WorkflowTemplate>> {
        let limit = page_limit(limit);
        let mut sql = String::from(
        "SELECT id, name, steps_json, budget_json, created_at FROM workflow_templates WHERE 1=1",
    );
        if after.is_some() {
            sql.push_str(KEYSET_PREDICATE);
        }
        sql.push_str(KEYSET_ORDER);
        // audited: clauses are compile-time constants; values are bound
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()));
        if let Some((created_at, id)) = &after {
            q = q.bind(created_at).bind(created_at).bind(id);
        }
        let rows = q.bind(limit).fetch_all(&self.pool).await?;
        Ok(rows
            .iter()
            .map(|r| WorkflowTemplate {
                id: r.try_get("id").unwrap_or_default(),
                name: r.try_get("name").unwrap_or_default(),
                steps: serde_json::from_str(
                    &r.try_get::<String, _>("steps_json").unwrap_or_default(),
                )
                .unwrap_or_default(),
                budget: workflow_budget_from_col("budget_json", r),
                created_at: r.try_get("created_at").unwrap_or_default(),
            })
            .collect())
    }
}
