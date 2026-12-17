//! tasks DTOs. Re-exported from `crate`.

use super::*;
use std::collections::BTreeMap;

/// Per-task model selection for adapters other than opencode. Keys are
/// environment variable names injected into the adapter process; only
/// model/provider-selection keys are allowed. Credentials stay CP-managed
/// (ADR 0029) and can never be supplied by a task creator.
pub fn validate_adapter_env_overrides(env: &BTreeMap<String, String>) -> Result<(), String> {
    for (key, value) in env {
        let upper = key.to_ascii_uppercase();
        if upper.is_empty()
            || !upper.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            || upper.starts_with(|c: char| c.is_ascii_digit())
        {
            return Err(format!("invalid env key: {key}"));
        }
        if ["KEY", "TOKEN", "SECRET", "AUTH", "PASSWORD", "CREDENTIAL"]
            .iter()
            .any(|p| upper.contains(p))
        {
            return Err(format!("credential env keys are not allowed: {key}"));
        }
        // Inline opencode config can embed provider credentials, so it is
        // deliberately NOT allowed here — use `opencode_override` instead.
        if !(upper.ends_with("_MODEL") || upper.ends_with("_BASE_URL") || upper == "MODEL") {
            return Err(format!("env key is not a model/provider setting: {key}"));
        }
        if value.len() > 4096 {
            return Err(format!("env value too long for {key}"));
        }
    }
    Ok(())
}

/// Map a model name to the conventional env key of an adapter. opencode is
/// special-cased by `OpencodeOverride`; unknown adapters get `MODEL` plus the
/// operator's explicit env overrides.
pub fn model_env_key(adapter: &str) -> &'static str {
    match adapter {
        "claude" => "ANTHROPIC_MODEL",
        "codex" => "CODEX_MODEL",
        "aider" => "AIDER_MODEL",
        "dsh" => "AGENTGRID_DSH_MODEL",
        "pi" => "AGENTGRID_PI_MODEL",
        "omp" => "MODEL",
        _ => "MODEL",
    }
}

/// Task lifecycle status (control-plane view of a user request).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Queued,
    Assigned,
    Running,
    Validating,
    Succeeded,
    Failed,
    Cancelled,
}

/// Per-attempt status (one execution of a task on a node).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptStatus {
    Assigned,
    Running,
    Validating,
    Succeeded,
    Failed,
    Cancelled,
    Lost,
}

/// A single streamed event tied to an attempt, with a monotonic `sequence`.
///
/// Hardening P0 item 9: `ingest_id` is the global, monotonic cursor assigned by
/// the control plane at ingest time (ordered across attempts), while
/// `sequence` remains the per-attempt monotonic counter. SSE `id:` /
/// `Last-Event-ID` and the `after_ingest` query use `ingest_id` so a client
/// resuming after a retry never reorders events across attempts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskEvent {
    pub attempt_id: String,
    pub sequence: u64,
    pub r#type: EventType,
    pub payload: serde_json::Value,
    pub created_at: String,
    /// Global monotonic ingest cursor. `#[serde(default)]` keeps pre-0037
    /// serialized events (and old clients) parseable.
    #[serde(default)]
    pub ingest_id: u64,
}

macro_rules! display_snake {
    ($t:ty) => {
        impl std::fmt::Display for $t {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                let s = serde_json::to_value(self)
                    .map_err(|_| std::fmt::Error)?
                    .as_str()
                    .ok_or(std::fmt::Error)?
                    .to_string();
                f.write_str(&s)
            }
        }
    };
}
display_snake!(TaskStatus);
display_snake!(AttemptStatus);
display_snake!(NodeStatus);
display_snake!(EventType);

/// Richer adapter event vocabulary introduced in Stage 3.1. Any unrecognized
/// `kind` string is preserved as `Other(String)` so a future adapter cannot
/// break the pipeline (unknown events become raw logs, never a fatal error).
#[derive(Debug, Clone, PartialEq)]
pub enum EventKind {
    Plan,
    ToolCall,
    ToolResult,
    FileChange,
    PermissionRequest,
    Usage,
    Handoff,
    Cancel,
    Status,
    Log,
    Progress,
    Result,
    Error,
    Other(String),
}

impl Serialize for EventKind {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let v = match self {
            EventKind::Plan => "plan",
            EventKind::ToolCall => "tool_call",
            EventKind::ToolResult => "tool_result",
            EventKind::FileChange => "file_change",
            EventKind::PermissionRequest => "permission_request",
            EventKind::Usage => "usage",
            EventKind::Handoff => "handoff",
            EventKind::Cancel => "cancel",
            EventKind::Status => "status",
            EventKind::Log => "log",
            EventKind::Progress => "progress",
            EventKind::Result => "result",
            EventKind::Error => "error",
            EventKind::Other(o) => o.as_str(),
        };
        s.serialize_str(v)
    }
}

impl<'de> Deserialize<'de> for EventKind {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Ok(match s.as_str() {
            "plan" => EventKind::Plan,
            "tool_call" => EventKind::ToolCall,
            "tool_result" => EventKind::ToolResult,
            "file_change" => EventKind::FileChange,
            "permission_request" => EventKind::PermissionRequest,
            "usage" => EventKind::Usage,
            "handoff" => EventKind::Handoff,
            "cancel" => EventKind::Cancel,
            "status" => EventKind::Status,
            "log" => EventKind::Log,
            "progress" => EventKind::Progress,
            "result" => EventKind::Result,
            "error" => EventKind::Error,
            other => EventKind::Other(other.to_string()),
        })
    }
}

impl EventKind {
    /// Map a 3.1 event kind onto the legacy stored [`EventType`] so the
    /// existing storage/query contract is unchanged.
    pub fn to_event_type(&self) -> EventType {
        match self {
            EventKind::Plan | EventKind::Handoff | EventKind::Status | EventKind::Cancel => {
                EventType::Status
            }
            EventKind::ToolCall | EventKind::ToolResult => EventType::Tool,
            EventKind::FileChange => EventType::Artifact,
            EventKind::PermissionRequest | EventKind::Log => EventType::Stdout,
            EventKind::Usage | EventKind::Progress => EventType::Metric,
            EventKind::Result => EventType::Result,
            EventKind::Error => EventType::Error,
            EventKind::Other(_) => EventType::Stdout,
        }
    }
}

/// Versioned adapter event envelope (Stage 3.1), layered over the stored
/// `TaskEvent`. `raw_ref` optionally points at a content-addressed raw blob
/// when the payload is too large to inline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentEventEnvelope {
    pub version: u8,
    pub kind: EventKind,
    pub payload: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_ref: Option<String>,
}

/// Request to open an agent session for an attempt (Stage 3.2).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateAgentSessionRequest {
    pub adapter: String,
}

/// A single agent execution inside an attempt (Stage 3.2).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSession {
    pub id: String,
    pub attempt_id: String,
    pub adapter: String,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub status: String,
    pub error_code: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CreateTaskRequest {
    pub prompt: String,
    pub repository: String,
    pub adapter: String,
    /// Specialized agent role (programmer/tester/reviewer...). CP resolves it
    /// into the role's system prompt, skills, MCP subset and tool policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_id: Option<i64>,
    /// Which per-role fallback chain this task uses when a model fails.
    /// Defaults to `worker`, or the specialized role's name when `role_id` is
    /// set. Chat turns use `front`, planning/verification steps use `brain`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_role: Option<String>,
    #[serde(default)]
    pub requested_node_id: Option<String>,
    /// Optional per-task timeout in seconds (server default if unset).
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Optional validation command overriding the repository default.
    #[serde(default)]
    pub validation_command: Option<String>,
    /// Optional exact commit the node should check out for the worktree
    /// (Stage 8: shared base_commit). `None` => branch from `default_branch`.
    #[serde(default)]
    pub base_commit: Option<String>,
    /// Optional ACP session id to resume (Stage 11.5). `None` => fresh session.
    #[serde(default)]
    pub parent_acp_session_id: Option<String>,
    /// Plan 2.9 (#20): consensus run. When set (`--consensus N` with
    /// `--models m1,m2,...`), the CP stamps one consensus_group_id across N
    /// tasks (one per adapter), each marked with `consensus_member =
    /// adapter name`. Aggregation on complete collapses the group; SHAs
    /// disagreeing → human-review approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consensus_group_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consensus_member: Option<String>,
    /// Competitor-gap feature (consensus patch review, nitpicker-inspired):
    /// `solve` (default) = N models solve one task, patches compared by SHA;
    /// `review` = N models review one diff, verdicts compared. Review groups
    /// set `review_of` to the task whose changes.patch they judge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consensus_mode: Option<String>,
    /// For `consensus_mode = "review"`: the task id whose changes.patch this
    /// review group judges. `None` for solve groups and independent tasks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_of: Option<String>,
    /// Per-task cost ceilings (autopilot safety): the attempt is killed with
    /// `error_code = "budget_exceeded"` when reported adapter usage passes
    /// either ceiling. `None` = unbounded (budgets still live on workflow
    /// templates). Zero is allowed and means zero tolerance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_cents: Option<u64>,
    /// Hardening P2 item 659: task-level network mode (`none` | `restricted` | `unrestricted`).
    /// Node policy sets max allowed mode; task requests a mode <= node max.
    #[serde(default)]
    pub network_mode: Option<String>,
    /// Optional security profile (e.g. "strict", "default-strict").
    /// When set to a profile ending in "-strict", the task will only be
    /// assigned to nodes with structured permission interception (not wrapper).
    #[serde(default)]
    pub security_profile: Option<String>,
    /// Plan 1.12 (#7): optional shared-context task group id — parallel
    /// attempts in the same group share `shared_context` notes and get the
    /// `AG_GROUP_ID` env var on the node.
    #[serde(default)]
    pub group_id: Option<String>,
    /// Plan 2.1 (#18): optional org-agent attribution. When set, the task
    /// counts against the agent's budget (hard-stop when exhausted).
    #[serde(default)]
    pub agent_id: Option<String>,
    /// Feature "opencode profiles": per-task override merged over the node's
    /// active profile and injected via OPENCODE_CONFIG_CONTENT (env, dies
    /// with the process). None = adapter runs purely under profiled local
    /// config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opencode_override: Option<OpencodeOverride>,
    /// Per-task model/provider env overrides for ANY adapter (not just
    /// opencode). Credential keys are rejected by
    /// [`validate_adapter_env_overrides`]; the values die with the child
    /// adapter process.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub adapter_env_overrides: BTreeMap<String, String>,
    /// Competitor-gap feature (GitHub write-back): when true, a successful
    /// attempt pushes its agent branch to the origin remote, opens a PR, and
    /// (if `github_issue` is set) comments on the issue. Best-effort: a
    /// write-back failure never fails the task.
    #[serde(default)]
    pub github_push: bool,
    /// GitHub repository `owner/name` for write-back (full_name from a
    /// webhook payload or `gh repo view`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_repo: Option<String>,
    /// GitHub issue number to comment on after a successful write-back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_issue: Option<i64>,
    /// Base ref the PR targets (falls back to the repository default branch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_base_ref: Option<String>,
    /// Project assembly: when true (with `github_push` + `github_repo`), the
    /// node creates the remote repository via the GitHub API if it does not
    /// exist yet (private, no auto-init), then pushes as usual. A plain-dir
    /// worktree is `git init`-ed first so there is something to push. All
    /// best-effort like the rest of write-back; a just-created remote skips
    /// the PR (no base branch exists yet) with an explanatory event.
    #[serde(default)]
    pub github_create: bool,
    /// Competitor-gap feature (task-level auto-retry, hatchet-inspired):
    /// total attempts allowed for this task. `1` (default) = single attempt,
    /// no auto-retry. When an attempt FAILS (never on cancel) and fewer than
    /// `max_attempts` attempts have run, the task is re-queued automatically
    /// instead of staying failed — same semantics as a manual `retry_task`.
    #[serde(default = "default_task_max_attempts")]
    pub max_attempts: u32,
    /// Whether losing the node counts as a failure that may spend the
    /// `max_attempts` budget. `None` (default) = yes.
    ///
    /// A lost attempt is the one failure the control plane has no evidence
    /// about: the node died mid-run, so it never reported what the agent did.
    /// Retrying is safe when the work is idempotent, and unsafe when the agent
    /// may already have pushed a branch or called out to the world. This knob
    /// is where that call gets made, per task; `Some(false)` keeps node loss
    /// terminal (`failed` / `node_lost`), which is the pre-existing behaviour.
    ///
    /// The retry is steered onto a *different* node: the node that lost the
    /// attempt is skipped while another node is online.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_on_node_loss: Option<bool>,
}

impl CreateTaskRequest {
    /// A plain task: three required fields, schema defaults for everything
    /// else. `Default::default()` alone would give `max_attempts = 0` (Rust's
    /// u32 default) while deserialization gives 1, so set the semantic
    /// default explicitly here too. Callers add non-default fields with
    /// struct-update syntax: `CreateTaskRequest { group_id: Some(id), ..CreateTaskRequest::new(..) }`.
    pub fn new(
        prompt: impl Into<String>,
        repository: impl Into<String>,
        adapter: impl Into<String>,
    ) -> Self {
        Self {
            prompt: prompt.into(),
            repository: repository.into(),
            adapter: adapter.into(),
            max_attempts: default_task_max_attempts(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskView {
    pub id: String,
    pub repository: String,
    pub prompt: String,
    pub adapter: String,
    pub status: TaskStatus,
    pub created_at: String,
    pub finished_at: Option<String>,
    pub assigned_attempt_id: Option<String>,
    #[serde(default)]
    pub validation_command: Option<String>,
    /// Distinct failure category when the task is not succeeded/cancelled
    /// cleanly: `agent_failed` / `validation_failed` / `timeout` etc. NULL on
    /// success or a clean cancel.
    #[serde(default)]
    pub error_code: Option<String>,
    /// Node this task is pinned to, if the creator requested one (Stage 8
    /// workflow placement). `None` => scheduler picks any eligible node.
    #[serde(default)]
    pub requested_node_id: Option<String>,
    /// Exact commit the node checked out for the worktree (Stage 8), if the
    /// task was pinned to one. `None` => branched from `default_branch`.
    #[serde(default)]
    pub base_commit: Option<String>,
    /// ACP session id to resume (Stage 11.5), if this task should continue a
    /// prior ACP session. `None` => a fresh session.
    #[serde(default)]
    pub parent_acp_session_id: Option<String>,
    /// Hardening P2 item 659: task-level network mode (`none` | `restricted` | `unrestricted`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_mode: Option<String>,
    /// Hardening P2 item 36: the security profile of the LATEST attempt
    /// (from `attempts.provenance.security_profile`). Surfaced so operators can
    /// see which policy the agent ran under. Before any attempt records
    /// provenance this falls back to the profile the task requested, so a
    /// queued task does not read back as unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security_profile: Option<String>,
    /// Plan 1.12 (#7): shared-context task group id, if the creator set one.
    /// Parallel attempts in the same group share `shared_context` notes and
    /// get the `AG_GROUP_ID` env var on the node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    /// Plan 2.1 (#18): org-agent attribution, if the task is agent-managed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// Plan 2.9 (#20): consensus-run tag — sibling tasks fired as one vote
    /// share consensus_group_id; the member name is the adapter. Aggregated
    /// on complete; independent tasks carry None.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consensus_group_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consensus_member: Option<String>,
    /// Competitor-gap feature (consensus patch review): `solve` | `review`
    /// (echoed from CreateTaskRequest; absent on older rows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consensus_mode: Option<String>,
    /// For review groups: the task id whose changes.patch is judged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_of: Option<String>,
    /// Specialized agent role attached by the planner (informational).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_id: Option<i64>,
    /// Feature "opencode profiles": the per-task override attached to this
    /// task (echoed from CreateTaskRequest). Not part of scheduling
    /// semantics — informational for dashboards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opencode_override: Option<OpencodeOverride>,
    /// Echo of the per-task model/provider env overrides (informational).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub adapter_env_overrides: BTreeMap<String, String>,
    /// Competitor-gap feature (GitHub write-back): echoed from
    /// CreateTaskRequest so operators can see which tasks push + PR.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_issue: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_base_ref: Option<String>,
    /// Project assembly: echoed from CreateTaskRequest (create-remote flag).
    #[serde(default)]
    pub github_create: bool,
    /// Competitor-gap feature (convergence metrics, loop-engineering): the
    /// attempt id this task was created from via `POST /v1/attempts/{id}/rework`.
    /// NULL for original tasks. Walking the chain gives the rework-iteration
    /// depth of a review loop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rework_of: Option<String>,
    /// Competitor-gap feature (task-level auto-retry): total attempts allowed
    /// (echoed from CreateTaskRequest; 1 = no auto-retry).
    #[serde(default = "default_task_max_attempts")]
    pub max_attempts: u32,
    /// Per-task cost ceilings, echoed from CreateTaskRequest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_cents: Option<u64>,
}

/// Plan 1.3 (#13): single-attempt detail (the `GET /v1/attempts/{id}` view).
/// Echoes the prompt from the owning task so a resumed attempt can inherit
/// context without a second lookup.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AttemptView {
    pub id: String,
    pub task_id: String,
    pub number: u32,
    pub node_id: String,
    pub status: AttemptStatus,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub commit_sha: Option<String>,
    pub exit_code: Option<i32>,
    pub error_code: Option<String>,
    /// The owning task's prompt (inherited context for `ag resume`).
    pub prompt: String,
    pub adapter: String,
    pub parent_acp_session_id: Option<String>,
    /// Competitor-gap feature (convergence metrics): feedback-loop rounds
    /// this attempt needed before it converged (0 = single-shot).
    #[serde(default)]
    pub validation_rounds: u32,
}

/// Why a queued task has no eligible node, plus per-node detail (Stage 2.4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskEligibility {
    pub task_id: String,
    /// Distinct reasons no node can run the task; empty when at least one node is eligible.
    pub no_eligible_nodes: Vec<String>,
    pub nodes: Vec<NodeEligibility>,
}
