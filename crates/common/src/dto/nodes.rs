//! nodes DTOs. Re-exported from `crate`.

use super::*;
use std::collections::BTreeMap;

/// Node registration/health status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeStatus {
    Pending,
    Online,
    Degraded,
    Offline,
    Revoked,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeView {
    pub id: String,
    pub name: String,
    pub status: NodeStatus,
    pub adapters: Vec<String>,
    pub repositories: Vec<String>,
    pub max_concurrency: u32,
    pub active_attempts: u32,
    pub last_heartbeat_at: String,
    pub agent_version: String,
    pub load_avg: f64,
    /// Plan 6.10: CPU count reported by the node heartbeat. 0 = not
    /// reported (legacy node); the scheduler load gate falls back to 1.
    #[serde(default)]
    pub cpu_count: u32,
    pub free_disk_mb: u64,
    /// Plan 6.10: MemAvailable minus the operator-reserved slice (MiB).
    /// 0 = not reported (legacy node / cold start).
    #[serde(default)]
    pub free_memory_mb: u64,
    /// Latest host MemAvailable (MiB) reported by the node heartbeat.
    /// 0 = not reported (legacy node / cold start).
    #[serde(default)]
    pub mem_available_mb: u64,
    /// Hardening P0 item 5: node is running an adapter with the unsafe
    /// unattended bypass active (no sandbox). Surfaced so operators can see
    /// which nodes run fully-unrestricted agents.
    #[serde(default)]
    pub unsafe_active: bool,
    /// Hardening P0 item 5: best-available permission interception across the
    /// node's adapters (`structured` | `wrapper` | `none`).
    #[serde(default = "default_permission_interception")]
    pub permission_interception: String,
    /// Hardening P2 item 35: total bytes in the node's durable outbox.
    #[serde(default)]
    pub outbox_bytes: u64,
    /// Hardening P2 item 35: total bytes staged in the node's artifact spool.
    #[serde(default)]
    pub artifact_spool_bytes: u64,
    /// Hardening P0 item 10: total pending event rows across all per-attempt
    /// spools.
    #[serde(default)]
    pub outbox_rows: u64,
    /// Hardening P0 item 10: age in milliseconds of the oldest unacked event
    /// across all per-attempt spools.
    #[serde(default)]
    pub outbox_oldest_pending_age_ms: u64,
    /// Hardening P0 item 10: total quarantined corrupt records in the outbox
    /// quarantine directory.
    #[serde(default)]
    pub outbox_corruption_count: u64,
    /// Hardening P0 item 10: pending completion records in completions.jsonl.
    #[serde(default)]
    pub outbox_completion_rows: u64,
    /// Hardening P2 item 35: cumulative repository-lock wait in milliseconds
    /// measured on the node (cross-process flock contention, surfaced via
    /// /metrics as a per-node gauge). 0 on legacy nodes.
    #[serde(default)]
    pub repo_lock_wait_ms: u64,
    /// Hardening P2 item 35: sandbox backend kind ("none" | "docker").
    #[serde(default = "default_sandbox_backend")]
    pub sandbox_backend: String,
    /// Hardening P2 item 35: whether the sandbox backend enforces resource
    /// limits (memory, CPU, pids).
    #[serde(default)]
    pub enforced_limits: bool,
    /// Plan 6.11: systemd transient scopes are usable on this host
    /// (`systemd-run --user` answers + cgroups v2 mounted). false on
    /// legacy nodes.
    #[serde(default)]
    pub systemd_scope_supported: bool,
    /// Hardening P2 item 37: node is drained — it keeps in-flight attempts but
    /// receives no NEW assignments (maintenance mode).
    #[serde(default)]
    pub drained: bool,
    /// Row creation time; the list_nodes keyset cursor is (created_at, id).
    #[serde(default)]
    pub created_at: String,
    /// Hardening P2 item 35: repository cache size in bytes.
    #[serde(default)]
    pub repo_cache_bytes: u64,
    /// Hardening P2 item 35: workspace size in bytes.
    #[serde(default)]
    pub workspace_bytes: u64,
    /// Hardening P2 item 659: node-level network mode (`none` | `restricted` | `unrestricted`).
    #[serde(default = "default_network_mode")]
    pub network_mode: String,
    /// Plan 2.5 (#204): per-repository attach state on this node
    /// (`cloning` | `ready` | `invalid` + error text). Empty on legacy
    /// nodes (unknown — not invalid).
    #[serde(default)]
    pub repo_states: Vec<RepoAttachView>,
    /// ADR 0029: how many of the node's local `AGENTGRID_ADAPTER_ENV` entries
    /// are plain values (readable inside the sandbox — T13a) versus
    /// gateway-delivered capabilities. `None` = the node has never reported it
    /// (legacy, or it has not beaten since upgrading); the panel says "not
    /// reported" rather than "clean", because those are different claims.
    #[serde(default)]
    pub adapter_env_delivery: Option<AdapterEnvDelivery>,
    /// ADR 0026 reachability: how many relays the last heartbeat crossed before
    /// it reached this control plane (`0` = none, i.e. the node dialled the
    /// control plane itself).
    ///
    /// **Observed, not reported.** A relay replaces `x-agentgrid-relay-hops`
    /// with its own count, so a node behind a relay cannot claim fewer hops
    /// than it used. It can only claim *more*, which buys it nothing (the
    /// number is a diagnostic, not an authorisation).
    ///
    /// `None` = no heartbeat since this column existed. `0` means no AgentGrid
    /// forwarder was in the path: every relay *and* every `agentgrid-cp-edge`
    /// stamps this header, whether or not it has a hop limit configured. It
    /// does not rule out an L4 balancer or a generic HTTP proxy — those do not
    /// stamp, and at layer 4 there is nothing to stamp with.
    #[serde(default)]
    pub relay_hops: Option<u32>,
    /// ADR 0012 reachability: the node reported that it reaches the control
    /// plane through its egress proxy pool. A node claim — see
    /// `HeartbeatRequest::egress_proxy` for why the control plane cannot
    /// verify it. `None` = never reported.
    #[serde(default)]
    pub egress_proxy: Option<bool>,
    /// This node can carry other nodes' traffic, and this is the address they
    /// should dial — the announcement that makes `ag nodes add --via` possible.
    ///
    /// A claim by the node, like `egress_proxy`, and for the same reason: the
    /// control plane cannot check an address whose entire purpose is to be
    /// reachable from somewhere the control plane is not. `None` = not a relay,
    /// or a relay that never stated a dialable address.
    #[serde(default)]
    pub relay_url: Option<String>,
    /// Where this node *listens* for relay traffic, exactly as configured
    /// (`AGENTGRID_RELAY_LISTEN`, e.g. `0.0.0.0:7900`).
    ///
    /// Reported separately from `relay_url` because "listening" and "announcing
    /// an address someone can dial" are different facts, and only the second
    /// makes a usable relay. Carrying both is what turns a half-configured
    /// relay — a `0.0.0.0` bind with no advertise address — from an empty cell
    /// into a stated problem. Not a dialable address by definition: this is a
    /// bind address, not a URL.
    #[serde(default)]
    pub relay_listen: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PollRequest {
    pub node_id: String,
    pub name: String,
    pub adapters: Vec<String>,
    pub repositories: Vec<String>,
    pub max_concurrency: u32,
    /// Node→control-plane protocol version (Stage 2.5). Absent on legacy
    /// nodes; a major mismatch marks the node `degraded`.
    #[serde(default)]
    pub protocol_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssemblyPublish {
    pub run_id: String,
    pub separate_branch: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Assignment {
    pub attempt_id: String,
    pub task_id: String,
    /// Hardening P0 item 8: fencing token. Generated by the CP at assignment;
    /// the node echoes it back on every mutating node->CP call (ack, events,
    /// complete, artifact, session) and the CP rejects a stale token (the
    /// node is reporting for an attempt that was reassigned/lost) with 409.
    /// Old nodes that never send a token are accepted under the N/N-1 policy
    /// (a blank token matches the default blank); upgraded nodes always set it.
    #[serde(default)]
    pub fencing_token: String,
    pub repository: String,
    pub prompt: String,
    pub adapter: String,
    /// Specialized agent role resolved by the control plane. Carries the full
    /// config (system prompt, pinned skills, MCP subset, tool guard, network
    /// mode) so the node needs no extra round trip and cannot drift from the
    /// decision the planner made. `None` = a plain, unspecialized task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<AgentRole>,
    /// Project-specific agent rules (system prompt). Empty/unset means use
    /// the CP default profile for the adapter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_prompt: Option<String>,
    /// Language toolchains required by the project; the node installs any
    /// missing ones before launching the agent.
    #[serde(default)]
    pub toolchains: Vec<String>,
    pub number: u32,
    /// The CP watches this assembly worker for inactivity. Older nodes
    /// retain the finite timeout below when they ignore this field.
    #[serde(default)]
    pub monitor_managed: bool,
    /// Reset the deadline on agent progress. Older nodes ignore this flag
    /// and retain the finite fallback in timeout_secs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub timeout_on_idle: bool,
    /// Wall time or idle time in seconds, depending on timeout_on_idle.
    pub timeout_secs: u64,
    /// Git remote URL; empty when the task runs in a plain directory.
    #[serde(default)]
    pub git_url: String,
    /// Branch new attempts branch from (e.g. `main`).
    #[serde(default)]
    pub default_branch: String,
    /// Optional validation command run after the agent succeeds (Stage 3.3).
    #[serde(default)]
    pub validation_command: Option<String>,
    /// Hardening P0 item 12: per-attempt validation timeout in seconds
    /// (default 300 when unset). The node kills the validation process tree on
    /// timeout and reports `validation_timeout`.
    #[serde(default)]
    pub validation_timeout_secs: Option<u64>,
    /// Optional exact commit the node should check out (Stage 8 base_commit).
    #[serde(default)]
    pub base_commit: Option<String>,
    /// Optional ACP session id the node should resume via `session/new`
    /// `parent_session_id` (Stage 11.5). `None` => a fresh session.
    #[serde(default)]
    pub parent_acp_session_id: Option<String>,
    /// Hardening P2 item 659: task-level network mode (`none` | `restricted` | `unrestricted`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_mode: Option<String>,
    /// Stage 13: optional external-origin provenance for this attempt, echoed
    /// by the node back on the completion call so the CP persists it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<ProvenanceRecord>,
    /// Stage 8 / line 239: worker commit SHAs an Integrator step should land
    /// into its worktree as an integration branch before the agent runs. Each
    /// is an upstream worker's winning commit. Empty for non-integrator steps.
    /// The node cherry-picks them in order (defense-in-depth: token-validated).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub upstream_commits: Vec<String>,
    /// Stage 8 / line 257: task ids parallel to `upstream_commits` (same
    /// order) so the node can fetch each upstream worker's `changes.patch`
    /// artifact from the control plane and `git apply` it when the commit SHA
    /// is not reachable via the shared Git remote (distributed workflow
    /// without a shared remote). Empty for non-integrator steps.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub upstream_task_ids: Vec<String>,
    /// Plan 1.12 (#7): shared-context task group id (from the task). When
    /// set, the node forwards it to the agent as `AG_GROUP_ID`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    /// Plan 2.4 (#22a): when true, the node makes the attempt's worktree
    /// read-only (sandbox bind-mount gets `:ro`). Used for verifier steps so
    /// a verifier cannot silently edit the code it is validating.
    #[serde(default)]
    pub read_only: bool,
    /// Plan 2.5 (#22b): self-healing eval cases for retry attempts. After a
    /// passed attempt the CP persists the winning change as
    /// `eval-case-<attempt>-<n>.yaml`; when the task is retried (task-level
    /// retry), the accumulated suite is shipped here, the node materialises
    /// them into the worktree at `.agentgrid/evals/` and the node probes
    /// them after the first successful validation — any failure regenerates
    /// the fix loop with the eval output as feedback.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub eval_cases: Vec<String>,
    /// Plan 2.9 (#20): consensus-run tag — a `consensus_group_id` ties
    /// sibling attempts that all ran the same prompt across different
    /// adapters (e.g. `claude,codex,opencode`). The CP stamps one group id
    /// per consensus batch; the assignment echoes it back so the node can
    /// emit provenance (`AG_CONSENSUS_GROUP=<id>`). Aggregation happens on
    /// complete: the last finisher collapse-evaluates the patch SHAs and
    /// creates a human-review approval when the SHAs disagree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consensus_group_id: Option<String>,
    /// Plan 2.9 (#20): adapter name for THIS member — informative only;
    /// drives nothing decision-wise but helps the reviewer spot which
    /// adapter produced which patch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consensus_member: Option<String>,
    /// Feature "opencode profiles": per-attempt override merged over the
    /// node's active profile and injected via OPENCODE_CONFIG_CONTENT for
    /// the `opencode` adaptaer. The env var dies with the process — an
    /// override can never leak into later attempts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opencode_override: Option<OpencodeOverride>,
    /// Per-task model/provider env overrides for any adapter. The node injects
    /// them into the attempt child process; credential keys are rejected by
    /// the control plane before assignment.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub adapter_env_overrides: BTreeMap<String, String>,
    /// Competitor-gap feature (GitHub write-back): when true the node pushes
    /// the attempt branch, opens a PR and comments on the linked issue after
    /// a successful finish (best-effort; see attempt_runner).
    #[serde(default)]
    pub github_push: bool,
    /// GitHub repository `owner/name` (PR + issue comment target).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_repo: Option<String>,
    /// GitHub issue number to comment on after write-back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_issue: Option<i64>,
    /// Base ref for the PR (falls back to `default_branch`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_base_ref: Option<String>,
    /// Project assembly: create the remote repo via the API when missing,
    /// `git init` a plain-dir worktree first (see `CreateTaskRequest`).
    #[serde(default)]
    pub github_create: bool,
    /// Stage 10: workflow role that owns this task (`architect`/`worker`/
    /// `reviewer`/`integrator`/`verifier`, snake_case), resolved from
    /// `role_runs` at assign time. `None` for direct (non-workflow) tasks.
    /// The node forwards it to cluster executors as the executor/verifier
    /// side selector (see `zeroshot_role`). Optional + defaulted so N/N-1
    /// nodes/CPs ignore it safely.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_role: Option<String>,
    /// Present only on the final collector or final review of an auto-publishing run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publication: Option<AssemblyPublish>,
    /// Per-task cost ceilings (see `CreateTaskRequest`); enforced by the
    /// node mid-attempt. Optional + defaulted for N/N-1 safety.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_cents: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancelState {
    pub cancel_requested: bool,
}

/// One-time enrollment token issued by an admin (TTL 10 min, only hash stored).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnrollTokenResponse {
    pub token: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnrollRequest {
    pub token: String,
    pub name: String,
    #[serde(default)]
    pub adapters: Vec<String>,
    #[serde(default)]
    pub repositories: Vec<String>,
    #[serde(default = "default_max_concurrency")]
    pub max_concurrency: u32,
    #[serde(default)]
    pub agent_version: String,
    /// Node→control-plane protocol version (Stage 2.5). Absent on legacy
    /// nodes; a major mismatch marks the node `degraded`.
    #[serde(default)]
    pub protocol_version: Option<String>,
    /// X25519 public key (base64) the control plane seals adapter-env secrets
    /// to (ADR 0028). Absent on nodes older than protocol 2 — those get no
    /// CP-managed adapter env at all rather than an undecryptable blob.
    #[serde(default)]
    pub public_key: Option<String>,
    /// Permission interception mode for this node's adapters. One of:
    /// "wrapper" (legacy stdout parsing) or "structured" (ACP-style).
    #[serde(default = "default_permission_interception")]
    pub permission_interception: String,
}

/// Node identity + secret credential returned once at enroll (never stored plaintext).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnrollResponse {
    pub node_id: String,
    pub credential: String,
}

/// `POST /v1/nodes/join-command` — the one line to run on a host that is not
/// reachable *from* here.
///
/// The control plane does not ssh anywhere; the host fetches what it needs from
/// the control plane it is joining. When the host cannot reach the control
/// plane at all, `server` is a **sibling node's relay** instead: the same
/// script, fetched through the sibling, and the daemon keeps dialling the
/// sibling afterwards.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JoinCommandResponse {
    /// Single-use enrollment token, already embedded in `command`.
    pub token: String,
    pub expires_at: String,
    /// The exact shell line, ready to paste on the new host.
    pub command: String,
    /// The URL the joining host dials: the control plane, or a relay.
    pub server: String,
    /// The node carrying the traffic, when the command was built through one.
    /// `None` = the host dials the control plane itself.
    #[serde(default)]
    pub via: Option<JoinVia>,
}

/// The relay a join command was built through.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JoinVia {
    pub node_id: String,
    pub name: String,
    /// The address the joining host dials. This is the *relay's own claim*
    /// (`relay_url` on the node), not something the control plane verified — a
    /// relay exists precisely to be reachable from where the control plane is
    /// not.
    pub relay_url: String,
    /// The relay's status at the moment the command was built.
    ///
    /// `revoked` is refused outright: that node cannot reach the control plane,
    /// so it cannot carry anyone else's traffic. `offline` is only a warning —
    /// it is transient, and an operator who names a relay deliberately knows
    /// more than the row does — but it is carried here so the warning can be
    /// printed before the command fails on a host nobody can log into.
    pub status: NodeStatus,
    /// When this relay last reached the control plane, verbatim rather than
    /// turned into an age: the operator's clock is the one that matters.
    pub last_heartbeat_at: String,
}

/// Per-adapter capability advertised in the heartbeat (Stage 3.2).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AdapterCapability {
    pub id: String,
    pub version: Option<String>,
    pub ready: bool,
    /// How the adapter intercepts permission requests
    /// (`"structured"` | `"wrapper"` | `"none"`). Wrapper adapters parse
    /// stdout heuristically and cannot strictly enforce a policy; `"none"`
    /// means the adapter never asks — it must be confined by sandbox or run
    /// with the explicit unsafe bypass. Hardening P0 item 5.
    #[serde(default = "default_permission_interception")]
    pub permission_interception: String,
}

/// Periodic node health/capability report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeartbeatRequest {
    #[serde(default)]
    pub status: Option<NodeStatus>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub adapters: Vec<String>,
    #[serde(default)]
    pub repositories: Vec<String>,
    #[serde(default = "default_max_concurrency")]
    pub max_concurrency: u32,
    #[serde(default)]
    pub agent_version: String,
    #[serde(default)]
    pub load_avg: f64,
    /// Plan 6.10: CPU count of the host (from /proc/cpuinfo or
    /// std::thread::available_parallelism). 0 = not reported; the
    /// scheduler load gate falls back to 1.
    #[serde(default)]
    pub cpu_count: u32,
    /// Plan 6.10: MemAvailable minus the operator-reserved slice
    /// (AGENTGRID_RESERVED_MEM_MB, default 256). The scheduler gate treats
    /// this as "memory the node may hand to new attempts". 0 = not
    /// reported; the gate only applies once a value is known.
    #[serde(default)]
    pub free_memory_mb: u64,
    #[serde(default)]
    pub free_disk_mb: u64,
    #[serde(default)]
    pub active_attempts: u32,
    /// Latest MemAvailable of the host (MiB, from /proc/meminfo). 0 = not
    /// reported: the scheduler memory gate only applies once a value known.
    #[serde(default)]
    pub mem_available_mb: u64,
    /// Node→control-plane protocol version (Stage 2.5). Absent on legacy
    /// nodes; a major mismatch marks the node `degraded`.
    #[serde(default)]
    pub protocol_version: Option<String>,
    /// X25519 public key (base64) the control plane seals adapter-env secrets
    /// to (ADR 0028). Absent on nodes older than protocol 2 — those get no
    /// CP-managed adapter env at all rather than an undecryptable blob.
    #[serde(default)]
    pub public_key: Option<String>,
    /// Per-adapter capability the node advertises each heartbeat (Stage 3.2):
    /// which adapters it can run, their versions, and whether each is ready.
    #[serde(default)]
    pub capabilities: Vec<AdapterCapability>,
    /// Stage 9.2: skills the node discovered on disk this heartbeat. The
    /// control plane upserts `(name, source)` rows into the trust ledger as
    /// untrusted (operator never decided) without overwriting an existing
    /// operator decision. Absent on legacy nodes (auto-discovery stays a
    /// hint, never blocks a task).
    #[serde(default)]
    pub discovered_skills: Vec<HeartbeatSkill>,
    /// Plan 1.8 (#15): per-account usage counters. Absent on legacy nodes.
    #[serde(default)]
    pub account_usage: Vec<AccountUsage>,
    /// Hardening P0 item 5: this node is running an adapter with the unsafe
    /// unattended bypass active (no sandbox). Absent on legacy nodes.
    #[serde(default)]
    pub unsafe_active: bool,
    /// Hardening P0 item 5: best-available permission interception across the
    /// node's adapters (`structured` | `wrapper` | `none`). Absent on legacy
    /// nodes (defaults to `wrapper`).
    #[serde(default = "default_permission_interception")]
    pub permission_interception: String,
    /// Hardening P2 item 35: total bytes currently buffered in the node's
    /// durable outbox (pending event + completion spools). 0 on legacy nodes.
    #[serde(default)]
    pub outbox_bytes: u64,
    /// Hardening P2 item 35: total bytes staged in the node's durable artifact
    /// spool (artifacts not yet delivered to the CP). 0 on legacy nodes.
    #[serde(default)]
    pub artifact_spool_bytes: u64,
    /// Hardening P0 item 10: total pending event rows across all per-attempt
    /// spools. 0 on legacy nodes.
    #[serde(default)]
    pub outbox_rows: u64,
    /// Hardening P0 item 10: age in milliseconds of the oldest unacked event
    /// across all per-attempt spools. 0 on legacy nodes or when empty.
    #[serde(default)]
    pub outbox_oldest_pending_age_ms: u64,
    /// Hardening P0 item 10: total quarantined corrupt records in the outbox
    /// quarantine directory. 0 on legacy nodes.
    #[serde(default)]
    pub outbox_corruption_count: u64,
    /// Opencode config drift detector: hash of the on-disk
    /// `~/.config/opencode/opencode.json` the node most recently applied.
    /// The CP compares it to the assigned profile's hash on heartbeat; a
    /// mismatch marks the node `degraded` until the next pull/reapply.
    /// Absent on legacy nodes → no drift check fires.
    #[serde(default)]
    pub applied_opencode_hash: Option<String>,
    /// Hardening P0 item 10: pending completion records in completions.jsonl.
    /// 0 on legacy nodes.
    #[serde(default)]
    pub outbox_completion_rows: u64,
    /// Hardening P2 item 35: cumulative repository-lock wait in milliseconds
    /// measured on the node. 0 on legacy nodes.
    #[serde(default)]
    pub repo_lock_wait_ms: u64,
    /// Plan 6.8: `git-lfs` is installed and its `version` probe answered.
    /// Absent/legacy nodes report false — LFS repos need manual attention.
    #[serde(default)]
    pub git_lfs_installed: bool,
    /// Plan 6.8: plain `git` resolves (submodule recursion is a clone-time
    /// argument, not a separate capability; the flag exists since 2.13).
    /// Absent on legacy nodes.
    #[serde(default)]
    pub git_submodules_supported: bool,
    /// Hardening P2 item 35: sandbox backend kind ("none" | "docker").
    /// Absent on legacy nodes (defaults to "none").
    #[serde(default = "default_sandbox_backend")]
    pub sandbox_backend: String,
    /// Hardening P2 item 35: whether the sandbox backend enforces resource
    /// limits (memory, CPU, pids). Always false for "none"; true for
    /// "docker" only when limits are actually configured. 0 on legacy nodes.
    #[serde(default)]
    pub enforced_limits: bool,
    /// Plan 6.11: systemd transient scopes are usable on this host
    /// (`systemd-run --user` answers + cgroups v2 mounted). Absent on
    /// legacy nodes (defaults to false — the scope backend is optional).
    #[serde(default)]
    pub systemd_scope_supported: bool,
    /// Plan 2.5 (#204): per-repository attach state (`cloning` | `ready` |
    /// `invalid` + error text). Absent on legacy nodes (empty — unknown).
    #[serde(default)]
    pub repo_states: Vec<RepoAttachView>,
    /// Hardening P2 item 35: repository cache size in bytes. 0 on legacy nodes.
    #[serde(default)]
    pub repo_cache_bytes: u64,
    /// Hardening P2 item 35: workspace size in bytes. 0 on legacy nodes.
    #[serde(default)]
    pub workspace_bytes: u64,
    /// Hardening P2 item 659: node-level network mode (`none` | `restricted` | `unrestricted`).
    #[serde(default = "default_network_mode")]
    pub network_mode: String,
    /// Plan 2.14 (#27): this node's resident-set size in MiB, sampled from
    /// `/proc/self/status` (`VmRSS`). The capacity-pressure gate reads
    /// `nodes.active_rss_mib` and refuses an assignment when
    /// `active_rss + forecast*attempts` exceeds `max_rss_mib`; before this
    /// writer existed the gate always saw 0 and never rejected on real
    /// memory pressure. Absent on legacy nodes (defaults to 0 → gate
    /// falls back to the per-attempt forecast only).
    #[serde(default)]
    pub active_rss_mib: u64,
    /// Plan 2.14 (#27): the hard memory ceiling in MiB this node wants the
    /// gate to enforce. The node operator declares it (typically matching the
    /// sandbox memory cap or the host's available RAM); before this writer
    /// existed the gate's `max_rss_mib` stayed pinned to the schema default
    /// (1024 MiB) forever, so an operator on a small host (Termux 256, RPi
    /// 512, …) could never lower it and the gate let real OOM pressure
    /// through. `0` = node does not want to override the schema default
    /// (legacy / value unset — the CP then keeps whatever row value it had).
    #[serde(default)]
    pub max_rss_mib: u64,
    /// Plan 6.12: schema version of the `capabilities` array above. Absent
    /// on legacy nodes; a mismatch with the CP is logged, never a gate.
    #[serde(default)]
    pub capabilities_schema_version: Option<String>,
    /// Plan 6.12: event-version contract this node speaks for the NDJSON
    /// ingest (`1` today). Absent on legacy nodes.
    #[serde(default)]
    pub supported_event_versions: Option<String>,
    /// ADR 0029 observability: how this node delivers its **local**
    /// `AGENTGRID_ADAPTER_ENV` entries. `None` on legacy nodes — "not
    /// reported", which is deliberately distinguishable from "reported, and
    /// nothing is a plain value". Without that distinction a node that never
    /// sends the field would look exactly like a fully-migrated one.
    #[serde(default)]
    pub adapter_env_delivery: Option<AdapterEnvDelivery>,
    /// ADR 0012 reachability: the node dials the control plane through its
    /// egress proxy pool, so it is not connected directly.
    ///
    /// **A claim, not an observation.** The control plane cannot see a forward
    /// proxy — the node's request looks like any other once it arrives — so the
    /// only source for this is the node itself. `None` = the node never said
    /// (a binary older than this field, or it has not beaten since upgrading),
    /// which is *not* the same claim as `Some(false)`.
    ///
    /// The other half of the same question — is this node relayed? — is
    /// **not** here on purpose: a node cannot tell a relay from a control
    /// plane, it just has a URL. That one is observed by the control plane
    /// from the `x-agentgrid-relay-hops` header and lands in
    /// `NodeView::relay_hops`.
    #[serde(default)]
    pub egress_proxy: Option<bool>,
    /// ADR 0026 reachability: relay hops this heartbeat crossed, **filled in
    /// by the control plane** from `x-agentgrid-relay-hops` before the row is
    /// written. The node never sends it.
    ///
    /// `#[serde(skip)]` in both directions, deliberately. The value describes
    /// the *transport the request arrived on*, not anything the node knows —
    /// a node cannot tell a relay from a control plane, it just has a URL. So
    /// the only party that can observe it is the receiver, and skipping
    /// deserialization means a node cannot spoof it even by editing its own
    /// request. Skipping serialization keeps it out of the heartbeat body the
    /// node sends, where it would otherwise be a field that means nothing.
    ///
    /// `None` = this heartbeat was not observed through a relay-aware
    /// receiver (only tests reach that state).
    #[serde(skip)]
    pub relay_hops: Option<u32>,
    /// This node carries other nodes' control-plane traffic, and this is the
    /// URL they should dial (`AGENTGRID_RELAY_ADVERTISE`, or the listen address
    /// when it is concrete enough to dial).
    ///
    /// **A claim.** The control plane cannot verify it — a relay exists
    /// precisely so that the peers who can reach it are the ones who cannot
    /// reach the control plane — so the only source is the node itself. That is
    /// why the panel and `ag nodes ls` print it as an announcement rather than
    /// as a reachable address, and why `agentgrid-node-daemon probe` exists: the
    /// one party who can check it is a host that tries.
    ///
    /// `None` = this node is not a relay, or it is one whose dialable address
    /// nobody stated (a `0.0.0.0` listen with no advertise address — the host's
    /// own name is a guess that fails on the *other* machine, which is the worst
    /// place to find out). `relay_listen` tells those two apart.
    #[serde(default)]
    pub relay_url: Option<String>,
    /// Where this node listens for relay traffic (`AGENTGRID_RELAY_LISTEN`).
    ///
    /// Present with `relay_url: null` is the one state worth naming out loud: a
    /// relay that is running and announcing nothing. "Not a relay" has neither
    /// field, and the fix for each is a different variable.
    #[serde(default)]
    pub relay_listen: Option<String>,
}

/// ADR 0029: how the node hands adapter credentials to the agent.
///
/// **Counts only.** Names and values stay on the node: the control plane has no
/// business knowing which variables exist, and ADR 0028 exists precisely to
/// keep values off it. The counts are enough for the question that matters —
/// "has this node finished migrating off plain values?" — because the operator
/// can read the names in the unit file they wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AdapterEnvDelivery {
    /// Entries handed to the agent as plain values: the key is readable inside
    /// the sandbox (threat-model T13a, open for these).
    #[serde(default)]
    pub plain: u32,
    /// Entries replaced by a per-attempt capability, so the real key never
    /// enters the sandbox.
    #[serde(default)]
    pub gateway: u32,
    /// Entries replaced by a **real, short-lived, provider-issued** token
    /// (ADR 0029 F/exchange). Counted apart from `gateway` because the two are
    /// different promises: a capability is worthless outside the gateway, an
    /// exchanged token works from anywhere until the provider expires it. A
    /// panel that added them together would report the safer number for the
    /// less safe mode.
    #[serde(default)]
    pub exchange: u32,
}

/// Plan 1.8 (#15): per-account usage reported by a node in its heartbeat so
/// the control plane can surface it at `GET /v1/nodes/{id}/accounts/usage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountUsage {
    /// Credential env var the account backs (e.g. `ANTHROPIC_API_KEY`).
    pub env: String,
    /// 0-based index of the token currently in use within the pool.
    pub token_index: usize,
    /// Attempts run on this account.
    pub attempts: u64,
    /// 429 / rate-limit hits that rotated to the next token.
    pub rate_limited: u64,
}

/// A skill name + source ("project" | "user" | "managed") advertised in a
/// heartbeat. Carries no path or body — the trust ledger only needs the
/// identity, never the skill content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeartbeatSkill {
    pub name: String,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PollResponse {
    pub assignment: Option<Assignment>,
    /// Plan 0.3 item 1.2: the full assignment batch (up to the node's free
    /// concurrency slots). Legacy nodes read only `assignment` (N/N-1
    /// compat); new nodes consume every entry.
    #[serde(default)]
    pub assignments: Vec<Assignment>,
    /// Egress proxy URLs the node should use (CP-managed list). Empty = keep
    /// current; the node's own env `AGENTGRID_PROXY_URLS` always wins when set.
    #[serde(default)]
    pub proxy_urls: Vec<String>,
    /// True when `proxy_urls` is the node's **complete** pool, not merely
    /// "nothing to say".
    ///
    /// Without it an empty list is ambiguous — "you have none" and "this
    /// control plane is too old to send any" look identical — so the node has
    /// to keep its last pool, which made removing the last proxy a no-op for
    /// every node already connected. An older control plane omits the field,
    /// so the old behaviour is preserved exactly.
    #[serde(default)]
    pub proxy_urls_complete: bool,
    /// CP-managed adapter environment (e.g. route claude at a custom proxy
    /// endpoint: adapter=claude, key=ANTHROPIC_BASE_URL). Entries with
    /// adapter="*" apply to every adapter. Empty = keep current.
    ///
    /// Values travel **sealed to this node's key** (ADR 0028): the control
    /// plane stores ciphertext and cannot read it back.
    #[serde(default)]
    pub adapter_env: Vec<SealedAdapterEnvEntry>,
    /// True when `adapter_env` is the node's **complete** set, not merely the
    /// entries that changed.
    ///
    /// Without this an empty list is ambiguous — "you have none" and "this
    /// control plane is too old to send any" look identical — and the node has
    /// to keep its last snapshot, which would make `ag adapter-env rm` a
    /// no-op until the node restarts. A protocol-1 control plane omits the
    /// field, so the old behaviour is preserved exactly.
    #[serde(default)]
    pub adapter_env_complete: bool,
    /// One-shot adapter setup job delivered to poll-transport nodes.
    #[serde(default)]
    pub adapter_setup: Option<AdapterSetupPayload>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SttModelSpec {
    pub id: i64,
    pub name: String,
    pub hf_id: String,
    pub engine: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdapterSetupPayload {
    pub job_id: String,
    pub adapters: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub install: bool,
}

/// One CP-managed env-var entry, sealed for the node receiving it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedAdapterEnvEntry {
    pub adapter: String,
    pub key: String,
    /// `agentgrid_common::seal` blob, bound to `(node, adapter, key)`.
    pub sealed: String,
}

/// A CP-managed entry after the node has opened it. Never serialized back to
/// the control plane: the plaintext exists only in the node's memory, for the
/// lifetime of the attempt that needs it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterEnvEntry {
    pub adapter: String,
    pub key: String,
    pub value: String,
}

/// Per-node eligibility for a (repository, adapter) pair, with reasons when not
/// eligible (Stage 2.4 `no_eligible_nodes` visibility).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeEligibility {
    pub node_id: String,
    pub status: NodeStatus,
    pub eligible: bool,
    pub reasons: Vec<String>,
}
