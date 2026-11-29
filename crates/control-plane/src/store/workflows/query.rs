//! Read-only workflow queries shared by the step and run layers.
//!
//! These used to live in `runs.rs` while `steps.rs` called them, which made
//! the two sibling modules know each other. A query is a property of the
//! stored workflow, not of the module that happens to define it, so the reads
//! sit below both consumers.

use super::from_snake;
use crate::Store;
use agentgrid_common::{TaskStatus, WorkflowRun, WorkflowRunStatus};
use anyhow::Result;
use sqlx::Row;

impl Store {
    pub async fn get_workflow_run(&self, id: &str) -> Result<Option<WorkflowRun>> {
        let row = sqlx::query(
        "SELECT id, template_id, status, context, repository, base_commit, auto_approve_plan, github_push, github_repo, github_issue, github_create, assembly, adapter, created_at, finished_at \
         FROM workflow_runs WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(&self.pool)
    .await?;
        Ok(row.map(|r| WorkflowRun {
            id: r.try_get("id").unwrap_or_default(),
            template_id: r.try_get("template_id").unwrap_or_default(),
            status: from_snake(&r.try_get::<String, _>("status").unwrap_or_default())
                .unwrap_or(WorkflowRunStatus::Pending),
            created_at: r.try_get("created_at").unwrap_or_default(),
            finished_at: r.try_get("finished_at").ok(),
            context: r.try_get("context").ok(),
            repository: r.try_get("repository").ok(),
            base_commit: r
                .try_get::<Option<String>, _>("base_commit")
                .ok()
                .flatten()
                .filter(|s| !s.is_empty()),
            auto_approve_plan: r
                .try_get::<bool, _>("auto_approve_plan")
                .unwrap_or_default(),
            github_push: r.try_get::<bool, _>("github_push").unwrap_or_default(),
            github_repo: r.try_get::<Option<String>, _>("github_repo").ok().flatten(),
            github_issue: r.try_get::<Option<i64>, _>("github_issue").ok().flatten(),
            github_create: r.try_get::<bool, _>("github_create").unwrap_or_default(),
            assembly: r.try_get::<bool, _>("assembly").unwrap_or_default(),
            adapter: r
                .try_get::<Option<String>, _>("adapter")
                .ok()
                .flatten()
                .filter(|s| !s.is_empty()),
        }))
    }

    /// Stage 13: read the pending plan awaiting approval for a run.
    pub async fn get_workflow_run_plan(&self, run_id: &str) -> Result<Option<String>> {
        let row = sqlx::query("SELECT plan FROM workflow_runs WHERE id = ?")
            .bind(run_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row
            .and_then(|r| r.try_get::<Option<String>, _>("plan").ok().flatten())
            .filter(|s| !s.is_empty()))
    }

    pub async fn get_task_status(&self, id: &str) -> Result<Option<TaskStatus>> {
        Ok(self.show_task(id).await?.map(|t| t.status))
    }
}
