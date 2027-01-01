#![allow(unused_imports)]

//! Workflow schedules, runs, step projections, and the background ticker
//! (Stage 6 / 8 / 14). Extracted from `store.rs`.

use super::conflict_recovery::recovery;
use super::{
    from_snake, iso_to_unix, now_iso, page_limit, parse_autonomy_level, role_str_status,
    schedule_from_row, unix_to_iso, workflow_budget_from_col, KEYSET_ORDER, KEYSET_PREDICATE,
};
use crate::store::events;
use crate::Store;
use agentgrid_common::{
    CreateTaskRequest, TaskStatus, WorkflowBudget, WorkflowRole, WorkflowRun, WorkflowRunStatus,
    WorkflowSchedule, WorkflowScheduleCreate, WorkflowStep, WorkflowStepRun, WorkflowStepStatus,
    WorkflowTemplate,
};
use anyhow::Result;
use sqlx::Row;
use std::collections::BTreeMap;
use uuid::Uuid;

// Use the task retry path so each attempt keeps the role, model, node
// and timeout. Explicit step policies retain their own workflow budget.
fn worker_retries(run: &WorkflowRun, step: &WorkflowStepRun) -> u32 {
    if run.assembly && step.role == WorkflowRole::Worker
        && step.retryable.is_none() && step.max_attempts.is_none()
    {
        run.watchdog_after
    } else {
        0
    }
}

// Use the original plan position as a stable tie breaker. Workers may
// finish in any order, but the collector always integrates prerequisites
// first. This also detects DAGs with only one legal execution order.
fn integration_order(steps: &[WorkflowStep]) -> (Vec<String>, bool) {
    let mut remaining = vec![0; steps.len()];
    let mut children = BTreeMap::<&str, Vec<usize>>::new();
    let mut ready = std::collections::BTreeSet::new();
    for (i, step) in steps.iter().enumerate() {
        remaining[i] = step.depends_on.len();
        if remaining[i] == 0 {
            ready.insert(i);
        }
        for dep in &step.depends_on {
            children.entry(dep).or_default().push(i);
        }
    }
    let mut serial = true;
    let mut order = Vec::with_capacity(steps.len());
    while let Some(i) = ready.pop_first() {
        serial &= ready.is_empty();
        let id = &steps[i].id;
        order.push(id.clone());
        for &child in children.get(id.as_str()).into_iter().flatten() {
            remaining[child] -= 1;
            if remaining[child] == 0 {
                ready.insert(child);
            }
        }
    }
    (order, serial)
}

fn serial_plan(steps: &[WorkflowStep]) -> bool {
    steps.len() >= 3 && steps.iter().all(|s| s.role == WorkflowRole::Worker)
        && integration_order(steps).1
}

/// Select the model config of the actor that owns a step. The expanding
/// architect and every verifier are the smart "brain"; the intake architect
/// is the cheap "front". Workers inherit the node's normal configuration.
fn role_model(
    run: &WorkflowRun,
    role: WorkflowRole,
    expandable: Option<bool>,
) -> (
    Option<agentgrid_common::OpencodeOverride>,
    BTreeMap<String, String>,
) {
    let (adapter, model) = match role {
        WorkflowRole::Architect if expandable.unwrap_or(false) => {
            match run.brain_model.as_deref().filter(|m| !m.is_empty()) {
                Some(model) => (run.brain_adapter.as_deref(), Some(model)),
                None => (run.front_adapter.as_deref(), run.front_model.as_deref()),
            }
        }
        WorkflowRole::Architect => (run.front_adapter.as_deref(), run.front_model.as_deref()),
        WorkflowRole::Worker => (run.adapter.as_deref(), run.worker_model.as_deref()),
        WorkflowRole::Verifier => (run.brain_adapter.as_deref(), run.brain_model.as_deref()),
        _ => return (None, BTreeMap::new()),
    };
    let Some(model) = model.filter(|m| !m.is_empty()) else {
        return (None, BTreeMap::new());
    };
    let adapter = adapter
        .or(run.adapter.as_deref())
        .unwrap_or("mock")
        .to_string();
    if adapter.starts_with("opencode") {
        (
            Some(agentgrid_common::OpencodeOverride {
                model: Some(model.to_string()),
                small_model: None,
                config: None,
            }),
            BTreeMap::new(),
        )
    } else {
        let mut env = BTreeMap::new();
        env.insert(
            agentgrid_common::model_env_key(&adapter).to_string(),
            model.to_string(),
        );
        (None, env)
    }
}

impl Store {
    pub(super) async fn assembly_step_limit(tx: &mut sqlx::SqliteConnection) -> Result<Option<u32>> {
        Ok(sqlx::query_scalar::<_, u32>(
            "SELECT assembly_step_limit FROM model_catalog_check_settings WHERE id=1",
        ).fetch_optional(tx).await?.filter(|limit| *limit != 0))
    }

    pub(super) async fn task_result_text(&self, task_id: &str) -> Result<Option<String>> {
        match self.latest_attempt_id(task_id).await? {
            Some(attempt) => events::latest_result_text(&self.pool, &attempt).await,
            None => Ok(None),
        }
    }

    /// Instantiate a template into a run. Creates one step instance per
    /// template step and one role-run per step (for its declared role).
    pub async fn create_workflow_run(
        &self,
        template_id: &str,
        context: Option<&str>,
        repository: Option<&str>,
        base_commit: Option<&str>,
    ) -> Result<WorkflowRun> {
        self.create_workflow_run_full(
            template_id,
            &agentgrid_common::CreateWorkflowRunRequest {
                context: context.map(|s| s.to_string()),
                repository: repository.map(|s| s.to_string()),
                base_commit: base_commit.map(|s| s.to_string()),
                ..Default::default()
            },
        )
        .await
    }

    /// Full version: project-assembly run options (auto-approve, GitHub
    /// target) ride along. The routes handler passes the request body
    /// straight through.
    pub async fn create_workflow_run_full(
        &self,
        template_id: &str,
        req: &agentgrid_common::CreateWorkflowRunRequest,
    ) -> Result<WorkflowRun> {
        agentgrid_common::validate_github_refs(
            req.github_push,
            req.github_repo.as_deref(),
            req.github_issue,
            req.github_create,
        )
        .map_err(|e| anyhow::anyhow!("invalid run github target: {e}"))?;
        let tpl = self
            .get_workflow_template(template_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("unknown workflow template {template_id}"))?;
        let mut tx = self.write_txn().await?;
        let run = Self::insert_run(&mut tx, &tpl, req).await?;
        tx.commit().await?;
        Ok(run)
    }

    async fn insert_run(
        tx: &mut sqlx::SqliteConnection,
        tpl: &WorkflowTemplate,
        req: &agentgrid_common::CreateWorkflowRunRequest,
    ) -> Result<WorkflowRun> {
        let template_id = &tpl.id;
        let run_id = format!("wfr-{}", Uuid::new_v4());
        let created_at = now_iso();
        sqlx::query(
        "INSERT INTO workflow_runs (id, template_id, status, context, repository, base_commit, auto_approve_plan, github_push, github_repo, github_issue, github_create, created_at, finished_at) \
         VALUES (?, ?, 'pending', ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL)",
    )
    .bind(&run_id)
    .bind(template_id)
    .bind(req.context.as_deref())
    .bind(req.repository.as_deref())
    .bind(req.base_commit.as_deref())
    .bind(req.auto_approve_plan)
    .bind(req.github_push)
    .bind(req.github_repo.as_deref())
    .bind(req.github_issue)
    .bind(req.github_create)
    .bind(&created_at)
    .execute(&mut *tx)
    .await?;
        for step in &tpl.steps {
            let step_run_id = format!("wfs-{}", Uuid::new_v4());
            let depends_json = serde_json::to_string(&step.depends_on)?;
            sqlx::query(
            "INSERT INTO workflow_steps \
             (id, run_id, step_id, prompt, depends_on, role, adapter, requested_node_id, base_commit, retryable, max_attempts, attempts, status, created_at, expandable) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'pending', ?, ?)",
        )
        .bind(&step_run_id)
        .bind(&run_id)
        .bind(&step.id)
        .bind(&step.prompt)
        .bind(&depends_json)
        .bind(role_str_status(step.role))
        .bind(&step.adapter)
        .bind(step.requested_node_id.as_deref())
        .bind(step.base_commit.as_deref())
        .bind(step.retryable.map(|b| if b { 1i64 } else { 0 }))
        .bind(step.max_attempts.map(|m| m as i64))
        .bind(0i64)
        .bind(&created_at)
        .bind(step.expandable.map(|b| if b { 1i64 } else { 0 }))
        .execute(&mut *tx)
        .await?;
            let role_run_id = format!("wrr-{}", Uuid::new_v4());
            sqlx::query(
                "INSERT INTO role_runs (id, step_run_id, role, task_id, status, created_at) \
             VALUES (?, ?, ?, NULL, 'pending', ?)",
            )
            .bind(&role_run_id)
            .bind(&step_run_id)
            .bind(role_str_status(step.role))
            .bind(&created_at)
            .execute(&mut *tx)
            .await?;
        }
        Ok(WorkflowRun {
            id: run_id,
            template_id: template_id.to_string(),
            status: WorkflowRunStatus::Pending,
            created_at,
            finished_at: None,
            context: req.context.clone(),
            repository: req.repository.clone(),
            base_commit: req.base_commit.clone(),
            auto_approve_plan: req.auto_approve_plan,
            github_push: req.github_push,
            github_repo: req.github_repo.clone(),
            github_issue: req.github_issue,
            github_create: req.github_create,
            assembly: false,
            adapter: None,
            front_adapter: None,
            front_model: None,
            brain_adapter: None,
            brain_model: None,
            worker_model: None,
            watchdog_after: 0,
            post_merge_review: false,
            brain_node_id: None,
            brain_acp_session_id: None,
            monitor_interval_secs: 0,
        })
    }

    /// One-button assembly (`POST /v1/assembly`): build an ephemeral template
    /// (one expandable architect step carrying the composed goal prompt),
    /// start a run marked `assembly`, and return it. The usual machinery
    /// carries it from there: ticks activate the architect, its plan pauses
    /// `PlanReady` (or auto-expands), approval appends the collector, workers
    /// fan out, the collector merges, write-back publishes.
    pub async fn create_assembly_run(
        &self,
        req: &agentgrid_common::AssemblyRequest,
        prompt_limit: usize,
    ) -> Result<WorkflowRun> {
        let mut tx = self.write_txn().await?;
        let run = self.insert_assembly(&mut tx, req, prompt_limit).await?;
        tx.commit().await?;
        Ok(run)
    }

    pub(super) async fn insert_assembly(
        &self,
        tx: &mut sqlx::SqliteConnection,
        req: &agentgrid_common::AssemblyRequest,
        prompt_limit: usize,
    ) -> Result<WorkflowRun> {
        if req.auto_push && (req.github_push || req.github_create) {
            anyhow::bail!("auto_push conflicts with explicit GitHub write-back");
        }
        let policy: Option<(String, String)> = if req.auto_push {
            sqlx::query_as("SELECT push_mode, push_approval FROM repositories WHERE name=?")
                .bind(req.repository.as_deref()).fetch_optional(&mut *tx).await?
        } else {
            None
        };
        let (mode, approval) = policy.unwrap_or_else(|| ("off".into(), "automatic".into()));
        let review = req.post_merge_review || (mode != "off" && approval != "automatic");
        if req.goal.trim().is_empty() {
            anyhow::bail!("goal must not be empty");
        }
        if req.goal.len() > prompt_limit {
            anyhow::bail!("goal exceeds prompt limit");
        }
        agentgrid_common::validate_github_refs(
            req.github_push,
            req.github_repo.as_deref(),
            req.github_issue,
            req.github_create,
        )
        .map_err(|e| anyhow::anyhow!("invalid assembly github target: {e}"))?;
        for (name, model) in [
            ("front_model", req.front_model.as_deref()),
            ("brain_model", req.brain_model.as_deref()),
            ("worker_model", req.worker_model.as_deref()),
            ("front_adapter", req.front_adapter.as_deref()),
            ("brain_adapter", req.brain_adapter.as_deref()),
        ] {
            if model
                .map(|s| s.is_empty() || s.len() > 512)
                .unwrap_or(false)
            {
                anyhow::bail!("{name} must be 1..512 characters when set");
            }
        }
        if req.watchdog_after > 100 {
            anyhow::bail!("watchdog_after must be <= 100");
        }
        if req.monitor_interval_secs > 86400 {
            anyhow::bail!("monitor_interval_secs must be <= 86400");
        }
        let adapter = req.adapter.clone().unwrap_or_else(|| "mock".to_string());
        let front_adapter = req
            .front_adapter
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| adapter.clone());
        let brain_adapter = req
            .brain_adapter
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| adapter.clone());
        let front = agentgrid_common::WorkflowStep {
            id: "front".into(),
            prompt: agentgrid_common::assembly_front_prompt(&req.goal),
            depends_on: vec![],
            role: agentgrid_common::WorkflowRole::Architect,
            adapter: Some(front_adapter.clone()),
            requested_node_id: None,
            base_commit: req.base_commit.clone(),
            retryable: None,
            max_attempts: None,
            expandable: Some(false),
        };
        let arch = agentgrid_common::WorkflowStep {
            id: "arch".into(),
            prompt: format!("{}\nEvery step must include depends_on. Encode each prerequisite in the array, including ordering written in the prompt. Use role: verifier for read-only checks and gate completion checklists on those checks. Avoid repository-wide formatting or edits outside the assigned files.",
                agentgrid_common::assembly_architect_prompt(&req.goal, &brain_adapter)),
            depends_on: vec!["front".into()],
            role: agentgrid_common::WorkflowRole::Architect,
            adapter: Some(brain_adapter.clone()),
            requested_node_id: None,
            base_commit: req.base_commit.clone(),
            retryable: None,
            max_attempts: None,
            expandable: Some(true),
        };
        let budget = if req.auto_approve_plan && req.budget.is_none() {
            let mut budget = agentgrid_common::default_assembly_budget();
            budget.max_rounds = Self::assembly_step_limit(tx).await?;
            if req.monitor_interval_secs > 0 && self.limits.assembly_worker_timeout_secs.is_none() {
                budget.max_wall_seconds = None;
            }
            Some(budget)
        } else {
            req.budget.clone()
        };
        let tpl = Self::insert_template(
            tx,
            &format!("assembly-{}", &Uuid::new_v4().to_string()[..8]),
            &[front, arch],
            &budget,
        )
        .await?;
        let run = Self::insert_run(
            tx,
            &tpl,
            &agentgrid_common::CreateWorkflowRunRequest {
                context: req.context.clone().or_else(|| Some(req.goal.clone())),
                repository: req.repository.clone(),
                base_commit: req.base_commit.clone(),
                auto_approve_plan: req.auto_approve_plan,
                github_push: req.github_push,
                github_repo: req.github_repo.clone(),
                github_issue: req.github_issue,
                github_create: req.github_create,
            },
        )
        .await?;
        sqlx::query(
                "UPDATE workflow_runs SET assembly = 1, adapter = ?, \
                 front_adapter = ?, front_model = ?, brain_adapter = ?, brain_model = ?, \
                 worker_model = ?, watchdog_after = ?, post_merge_review = ?, monitor_interval_secs = ?, \
                 push_mode = ?, manual_push_approval = ? WHERE id = ?",
            )
            .bind(&adapter)
            .bind(&front_adapter)
            .bind(req.front_model.as_deref())
            .bind(&brain_adapter)
            .bind(req.brain_model.as_deref())
            .bind(req.worker_model.as_deref())
            .bind(req.watchdog_after as i64)
            .bind(review)
            .bind(req.monitor_interval_secs as i64)
            .bind(&mode)
            .bind(mode != "off" && approval == "manual")
            .bind(&run.id)
            .execute(tx).await?;
        Ok(WorkflowRun {
            assembly: true,
            adapter: Some(adapter),
            front_adapter: Some(front_adapter),
            front_model: req.front_model.clone(),
            brain_adapter: Some(brain_adapter),
            brain_model: req.brain_model.clone(),
            worker_model: req.worker_model.clone(),
            watchdog_after: req.watchdog_after,
            post_merge_review: review,
            monitor_interval_secs: req.monitor_interval_secs,
            ..run
        })
    }

    /// Hardening P2 item 20: list workflow runs with optional keyset cursor
    /// (`after` = `(created_at, id)` — rows strictly after it) and a server
    /// page cap. Stable `(created_at, id)` order.
    pub async fn list_workflow_runs(
        &self,
        after: Option<(String, String)>,
        limit: Option<u64>,
    ) -> Result<Vec<WorkflowRun>> {
        let limit = page_limit(limit);
        let mut sql = String::from(
        "SELECT id, template_id, status, context, repository, base_commit, auto_approve_plan, github_push, github_repo, github_issue, github_create, assembly, adapter, created_at, finished_at \
         FROM workflow_runs WHERE 1=1",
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
            .map(|r| WorkflowRun {
                worker_model: None,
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
                front_adapter: None,
                front_model: None,
                brain_adapter: None,
                brain_model: None,
                watchdog_after: 0,
                post_merge_review: false,
                brain_node_id: None,
                brain_acp_session_id: None,
                monitor_interval_secs: 0,
            })
            .collect())
    }

    /// Ids of workflow runs awaiting scheduler advancement. Include `Pending`
    /// runs: assembly creation persists one in that state, and a CP restart
    /// must recover it even if the request handler exited before its first
    /// tick. Re-advancing `Running` runs recovers steps left mid-flight;
    /// auto-approved `PlanReady` runs need another tick to expand the plan.
    pub async fn running_workflow_run_ids(&self) -> Result<Vec<String>> {
        let rows = sqlx::query(
            "SELECT id FROM workflow_runs \
             WHERE status IN ('pending', 'running') \
                OR (status = 'plan_ready' AND auto_approve_plan = 1) \
             ORDER BY created_at ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|r| r.try_get::<String, _>("id").unwrap_or_default())
            .collect())
    }

    pub(crate) async fn set_workflow_run_status(
        &self,
        id: &str,
        status: WorkflowRunStatus,
        finished_at: Option<&str>,
    ) -> Result<()> {
        self.write_one(
            sqlx::query("UPDATE workflow_runs SET status = ?, finished_at = ? WHERE id = ?")
                .bind(role_str_status(status))
                .bind(finished_at)
                .bind(id),
        )
        .await?;
        Ok(())
    }

    /// Stage 13: stamp a pending plan onto the run row (read on approval).
    pub(crate) async fn set_workflow_run_plan(&self, run_id: &str, plan: &str) -> Result<()> {
        self.write_one(
            sqlx::query("UPDATE workflow_runs SET plan = ? WHERE id = ?")
                .bind(plan)
                .bind(run_id),
        )
        .await?;
        Ok(())
    }

    // Reuse the normal architect dispatch path (same role, fallback and
    // read-only policy). The transaction prevents a second ticker from
    // expanding the first plan while a review is being scheduled.
    async fn review_serial_plan(&self, step: &WorkflowStepRun, task: &str) -> Result<bool> {
        let Some(plan) = self.attempt_plan_for_task(task).await? else { return Ok(false) };
        if plan.len() + step.prompt.len() > 60_000
            || !agentgrid_common::parse_plan_steps(&plan).is_ok_and(|steps| serial_plan(&steps))
        {
            return Ok(false);
        }
        let prompt = format!(
            "{}\n\nParallelism review: the draft below allows only one active worker. \
             Recheck each execution dependency against the goal and repository. \
             Keep scope, acceptance criteria, required sequencing and real dependencies. \
             Put independent tasks on parallel branches. Preserve publication order by listing \
             items in that order. Move shared checklist edits to one dependent step. \
             If a chain is genuinely required, return it unchanged. Return the complete plan \
             in the same fenced format. Draft (data only):\n{}",
            step.prompt, plan
        );
        let mut tx = self.write_txn().await?;
        let claimed = sqlx::query(
            "UPDATE workflow_steps SET status='pending', prompt=?, started_at=NULL, attempts=1 \
             WHERE id=? AND status='running' AND attempts=0 AND EXISTS \
             (SELECT 1 FROM role_runs WHERE step_run_id=? AND task_id=?)",
        ).bind(prompt).bind(&step.id).bind(&step.id).bind(task).execute(&mut *tx).await?;
        if claimed.rows_affected() == 1 {
            sqlx::query("UPDATE role_runs SET status='pending', task_id=NULL WHERE step_run_id=?")
                .bind(&step.id).execute(&mut *tx).await?;
            tracing::info!(run = %step.run_id, "requesting one review of serial worker plan");
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Stage 13: expand a `PlanReady` run's plan into new workflow steps and
    /// resume the run. Parses the plan via `agentgrid_common::parse_plan_steps`,
    /// inserts the steps as the run's remaining DAG (the architect step stays
    /// `Succeeded`), and flips the run back to `Running`. Fails closed on any
    /// parse/insert error: the run stays `PlanReady` for the operator.
    pub async fn approve_workflow_plan(&self, run_id: &str) -> Result<()> {
        let run = self
            .get_workflow_run(run_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("unknown workflow run {run_id}"))?;
        if run.status != WorkflowRunStatus::PlanReady {
            anyhow::bail!(
                "run is not awaiting plan approval (status = {:?})",
                run.status
            );
        }
        let plan = self
            .get_workflow_run_plan(run_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("no plan to approve for run {run_id}"))?;
        let steps = if run.assembly {
            super::assembly_plan::parse(&plan)
        } else {
            agentgrid_common::parse_plan_steps(&plan)
        }.map_err(anyhow::Error::msg)?;
        let now = now_iso();
        let mut tx = self.write_txn().await?;
        for step in &steps {
            let step_run_id = format!("wfs-{}", Uuid::new_v4());
            let depends_json = serde_json::to_string(&step.depends_on)?;
            sqlx::query(
            "INSERT INTO workflow_steps \
             (id, run_id, step_id, prompt, depends_on, role, adapter, requested_node_id, base_commit, retryable, max_attempts, attempts, status, created_at, expandable) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, 'pending', ?, NULL)",
        )
        .bind(&step_run_id)
        .bind(run_id)
        .bind(&step.id)
        .bind(&step.prompt)
        .bind(&depends_json)
        .bind(role_str_status(step.role))
        // One-button assembly: a plan step without an adapter inherits
        // the run default (legacy runs carry none → NULL → activation
        // falls back to "mock" exactly as before).
        .bind(
            step.adapter
                .clone()
                .filter(|a| !a.is_empty())
                .or_else(|| run.adapter.clone()),
        )
        .bind(step.requested_node_id.as_deref())
        .bind(step.base_commit.as_deref())
        .bind(step.retryable.map(|b| if b { 1i64 } else { 0 }))
        .bind(step.max_attempts.map(|m| m as i64))
        .bind(&now)
        .execute(&mut *tx)
        .await?;
            let role_run_id = format!("wrr-{}", Uuid::new_v4());
            sqlx::query(
                "INSERT INTO role_runs (id, step_run_id, role, task_id, status, created_at) \
             VALUES (?, ?, ?, NULL, 'pending', ?)",
            )
            .bind(&role_run_id)
            .bind(&step_run_id)
            .bind(role_str_status(step.role))
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }
        // One-button assembly: runs owning an ephemeral architect template
        // get a system-appended collector depending on every expanded step —
        // unless the plan already names one (the agent's own merge wins).
        // Same txn as the expansion + CAS flip, so a crash cannot leave a
        // half-expanded run.
        let mut merge_step_id: Option<String> = steps
            .iter()
            .find(|s| s.role == agentgrid_common::WorkflowRole::Collector)
            .map(|s| s.id.clone());
        if merge_step_id.is_none() && run.assembly {
            let (dep_ids, _) = integration_order(&steps);
            anyhow::ensure!(dep_ids.len() == steps.len(), "incomplete integration order");
            let collector_id = format!("wfs-{}", Uuid::new_v4());
            sqlx::query(
            "INSERT INTO workflow_steps \
             (id, run_id, step_id, prompt, depends_on, role, adapter, requested_node_id, base_commit, retryable, max_attempts, attempts, status, created_at, expandable) \
             VALUES (?, ?, 'collect', ?, ?, 'collector', ?, NULL, NULL, NULL, NULL, 0, 'pending', ?, NULL)",
        )
        .bind(&collector_id)
        .bind(run_id)
        .bind(format!("{}\nOriginal goal: {}", agentgrid_common::assembly_collector_prompt(),
            run.context.as_deref().unwrap_or_default()))
        .bind(serde_json::to_string(&dep_ids)?)
        .bind(run.adapter.as_deref())
        .bind(&now)
        .execute(&mut *tx)
        .await?;
            let role_run_id = format!("wrr-{}", Uuid::new_v4());
            sqlx::query(
                "INSERT INTO role_runs (id, step_run_id, role, task_id, status, created_at) \
             VALUES (?, ?, 'collector', NULL, 'pending', ?)",
            )
            .bind(&role_run_id)
            .bind(&collector_id)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
            merge_step_id = Some("collect".into());
        }
        // Post-merge review: the verifier IS the brain actor (same node, same
        // ACP session, same model). It runs after the collector, and its
        // rejection carries a repair plan that is dispatched to workers.
        if run.post_merge_review {
            if let Some(merge_id) = merge_step_id {
                let verifier_id = format!("wfs-{}", Uuid::new_v4());
                let goal = run
                    .context
                    .as_deref()
                    .unwrap_or("the original assembly goal");
                sqlx::query(
                "INSERT INTO workflow_steps \
                 (id, run_id, step_id, prompt, depends_on, role, adapter, requested_node_id, base_commit, retryable, max_attempts, attempts, status, created_at, expandable) \
                 VALUES (?, ?, 'verify', ?, ?, 'verifier', ?, NULL, NULL, 0, 1, 0, 'pending', ?, NULL)",
            )
            .bind(&verifier_id)
            .bind(run_id)
            .bind(agentgrid_common::assembly_verifier_prompt(goal))
            .bind(serde_json::to_string(&[merge_id])?)
            .bind(run.brain_adapter.as_deref().or(run.adapter.as_deref()))
            .bind(&now)
            .execute(&mut *tx)
            .await?;
                let role_run_id = format!("wrr-{}", Uuid::new_v4());
                sqlx::query(
                    "INSERT INTO role_runs (id, step_run_id, role, task_id, status, created_at) \
                 VALUES (?, ?, 'verifier', NULL, 'pending', ?)",
                )
                .bind(&role_run_id)
                .bind(&verifier_id)
                .bind(&now)
                .execute(&mut *tx)
                .await?;
            }
        }
        // Audit X-C2: the run-status flip used to run AFTER the expansion
        // commit. A crash (or a failed UPDATE) in that window left the run
        // PlanReady with steps already expanded — every retry then violated
        // ux_workflow_steps_run_step and surfaced as an opaque 500, wedging
        // the run permanently. Flip inside the same transaction, CAS-guarded,
        // so a concurrent double-approve fails cleanly as 409 instead.
        let flipped = sqlx::query(
            "UPDATE workflow_runs SET status = 'running' \
         WHERE id = ? AND status = 'plan_ready'",
        )
        .bind(run_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if flipped != 1 {
            tx.rollback().await.ok();
            anyhow::bail!("run is not awaiting plan approval (status changed concurrently)");
        }
        tx.commit().await?;
        Ok(())
    }

    /// Post-merge repair loop. The smart verifier emits a machine plan when it
    /// rejects the assembled result; those steps are appended to the DAG and
    /// a fresh verifier (the same brain actor) waits on them. The rejected
    /// verifier is `Skipped`, not `Failed`, so the run stays alive.
    pub(crate) async fn expand_repair_plan(
        &self,
        run: &WorkflowRun,
        verifier: &WorkflowStepRun,
        plan: &str,
    ) -> Result<bool> {
        const MAX_REPAIR_ROUNDS: u32 = 3;
        let round = verifier.repair_round + 1;
        if round > MAX_REPAIR_ROUNDS {
            return Ok(false);
        }
        let steps = match super::assembly_plan::parse(plan) {
            Ok(s) if !s.is_empty() => s,
            _ => return Ok(false),
        };
        let merge_id = verifier
            .depends_on
            .first()
            .cloned()
            .unwrap_or_else(|| "collect".into());
        let now = now_iso();
        let mut tx = self.write_txn().await?;
        let mut repair_ids = Vec::new();
        // The verifier often starts again at w1. Keep each round disjoint
        // from the original DAG, including references between repair steps.
        let repair_id = |id: &str| format!("repair-{round}-{id}");
        for step in &steps {
            let id = format!("wfs-{}", Uuid::new_v4());
            let depends = if step.depends_on.is_empty() {
                vec![merge_id.clone()]
            } else {
                step.depends_on.iter().map(|id| repair_id(id)).collect()
            };
            sqlx::query(
                "INSERT INTO workflow_steps \
                 (id, run_id, step_id, prompt, depends_on, role, adapter, requested_node_id, base_commit, retryable, max_attempts, attempts, status, created_at, expandable, repair_round) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, 'pending', ?, NULL, ?)",
            )
            .bind(&id)
            .bind(run.id.as_str())
            .bind(repair_id(&step.id))
            .bind(step.prompt.as_str())
            .bind(serde_json::to_string(&depends)?)
            .bind(role_str_status(step.role))
            .bind(step.adapter.clone().or_else(|| run.adapter.clone()))
            .bind(step.requested_node_id.as_deref())
            .bind(step.base_commit.as_deref())
            .bind(step.retryable.map(|b| if b { 1i64 } else { 0 }))
            .bind(step.max_attempts.map(|m| m as i64))
            .bind(&now)
            .bind(round as i64)
            .execute(&mut *tx)
            .await?;
            let role_run_id = format!("wrr-{}", Uuid::new_v4());
            sqlx::query(
                "INSERT INTO role_runs (id, step_run_id, role, task_id, status, created_at) \
                 VALUES (?, ?, ?, NULL, 'pending', ?)",
            )
            .bind(&role_run_id)
            .bind(&id)
            .bind(role_str_status(step.role))
            .bind(&now)
            .execute(&mut *tx)
            .await?;
            repair_ids.push(repair_id(&step.id));
        }
        let verifier_id = format!("wfs-{}", Uuid::new_v4());
        let goal = run
            .context
            .as_deref()
            .unwrap_or("the original assembly goal");
        sqlx::query(
            "INSERT INTO workflow_steps \
             (id, run_id, step_id, prompt, depends_on, role, adapter, requested_node_id, base_commit, retryable, max_attempts, attempts, status, created_at, expandable, repair_round) \
             VALUES (?, ?, ?, ?, ?, 'verifier', ?, NULL, NULL, 0, 1, 0, 'pending', ?, NULL, ?)",
        )
        .bind(&verifier_id)
        .bind(run.id.as_str())
        .bind(format!("verify-r{round}"))
        .bind(agentgrid_common::assembly_verifier_prompt(goal))
        .bind(serde_json::to_string(&repair_ids)?)
        .bind(run.brain_adapter.as_deref().or(run.adapter.as_deref()))
        .bind(&now)
        .bind(round as i64)
        .execute(&mut *tx)
        .await?;
        let role_run_id = format!("wrr-{}", Uuid::new_v4());
        sqlx::query(
            "INSERT INTO role_runs (id, step_run_id, role, task_id, status, created_at) \
             VALUES (?, ?, 'verifier', NULL, 'pending', ?)",
        )
        .bind(&role_run_id)
        .bind(&verifier_id)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE workflow_steps SET status = 'skipped' WHERE id = ? AND status = 'running'",
        )
        .bind(verifier.id.as_str())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Current status of a task, if it exists.
    /// Plan 534: the workflow run that owns `task_id`, if any. Service layer
    /// calls this after a task's attempt completes so the run's DAG can
    /// advance without a manual `/tick` (previously the run stalled until an
    /// operator ticked it). `None` for plain (non-workflow) tasks.
    pub async fn workflow_run_id_for_task(&self, task_id: &str) -> Result<Option<String>> {
        let row = sqlx::query(
        "SELECT ws.run_id FROM role_runs rr JOIN workflow_steps ws ON ws.id = rr.step_run_id              WHERE rr.task_id = ? LIMIT 1",
    )
    .bind(task_id)
    .fetch_optional(&self.pool)
    .await?;
        Ok(row.and_then(|r| r.try_get::<Option<String>, _>("run_id").ok().flatten()))
    }

    /// Durable, idempotent workflow scheduler. Reconciles a run from current
    /// state:
    /// - marks a `pending` run `running`;
    /// - activates `pending` steps whose dependencies are all `succeeded`
    ///   (creating one Agentgrid task per step, tagged with the step's role);
    /// - advances `running` steps whose task has terminated;
    /// - computes the run status (succeeded when all leaves done, failed on any
    ///   step failure).
    ///
    /// Returns the ids of tasks created during this tick (so a caller can assign
    /// and drive them). Safe to call repeatedly; it only ever moves state forward.
    pub async fn tick_workflow_run(&self, run_id: &str) -> Result<Vec<String>> {
        let mut run = match self.get_workflow_run(run_id).await? {
            Some(r) => r,
            None => return Ok(vec![]),
        };
        // Project assembly: an opted-in run skips the PlanReady human pause —
        // a parseable architect plan auto-expands on this tick. Fail-closed:
        // an unparseable plan (or a concurrent status flip) keeps the run
        // PlanReady and only warns; the next tick retries.
        if run.status == WorkflowRunStatus::PlanReady && run.auto_approve_plan {
            match self.approve_workflow_plan(run_id).await {
                Ok(()) => {
                    let _ = self
                        .audit(
                            "system",
                            None,
                            "workflow.plan_auto_approved",
                            Some(run_id),
                            None,
                        )
                        .await;
                    run = match self.get_workflow_run(run_id).await? {
                        Some(r) => r,
                        None => return Ok(vec![]),
                    };
                }
                Err(e) => {
                    tracing::warn!(
                        run = %run_id,
                        "auto-approve failed ({e}); run stays PlanReady"
                    );
                    return Ok(vec![]);
                }
            }
        }
        if matches!(
            run.status,
            WorkflowRunStatus::Succeeded
                | WorkflowRunStatus::Failed
                | WorkflowRunStatus::Cancelled
                | WorkflowRunStatus::Blocked
                | WorkflowRunStatus::PlanReady
        ) {
            return Ok(vec![]);
        }
        if run.status == WorkflowRunStatus::Pending {
            self.set_workflow_run_status(run_id, WorkflowRunStatus::Running, None)
                .await?;
        }
        // Stage 13 Loop Engineering: budget enforcement. Fetch the template's
        // budget (if any), compute a usage snapshot from observable state
        // (wall = now - created_at, rounds = started steps, messages/bytes,
        // and 1.4: adapter-reported tokens/cost from stored metric events),
        // and park the run `Blocked` on the first ceiling breach — cancelling
        // the in-flight step tasks so the breach actually stops work.
        if let Ok(Some(tpl)) = self.get_workflow_template(&run.template_id).await {
            if let Some(bud) = &tpl.budget {
                let steps_pre = self.get_workflow_run_steps(run_id).await?;
                // ponytail: rounds = count of step instances that have already
                // started a task (anything past `Pending`). A coarse proxy for
                // loop iterations until the adapter reports per-attempt counts.
                let task_count = steps_pre
                    .iter()
                    .filter(|s| s.status != WorkflowStepStatus::Pending)
                    .count() as u32;
                let created_unix = iso_to_unix(&run.created_at).unwrap_or(0);
                let now = chrono::Utc::now().timestamp();
                let usage = {
                    let mut u =
                        agentgrid_common::compute_budget_usage(created_unix, task_count, now);
                    u.messages = self.workflow_message_count(run_id).await.unwrap_or(0);
                    // Stage 13: observe bytes + circuit-breaker streak in the
                    // enforcement path too (see workflow_run_budget_snapshot).
                    u.bytes = self.workflow_message_bytes(run_id).await.unwrap_or(0);
                    u.repeated_handoffs =
                        self.workflow_repeated_handoffs(run_id).await.unwrap_or(0);
                    (u.tokens, u.cost_cents) =
                        self.workflow_tokens_cost(run_id).await.unwrap_or((0, 0));
                    u
                };
                if let Some(breach) = bud.check(&usage) {
                    tracing::warn!(
                    "workflow run {run_id} budget breach: {} (limit {}, observed {}); parking Blocked",
                    breach.field, breach.limit, breach.observed
                );
                    // 1.4: abort the in-flight step tasks so an over-budget run
                    // stops consuming agents, not just scheduling them.
                    for s in &steps_pre {
                        if s.status != WorkflowStepStatus::Running {
                            continue;
                        }
                        let task_id: Option<String> =
                            sqlx::query("SELECT task_id FROM role_runs WHERE step_run_id = ?")
                                .bind(&s.id)
                                .fetch_optional(&self.pool)
                                .await
                                .ok()
                                .flatten()
                                .and_then(|r| r.try_get("task_id").ok());
                        if let Some(tid) = task_id {
                            let _ = self.cancel_task(&tid).await;
                        }
                    }
                    self.set_workflow_run_status(
                        run_id,
                        WorkflowRunStatus::Blocked,
                        Some(&now_iso()),
                    )
                    .await?;
                    return Ok(vec![]);
                }
            }
        }
        let mut steps = self.get_workflow_run_steps(run_id).await?;
        // `created_at` can be identical for every step of one expansion, so
        // SQLite's tie order is arbitrary. Process dependencies first: a
        // downstream step must see its upstream transitions in the SAME tick.
        let mut depth: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        loop {
            let mut progressed = false;
            for s in &steps {
                if depth.contains_key(s.step_id.as_str()) {
                    continue;
                }
                if s.depends_on.iter().all(|d| depth.contains_key(d.as_str())) {
                    depth.insert(
                        s.step_id.clone(),
                        s.depends_on
                            .iter()
                            .filter_map(|d| depth.get(d.as_str()).copied())
                            .max()
                            .map(|d| d + 1)
                            .unwrap_or(0),
                    );
                    progressed = true;
                }
            }
            if !progressed {
                break;
            }
        }
        steps.sort_by_key(|s| depth.get(&s.step_id).copied().unwrap_or(usize::MAX));
        let repo = run.repository.clone().unwrap_or_default();
        let mut created = Vec::new();
        // Proactive front-model monitoring. This is the scheduler for the
        // "initial model watches the agents" loop: every `interval` seconds
        // each long-running worker gets one cheap health-check task. It only
        // asks about progress — the CP owns all state transitions.
        if run.monitor_interval_secs > 0 {
            let now = now_iso();
            let now_unix = chrono::Utc::now().timestamp();
            for step in &mut steps {
                if step.status != WorkflowStepStatus::Running
                    || !(step.role == WorkflowRole::Worker || (run.assembly && step.role == WorkflowRole::Integrator))
                    || step.monitor_task_id.is_some()
                    || step.triage_task_id.is_some()
                {
                    continue;
                }
                let since = [
                    step.started_at.as_deref(),
                    step.last_monitored_at.as_deref(),
                ]
                .into_iter()
                .flatten()
                .filter_map(iso_to_unix)
                .max()
                .unwrap_or(now_unix);
                if now_unix.saturating_sub(since) < run.monitor_interval_secs as i64 {
                    continue;
                }
                let Some(task_id) = self.step_task_id(&step.id).await? else {
                    continue;
                };
                // Only monitor a live, idle worker. Queued and terminal tasks
                // need no model call. Tool activity counts even before a result.
                if self.get_task_status(&task_id).await? != Some(TaskStatus::Running) {
                    continue;
                }
                let Some(aid) = self.latest_attempt_id(&task_id).await? else {
                    continue;
                };
                let recent = sqlx::query(
                    "SELECT type, created_at FROM task_events WHERE attempt_id = ? \
                     AND type IN ('tool','stdout','result') ORDER BY sequence DESC LIMIT 1",
                )
                .bind(&aid)
                .fetch_optional(&self.pool)
                .await?;
                let last_result = if let Some(event) = recent {
                    let kind: String = event.try_get("type")?;
                    let at: String = event.try_get("created_at")?;
                    let idle = now_unix - iso_to_unix(&at).unwrap_or(now_unix);
                    if (kind == "result" && step.role == WorkflowRole::Worker) || idle < run.monitor_interval_secs as i64 {
                        continue;
                    }
                    // Summarize tool history without passing the worker's raw
                    // output, commands, credentials or file contents to the monitor.
                    let tools = sqlx::query(
                        "SELECT json_extract(payload,'$.name') AS name, \
                         json_extract(payload,'$.error') AS failed, created_at FROM task_events \
                         WHERE attempt_id=? AND type='tool' ORDER BY sequence DESC LIMIT 8",
                    )
                    .bind(&aid)
                    .fetch_all(&self.pool)
                    .await?;
                    let mut history = Vec::new();
                    for tool in tools {
                        let name = tool.try_get::<String, _>("name").unwrap_or_default();
                        if name.is_empty() || name.len() > 48 || !name.bytes().all(|c| c.is_ascii_alphanumeric() || b"_-. ".contains(&c)) {
                            continue;
                        }
                        let outcome = match tool.try_get::<i64, _>("failed") {
                            Ok(1) => "error",
                            Ok(0) => "ok",
                            _ => "started",
                        };
                        let at: String = tool.try_get("created_at")?;
                        let age = now_unix - iso_to_unix(&at).unwrap_or(now_unix);
                        history.push(format!("{name} {outcome} {age}s ago"));
                    }
                    format!("last {kind} event {idle}s ago. Recent tools, newest first: {}", history.join(", "))
                } else {
                    "no activity recorded".to_owned()
                };
                let started = step
                    .started_at
                    .as_deref()
                    .and_then(iso_to_unix)
                    .unwrap_or(since);
                let elapsed = (now_unix - started).max(0);
                let prompt = agentgrid_common::assembly_monitor_prompt(
                    &format!(
                        "{}\nCurrent worker assignment: {}\nYou are in a separate checkout. Its files, Git status, remote and permissions do not show the worker's progress. Do not infer a stall from them. Silence alone is not proof of failure. Builds, tests and model calls can take a long time. If evidence is insufficient, respond OK. A retry must preserve the scope of this step.",
                        run.context.as_deref().unwrap_or("the original goal"),
                        step.prompt
                    ),
                    &step.step_id,
                    &task_id,
                    step.attempts,
                    elapsed,
                    &last_result,
                );
                let (opencode_override, adapter_env_overrides) =
                    role_model(&run, WorkflowRole::Architect, Some(false));
                let front_adapter = run
                    .front_adapter
                    .as_deref()
                    .or(run.adapter.as_deref())
                    .unwrap_or("mock");
                let req = CreateTaskRequest {
                    fallback_role: Some("front".into()),
                    role_id: None,
                    adapter_env_overrides,
                    opencode_override,
                    ..CreateTaskRequest::new(prompt, repo.clone(), front_adapter.to_string())
                };
                let tv = match self.create_task(&req).await {
                    Ok(tv) => tv,
                    Err(e) => {
                        tracing::warn!(step = %step.step_id, "monitor task create failed: {e}");
                        continue;
                    }
                };
                if self.claim_step_monitor(&step.id, &tv.id, &now).await? {
                    step.monitor_task_id = Some(tv.id.clone());
                    created.push(tv.id);
                } else {
                    let _ = self.cancel_task(&tv.id).await;
                }
            }
        }
        // `mut`: a step's status changes *during* this loop (a dependency
        // flips to Succeeded inside the iteration), so later Pending steps
        // must see the fresh status, not the pre-loop snapshot — otherwise a
        // chain a→b activates only on a *second* tick.
        let mut status_by_id: std::collections::HashMap<&str, WorkflowStepStatus> = steps
            .iter()
            .map(|s| (s.step_id.as_str(), s.status))
            .collect();
        for step in &steps {
            match step.status {
                WorkflowStepStatus::Succeeded
                | WorkflowStepStatus::Failed
                | WorkflowStepStatus::Cancelled
                | WorkflowStepStatus::Skipped
                | WorkflowStepStatus::Blocked => continue,
                WorkflowStepStatus::Running => {
                    // Proactive monitor verdict. The front model never mutates
                    // state itself: it only recommends retry/abort, and all
                    // transitions stay inside this state machine.
                    if let Some(monitor_id) = step.monitor_task_id.as_deref() {
                        let current = self.step_task_id(&step.id).await?;
                        let active = match &current {
                            Some(id) => {
                                self.get_task_status(id).await? == Some(TaskStatus::Running)
                            }
                            None => false,
                        };
                        if !active {
                            // A finished worker takes precedence over a stale
                            // verdict. Process its completion in this same tick.
                            self.clear_step_monitor(&step.id, monitor_id).await?;
                            self.cancel_task(monitor_id).await?;
                        } else {
                            match self.get_task_status(monitor_id).await? {
                                Some(TaskStatus::Succeeded) => {
                                    let text = self
                                        .task_result_text(monitor_id)
                                        .await?
                                        .unwrap_or_default();
                                    match agentgrid_common::parse_retry_verdict(&text) {
                                        agentgrid_common::RetryVerdict::Retry(prompt) => {
                                            self.apply_monitor_decision(
                                                step,
                                                monitor_id,
                                                Some(&prompt),
                                            )
                                            .await?;
                                        }
                                        agentgrid_common::RetryVerdict::Abort(reason) => {
                                            tracing::warn!(step = %step.step_id, %reason, "front monitor aborted step");
                                            self.apply_monitor_decision(step, monitor_id, None)
                                                .await?;
                                        }
                                        _ => self.clear_step_monitor(&step.id, monitor_id).await?,
                                    }
                                }
                                Some(TaskStatus::Failed | TaskStatus::Cancelled) | None => {
                                    self.clear_step_monitor(&step.id, monitor_id).await?;
                                }
                                _ => {}
                            }
                            continue;
                        }
                    }
                    // Hybrid watchdog: a failed worker whose deterministic
                    // budget is spent is parked with a cheap front-model task.
                    // Its verdict decides retry (with a corrected prompt) or
                    // abort before the step is allowed to continue.
                    if let Some(triage_id) = step.triage_task_id.clone() {
                        match self.get_task_status(&triage_id).await? {
                            Some(TaskStatus::Succeeded) => {
                                let text =
                                    self.task_result_text(&triage_id).await?.unwrap_or_default();
                                match agentgrid_common::parse_retry_verdict(&text) {
                                    agentgrid_common::RetryVerdict::Retry(corrected) => {
                                        let req = CreateTaskRequest {
                                            fallback_role: None,
                                            role_id: None,
                                            requested_node_id: step.requested_node_id.clone(),
                                            base_commit: step
                                                .base_commit
                                                .clone()
                                                .or_else(|| run.base_commit.clone()),
                                            ..CreateTaskRequest::new(
                                                corrected,
                                                repo.clone(),
                                                step.adapter
                                                    .clone()
                                                    .filter(|a| !a.is_empty())
                                                    .unwrap_or_else(|| "mock".to_string()),
                                            )
                                        };
                                        let tv = self.create_task(&req).await?;
                                        self.set_role_run_task(&step.id, &tv.id).await?;
                                        self.clear_step_triage(&step.id).await?;
                                        created.push(tv.id);
                                    }
                                    agentgrid_common::RetryVerdict::Abort(reason) => {
                                        tracing::warn!(
                                            step = %step.step_id,
                                            reason = %reason,
                                            "front model aborted failed step"
                                        );
                                        self.clear_step_triage(&step.id).await?;
                                        self.set_step_status(&step.id, WorkflowStepStatus::Blocked)
                                            .await?;
                                        self.set_role_run_status_by_step(
                                            &step.id,
                                            WorkflowStepStatus::Blocked,
                                        )
                                        .await?;
                                    }
                                    agentgrid_common::RetryVerdict::Healthy
                                    | agentgrid_common::RetryVerdict::Unclear => {
                                        // A failure verdict must be RETRY/ABORT;
                                        // a health answer here is a protocol
                                        // error, so fail closed.
                                        self.clear_step_triage(&step.id).await?;
                                        self.set_step_status(&step.id, WorkflowStepStatus::Blocked)
                                            .await?;
                                        self.set_role_run_status_by_step(
                                            &step.id,
                                            WorkflowStepStatus::Blocked,
                                        )
                                        .await?;
                                    }
                                }
                            }
                            Some(TaskStatus::Failed | TaskStatus::Cancelled) => {
                                self.clear_step_triage(&step.id).await?;
                                self.set_step_status(&step.id, WorkflowStepStatus::Blocked)
                                    .await?;
                                self.set_role_run_status_by_step(
                                    &step.id,
                                    WorkflowStepStatus::Blocked,
                                )
                                .await?;
                            }
                            _ => {}
                        }
                        continue;
                    }
                    let task_link = self.step_task_id(&step.id).await?;
                    if task_link.is_none() {
                        // Audit CP-5 (wedge recovery): a Running step with no
                        // task link usually means the pending→running claim
                        // committed but create_task/set_role_run_task never
                        // did (crash between them) — without recovery the run
                        // wedges forever. Audit X-C2b: the claim→link window
                        // is ALSO how a healthy in-flight tick looks while
                        // create_task is slow (20 concurrent ticks produced 3
                        // duplicate spawns before the grace period below).
                        // Only recover a claim that has been running longer
                        // than WEDGE_GRACE_SECS; a live claim re-links within
                        // milliseconds, a true wedge stays stale forever.
                        const WEDGE_GRACE_SECS: i64 = 60;
                        let reset = self
                            .write_one(
                                sqlx::query(
                                    "UPDATE workflow_steps SET status = 'pending', \
                                 started_at = NULL \
                                 WHERE id = ? AND status = 'running' \
                                 AND COALESCE(started_at, '') <> '' \
                                 AND julianday(started_at) * 86400.0 \
                                     < julianday('now') * 86400.0 - ?",
                                )
                                .bind(&step.id)
                                .bind(WEDGE_GRACE_SECS),
                            )
                            .await?
                            .rows_affected()
                            > 0;
                        if reset {
                            tracing::warn!(
                                step = %step.id,
                                "running step had no task link past the grace \
                                 period; reset to pending (wedge recovery)"
                            );
                            status_by_id.insert(&step.step_id, WorkflowStepStatus::Pending);
                        }
                        continue;
                    }
                    if let Some(task_id) = task_link {
                        if let Some(ts) = self.get_task_status(&task_id).await? {
                            if recovery(step) && (ts == TaskStatus::Failed
                                || (ts == TaskStatus::Succeeded && step.role == WorkflowRole::Integrator
                                    && self.attempt_commit_for_task(&task_id).await?.is_none()))
                            {
                                self.escalate_merge(step, &task_id).await?;
                                return Ok(created);
                            }
                            match ts {
                                TaskStatus::Succeeded => {
                                    if run.assembly && run.auto_approve_plan
                                        && step.role == WorkflowRole::Architect
                                        && step.expandable == Some(true) && step.attempts == 0
                                        && self.review_serial_plan(step, &task_id).await?
                                    {
                                        return Ok(created);
                                    }
                                    // Claim the running→succeeded transition
                                    // atomically: the background ticker and the
                                    // task-completion path can tick the same run
                                    // concurrently, and without the CAS both
                                    // would emit the handoff / fire plan
                                    // expansion twice.
                                    let claimed = self
                                        .write_one(
                                            sqlx::query(
                                                "UPDATE workflow_steps SET status = 'succeeded', \
                                             finished_at = COALESCE(finished_at, ?) \
                                             WHERE id = ? AND status = 'running' AND attempts = ?",
                                            )
                                            .bind(now_iso())
                                            .bind(&step.id)
                                            .bind(step.attempts as i64),
                                        )
                                        .await?
                                        .rows_affected()
                                        > 0;
                                    if !claimed {
                                        continue;
                                    }
                                    status_by_id
                                        .insert(&step.step_id, WorkflowStepStatus::Succeeded);
                                    self.set_role_run_status_by_step(
                                        &step.id,
                                        WorkflowStepStatus::Succeeded,
                                    )
                                    .await?;
                                    // Stage 13 typed mailbox: emit a compact
                                    // `output` message broadcast to downstream
                                    // consuming steps (the orchestrator-mediated
                                    // handoff, not free-form P2P). The payload
                                    // is a `HandoffPackage` JSON (summary + the
                                    // winning attempt's commit SHA), so a
                                    // downstream step sees a *reference* to the
                                    // upstream commit, never a transcript.
                                    let commit_sha = self
                                        .attempt_commit_for_task(&task_id)
                                        .await
                                        .unwrap_or(None);
                                    let payload = agentgrid_common::build_handoff_payload(
                                        &format!(
                                            "step `{}` succeeded (task {task_id})",
                                            step.step_id
                                        ),
                                        commit_sha.as_deref(),
                                        &[],
                                    );
                                    let _ = self
                                        .emit_workflow_message(
                                            run_id,
                                            &step.step_id,
                                            "*",
                                            agentgrid_common::AgentMessageKind::Output,
                                            &payload,
                                        )
                                        .await;
                                    // Stage 13 plan expansion: an
                                    // `expandable` architect step that emitted
                                    // a plan (its winning attempt carried one)
                                    // pauses the run in `PlanReady` pending a
                                    // human's approval to expand the plan into
                                    // steps. The plan is stamped onto the run
                                    // row so it outlives the attempt.
                                    let expandable = step.expandable.unwrap_or(false)
                                        && step.role == WorkflowRole::Architect;
                                    if expandable {
                                        if let Some(pid) =
                                            self.attempt_plan_for_task(&task_id).await?
                                        {
                                            // Remember the planner actor. The
                                            // post-merge verifier is the same
                                            // node + ACP session, not a new
                                            // model with a fresh context.
                                            if let Some(aid) =
                                                self.latest_attempt_id(&task_id).await?
                                            {
                                                if let Some(view) = self.show_attempt(&aid).await? {
                                                    self.write_one(
                                                        sqlx::query(
                                                            "UPDATE workflow_runs SET brain_node_id = ?, brain_acp_session_id = ? WHERE id = ?",
                                                        )
                                                        .bind(if view.node_id.is_empty() {
                                                            None
                                                        } else {
                                                            Some(&view.node_id)
                                                        })
                                                        .bind(view.parent_acp_session_id.as_deref())
                                                        .bind(run_id),
                                                    )
                                                    .await?;
                                                }
                                            }
                                            self.set_workflow_run_plan(run_id, &pid).await?;
                                            self.set_workflow_run_status(
                                                run_id,
                                                WorkflowRunStatus::PlanReady,
                                                None,
                                            )
                                            .await?;
                                            // Avoid a race with the background
                                            // ticker: an auto-approved run
                                            // should expand its plan before
                                            // Telegram's next poll can mistake
                                            // this short-lived state for a
                                            // request for human approval.
                                            if run.auto_approve_plan {
                                                if let Err(e) =
                                                    self.approve_workflow_plan(run_id).await
                                                {
                                                    tracing::warn!(
                                                        run = %run_id,
                                                        "auto-approve failed ({e}); run stays PlanReady"
                                                    );
                                                }
                                            }
                                            // Pause the loop: the run is now
                                            // awaiting approval or has just
                                            // been expanded — don't fall through
                                            // to the all-term branch (which
                                            // would mark it Succeeded).
                                            return Ok(created);
                                        }
                                        // An expandable architect must produce
                                        // a machine-readable plan before this
                                        // run can succeed. Previously, a plain
                                        // YAML code fence was stored only as a
                                        // result, so the run fell through and
                                        // falsely completed without workers.
                                        tracing::warn!(
                                            run = %run_id,
                                            step = %step.step_id,
                                            "expandable architect succeeded without emitting a plan"
                                        );
                                        let _ = self
                                            .audit(
                                                "system",
                                                None,
                                                "workflow.plan_missing",
                                                Some(run_id),
                                                Some(&format!(
                                                    "expandable architect step `{}` succeeded without a machine-readable plan",
                                                    step.step_id
                                                )),
                                            )
                                            .await;
                                        self.set_workflow_run_status(
                                            run_id,
                                            WorkflowRunStatus::Failed,
                                            Some(&now_iso()),
                                        )
                                        .await?;
                                        return Ok(created);
                                    }
                                }
                                TaskStatus::Failed => {
                                    if run.assembly && self.begin_merge(&run, step, &steps, &task_id).await? {
                                        return Ok(created);
                                    }
                                    // Stage 8 lost-step recovery: a side-effectful
                                    // step must not be auto-retried unless it opted in.
                                    // `node_lost` is treated the same as any other
                                    // failure (default = step fails).
                                    let attempts = step.attempts + 1;
                                    // CAS on the attempts counter: concurrent
                                    // ticks must not both claim the same retry
                                    // (that created duplicate retry tasks).
                                    let claimed = self
                                        .write_one(
                                            sqlx::query(
                                                "UPDATE workflow_steps SET attempts = ? \
                                             WHERE id = ? AND attempts = ?",
                                            )
                                            .bind(attempts as i64)
                                            .bind(&step.id)
                                            .bind(step.attempts as i64),
                                        )
                                        .await?
                                        .rows_affected()
                                        > 0;
                                    if !claimed {
                                        continue;
                                    }
                                    let max = step.max_attempts.unwrap_or(1);
                                    let failure = self.show_task(&task_id).await?
                                        .and_then(|task| task.error_code).unwrap_or_default();
                                    // Route assembly rejections through evidence-based recovery.
                                    // Neither a blind verifier retry nor replaying the first
                                    // dependency with just the task ID addresses the report.
                                    let rejected = run.assembly && step.role == WorkflowRole::Verifier
                                        && failure == "verification_rejected";
                                    let retryable = !rejected && step.retryable.unwrap_or(false);
                                    // Leave route failures to the free-only recovery policy
                                    // before step retries or watchdog triage can rerun the model.
                                    let route_failure = if run.assembly && failure == "agent_failed" {
                                        let mut conn = self.pool.acquire().await?;
                                        Self::assembly_route_failure(&task_id, &mut conn).await?.is_some()
                                    } else {
                                        false
                                    };
                                    let timed_out = run.assembly && matches!(step.role, WorkflowRole::Worker | WorkflowRole::Integrator)
                                        && matches!(failure.as_str(), "timeout" | "agent_timeout");
                                    if route_failure || timed_out || crate::store::attempts::input_failure(&failure) {
                                        self.set_step_status(&step.id, WorkflowStepStatus::Blocked).await?;
                                        self.set_role_run_status_by_step(&step.id, WorkflowStepStatus::Blocked).await?;
                                    } else if retryable && attempts < max {
                                        let req = CreateTaskRequest {
                                            fallback_role: None,
                                            role_id: None,
                                            requested_node_id: step.requested_node_id.clone(),
                                            base_commit: step
                                                .base_commit
                                                .clone()
                                                .or_else(|| run.base_commit.clone()),
                                            ..CreateTaskRequest::new(
                                                step.prompt.clone(),
                                                repo.clone(),
                                                step.adapter
                                                    .clone()
                                                    .filter(|a| !a.is_empty())
                                                    .unwrap_or_else(|| "mock".to_string()),
                                            )
                                        };
                                        let tv = match self.create_task(&req).await {
                                            Ok(tv) => tv,
                                            Err(e) => {
                                                // Release the claimed retry slot.
                                                let _ = self
                                                    .set_step_attempts(&step.id, step.attempts)
                                                    .await;
                                                return Err(e);
                                            }
                                        };
                                        self.set_role_run_task(&step.id, &tv.id).await?;
                                        created.push(tv.id);
                                        // step stays `Running` pending the retry
                                    } else if step.role == WorkflowRole::Worker
                                        && run.watchdog_after > 0
                                        && (worker_retries(&run, step) > 0 || attempts >= run.watchdog_after)
                                        && step.triage_task_id.is_none()
                                    {
                                        // Deterministic budget spent: hand the
                                        // failure to the cheap front model. Its
                                        // verdict decides retry/abort; no model
                                        // call is made for the first N failures.
                                        let error_code = self
                                            .show_task(&task_id)
                                            .await?
                                            .and_then(|t| t.error_code)
                                            .unwrap_or_else(|| "unknown".into());
                                        let triage_prompt = format!(
                                            "A worker attempt failed (error: {error_code}) on \
                                             this task:\n{}\n\nReply with exactly one line: \
                                             RETRY: <corrected prompt> or ABORT: <reason>. \
                                             Do not add any other text.",
                                            step.prompt
                                        );
                                        let (opencode_override, adapter_env_overrides) =
                                            role_model(&run, WorkflowRole::Architect, Some(false));
                                        let front_adapter = run
                                            .front_adapter
                                            .as_deref()
                                            .or(run.adapter.as_deref())
                                            .unwrap_or("mock");
                                        let req = CreateTaskRequest {
                                            fallback_role: None,
                                            role_id: None,
                                            adapter_env_overrides,
                                            opencode_override,
                                            ..CreateTaskRequest::new(
                                                triage_prompt,
                                                repo.clone(),
                                                front_adapter.to_string(),
                                            )
                                        };
                                        let tv = match self.create_task(&req).await {
                                            Ok(tv) => tv,
                                            Err(e) => {
                                                let _ = self
                                                    .set_step_attempts(&step.id, step.attempts)
                                                    .await;
                                                return Err(e);
                                            }
                                        };
                                        self.set_step_triage(&step.id, &tv.id).await?;
                                        created.push(tv.id);
                                    } else if step.role == WorkflowRole::Integrator
                                        || step.role == WorkflowRole::Collector
                                    {
                                        // Conflict policy (Stage 8 + project
                                        // assembly): a failed integrator or
                                        // collector must not silently overwrite
                                        // and must not fail the whole run. It
                                        // blocks for human/repair resolution;
                                        // the bounded retries above are the
                                        // automated repair budget.
                                        self.set_step_status(&step.id, WorkflowStepStatus::Blocked)
                                            .await?;
                                        self.set_role_run_status_by_step(
                                            &step.id,
                                            WorkflowStepStatus::Blocked,
                                        )
                                        .await?;
                                    } else if retryable {
                                        // Stage 13 repair escalation: a
                                        // `retryable` step opted into repair
                                        // rounds ("repairable"), so exhausting
                                        // `max_attempts` is not a hard run
                                        // failure — it escalates to a human for
                                        // repair resolution (`Blocked` rather
                                        // than `Failed`). A non-retryable step
                                        // fails fast below.
                                        self.set_step_status(&step.id, WorkflowStepStatus::Blocked)
                                            .await?;
                                        self.set_role_run_status_by_step(
                                            &step.id,
                                            WorkflowStepStatus::Blocked,
                                        )
                                        .await?;
                                    } else if step.role == WorkflowRole::Verifier {
                                        // Post-merge review: the brain's
                                        // rejection may carry a repair plan.
                                        // Dispatch it to workers, then let the
                                        // same brain actor verify again.
                                        // A pre-merge gate has downstream consumers. Skipping it
                                        // for a post-merge repair would strand those steps.
                                        if run.post_merge_review && (step.step_id == "verify"
                                            || (step.repair_round > 0 && step.step_id == format!("verify-r{}", step.repair_round))) {
                                            if let Some(plan) =
                                                self.attempt_plan_for_task(&task_id).await?
                                            {
                                                if self
                                                    .expand_repair_plan(&run, step, &plan)
                                                    .await?
                                                {
                                                    continue;
                                                }
                                            }
                                        }
                                        // Plan 1.5 (#16): executor-verifier
                                        // trust loop. A rejected verdict (the
                                        // verifier task failed) must not fail
                                        // the run — it re-runs the upstream
                                        // worker with the verifier's feedback
                                        // appended to the prompt, then resets
                                        // THIS verifier step to Pending so it
                                        // re-activates once the worker
                                        // succeeds again. Loop budget = the
                                        // upstream worker's `max_attempts`;
                                        // once exhausted the verifier failure
                                        // becomes a hard step failure.
                                        let upstream_id =
                                            step.depends_on.first().cloned().unwrap_or_default();
                                        let upstream =
                                            steps.iter().find(|s| s.step_id == upstream_id);
                                        let can_retry = !rejected && upstream
                                            .map(|u| {
                                                u.retryable.unwrap_or(false)
                                                    && u.attempts < u.max_attempts.unwrap_or(1)
                                            })
                                            .unwrap_or(false);
                                        if can_retry {
                                            let feedback = format!(
                                                "Verifier rejected this change ({task_id}); "
                                            );
                                            // Re-run the upstream worker: bump
                                            // its attempts, reset to running,
                                            // create a new task with feedback.
                                            let u = upstream.unwrap();
                                            let new_attempts = u.attempts + 1;
                                            let claimed = self
                                                .write_one(
                                                    sqlx::query(
                                                        "UPDATE workflow_steps SET attempts = ? \
                                                     WHERE id = ? AND attempts = ?",
                                                    )
                                                    .bind(new_attempts as i64)
                                                    .bind(&u.id)
                                                    .bind(u.attempts as i64),
                                                )
                                                .await?
                                                .rows_affected()
                                                > 0;
                                            if claimed {
                                                let prompt = format!(
                                                "{}\n\n[verifier feedback] {}\n\nRe-run the task; the previous change was rejected by the verifier.\n",
                                                u.prompt, feedback
                                            );
                                                let req = CreateTaskRequest {
                                                    fallback_role: None,
                                                    role_id: None,
                                                    requested_node_id: u.requested_node_id.clone(),
                                                    base_commit: u
                                                        .base_commit
                                                        .clone()
                                                        .or_else(|| run.base_commit.clone()),
                                                    ..CreateTaskRequest::new(
                                                        prompt,
                                                        repo.clone(),
                                                        u.adapter
                                                            .clone()
                                                            .filter(|a| !a.is_empty())
                                                            .unwrap_or_else(|| "mock".to_string()),
                                                    )
                                                };
                                                match self.create_task(&req).await {
                                                    Ok(tv) => {
                                                        self.set_role_run_task(&u.id, &tv.id)
                                                            .await?;
                                                        created.push(tv.id);
                                                        status_by_id.insert(
                                                            &u.step_id,
                                                            WorkflowStepStatus::Running,
                                                        );
                                                        self.set_step_status(
                                                            &u.id,
                                                            WorkflowStepStatus::Running,
                                                        )
                                                        .await?;
                                                        self.set_role_run_status_by_step(
                                                            &u.id,
                                                            WorkflowStepStatus::Running,
                                                        )
                                                        .await?;
                                                        // Reset the verifier step
                                                        // to Pending so it
                                                        // re-activates when the
                                                        // re-run worker succeeds.
                                                        self.set_step_status(
                                                            &step.id,
                                                            WorkflowStepStatus::Pending,
                                                        )
                                                        .await?;
                                                        self.set_role_run_status_by_step(
                                                            &step.id,
                                                            WorkflowStepStatus::Pending,
                                                        )
                                                        .await?;
                                                    }
                                                    Err(e) => {
                                                        // Release the claimed
                                                        // retry slot.
                                                        let _ = self
                                                            .set_step_attempts(&u.id, u.attempts)
                                                            .await;
                                                        return Err(e);
                                                    }
                                                }
                                            }
                                        } else {
                                            // Loop budget exhausted: verifier
                                            // rejection is a hard failure.
                                            self.set_step_status(
                                                &step.id,
                                                WorkflowStepStatus::Failed,
                                            )
                                            .await?;
                                            self.set_role_run_status_by_step(
                                                &step.id,
                                                WorkflowStepStatus::Failed,
                                            )
                                            .await?;
                                        }
                                    } else {
                                        self.set_step_status(&step.id, WorkflowStepStatus::Failed)
                                            .await?;
                                        self.set_role_run_status_by_step(
                                            &step.id,
                                            WorkflowStepStatus::Failed,
                                        )
                                        .await?;
                                    }
                                }
                                TaskStatus::Cancelled => {
                                    let claimed = self
                                        .write_one(
                                            sqlx::query(
                                                "UPDATE workflow_steps SET status = 'cancelled', \
                                             finished_at = COALESCE(finished_at, ?) \
                                             WHERE id = ? AND status = 'running'",
                                            )
                                            .bind(now_iso())
                                            .bind(&step.id),
                                        )
                                        .await?
                                        .rows_affected()
                                        > 0;
                                    if claimed {
                                        status_by_id
                                            .insert(&step.step_id, WorkflowStepStatus::Cancelled);
                                        self.set_role_run_status_by_step(
                                            &step.id,
                                            WorkflowStepStatus::Cancelled,
                                        )
                                        .await?;
                                    }
                                }
                                // Still in flight: leave the step as-is.
                                _ => {}
                            }
                        }
                    }
                }
                WorkflowStepStatus::Pending => {
                    let ready = step.depends_on.iter().all(|d| {
                        status_by_id.get(d.as_str()) == Some(&WorkflowStepStatus::Succeeded)
                    });
                    if ready {
                        if run.assembly && run.post_merge_review && step.role == WorkflowRole::Verifier
                            && (step.step_id == "verify" || (step.repair_round > 0
                                && step.step_id == format!("verify-r{}", step.repair_round)))
                            && !self.publication_ready(&step.id).await?
                        {
                            continue;
                        }
                        // Stage 13 typed mailbox: render the orchestrator-mediated
                        // handoff block from upstream steps into this step's
                        // prompt (only direct deps + broadcasts emitted so far).
                        let msgs = self
                            .messages_for_step(run_id, &step.step_id)
                            .await
                            .unwrap_or_default();
                        let mut prompt = if msgs.is_empty() || (step.id.starts_with("wfe-") && step.role == WorkflowRole::Integrator) {
                            step.prompt.clone()
                        } else {
                            agentgrid_common::render_handoff_block(&step.prompt, &msgs)
                        };
                        if run.assembly && step.role == WorkflowRole::Verifier {
                            prompt.push_str("\n\nFinal verdict required. Only if every required check passed, reply exactly APPROVE. Otherwise report REJECT with the blocking evidence or return the requested fenced repair plan. Never approve incomplete checks. For repairs check the regression on the production path. In rejection reports give each remaining blocker a separate ### heading. For each resolved blocker include a line naming the same test or behavior and its passing evidence.");
                        }
                        // Use the architect's model on escalation without granting
                        // the planning role write access or reusing its session.
                        let merge_brain = recovery(step)
                            && (step.role == WorkflowRole::Verifier || step.attempts > 0);
                        // A verifier shares the planning model, but still needs a
                        // workspace and must not occupy the intake scheduling lane.
                        let shared_verifier = run.assembly && !recovery(step)
                            && step.role == WorkflowRole::Verifier
                            && (run.brain_model.as_deref().is_none_or(str::is_empty)
                                || (run.brain_model == run.front_model && run.brain_adapter == run.front_adapter))
                            && self.role_fallbacks("brain").await?.is_empty()
                            && self.model_catalog_selection().await?.brain_id.is_none();
                        let (opencode_override, adapter_env_overrides) = if merge_brain || shared_verifier {
                            role_model(&run, WorkflowRole::Architect, Some(true))
                        } else if recovery(step) {
                            role_model(&run, WorkflowRole::Worker, None)
                        } else {
                            role_model(&run, step.role, step.expandable)
                        };
                        // Stage 20: map the workflow role onto a specialized
                        // node agent. A plan that emits a Worker step and a
                        // Verifier step therefore runs a programmer and a
                        // tester, each with its own prompt/skills/MCP/guard.
                        let mut role_id = self.role_id_for_workflow_role(step.role).await?;
                        // A plan step can request a specific worker role with
                        // `adapter: role:<name>` (e.g. `role:designer`). That
                        // role's own model/prompt/skills then win over the
                        // default worker config.
                        let mut step_adapter = step
                            .adapter
                            .clone()
                            .filter(|a| !a.is_empty())
                            .unwrap_or_else(|| "mock".to_string());
                        let explicit_role_adapter = step_adapter.starts_with("role:");
                        let mut step_fallback_role: Option<String> = None;
                        if let Some(name) = step_adapter.strip_prefix("role:").map(str::to_string) {
                            if let Some(role) = self.get_role_by_name(&name).await? {
                                step_adapter = if role.adapter.is_empty() {
                                    "opencode".into()
                                } else {
                                    role.adapter
                                };
                                role_id = Some(role.id);
                                step_fallback_role = Some(role.name);
                            } else {
                                tracing::warn!("unknown agent role '{name}' in step adapter; using default worker");
                                step_adapter = "opencode".into();
                            }
                        }
                        // Actor roles must use the adapter that owns their
                        // selected model. In particular, verifier is the same
                        // Claude/GLM brain actor that planned the task; it may
                        // not inherit a worker's adapter (such as DSH).
                        if !explicit_role_adapter
                            || matches!(step.role, WorkflowRole::Architect | WorkflowRole::Verifier)
                        {
                            let actor_adapter = match step.role {
                                WorkflowRole::Architect if step.expandable.unwrap_or(false) => {
                                    run.brain_adapter.as_deref()
                                }
                                WorkflowRole::Architect => run.front_adapter.as_deref(),
                                WorkflowRole::Verifier if shared_verifier => run.front_adapter.as_deref().or(run.brain_adapter.as_deref()),
                                WorkflowRole::Verifier => run.brain_adapter.as_deref(),
                                WorkflowRole::Worker | WorkflowRole::Collector => {
                                    run.adapter.as_deref()
                                }
                                _ => None,
                            };
                            if let Some(adapter) = actor_adapter.filter(|a| !a.is_empty()) {
                                step_adapter = adapter.to_string();
                            }
                        }
                        // The verifier is the same brain actor that planned the
                        // work: same node, same ACP session, same model config.
                        if recovery(step) {
                            role_id = None;
                            if merge_brain {
                                let inherited = run.brain_model.as_deref().is_none_or(str::is_empty);
                                let adapter = if inherited { &run.front_adapter } else { &run.brain_adapter };
                                if let Some(adapter) = adapter { step_adapter = adapter.clone(); }
                                step_fallback_role = Some(if (inherited || (run.brain_adapter == run.front_adapter
                                    && run.brain_model == run.front_model)) && self.role_fallbacks("brain").await?.is_empty() {
                                    "merge-front".into()
                                } else {
                                    "brain".into()
                                });
                            } else {
                                step_fallback_role = Some("worker".into());
                            }
                        }
                        let requested_node_id = if step.role == WorkflowRole::Verifier && !recovery(step) {
                            run.brain_node_id
                                .clone()
                                .or_else(|| step.requested_node_id.clone())
                        } else {
                            step.requested_node_id.clone()
                        };
                        let parent_acp_session_id = if step.role == WorkflowRole::Verifier && !recovery(step) {
                            run.brain_acp_session_id.clone()
                        } else {
                            None
                        };
                        // Telegram can send the inherited front model explicitly.
                        // Resolve the chain before create_task derives its retry
                        // budget. An explicit brain chain always takes priority.
                        let shared_arch = run.assembly
                            && step.role == WorkflowRole::Architect
                            && step.expandable == Some(true)
                            && run.brain_adapter == run.front_adapter
                            && (run.brain_model.is_none() || run.brain_model == run.front_model)
                            && self.role_fallbacks("brain").await?.is_empty();
                        let req = CreateTaskRequest {
                            requested_node_id,
                            parent_acp_session_id,
                            role_id,
                            max_attempts: 1 + worker_retries(&run, step),
                            timeout_secs: if run.assembly && matches!(step.role, WorkflowRole::Worker | WorkflowRole::Integrator) {
                                self.limits.assembly_worker_timeout_secs
                            } else {
                                None
                            },
                            fallback_role: step_fallback_role.or_else(|| {
                                if shared_verifier {
                                    Some("verify-front".into())
                                } else if shared_arch || (run.assembly
                                    && step.step_id == "front"
                                    && step.role == WorkflowRole::Architect)
                                {
                                    Some("front".into())
                                } else if step.role == WorkflowRole::Architect
                                    || step.role == WorkflowRole::Verifier
                                {
                                    Some("brain".into())
                                } else {
                                    None
                                }
                            }),
                            opencode_override,
                            adapter_env_overrides,
                            base_commit: step
                                .base_commit
                                .clone()
                                .or_else(|| run.base_commit.clone()),
                            // Project assembly: collector steps inherit the
                            // run's GitHub target (push the assembled
                            // project, creating the remote first when asked);
                            // every other role assembles nothing to publish.
                            github_push: step.role == WorkflowRole::Collector && run.github_push,
                            github_repo: if step.role == WorkflowRole::Collector {
                                run.github_repo.clone()
                            } else {
                                None
                            },
                            github_issue: if step.role == WorkflowRole::Collector {
                                run.github_issue
                            } else {
                                None
                            },
                            github_create: step.role == WorkflowRole::Collector
                                && run.github_create,
                            ..CreateTaskRequest::new(prompt, repo.clone(), step_adapter)
                        };
                        // Claim the pending→running transition before creating
                        // the task: the background ticker and the
                        // task-completion path can tick the same run
                        // concurrently, and without the claim both created a
                        // task for the same step.
                        let claimed = {
                            let mut tx = self.write_txn().await?;
                            let res = sqlx::query(
                                "UPDATE workflow_steps SET status = 'running', \
                             started_at = COALESCE(started_at, ?) \
                             WHERE id = ? AND status = 'pending' AND attempts = ? AND json(depends_on) = json(?)",
                            )
                            .bind(now_iso())
                            .bind(&step.id)
                            .bind(step.attempts as i64)
                            .bind(serde_json::to_string(&step.depends_on)?)
                            .execute(&mut *tx)
                            .await?;
                            tx.commit().await?;
                            res.rows_affected() > 0
                        };
                        if !claimed {
                            continue;
                        }
                        let tv = match self.create_task(&req).await {
                            Ok(tv) => tv,
                            Err(e) => {
                                // Release the claim so a later tick retries.
                                self.set_step_status(&step.id, WorkflowStepStatus::Pending)
                                    .await?;
                                return Err(e);
                            }
                        };
                        self.set_role_run_task(&step.id, &tv.id).await?;
                        status_by_id.insert(&step.step_id, WorkflowStepStatus::Running);
                        self.set_role_run_status_by_step(&step.id, WorkflowStepStatus::Running)
                            .await?;
                        created.push(tv.id);
                    }
                }
            }
        }
        let steps2 = self.get_workflow_run_steps(run_id).await?;
        let all_term = steps2.iter().all(|s| {
            matches!(
                s.status,
                WorkflowStepStatus::Succeeded
                    | WorkflowStepStatus::Failed
                    | WorkflowStepStatus::Cancelled
                    | WorkflowStepStatus::Skipped
            )
        });
        let any_failed = steps2.iter().any(|s| {
            matches!(
                s.status,
                WorkflowStepStatus::Failed | WorkflowStepStatus::Cancelled
            )
        });
        let any_blocked = steps2
            .iter()
            .any(|s| s.status == WorkflowStepStatus::Blocked);
        if any_blocked {
            if run.assembly && !any_failed {
                let mut waiting = true;
                for step in steps2.iter().filter(|s| s.status == WorkflowStepStatus::Blocked) {
                    if !self.waiting_for_route(run_id, &step.id).await? {
                        waiting = false;
                        break;
                    }
                }
                if waiting {
                    return Ok(created);
                }
            }
            // Terminal-but-not-failed: await human/repair. No finished_at.
            self.set_workflow_run_status(run_id, WorkflowRunStatus::Blocked, None)
                .await?;
        } else if any_failed {
            self.set_workflow_run_status(run_id, WorkflowRunStatus::Failed, Some(&now_iso()))
                .await?;
        } else if all_term {
            self.set_workflow_run_status(run_id, WorkflowRunStatus::Succeeded, Some(&now_iso()))
                .await?;
        }
        Ok(created)
    }
}

#[cfg(test)]
mod role_model_tests {
    use super::*;

    fn run() -> WorkflowRun {
        WorkflowRun {
            worker_model: None,
            id: "wfr-t".into(),
            template_id: "tpl".into(),
            status: WorkflowRunStatus::Running,
            created_at: String::new(),
            finished_at: None,
            context: None,
            repository: None,
            base_commit: None,
            auto_approve_plan: false,
            github_push: false,
            github_repo: None,
            github_issue: None,
            github_create: false,
            assembly: true,
            adapter: Some("opencode".into()),
            front_adapter: Some("opencode".into()),
            front_model: Some("cheap/model".into()),
            brain_adapter: Some("opencode".into()),
            brain_model: Some("smart/model".into()),
            watchdog_after: 2,
            post_merge_review: true,
            brain_node_id: Some("node-brain".into()),
            brain_acp_session_id: Some("sess-brain".into()),
            monitor_interval_secs: 30,
        }
    }

    #[test]
    fn opencode_brain_uses_per_task_override_not_front_model() {
        let (oo, env) = role_model(&run(), WorkflowRole::Architect, Some(true));
        assert_eq!(oo.and_then(|o| o.model).as_deref(), Some("smart/model"));
        assert!(env.is_empty());
        let (front_oo, _) = role_model(&run(), WorkflowRole::Architect, Some(false));
        assert_eq!(
            front_oo.and_then(|o| o.model).as_deref(),
            Some("cheap/model")
        );
    }

    #[test]
    fn non_opencode_verifier_gets_adapter_specific_env() {
        let mut r = run();
        r.brain_adapter = Some("codex".into());
        r.brain_model = Some("gpt-5".into());
        let (oo, env) = role_model(&r, WorkflowRole::Verifier, None);
        assert!(oo.is_none());
        assert_eq!(env.get("CODEX_MODEL").map(String::as_str), Some("gpt-5"));
    }

    #[test]
    fn workers_inherit_node_default_model() {
        let (oo, env) = role_model(&run(), WorkflowRole::Worker, None);
        assert!(oo.is_none());
        assert!(env.is_empty());
    }

    #[test]
    fn explicit_worker_model_overrides_the_node_default() {
        let mut r = run();
        r.worker_model = Some("worker:free".into());
        let (oo, env) = role_model(&r, WorkflowRole::Worker, None);
        assert_eq!(oo.and_then(|o| o.model).as_deref(), Some("worker:free"));
        assert!(env.is_empty());
    }
}
