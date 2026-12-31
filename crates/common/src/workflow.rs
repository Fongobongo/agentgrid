//! Workflow engine types (Stage 7). Shared between control plane and CLI.

use serde::{Deserialize, Serialize};

/// Role a workflow step runs as. The orchestrator can fan a step out across
/// these roles; v1 creates one role-run per step for its declared role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowRole {
    /// Designs the approach / writes a plan. (Future: produces a spec task.)
    Architect,
    /// Implements the change. (Default.)
    #[default]
    Worker,
    /// Reviews a peer's output before integration.
    Reviewer,
    /// Merges worker results into an integration branch.
    Integrator,
    /// Checks the result against the acceptance criteria. (Future: runs the
    /// verification task and gates downstream steps on its outcome.)
    Verifier,
    /// Project assembly: merges upstream worker outputs into one worktree
    /// (cherry-pick when the objects are reachable, patch-bundle apply
    /// otherwise — same mechanics as `Integrator`), working on plain-dir
    /// tasks too (the node `git init`s the worktree first). A failing
    /// collector blocks the run for human/repair resolution like an
    /// integrator, never silently overwriting.
    Collector,
}

/// Stage 13: a machine-readable plan emitted by an `expandable` architect
/// step, parsed into the worker steps the run should expand into on approval.
/// Only the structural subset needed for a WorkflowStep (`id`, `prompt`,
/// `depends_on`, `role`, optional `adapter`/`requested_node_id`/`retryable`/
/// `max_attempts`); unknown fields are ignored so the architect writer can
/// attach metadata. The architect step itself is NOT re-added here — the
/// caller keeps the original architect step succeeded and only inserts these
/// new worker steps as the run's remaining DAG.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PlanStep {
    id: String,
    prompt: String,
    #[serde(default)]
    depends_on: Vec<String>,
    #[serde(default)]
    role: PlanRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    adapter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    requested_node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retryable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_attempts: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PlanRole {
    Architect,
    #[default]
    Worker,
    Reviewer,
    Integrator,
    Verifier,
    Collector,
}

impl From<PlanRole> for WorkflowRole {
    fn from(r: PlanRole) -> Self {
        match r {
            PlanRole::Architect => WorkflowRole::Architect,
            PlanRole::Worker => WorkflowRole::Worker,
            PlanRole::Reviewer => WorkflowRole::Reviewer,
            PlanRole::Integrator => WorkflowRole::Integrator,
            PlanRole::Verifier => WorkflowRole::Verifier,
            PlanRole::Collector => WorkflowRole::Collector,
        }
    }
}

/// Stage 13: parse a machine-readable plan (YAML or JSON array of steps) into
/// validated `WorkflowStep`s. Returns the first structural violation as a
/// named error string, or the steps on success. Both YAML and JSON arrays are
/// accepted at the same API field — YAML dovetails with the existing
/// workflow-template language.
/// ponytail: splitting the YAML deserializer out for the architect's free-form
/// plan is speculative; reuse the canonical YAML deserializer via serde for
/// both forms.
pub fn parse_plan_steps(plan: &str) -> Result<Vec<WorkflowStep>, String> {
    if plan.trim().is_empty() {
        return Err("plan is empty".into());
    }
    let parsed: Vec<PlanStep> = if plan.trim_start().starts_with('[') {
        serde_json::from_str(plan).map_err(|e| format!("json parse: {e}"))?
    } else {
        serde_saphyr::from_str(plan).map_err(|e| format!("yaml parse: {e}"))?
    };
    if parsed.is_empty() {
        return Err("plan declares no steps".into());
    }
    let steps: Vec<WorkflowStep> = parsed
        .into_iter()
        .map(|p| WorkflowStep {
            id: p.id,
            prompt: p.prompt,
            depends_on: p.depends_on,
            role: WorkflowRole::from(p.role),
            adapter: p.adapter,
            requested_node_id: p.requested_node_id,
            retryable: p.retryable,
            max_attempts: p.max_attempts,
            // Stage 13: per-step base_commit is not part of an architect's
            // generated plan (the plan inherits the run's base_commit).
            base_commit: None,
            // Expanded worker steps are not themselves plan producers.
            expandable: Some(false),
        })
        .collect();
    // Re-validate the expanded DAG (no cycles, unique ids, no orphan deps).
    // Validate against only the new steps — the plan is the *full* set of
    // remaining steps, not added to the architect step.
    let tmp = WorkflowTemplate {
        id: "__plan__".into(),
        name: "__plan__".into(),
        steps: steps.clone(),
        budget: None,
        created_at: "".into(),
    };
    tmp.validate_dag()?;
    Ok(steps)
}

/// Lifecycle of a workflow run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowRunStatus {
    #[default]
    Pending,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    /// Run is stuck awaiting human/repair resolution (e.g. an integrator
    /// merge conflict); it is terminal-but-not-failed (Stage 8 conflict policy).
    Blocked,
    /// Stage 13 plan expansion: an `expandable` architect step finished
    /// and produced a machine-readable plan (YAML/JSON) of the worker steps to
    /// run. The run pauses here pending a human's explicit approval
    /// (`POST /v1/workflow-runs/{id}/approve-plan`); once approved the plan is
    /// expanded into new workflow steps and the run resumes. Terminal-until-approval,
    /// like `Blocked`.
    PlanReady,
}

/// Lifecycle of an individual step within a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowStepStatus {
    #[default]
    Pending,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Skipped,
    /// Step is stuck awaiting human/repair resolution (Stage 8 conflict policy).
    Blocked,
}

/// Lifecycle of a single role execution within a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoleRunStatus {
    #[default]
    Pending,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

/// Stage 13 Loop Engineering: a communication / execution budget attached to a
/// workflow template. Enforced at run time by the scheduler / loop tick (a
/// follow-up): when any ceiling is exceeded the run is parked `Blocked`
/// (waits approval), not killed. `max_repeated_handoffs` is the circuit breaker
/// threshold: if two consecutive steps hand off to each other more than this
/// many times, the loop trips (repeated identical handoff = runaway).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkflowBudget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_messages: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rounds: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_cents: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_wall_seconds: Option<u64>,
    /// Circuit breaker: max identical sequential handoffs before trip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_repeated_handoffs: Option<u32>,
}

impl WorkflowBudget {
    /// Pure check: does `usage` exceed any set ceiling? Returns the first
    /// ceiling breached (so the caller can park the run `Blocked`). `None` =
    /// within budget. Unset ceilings are never breached (treated as unbounded).
    pub fn check(&self, usage: &BudgetUsage) -> Option<BudgetBreach> {
        if let Some(m) = self.max_messages {
            if usage.messages > m {
                return Some(BudgetBreach {
                    field: "max_messages".into(),
                    limit: m as u64,
                    observed: usage.messages as u64,
                });
            }
        }
        if let Some(m) = self.max_rounds {
            if usage.rounds > m {
                return Some(BudgetBreach {
                    field: "max_rounds".into(),
                    limit: m as u64,
                    observed: usage.rounds as u64,
                });
            }
        }
        if let Some(m) = self.max_bytes {
            if usage.bytes > m {
                return Some(BudgetBreach {
                    field: "max_bytes".into(),
                    limit: m,
                    observed: usage.bytes,
                });
            }
        }
        if let Some(m) = self.max_tokens {
            if usage.tokens > m {
                return Some(BudgetBreach {
                    field: "max_tokens".into(),
                    limit: m,
                    observed: usage.tokens,
                });
            }
        }
        if let Some(m) = self.max_cost_cents {
            if usage.cost_cents > m {
                return Some(BudgetBreach {
                    field: "max_cost_cents".into(),
                    limit: m,
                    observed: usage.cost_cents,
                });
            }
        }
        if let Some(m) = self.max_wall_seconds {
            if usage.wall_seconds > m {
                return Some(BudgetBreach {
                    field: "max_wall_seconds".into(),
                    limit: m,
                    observed: usage.wall_seconds,
                });
            }
        }
        if let Some(m) = self.max_repeated_handoffs {
            if usage.repeated_handoffs > m {
                return Some(BudgetBreach {
                    field: "max_repeated_handoffs".into(),
                    limit: m as u64,
                    observed: usage.repeated_handoffs as u64,
                });
            }
        }
        None
    }
}

/// Observed usage fed to `WorkflowBudget::check`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BudgetUsage {
    pub messages: u32,
    pub rounds: u32,
    pub bytes: u64,
    pub tokens: u64,
    pub cost_cents: u64,
    pub wall_seconds: u64,
    pub repeated_handoffs: u32,
}

/// A single ceiling breach (which field fired + how far over).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BudgetBreach {
    pub field: String,
    pub limit: u64,
    pub observed: u64,
}

/// Stage 13 typed AgentMessage mailbox: orchestrator-mediated messages between
/// workflow steps (no free-form P2P). Only a small set of fixed kinds are
/// allowed; the payload carries a compact structured summary, never a full
/// transcript. The orchestrator emits an `output` message automatically when
/// a step succeeds; a consuming step renders all matching messages into its
/// prompt on activation.
/// ponytail: free-form `event_type` would be a backdoor to P2P; keep a fixed
/// enum and add a variant when a real use case appears.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentMessage {
    pub from_step_id: String,
    /// `"*"` = broadcast to all downstream steps sharing the sender's run.
    pub to_step_id: String,
    pub kind: AgentMessageKind,
    /// Compact structured summary (JSON object: {"summary":...}); already
    /// masked/trusted by the orchestrator before reaching a consumer.
    pub payload: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentMessageKind {
    /// Compact output summary emitted by the orchestrator when a step succeeds
    /// (label + optional commit). The MVP never carries transcripts.
    #[default]
    Output,
    /// A machine-readable plan (an `expandable` architect's plan).
    Plan,
    /// A free-form note the orchestrator captured on a fail/repair escalation.
    Note,
}

impl AgentMessageKind {
    pub fn as_str(self) -> &'static str {
        match self {
            AgentMessageKind::Output => "output",
            AgentMessageKind::Plan => "plan",
            AgentMessageKind::Note => "note",
        }
    }
}

/// Stage 13: parse `AgentMessageKind` from a snake_case stored tag.
/// ponytail: only used by the store's read path.
/// Stage 13: build the compact structured payload for an `output` handoff
/// message. References commit_sha + summary, never a full transcript. Encoded
/// as a single-line JSON string (`HandoffPackage`) so the mailbox stays
/// compact and grep-able.
/// ponytail: artifacts aren't stored yet (binary LargeObject API is deferred),
/// `artifacts` stays an empty array until a real artifact-store is wired.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HandoffPackage {
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    #[serde(default)]
    pub artifacts: Vec<String>,
}

/// Stage 13: serialize a `HandoffPackage` as the payload for an AgentMessage.
/// Inverse: parse at the consumer (a typed renderer) — keeps transcripts out.
pub fn build_handoff_payload(
    summary: &str,
    commit_sha: Option<&str>,
    artifact_refs: &[String],
) -> String {
    let pkg = HandoffPackage {
        summary: summary.to_string(),
        commit_sha: commit_sha.map(|s| s.to_string()),
        artifacts: artifact_refs.to_vec(),
    };
    serde_json::to_string(&pkg).unwrap_or_else(|_| "{}".into())
}

impl std::str::FromStr for AgentMessageKind {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "output" => Ok(AgentMessageKind::Output),
            "plan" => Ok(AgentMessageKind::Plan),
            "note" => Ok(AgentMessageKind::Note),
            _ => Err(()),
        }
    }
}

/// Stage 13: render the messages a consuming step should see (its direct
/// dependencies that are now `Succeeded`) as a compact handoff block to prepend
/// to the step's prompt. Eliminates free-form P2P: the orchestrator mediates by
/// rendering typed messages from already-succeeded deps only; empty khi there
/// are none.
/// ponytail: a single contiguous render function is a tiny test surface.
pub fn render_handoff_block(prompt: &str, messages: &[AgentMessage]) -> String {
    if messages.is_empty() {
        return prompt.to_string();
    }
    let mut out = String::from("## Handoff from upstream steps\n");
    for m in messages {
        // Prefer the compact `HandoffPackage` JSON payload (summary + commit
        // reference + artifact refs); fall back to raw text for `plan`/`note`
        // kinds that don't use the package shape.
        let rendered = match serde_json::from_str::<HandoffPackage>(&m.payload) {
            Ok(pkg) => {
                let mut s = format!("- summary: {}\n", pkg.summary.trim());
                if let Some(sha) = pkg.commit_sha.as_deref() {
                    s.push_str(&format!("- commit: `{}`\n", sha));
                }
                if !pkg.artifacts.is_empty() {
                    s.push_str(&format!("- artifacts: {}\n", pkg.artifacts.join(", ")));
                }
                s
            }
            Err(_) => format!("{}\n", m.payload.trim()),
        };
        out.push_str(&format!(
            "### `{}`: {}\n{}",
            m.from_step_id,
            m.kind.as_str(),
            rendered
        ));
    }
    out.push('\n');
    out.push_str(prompt);
    out
}

/// Stage 13: compute a `BudgetUsage` snapshot from observable run state, for
/// `WorkflowBudget::check`. The caller passes the run's `created_at` unix
/// seconds (parse the RFC3339/ISO stored value), the count of tasks created so
/// far (one per step attempt = one round), and the current tick's unix time.
/// `messages`/`bytes`/`tokens`/`cost`/`repeated_handoffs` are left at 0 by
/// default — the caller sets them when the scheduler can observe them. The
/// `wall_seconds` proxy is `now - created_at`.
/// ponytail: rounds = task attempts is a coarse proxy for loop iterations; fine
/// until the adapter reports per-attempt message/token counts.
pub fn compute_budget_usage(created_at_unix: i64, task_count: u32, now_unix: i64) -> BudgetUsage {
    let wall = if now_unix > created_at_unix {
        (now_unix - created_at_unix) as u64
    } else {
        0
    };
    BudgetUsage {
        rounds: task_count,
        wall_seconds: wall,
        ..Default::default()
    }
}

/// One node in a workflow DAG. `depends_on` lists other step ids that must
/// finish before this step starts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowStep {
    pub id: String,
    pub prompt: String,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub role: WorkflowRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<String>,
    /// Optional placement constraint: pin this step's task to a specific node
    /// (Stage 8: node affinity). `None` lets the scheduler pick any eligible node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_node_id: Option<String>,
    /// Optional exact commit all attempts of this step start from (Stage 8
    /// shared base_commit). Overrides the run-level `base_commit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    /// If `true`, a failed/lost attempt is retried up to `max_attempts`
    /// (Stage 8 lost-step recovery). Side-effectful steps must opt in; the
    /// default (unset) never auto-retries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retryable: Option<bool>,
    /// Max attempts including the first; default 1 (no retry).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,
    /// Stage 13 plan expansion: when set on an Architect step, the
    /// architect's emitted plan (YAML/JSON) ends a run in `PlanReady`, and the
    /// plan is expanded into new steps on approval
    /// (`POST /v1/workflow-runs/{id}/approve-plan`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expandable: Option<bool>,
}

/// A reusable workflow definition (the DAG).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowTemplate {
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub steps: Vec<WorkflowStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<WorkflowBudget>,
    #[serde(default)]
    pub created_at: String,
}

impl WorkflowTemplate {
    /// Parse a template from YAML (Stage 8 convenience; the control plane also
    /// accepts YAML bodies on `POST /v1/workflows`).
    pub fn from_yaml(s: &str) -> Result<Self, serde_saphyr::Error> {
        serde_saphyr::from_str(s)
    }

    /// Plan 1.9 (#17): read a workflow from a `.agentgrid/workflows/*.yaml` file
    /// (or any path) with strict schema + DAG validation, returning the first
    /// human-readable violation as a `String`. When `allowed_adapters` is `Some`,
    /// every step whose `adapter` is set must name one of those — so a CI step can
    /// validate against the repo's known adapters.
    pub fn read_workflow_yaml(
        path: &str,
        allowed_adapters: Option<&[String]>,
    ) -> Result<Self, String> {
        let body = std::fs::read_to_string(path).map_err(|e| format!("read {path}: {e}"))?;
        let mut tmpl: WorkflowTemplate =
            serde_saphyr::from_str(&body).map_err(|e| format!("yaml parse {path}: {e}"))?;
        if tmpl.id.is_empty() {
            tmpl.id = "__from_yaml__".into();
        }
        if tmpl.name.trim().is_empty() {
            return Err(format!("{path}: workflow has no name"));
        }
        if tmpl.steps.is_empty() {
            return Err(format!("{path}: workflow declares no steps"));
        }
        for (i, s) in tmpl.steps.iter().enumerate() {
            if s.id.trim().is_empty() {
                return Err(format!("{path}: step {i} has no id"));
            }
            if s.prompt.trim().is_empty() {
                return Err(format!("{path}: step `{}` has no prompt", s.id));
            }
            if let Some(adapter) = s.adapter.as_deref() {
                if adapter.trim().is_empty() {
                    return Err(format!("{path}: step `{}` declares an empty adapter", s.id));
                }
                if let Some(allowed) = allowed_adapters {
                    if !allowed.iter().any(|a| a == adapter) {
                        return Err(format!(
                            "{path}: step `{}` names unknown adapter `{adapter}` (allowed: {})",
                            s.id,
                            allowed.join(", ")
                        ));
                    }
                }
            }
        }
        tmpl.validate_dag()?;
        Ok(tmpl)
    }

    /// Validate the step graph is a well-formed DAG (ADR 0004). Returns the
    /// first structural violation as a named error string, or `Ok(())`.
    /// Checks: unique ids, no self-dep, no orphan dep, acyclic.
    pub fn validate_dag(&self) -> Result<(), String> {
        let mut ids: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for s in &self.steps {
            if !ids.insert(s.id.as_str()) {
                return Err(format!("duplicate step id: {}", s.id));
            }
        }
        let known: std::collections::HashSet<&str> =
            self.steps.iter().map(|s| s.id.as_str()).collect();
        for s in &self.steps {
            for dep in &s.depends_on {
                if dep == &s.id {
                    return Err(format!("self-dependency: {}", s.id));
                }
                if !known.contains(dep.as_str()) {
                    return Err(format!("unknown dependency {dep} on step {}", s.id));
                }
            }
        }
        // Acyclic via DFS colour-mark (white/gray/black). A gray revisit = cycle.
        let adj: std::collections::HashMap<&str, &Vec<String>> = self
            .steps
            .iter()
            .map(|s| (s.id.as_str(), &s.depends_on))
            .collect();
        let mut color: std::collections::HashMap<&str, u8> = std::collections::HashMap::new(); // 0=white,1=gray,2=black
        for s in &self.steps {
            if color.get(s.id.as_str()).copied().unwrap_or(0) != 0 {
                continue;
            }
            let mut stack: Vec<(&str, usize)> = vec![(s.id.as_str(), 0)];
            while let Some(&(node, i)) = stack.last() {
                let deps = adj[node];
                if i == 0 {
                    color.insert(node, 1);
                }
                if i < deps.len() {
                    let next = deps[i].as_str();
                    stack.last_mut().unwrap().1 += 1;
                    let c = color.get(next).copied().unwrap_or(0);
                    if c == 1 {
                        return Err(format!("cycle detected via {node} -> {next}"));
                    }
                    if c == 0 {
                        stack.push((next, 0));
                    }
                } else {
                    color.insert(node, 2);
                    stack.pop();
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_tmp(name: &str, content: &str) -> String {
        let p =
            std::env::temp_dir().join(format!("ag-wf-yaml-{name}-{}.yaml", uuid::Uuid::new_v4()));
        std::fs::write(&p, content).unwrap();
        p.to_string_lossy().into_owned()
    }

    #[test]
    fn read_workflow_yaml_parses_a_valid_file() {
        let path = write_tmp(
            "ok",
            r#"
name: ci-fix
steps:
  - id: plan
    prompt: design the fix
    role: architect
    adapter: mock
  - id: work
    prompt: apply it
    depends_on: [plan]
    role: worker
    adapter: mock
"#,
        );
        let allowed = vec!["mock".to_string()];
        let tmpl = WorkflowTemplate::read_workflow_yaml(&path, Some(&allowed)).unwrap();
        assert_eq!(tmpl.name, "ci-fix");
        assert_eq!(tmpl.steps.len(), 2);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn read_workflow_yaml_rejects_invalid_yaml() {
        let path = write_tmp("bad", "name: ci\nsteps: [ this is not valid yaml ");
        let err = WorkflowTemplate::read_workflow_yaml(&path, None).unwrap_err();
        assert!(err.contains("yaml parse"), "err: {err}");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn read_workflow_yaml_rejects_unknown_adapter() {
        let path = write_tmp(
            "unknown",
            r#"
name: ci
steps:
  - id: work
    prompt: do
    adapter: bogus-adapter
"#,
        );
        let allowed = vec!["mock".to_string(), "claude".to_string()];
        let err = WorkflowTemplate::read_workflow_yaml(&path, Some(&allowed)).unwrap_err();
        assert!(
            err.contains("unknown adapter `bogus-adapter`"),
            "err: {err}"
        );
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn read_workflow_yaml_rejects_cycle_and_missing_prompt() {
        let p = write_tmp(
            "cycle",
            r#"
name: ci
steps:
  - id: a
    prompt: do
    depends_on: [b]
  - id: b
    prompt: do
    depends_on: [a]
"#,
        );
        let err = WorkflowTemplate::read_workflow_yaml(&p, None).unwrap_err();
        assert!(err.contains("cycle"), "err: {err}");
        std::fs::remove_file(&p).ok();

        // The deserializer rejects a missing `prompt` at parse time before the
        // schema check runs — the error must still name `prompt`.
        let p = write_tmp("noprompt", "name: ci\nsteps:\n  - id: a\n");
        let err = WorkflowTemplate::read_workflow_yaml(&p, None).unwrap_err();
        assert!(err.contains("prompt"), "err: {err}");
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn yaml_round_trips_to_template() {
        let yaml = r#"
name: demo
steps:
  - id: plan
    prompt: plan it
    role: architect
  - id: work
    prompt: do it
    depends_on: [plan]
    role: worker
"#;
        let t = WorkflowTemplate::from_yaml(yaml).expect("yaml parses");
        assert_eq!(t.name, "demo");
        assert_eq!(t.steps.len(), 2);
        assert_eq!(t.steps[0].id, "plan");
        assert_eq!(t.steps[1].depends_on, vec!["plan".to_string()]);
        // Re-serialize to JSON to prove serde compatibility with the API shape.
        let json = serde_json::to_string(&t).unwrap();
        let back: WorkflowTemplate = serde_json::from_str(&json).unwrap();
        assert_eq!(back.name, t.name);
    }

    fn tmpl(steps: &[(&str, &[&str])]) -> WorkflowTemplate {
        WorkflowTemplate {
            id: "t".into(),
            name: "x".into(),
            created_at: "".into(),
            budget: None,
            steps: steps
                .iter()
                .map(|(id, deps)| WorkflowStep {
                    id: (*id).into(),
                    prompt: "".into(),
                    role: WorkflowRole::Worker,
                    depends_on: deps.iter().map(|s| (*s).to_string()).collect(),
                    adapter: None,
                    requested_node_id: None,
                    base_commit: None,
                    retryable: None,
                    max_attempts: None,
                    expandable: None,
                })
                .collect(),
        }
    }

    #[test]
    fn validate_dag_accepts_simple_chain() {
        assert!(
            tmpl(&[("plan", &[]), ("work", &["plan"]), ("verify", &["work"])])
                .validate_dag()
                .is_ok()
        );
    }

    #[test]
    fn validate_dag_accepts_parallel_fan_out() {
        assert!(
            tmpl(&[("a", &[]), ("b", &["a"]), ("c", &["a"]), ("d", &["b", "c"])])
                .validate_dag()
                .is_ok()
        );
    }

    #[test]
    fn budget_check_no_breach_when_unset_or_within() {
        // No ceiling set => unbounded, never breaches.
        let b = WorkflowBudget::default();
        assert_eq!(
            b.check(&BudgetUsage {
                messages: 999,
                ..Default::default()
            }),
            None
        );
        // Within all set ceilings.
        let b = WorkflowBudget {
            max_messages: Some(10),
            max_tokens: Some(5000),
            max_repeated_handoffs: Some(3),
            ..Default::default()
        };
        let u = BudgetUsage {
            messages: 10,
            tokens: 4999,
            repeated_handoffs: 3,
            ..Default::default()
        };
        assert_eq!(
            b.check(&u),
            None,
            "equal-to-limit is NOT a breach (strict >)"
        );
    }

    #[test]
    fn budget_check_reports_first_breach() {
        let b = WorkflowBudget {
            max_messages: Some(5),
            max_rounds: Some(2),
            max_repeated_handoffs: Some(3),
            ..Default::default()
        };
        // Only max_messages is over.
        let u = BudgetUsage {
            messages: 6,
            rounds: 1,
            repeated_handoffs: 1,
            ..Default::default()
        };
        let breach = b.check(&u).expect("max_messages breached");
        assert_eq!(breach.field, "max_messages");
        assert_eq!(breach.limit, 5);
        assert_eq!(breach.observed, 6);
        // Circuit breaker trips on repeated handoffs over threshold.
        let u = BudgetUsage {
            messages: 1,
            rounds: 1,
            repeated_handoffs: 4,
            ..Default::default()
        };
        let breach = b.check(&u).expect("circuit tripped");
        assert_eq!(breach.field, "max_repeated_handoffs");
        assert_eq!(breach.observed, 4);
    }

    #[test]
    fn budget_round_trips_in_template_yaml() {
        let yaml = r#"
name: looped
budget:
  max_messages: 10
  max_rounds: 5
  max_repeated_handoffs: 3
steps:
  - id: a
    prompt: hi
    role: architect
"#;
        let t = WorkflowTemplate::from_yaml(yaml).expect("yaml parses");
        let b = t.budget.clone().expect("budget present");
        assert_eq!(b.max_messages, Some(10));
        assert_eq!(b.max_rounds, Some(5));
        assert_eq!(b.max_repeated_handoffs, Some(3));
        assert!(b.max_tokens.is_none(), "unset ceilings stay unset");
        // Re-serialize to JSON and back.
        let json = serde_json::to_string(&t).unwrap();
        let back: WorkflowTemplate = serde_json::from_str(&json).unwrap();
        assert_eq!(back.budget, t.budget);
    }

    #[test]
    fn compute_budget_usage_wall_and_rounds_proxy() {
        // Wall is now - created_at; rounds = task attempts.
        let u = compute_budget_usage(1000, 4, 1015);
        assert_eq!(u.wall_seconds, 15);
        assert_eq!(u.rounds, 4);
        assert_eq!(u.messages, 0, "messages proxy not yet observed");
        // Negative delta clamps to 0 (clock skew / badly set created_at).
        assert_eq!(compute_budget_usage(2000, 1, 1999).wall_seconds, 0);
        // Feeding that usage into a budget with a tight wall_seconds ceiling
        // trips at the proxy boundary.
        let b = WorkflowBudget {
            max_wall_seconds: Some(10),
            ..Default::default()
        };
        assert!(b.check(&compute_budget_usage(1000, 1, 1015)).is_some());
        assert!(b.check(&compute_budget_usage(1000, 1, 1009)).is_none());
    }

    #[test]
    fn ratify_l4_schedule_requires_budget_and_passes_lower_autonomy() {
        // A template with no budget: l4 schedule is refused (fail-closed),
        // lower autonomy passes.
        let no_budget = WorkflowTemplate {
            id: "t".into(),
            name: "x".into(),
            steps: vec![],
            budget: None,
            created_at: "".into(),
        };
        assert!(ratify_l4_schedule(&no_budget, "l4").is_err());
        assert!(ratify_l4_schedule(&no_budget, "l2").is_ok());
        assert!(ratify_l4_schedule(&no_budget, "l0").is_ok());
        // A template with a budget: l4 schedule is ratified.
        let with_budget = WorkflowTemplate {
            id: "t".into(),
            name: "x".into(),
            steps: vec![],
            budget: Some(WorkflowBudget {
                max_rounds: Some(5),
                ..Default::default()
            }),
            created_at: "".into(),
        };
        assert!(ratify_l4_schedule(&with_budget, "l4").is_ok());
    }

    #[test]
    fn parse_plan_steps_yaml_and_json_round_trip() {
        // YAML plan (one worker, one verifier depending on it).
        let yaml = "\
- id: w
  prompt: do work
  role: worker
- id: v
  prompt: verify
  depends_on: [w]
  role: verifier
";
        let steps = parse_plan_steps(yaml).expect("yaml plan parses");
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].id, "w");
        assert_eq!(steps[0].role, WorkflowRole::Worker);
        assert_eq!(steps[1].depends_on, vec!["w".to_string()]);
        assert_eq!(steps[1].role, WorkflowRole::Verifier);
        // JSON array form parses the same.
        let json = r#"[{"id":"a","prompt":"p","role":"worker"}]
"#;
        let s = parse_plan_steps(json).expect("json plan parses");
        assert_eq!(s[0].id, "a");
        // Empty plan is rejected.
        assert!(parse_plan_steps("").is_err());
        assert!(parse_plan_steps("[]").is_err());
        // Cyclic plan is rejected (validate_dag runs on the parsed steps).
        let cyc = "\
- id: a
  role: worker
  depends_on: [b]
- id: b
  role: worker
  depends_on: [a]
";
        assert!(parse_plan_steps(cyc).is_err());
    }

    #[test]
    fn render_handoff_block_injects_typed_messages_and_passes_when_empty() {
        // No messages => prompt unchanged.
        let out_empty = render_handoff_block("do work", &[]);
        assert_eq!(out_empty, "do work");
        // One output + one note => ordered block prepended.
        let msgs = vec![
            AgentMessage {
                from_step_id: "arch".into(),
                to_step_id: "*".into(),
                kind: AgentMessageKind::Output,
                payload: "summary: designed approach".into(),
            },
            AgentMessage {
                from_step_id: "w1".into(),
                to_step_id: "verifier".into(),
                kind: AgentMessageKind::Note,
                payload: "note: edge case X".into(),
            },
        ];
        let out = render_handoff_block("do work", &msgs);
        assert!(out.starts_with("## Handoff from upstream steps\n"));
        assert!(out.contains("### `arch`: output"));
        assert!(out.contains("summary: designed approach"));
        assert!(out.contains("### `w1`: note"));
        assert!(out.ends_with("do work"), "original prompt kept at the tail");
    }

    #[test]
    fn handoff_payload_references_commit_and_artifacts_not_transcripts() {
        // A HandoffPackage payload is a compact structured reference (summary +
        // commit_sha + artifact refs), never a transcript.
        let p = build_handoff_payload(
            "designed approach",
            Some("deadbeef"),
            &["art-1".to_string()],
        );
        let parsed: HandoffPackage = serde_json::from_str(&p).unwrap();
        assert_eq!(parsed.summary, "designed approach");
        assert_eq!(parsed.commit_sha.as_deref(), Some("deadbeef"));
        assert_eq!(parsed.artifacts, vec!["art-1"]);
        assert!(!p.contains("transcript"));
        // render_handoff_block unpacks the package fields, not the raw JSON.
        let m = AgentMessage {
            from_step_id: "arch".into(),
            to_step_id: "*".into(),
            kind: AgentMessageKind::Output,
            payload: p,
        };
        let out = render_handoff_block("do work", &[m]);
        assert!(out.contains("### `arch`: output"));
        assert!(out.contains("- summary: designed approach"));
        assert!(out.contains("- commit: `deadbeef`"));
        assert!(out.contains("- artifacts: art-1"));
    }

    #[test]
    fn agent_message_kind_round_trips_snake_case() {
        for k in [
            AgentMessageKind::Output,
            AgentMessageKind::Plan,
            AgentMessageKind::Note,
        ] {
            let s = k.as_str();
            assert_eq!(s.parse::<AgentMessageKind>().unwrap(), k);
        }
        assert!("bogus".parse::<AgentMessageKind>().is_err());
    }

    #[test]
    fn validate_dag_rejects_duplicate_ids() {
        let e = tmpl(&[("a", &[]), ("a", &[])]).validate_dag().unwrap_err();
        assert!(e.contains("duplicate step id"));
    }

    #[test]
    fn validate_dag_rejects_self_dep() {
        let e = tmpl(&[("a", &["a"])]).validate_dag().unwrap_err();
        assert!(e.contains("self-dependency"));
    }

    #[test]
    fn validate_dag_rejects_orphan_dep() {
        let e = tmpl(&[("a", &["nope"])]).validate_dag().unwrap_err();
        assert!(e.contains("unknown dependency nope"));
    }

    #[test]
    fn validate_dag_rejects_direct_cycle() {
        let e = tmpl(&[("a", &["b"]), ("b", &["a"])])
            .validate_dag()
            .unwrap_err();
        assert!(e.contains("cycle detected"));
    }

    #[test]
    fn validate_dag_rejects_transitive_cycle() {
        let e = tmpl(&[("a", &["c"]), ("b", &["a"]), ("c", &["b"])])
            .validate_dag()
            .unwrap_err();
        assert!(e.contains("cycle detected"));
    }

    #[test]
    fn assembly_architect_prompt_carries_goal_adapter_and_contract() {
        let p = assembly_architect_prompt("build a blog", "claude");
        assert!(p.contains("build a blog"), "goal must travel");
        assert!(p.contains("claude"), "default adapter must travel");
        assert!(p.contains("depends_on"), "contract shape must be stated");
        assert!(
            p.contains("collect"),
            "must reserve collection to the system"
        );
    }

    #[test]
    fn assembly_collector_prompt_is_nonempty_and_merge_scoped() {
        let p = assembly_collector_prompt();
        assert!(p.contains("merged"), "collector starts from merged tree");
    }

    #[test]
    fn front_gate_verdicts_are_machine_readable() {
        use super::{assembly_front_gate_prompt, parse_front_verdict, FrontVerdict};
        assert!(assembly_front_gate_prompt("build x").contains("NEED_INFO"));
        assert_eq!(
            parse_front_verdict("SUFFICIENT: build x, tests must pass"),
            FrontVerdict::Sufficient("build x, tests must pass".into())
        );
        assert_eq!(
            parse_front_verdict("SEARCH_CODE: where is auth handled"),
            FrontVerdict::SearchCode("where is auth handled".into())
        );
        assert_eq!(
            parse_front_verdict("SEARCH_WEB: current rust version"),
            FrontVerdict::SearchWeb("current rust version".into())
        );
        assert_eq!(
            parse_front_verdict("NEED_INFO: which database?"),
            FrontVerdict::NeedInfo("which database?".into())
        );
        // A model that ignores the protocol must not wedge the pipeline.
        assert!(matches!(
            parse_front_verdict("Just do it"),
            FrontVerdict::Sufficient(_)
        ));
    }

    #[test]
    fn front_and_verifier_prompts_carry_the_goal() {
        assert!(assembly_front_prompt("build a blog").contains("build a blog"));
        let v = assembly_verifier_prompt("build a blog");
        assert!(v.contains("build a blog"));
        assert!(v.contains("APPROVE"));
        assert!(v.contains("depends_on"));
        let m = assembly_monitor_prompt("blog", "w1", "t1", 2, 90, "writing files");
        assert!(m.contains("blog"));
        assert!(m.contains("w1"));
        assert!(m.contains("OK:"));
        assert!(m.contains("90s"));
    }

    #[test]
    fn retry_verdict_is_strict_and_fail_closed() {
        assert_eq!(
            parse_retry_verdict("RETRY: rewrite the parser first"),
            RetryVerdict::Retry("rewrite the parser first".into())
        );
        assert_eq!(
            parse_retry_verdict("abort: credentials missing"),
            RetryVerdict::Abort("credentials missing".into())
        );
        assert_eq!(parse_retry_verdict("looks fine"), RetryVerdict::Unclear);
        assert_eq!(parse_retry_verdict("RETRY:"), RetryVerdict::Unclear);
        assert_eq!(
            parse_retry_verdict("OK: still progressing"),
            RetryVerdict::Healthy
        );
        assert_eq!(parse_retry_verdict("healthy: fine"), RetryVerdict::Healthy);
    }

    #[test]
    fn assembly_request_watchdog_default_is_one_hundred() {
        let req: AssemblyRequest = serde_json::from_str(r#"{"goal":"x"}"#).unwrap();
        assert_eq!(req.watchdog_after, 100);
        assert!(!req.post_merge_review);
    }

    #[test]
    fn adapter_env_validation_allows_models_and_denies_credentials() {
        let mut ok = std::collections::BTreeMap::new();
        ok.insert("AIDER_MODEL".into(), "openai/gpt-4o".into());
        ok.insert("MODEL".into(), "x/y".into());
        assert!(super::super::validate_adapter_env_overrides(&ok).is_ok());

        let mut bad = std::collections::BTreeMap::new();
        bad.insert("OPENAI_API_KEY".into(), "sk-secret".into());
        assert!(super::super::validate_adapter_env_overrides(&bad).is_err());

        let mut bad2 = std::collections::BTreeMap::new();
        bad2.insert("HTTP_PROXY".into(), "http://x".into());
        assert!(super::super::validate_adapter_env_overrides(&bad2).is_err());
        assert_eq!(super::super::model_env_key("codex"), "CODEX_MODEL");
    }

    #[test]
    fn default_assembly_budget_bounds_rounds_and_wall() {
        let b = default_assembly_budget();
        assert_eq!(b.max_rounds, Some(50));
        assert_eq!(b.max_wall_seconds, Some(4 * 3600));
    }

    #[test]
    fn assembly_request_defaults_are_manual_and_minimal() {
        let r: AssemblyRequest = serde_json::from_str(r#"{"goal":"x"}"#).unwrap();
        assert_eq!(r.goal, "x");
        assert!(!r.auto_approve_plan, "autopilot is opt-in");
        assert!(r.adapter.is_none());
        assert!(r.budget.is_none());
        assert!(!r.github_push);
        let back = serde_json::to_string(&r).unwrap();
        assert!(back.contains("\"goal\":\"x\""));
    }
}

/// One execution of a template.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowRun {
    pub id: String,
    pub template_id: String,
    pub status: WorkflowRunStatus,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    /// Shared JSON context passed to every step (optional).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// Target repository the step tasks run against (optional; v1: whole run).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// Shared base_commit for every step's attempts (Stage 8): parallel workers
    /// of one run start from the same commit. `None` => each task branches from
    /// its repository `default_branch`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    /// Project assembly run options (see `CreateWorkflowRunRequest`).
    #[serde(default)]
    pub auto_approve_plan: bool,
    #[serde(default)]
    pub github_push: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_issue: Option<i64>,
    #[serde(default)]
    pub github_create: bool,
    /// One-button assembly (`POST /v1/assembly`): the run owns an ephemeral
    /// architect template and gets a system-appended collector step on plan
    /// approval. Manual runs carry false.
    #[serde(default)]
    pub assembly: bool,
    /// Default adapter for expanded steps when a plan step omits one
    /// (assembly runs; legacy runs carry None → activation falls back to
    /// `"mock"` as before).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<String>,
    /// Cheap "front door" model: normalises the incoming goal before the
    /// architect plans, and decides hard retries after the deterministic
    /// budget is spent. `None` = inherit the run adapter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub front_adapter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub front_model: Option<String>,
    /// Smart "brain" model: writes the plan and checks the assembled result.
    /// `None` = inherit the run adapter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brain_adapter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brain_model: Option<String>,
    /// Executor model for worker steps. `None` = global worker default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_model: Option<String>,
    /// Deterministic retries before asking the front model to decide.
    /// `0` disables the model-driven escalation.
    #[serde(default)]
    pub watchdog_after: u32,
    /// Append a smart verifier after the collector. Its verdict can emit a
    /// repair plan that is dispatched back to the workers.
    #[serde(default)]
    pub post_merge_review: bool,
    /// Node + ACP session of the brain's architect attempt. The verifier is
    /// the same actor on the same node/session, not a fresh model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brain_node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brain_acp_session_id: Option<String>,
    /// How often the cheap front model checks running worker steps for
    /// stalls/problems. `0` = no proactive monitoring (failure-driven only).
    #[serde(default)]
    pub monitor_interval_secs: u64,
}

/// A step instance inside a run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowStepRun {
    pub id: String,
    pub run_id: String,
    pub step_id: String,
    pub prompt: String,
    pub depends_on: Vec<String>,
    pub role: WorkflowRole,
    pub adapter: Option<String>,
    /// Optional placement constraint (Stage 8): node this step's task is pinned to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_node_id: Option<String>,
    /// Exact commit this step's attempts start from (Stage 8), if pinned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    /// Retryable step? (Stage 8 lost-step recovery.)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retryable: Option<bool>,
    /// Max attempts including the first (Stage 8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,
    /// Stage 13 plan expansion flag (mirrors `WorkflowStep.expandable`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expandable: Option<bool>,
    /// Attempts made so far for this step (Stage 8).
    #[serde(default)]
    pub attempts: u32,
    pub status: WorkflowStepStatus,
    pub created_at: String,
    /// Stage 11.6 follow-up: step timing for the span waterfall (set by
    /// `set_step_status` when the step transitions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    /// Set while a cheap front-model task decides whether a failed step
    /// should be retried (hybrid watchdog).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub triage_task_id: Option<String>,
    /// Number of repair rounds already produced by the post-merge verifier.
    #[serde(default)]
    pub repair_round: u32,
    /// Set while a cheap front-model health-check task runs for this step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitor_task_id: Option<String>,
    /// Last time the front model was asked to check this step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_monitored_at: Option<String>,
}

/// Request body for `POST /v1/workflows` — define a template.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateWorkflowRequest {
    pub name: String,
    pub steps: Vec<WorkflowStep>,
    /// Default shared context JSON for runs of this template (optional).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// Stage 13 Loop Engineering: optional budget + circuit breaker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<WorkflowBudget>,
}

/// Request body for `POST /v1/workflows/{id}/runs`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateWorkflowRunRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// Target repository for the step tasks (optional; defaults to none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// Shared base_commit for every step (optional; Stage 8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    /// Project assembly: skip the `PlanReady` human approval — an expandable
    /// architect's plan auto-expands on the next tick. Default off (a human
    /// approves). The plan still parses fail-closed; an unparseable plan
    /// keeps the run `PlanReady` and only warns.
    #[serde(default)]
    pub auto_approve_plan: bool,
    /// Project assembly: write-back target inherited by collector steps —
    /// on success the collector pushes the assembled project to `github_repo`
    /// (creating it first when `github_create` is set). Other roles ignore it.
    #[serde(default)]
    pub github_push: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_issue: Option<i64>,
    #[serde(default)]
    pub github_create: bool,
}

/// Request body for `POST /v1/assembly` — the one-button entry: a goal plus
/// assembly options. The server builds an ephemeral template (one expandable
/// architect step), starts a run, and returns it; the usual workflow
/// machinery (ticks, approvals unless opted out, collector, write-back)
/// carries it from there.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AssemblyRequest {
    /// Apply the registered project's publication mode and approval policy.
    /// The default targets its main branch. No PR or repository creation.
    #[serde(default)]
    pub auto_push: bool,
    /// The goal in free text (required, non-empty, capped like a prompt).
    #[serde(default)]
    pub goal: String,
    /// Target repository for the step tasks (optional; none = plain-dir
    /// assembly with scaffold init).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// Agent adapter for the architect and (by default) every expanded step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<String>,
    /// Shared base_commit for every step (optional; Stage 8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    /// Optional run context JSON.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// Skip the `PlanReady` human approval (default off).
    #[serde(default)]
    pub auto_approve_plan: bool,
    /// Optional budget. When `auto_approve_plan` is set and no budget is
    /// given, the server stamps a conservative default budget so an
    /// unattended run cannot iterate forever.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<WorkflowBudget>,
    /// Write-back target inherited by the auto-appended collector step.
    #[serde(default)]
    pub github_push: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_issue: Option<i64>,
    #[serde(default)]
    pub github_create: bool,
    /// Cheap model that normalises the goal and decides hard retries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub front_adapter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub front_model: Option<String>,
    /// Smart model that plans and verifies. Any adapter is allowed; the
    /// provider/model is chosen by the operator (per-task env or opencode
    /// override).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brain_adapter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brain_model: Option<String>,
    /// Executor model. `None` = global worker model / node default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_model: Option<String>,
    /// Deterministic retries before escalating to the front model. 0 = off.
    #[serde(default = "default_watchdog_after")]
    pub watchdog_after: u32,
    /// Run the smart verifier after the collector; a rejection emits a repair
    /// plan that is dispatched back to workers.
    #[serde(default)]
    pub post_merge_review: bool,
    /// Proactive front-model health checks for running workers. `0` = off.
    #[serde(default)]
    pub monitor_interval_secs: u64,
}

/// Default number of deterministic retries before the front model is asked
/// to decide. Set explicitly by the caller; 0 disables escalation.
pub fn default_watchdog_after() -> u32 {
    100
}

/// Conservative default budget stamped onto auto-approved assembly runs that
/// arrive without one: 50 step-rounds, 4h wall clock. Explicit budgets
/// always win; manual (non-auto) assembly gets none.
pub fn default_assembly_budget() -> WorkflowBudget {
    WorkflowBudget {
        max_messages: None,
        max_rounds: Some(50),
        max_bytes: None,
        max_tokens: None,
        max_cost_cents: None,
        max_wall_seconds: Some(4 * 3600),
        max_repeated_handoffs: None,
    }
}

/// Compose the architect prompt for an assembly run: the operator's goal plus
/// the machine-plan contract (`parse_plan_steps` shape). Pure and
/// unit-tested; the E2E plan-stub speaks the same contract.
pub fn assembly_architect_prompt(goal: &str, adapter: &str) -> String {
    format!(
        "Goal: {goal}\n\
         \n\
         You are the architect of an automated assembly run. Decompose the goal \
         into worker steps and output ONE machine-readable plan and nothing else.\n\
         \n\
         Output exactly one fenced block, using the opening fence ` ```plan `\
         and a closing ` ``` `; put only the YAML array inside it. Do not use\
         a `yaml` fence or add text outside the block.\n\
         Plan format (YAML array, one item per step):\n\
         - id: unique step id ([a-z0-9-] characters, e.g. w1)\n\
         - prompt: use a YAML literal block (|). Start with Task: followed by a short public English action title (max 70 ASCII characters, no secrets, URLs or brackets). On subsequent lines give the self-contained instructions, files to write and acceptance criteria.\n\
         - depends_on: [ids that must succeed first] (may be [])\n\
         - role: worker (default) or verifier for a checking step\n\
         - adapter: omit to use \"{adapter}\"\n\
         \n\
         Rules:\n\
         - list steps in integration order, prerequisites first. The collector integrates in this \
         order regardless of completion time. A requested commit or push order does not require \
         sequential execution. Keep explicit execution order and actual prerequisites in depends_on;\n\
         - schedule independent work in parallel, with up to four workers per wave. \
         Use depends_on: [] for independent roots. Checklist numbering alone does not impose order. \
         Check every edge: which output is consumed, which edits would conflict, or what explicit \
         execution constraint requires waiting? Remove all other edges. For example, storage tests, \
         gateway fixtures and dashboard benchmarks can start together after a common prerequisite. \
         Split independent UI work from API integration when useful;\n\
         - keep edits disjoint. If several tasks need the same checklist updated, assign all its \
         updates to one final worker depending on those tasks. Tell the other workers to leave \
         the checklist untouched. Do not split a small task just to fill slots;\n\
         - for a small documentation-only change use one worker with a source-to-output check. \
         The system will collect it and apply project settings. Avoid redundant reviews and builds;\n\
         - workers edit and test files only. The host commits changes and publishes \
         the result according to project settings. Do not ask workers to \
         commit, push or configure remotes;\n\
         - dependencies must be acyclic; every referenced id must exist;\n\
         - do NOT add a final merge/collect step: the system appends collection automatically."
    )
}

/// Prompt for the system-appended collector step: upstream outputs are
/// already merged into its worktree by the node before the agent runs.
pub fn assembly_collector_prompt() -> String {
    "Assemble: upstream worker outputs are already merged into this worktree. \
     Verify the tree is coherent and complete (every part present, no conflicts \
     left over), fix anything incoherent, and finish cleanly. Do not drop any part. \
     Inspect git diff agentgrid-base HEAD when available. For documentation-only changes \
     verify content and links without compiling the project unless requested. \
     Report changed and removed paths, checks performed and any limitations."
        .to_string()
}

/// Prompt for the cheap front step. It normalises the operator goal into a
/// self-contained brief; its output reaches the architect through the typed
/// handoff mailbox.
pub fn assembly_front_prompt(goal: &str) -> String {
    format!(
        "Normalise this build request for a planning agent. Restate the goal \
         precisely, list acceptance criteria and constraints, and name the \
         parts that can be built in parallel. Do not implement anything and \
         do not emit a plan. The checkout is read-only. Git commits and pushes \
         are handled by the host. Preserve requested execution order. Request: {goal}"
    )
}

/// Prompt for the front model. It answers requests that need no project work;
/// only build/change requests continue to assembly, while repository/web facts
/// are researched first and genuinely incomplete requests are clarified.
pub fn assembly_front_gate_prompt(goal: &str) -> String {
    format!(
        "You are a read-only request classifier for a project chat. Never execute \
         commands, edit files, implement a request, commit or push. Only return a verdict. \
         The host handles Git and publication after review. Missing write access or a \
         remote in this checkout is expected and never requires user clarification. \
         First decide whether \
         the latest user request can be answered directly from the conversation \
         without inspecting or changing the repository, using web research, or \
         planning implementation work. Greetings, thanks, ordinary questions, \
         and simple explanations should be answered directly. For a direct \
         answer, reply with EXACTLY one first line:\n\
         ANSWER: <concise natural-language answer>\n\
         If the user asks for repository facts, reply with:\n\
         SEARCH_CODE: <what to look up in the repository>\n\
         If current external facts are needed, reply with:\n\
         SEARCH_WEB: <what to look up on the web>\n\
         If the user asks to build, change, or investigate the project, reply \
         with one of these machine-readable verdicts:\n\
         SUFFICIENT: <self-contained brief, acceptance criteria, constraints>\n\
         NEED_INFO: <one precise question for the user>\n\
         A direct instruction to proceed with previously discussed work, including \
         doing plan items in order with commits and pushes, requires SUFFICIENT when \
         the history identifies the work. Preserve order and publication requirements. \
         Use existing research to answer factual questions. Do not send direct-answer \
         requests to planning. Use NEED_INFO only \
         when a project task cannot proceed without a detail only the user can \
         provide. Never write code or a plan in this gate response.\n\
         Request: {goal}"
    )
}

/// A parsed verdict from the front gate. Unknown/unmarked replies are treated
/// as sufficient so a chatty model cannot wedge the pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrontVerdict {
    Answer(String),
    Sufficient(String),
    SearchCode(String),
    SearchWeb(String),
    NeedInfo(String),
}

pub fn parse_front_verdict(text: &str) -> FrontVerdict {
    let trimmed = text.trim();
    let (tag, rest) = match trimmed.split_once(':') {
        Some((a, b)) => (a.trim().to_ascii_uppercase(), b.trim()),
        None => return FrontVerdict::Sufficient(trimmed.to_string()),
    };
    let body = if rest.is_empty() { trimmed } else { rest };
    match tag.as_str() {
        "ANSWER" => FrontVerdict::Answer(body.to_string()),
        "SUFFICIENT" => FrontVerdict::Sufficient(body.to_string()),
        "SEARCH_CODE" => FrontVerdict::SearchCode(body.to_string()),
        "SEARCH_WEB" => FrontVerdict::SearchWeb(body.to_string()),
        "NEED_INFO" => FrontVerdict::NeedInfo(body.to_string()),
        _ => FrontVerdict::Sufficient(trimmed.to_string()),
    }
}

pub fn assembly_code_search_prompt(query: &str) -> String {
    format!(
        "Search the repository for information needed by a planning agent. \
         Do not modify files. Report concrete file paths, symbols and short \
         excerpts with a compact conclusion.\nNeed: {query}"
    )
}

pub fn assembly_web_search_prompt(query: &str) -> String {
    format!(
        "Use your available web/search tools to research the following, then \
         report a short factual summary with sources. Do not modify files.\nNeed: {query}"
    )
}

/// Prompt for the smart post-merge verifier. The same actor that wrote the
/// plan checks the merged result.
pub fn assembly_verifier_prompt(goal: &str) -> String {
    format!(
        "You planned this assembly. Verify the merged worktree against the \
         original goal: {goal}\n\
         Use git diff agentgrid-base HEAD and git show agentgrid-base:<path> in Git worktrees. \
         Check removed sources against the final content when consolidating files. \
         Do not approve if a required check could not be completed.\n\
         If it is complete and coherent, reply APPROVE.\n\
         If not, emit ONLY a machine-readable YAML repair plan (same shape as \
         your original plan: id/prompt/depends_on/role/adapter) describing the \
         worker steps needed to fix it. Do not add a merge step."
    )
}

/// Prompt for a proactive health check of a running worker step. The front
/// model sees only compact status (no transcripts) and returns one verdict.
pub fn assembly_monitor_prompt(
    goal: &str,
    step_id: &str,
    task_id: &str,
    attempts: u32,
    elapsed_secs: i64,
    last_result: &str,
) -> String {
    let tail: String = last_result
        .chars()
        .rev()
        .take(800)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!(
        "You are watching one worker in an automated assembly run.\n\
         Goal: {goal}\n\
         Step: {step_id} (task {task_id}), attempts: {attempts}, running for {elapsed_secs}s.\n\
         Last result tail: {tail}\n\
         Decide whether this worker is making progress. Reply with exactly one line:\n\
         OK: <short reason> | RETRY: <corrected full prompt> | ABORT: <reason>\n\
         Use RETRY only when the worker is stuck or clearly off track; do not restart healthy work."
    )
}

/// Verdict of the cheap front model when a worker exhausted its deterministic
/// retry budget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetryVerdict {
    /// Retry with a (possibly corrected) prompt.
    Retry(String),
    /// Stop: the failure is terminal.
    Abort(String),
    /// The checked step is fine; keep going.
    Healthy,
    /// Unparseable answer — no automatic action.
    Unclear,
}

/// Parse a front-model verdict. Deliberately strict: only a leading
/// `RETRY:` / `ABORT:` line is honoured; anything else fails closed.
pub fn parse_retry_verdict(text: &str) -> RetryVerdict {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    let upper = line.to_ascii_uppercase();
    if upper.starts_with("RETRY:") {
        let body = line
            .split_once(':')
            .map(|(_, b)| b.trim().to_string())
            .unwrap_or_default();
        return if body.is_empty() {
            RetryVerdict::Unclear
        } else {
            RetryVerdict::Retry(body)
        };
    }
    if upper.starts_with("ABORT:") {
        let reason = line
            .split_once(':')
            .map(|(_, b)| b.trim().to_string())
            .unwrap_or_default();
        return if reason.is_empty() {
            RetryVerdict::Unclear
        } else {
            RetryVerdict::Abort(reason)
        };
    }
    if upper.starts_with("OK:") || upper.starts_with("HEALTHY:") {
        return RetryVerdict::Healthy;
    }
    RetryVerdict::Unclear
}

/// `GET /v1/workflow-runs/{id}` response: the run plus its step instances.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowRunWithSteps {
    pub run: WorkflowRun,
    pub steps: Vec<WorkflowStepRun>,
}

/// One step in a workflow projection (Stage 8 ACP plan projection): the live
/// view an external client gets — role, status, placement, the spawned task,
/// the node it is assigned to, and the latest attempt verdict.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepProjection {
    /// Completed or in-flight free route checks and next due time (Unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_wait: Option<RouteWait>,
    pub step_id: String,
    pub role: WorkflowRole,
    pub status: WorkflowStepStatus,
    pub depends_on: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_node_id: Option<String>,
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// Node the step's task is assigned to (None until assigned).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    /// Latest attempt verdict: `succeeded` | `failed` | `running` | `pending`.
    pub verdict: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    /// Stage 11.6 follow-up: step timing for the span waterfall. `started_at`
    /// is set when the step leaves pending for running; `finished_at` on a
    /// terminal transition. None until then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    /// The step's prompt (plan 3.3), from the step run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Commit SHA of the latest attempt, if any — the diff target (plan 3.3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    /// Node publication status and verified patch availability.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publication: Option<serde_json::Value>,
    #[serde(default)]
    pub has_patch: bool,
    /// Latest `result` event text of the step's task, truncated (plan 3.3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteWait {
    pub rounds: i64,
    pub due: i64,
    pub limit: u32,
}

/// Live projection of a workflow run's Loop Engineering budget state: the
/// raw ceiling limits (if any), the observable usage fed to the check, and the
/// first ceiling breach (if the budget is tripped). `None` limits = unbounded.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BudgetSnapshot {
    pub limits: WorkflowBudget,
    pub usage: BudgetUsage,
    pub breach: Option<BudgetBreach>,
}

/// Live projection of a workflow run for external (ACP) clients.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowProjection {
    pub run: WorkflowRun,
    pub steps: Vec<StepProjection>,
    /// Stage 13: budget snapshot for the run's template, if the template
    /// declares a `WorkflowBudget`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<BudgetSnapshot>,
    /// Stage 13 plan approval: the pending machine-readable plan on a
    /// `PlanReady` run (read-only; approve via `/approve-plan`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_plan: Option<String>,
}

/// Stage 13: a scheduled trigger that creates a `WorkflowRun` of a template
/// on a fixed interval (seconds). A schedule carries the autonomy the runs
/// execute under — `l4` is only allowed when the template also declares a
/// command policy + budget (enforced at create time, Stage 13 follow-up: the
/// budget check; this lands the schedule infra).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowSchedule {
    pub id: String,
    pub template_id: String,
    /// Interval between runs in seconds (>=1).
    pub interval_seconds: i64,
    /// Autonomy level for the runs this schedule spawns (`l0`..`l4`).
    #[serde(default = "default_autonomy_l2")]
    pub autonomy: String,
    /// ISO timestamp of the last run this schedule triggered, or empty.
    #[serde(default)]
    pub last_run_at: String,
    /// Whether the schedule is active (false = paused).
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub created_at: String,
}

/// Body for `POST /v1/workflows/{tid}/schedules`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkflowScheduleCreate {
    pub interval_seconds: i64,
    #[serde(default = "default_autonomy_l2")]
    pub autonomy: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_autonomy_l2() -> String {
    "l2".into()
}

/// Stage 13 L4 ratify: an `l4` schedule is a fully-autonomous trigger that can
/// run a workflow with no human in the loop. To keep the loop bounded we gate
/// it on the template having declared a `WorkflowBudget` (catches runaway
/// cost/rounds/wall) — and the node still routes the spawned tasks through the
/// configured command policy (external provider / default fail-closed `Ask`).
/// Returns `Ok(())` when ratify passes, `Err(reason)` otherwise. Non-l4
/// schedules always pass (human can approve the lower-autonomy runs).
/// ponytail: budget presence is the gating observable; the single secret id
/// and command-policy wiring already live on the node, so we don't re-decide
/// them here.
pub fn ratify_l4_schedule(template: &WorkflowTemplate, autonomy: &str) -> Result<(), String> {
    if autonomy != "l4" {
        return Ok(());
    }
    if template.budget.is_none() {
        return Err(
            "l4 schedule requires the template to declare a budget; refuses to create a \
             fully-autonomous trigger with no run budget"
                .to_string(),
        );
    }
    Ok(())
}

fn default_true() -> bool {
    true
}

/// Recognize provider billing failures without copying account details into reports.
pub fn provider_payment_required(payload: &serde_json::Value) -> bool {
    if payload["http_status"] == 402 {
        return true;
    }
    let text = payload["text"].as_str().unwrap_or("").trim_start();
    text.contains("HTTP 402 Payment Required")
        || text.starts_with("HTTP 402 ")
        || text == "HTTP 402"
        || text.starts_with("402 Payment Required")
        || text.strip_prefix("402 ").is_some_and(|body| {
            serde_json::from_str::<serde_json::Value>(body)
                .is_ok_and(|v| v.get("error").is_some())
        })
}

// A project URL returning 404 is not a reason to change models. Require
// provider-specific evidence on an adapter error, never ordinary stderr.
pub fn missing_model_route(payload: &serde_json::Value) -> bool {
    let raw = payload["text"].as_str().unwrap_or("").trim();
    match payload["http_status"].as_u64() {
        Some(404) => {}
        None if raw.starts_with("404 {") || raw.starts_with("HTTP 404 ") => {}
        _ => return false,
    }
    let text = raw.to_ascii_lowercase();
    let body = text
        .find('{')
        .and_then(|i| serde_json::from_str::<serde_json::Value>(&text[i..]).ok());
    let error = body.as_ref().unwrap_or(payload);
    let code = error
        .pointer("/error/code")
        .or_else(|| error.get("code"))
        .or_else(|| payload.get("provider_code"))
        .and_then(|v| v.as_str())
        .map(str::to_ascii_lowercase);
    if matches!(
        code.as_deref(),
        Some("model_not_found" | "deploymentnotfound" | "deployment_not_found")
    ) {
        return true;
    }
    let detail = error
        .get("detail")
        .or_else(|| error.pointer("/error/message"))
        .or_else(|| error.get("message"))
        .and_then(|v| v.as_str())
        .unwrap_or(&text)
        .to_ascii_lowercase();
    (detail.starts_with("function id ")
        && detail.contains("specified function in account")
        && detail.contains("is not found"))
        || (detail.starts_with("model ")
            && (detail.contains("not found") || detail.contains("does not exist")))
        || detail.starts_with("no endpoints found for ")
}
