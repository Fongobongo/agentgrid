//! repo DTOs. Re-exported from `crate`.

use super::*;

/// Plan 2.5 (#204): one repository's attach state on a node. `state` is
/// `cloning` (a clone/fetch is in flight), `ready` (mirror usable) or
/// `invalid` (last clone/fetch failed — `error` names the cause).
/// A plain string (not an enum) so future states stay wire-compatible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoAttachView {
    pub name: String,
    pub state: String,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateRepositoryRequest {
    pub name: String,
    pub git_url: String,
    pub default_branch: String,
    #[serde(default)]
    pub validation_command: Option<String>,
    /// Plan 6.9: structured host/tool requirements for tasks on this
    /// repository. Absent = unconstrained (legacy rows / plain tasks).
    #[serde(default)]
    pub requirements: Option<RepoRequirements>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RepositoryView {
    pub id: String,
    pub name: String,
    pub git_url: String,
    pub default_branch: String,
    pub validation_command: Option<String>,
    pub created_at: String,
    /// Plan 6.9: structured requirements (None = unconstrained).
    #[serde(default)]
    pub requirements: Option<RepoRequirements>,
}

/// Plan 6.9: structured repository requirements — OS, arch, tools with
/// version requirements, and host resource floors. Stored as JSON on the
/// repository row; the scheduler enforces the fields it has node data
/// for today (`memory_mb`), the rest is operator-visible eligibility
/// context (and the contract future gates build on).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RepoRequirements {
    /// Required host OS (`linux`, `darwin`, `windows`). None = any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    /// Required host arch (`x86_64`, `aarch64`). None = any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    /// Required tools with version requirements (`git >=2.39`,
    /// `node ^22`). Empty = none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ToolRequirement>,
    /// Minimum host memory (MiB). None = no floor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mb: Option<u64>,
    /// Minimum free disk (MiB). None = no floor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_mb: Option<u64>,
}

/// One required tool: name + semver requirement (see [`version`] for the
/// accepted forms). An empty `version_req` is rejected at validation —
/// omit the tool instead of constraining nothing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolRequirement {
    pub name: String,
    pub version_req: String,
}

/// A multi-turn chat conversation routed through the control plane to a coding
/// agent on some node. Each user message becomes a task whose prompt is the
/// composed conversation history, so any node picking it up sees full context.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Conversation {
    pub id: String,
    pub adapter: String,
    pub repository: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConversationMessage {
    pub seq: i64,
    pub role: String,
    pub content: String,
    pub task_id: Option<String>,
    pub created_at: String,
}

/// A specialized agent role. A brain/planner step can split work into a
/// programmer and a tester, each with its own prompt, skills, MCP subset and
/// tool/network policy — the pattern used by Orca Ensemble, Orkas and
/// Agency Orchestrator role files.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentRole {
    pub id: i64,
    pub name: String,
    pub system_prompt: String,
    pub adapter: String,
    #[serde(default)]
    pub model_id: Option<i64>,
    #[serde(default)]
    pub pinned_skills: Vec<String>,
    #[serde(default)]
    pub mcp_server_ids: Vec<String>,
    #[serde(default)]
    pub guard_allow: String,
    #[serde(default)]
    pub guard_deny: String,
    #[serde(default)]
    pub network_mode: String,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentRoleCreate {
    pub name: String,
    pub system_prompt: String,
    /// Empty means "inherit the task/step adapter" — a role should not force
    /// every node to run a different CLI unless the operator says so.
    #[serde(default)]
    pub adapter: String,
    #[serde(default)]
    pub model_id: Option<i64>,
    #[serde(default)]
    pub pinned_skills: Vec<String>,
    #[serde(default)]
    pub mcp_server_ids: Vec<String>,
    #[serde(default)]
    pub guard_allow: String,
    #[serde(default)]
    pub guard_deny: String,
    #[serde(default)]
    pub network_mode: String,
    #[serde(default)]
    pub read_only: bool,
}

/// Partial update for a specialized role. Every field is optional; only the
/// ones present change (the audit log records which were touched).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentRolePatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<Option<i64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_skills: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_server_ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_allow: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_deny: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

impl AgentRole {
    /// The prompt the agent actually sees: the role's own system prompt plus
    /// a short brief listing its pinned skills. Skills are also enforced by
    /// the node (only these names are injected / trusted), but naming them in
    /// the prompt helps adapters that do not expose a skill-discovery tool.
    pub fn effective_system_prompt(&self) -> String {
        let mut out = self.system_prompt.trim().to_string();
        if !self.pinned_skills.is_empty() {
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str("## Skills available to this role\n");
            for s in &self.pinned_skills {
                out.push_str(&format!("- {s}\n"));
            }
        }
        out
    }

    /// True when this role is allowed to change files. The node uses it in
    /// addition to (never instead of) the workflow verifier read-only flag.
    pub fn may_write(&self) -> bool {
        !self.read_only
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateConversationRequest {
    pub adapter: String,
    #[serde(default)]
    pub repository: String,
    /// Optional free-catalog entry chosen in the web UI or via Telegram
    /// `/model <id>`; its model/base URL are applied to every turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppendMessageRequest {
    pub content: String,
    /// `user` by default; the gateway records the agent's answer as
    /// `assistant` so later brain-stage runs see it in the history.
    #[serde(default = "default_message_role")]
    pub role: String,
}

fn default_message_role() -> String {
    "user".into()
}

/// Plan 1.12 (#7): one shared-context note for a task group (flat key→value).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedContextEntry {
    pub key: String,
    pub value: String,
    pub updated_at: String,
}

/// Plan 2.1 (#18): a long-lived org agent — identity, role, prompt template,
/// attached skills, and a budget (max tasks + optional USD display).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub role: String,
    pub prompt: String,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub budget_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tasks: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heartbeat_interval_secs: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_heartbeat_at: Option<String>,
    pub created_at: String,
    /// Task count so far (computed at read time). NULL/0 when unmanaged.
    #[serde(default)]
    pub tasks_spent: i64,
}

/// Plan 2.1 (#18): create-an-agent request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentCreate {
    pub name: String,
    #[serde(default = "default_agent_role")]
    pub role: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub budget_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tasks: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heartbeat_interval_secs: Option<i64>,
}

/// Plan 2.1 (#18): one immutable row of the agent audit trail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentAction {
    pub id: String,
    pub agent_id: String,
    pub action: String,
    pub detail: String,
    pub created_at: String,
}

/// Plan 1.6 (#3b): an inline annotation a reviewer left on an attempt's
/// diff/plan. `file` is the file path ("" for a whole-patch or plan-level
/// comment); `line_start`/`line_end` are 1-based and inclusibe, `None` for a
/// Plan 2.8 (#19): one repo-level learning row ("instinct"). Rows land as
/// `approved = 0` when nobody has verified them; only `approved = 1` rows
/// are ever injected into an attempt prompt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RepoLearning {
    pub id: String,
    pub repository: String,
    pub statement: String,
    pub confidence: f64,
    pub source_attempt_id: Option<String>,
    pub approved: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// Plan 2.8 (#19): `ag learn add` payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AddLearningRequest {
    pub repository: String,
    pub statement: String,
    #[serde(default = "default_learning_confidence")]
    pub confidence: f64,
    #[serde(default)]
    pub source_attempt_id: Option<String>,
}

/// ── opencode-config management (feature "opencode profiles") ──────────
///
/// The control plane is the source of truth for per-node opencode
/// configuration. A profile is a named bundle of opencode settings stored
/// as opaque JSON — the schema belongs to opencode, not to us; the CP
/// validates syntax + a small key allowlist and lets the node-side
/// `opencode debug config` be the final oracle. Secrets stay out: API keys
/// are referenced as `{env:VAR}` placeholders inside the config.
///
/// Delivery: CP pushes `NodeWsMsg::ConfigUpdate` on profile change; the
/// node applies when the assignment matches its rated profile and the hash
/// differs. A node may also self-heal pull after N consecutive
/// config-class errors (default 3), and an opt-in interval pull is
/// available but OFF by default.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpencodeProfile {
    pub id: String,
    pub name: String,
    /// Opaque opencode config object (JSON). Unknown fields to us are passed
    /// through untouched.
    pub config: serde_json::Value,
    /// sha256 hex of the canonical JSON; compared by nodes to skip no-change
    /// writes. Bumped by the server on every write.
    pub hash: String,
    /// Previous profile revision (one step back, for operator rollback).
    /// None until at least one PUT has overwritten the row. Emerges from
    /// migration 0067; the rollback endpoint swaps cur→prev and pushes the
    /// swap to every assigned node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev: Option<Box<OpencodeProfileRevision>>,
    /// Optional absolute expiry (RFC3339 UTC). The control-plane janitor
    /// deletes the profile once this timestamp passes — same semantics as a
    /// manual DELETE (assigned nodes drop it, last-applied config stays on
    /// disk). NULL = never expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// Number of node applies recorded for this profile in the audit feed
    /// (populated by the list route; None elsewhere).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apply_count: Option<i64>,
    /// Bundle-pinned agentgrid skill names (item 10). The node reconcile
    /// these against the trust ledger on apply and reports untrusted pins in
    /// the apply audit. NULL/empty = no pin set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_skills: Option<Vec<String>>,
    pub created_at: String,
    pub updated_at: String,
}

/// Rolled-back profile contents (still allowlisted the same way). Small —
/// just id, config, hash, updated_at is enough to render the revert button.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpencodeProfileRevision {
    pub hash: String,
    pub config: serde_json::Value,
    pub updated_at: String,
}

/// `PUT /v1/opencode-profiles/{name}` body — create-or-replace (PUT, not
/// PATCH: profiles are small and the client always knows the full desired
/// state; merge-on-server would hide drift).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpsertOpencodeProfileRequest {
    pub config: serde_json::Value,
    /// Optional absolute expiry (RFC3339 UTC); the janitor deletes the
    /// profile once this passes. `null`/absent clears any previous expiry.
    #[serde(default)]
    pub expires_at: Option<String>,
    /// Optional set of agentgrid skill names pinned to this profile; the node
    /// reconcile these against the trust ledger on apply.
    #[serde(default)]
    pub pinned_skills: Option<Vec<String>>,
}

/// `POST /v1/nodes/{id}/opencode-profile` body — assign (or clear with
/// `null`) the profile a node should apply.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssignOpencodeProfileRequest {
    pub profile_id: Option<String>,
}

/// Node pull response: the profile assigned to the calling node, or empty
/// when none is. Served from a small in-memory cache on the CP — this is a
/// hot path on error-threshold self-healing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActiveOpencodeConfigResponse {
    pub profile_id: Option<String>,
    pub hash: Option<String>,
    pub config: Option<serde_json::Value>,
    /// Bundle-pinned skill names for the node to reconcile against the trust
    /// ledger (absent/empty when no profile is assigned or none pinned).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_skills: Option<Vec<String>>,
}

/// One row of the per-node apply audit (`GET /v1/nodes/{id}/opencode-audit`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpencodeConfigAuditEntry {
    pub at: String,
    pub profile_id: Option<String>,
    pub hash: String,
    /// 'ws_push' | 'error_threshold' | 'interval' | 'startup'
    pub trigger: String,
    /// Outcome of the node-side `opencode debug config` oracle (migration
    /// 0069). Absent on pre-oracle nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify: Option<String>,
    /// Pinned skill names the node found untrusted this apply (item 10).
    /// Absent when the profile had no pins or the node did not reconcile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_untrusted: Option<Vec<String>>,
}

/// Per-attempt opencode override (plan C #4): the caller can pin a model /
/// small_model and/or pass an inline partial config for ONE task. The node
/// merges it over the profiled config and injects via
/// `OPENCODE_CONFIG_CONTENT`; the env var dies with the process, so the
/// override cannot leak into later attempts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OpencodeOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub small_model: Option<String>,
    /// Partial opencode config object — merged shallowly over the node's
    /// active profile (override keys win).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<serde_json::Value>,
}

/// Adapters that consume OpenCode-compatible per-task model overrides.
pub fn is_opencode_adapter(adapter: &str) -> bool {
    matches!(adapter.split(':').next(), Some("opencode" | "dsh"))
}

impl OpencodeOverride {
    /// Scope a sealed catalog key to this exact route. A different endpoint
    /// or model must never inherit another conversation's credential.
    pub fn catalog_scope(&self) -> Option<String> {
        let (provider, _) = self.model.as_deref()?.split_once('/')?;
        provider.strip_prefix("agentgrid-")?.parse::<i64>().ok()?;
        let digest = crate::sha256_hex(&serde_json::to_vec(self).ok()?);
        Some(format!("{provider}-{digest}"))
    }
}
