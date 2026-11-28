//! events DTOs. Re-exported from `crate`.

use super::*;

/// Stored event kinds. Mirrors the spec's `status | stdout | stderr | tool |
/// artifact | metric` plus `result`/`error` carried over from the adapter
/// contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventType {
    Status,
    Stdout,
    Stderr,
    Tool,
    Artifact,
    Metric,
    Result,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IncomingEvent {
    pub sequence: u64,
    pub r#type: EventType,
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IngestEventsRequest {
    pub events: Vec<IncomingEvent>,
}

/// Response to `POST /v1/node/attempts/{id}/events`.
///
/// `highest_contiguous_sequence` is the largest in-order sequence the control
/// plane currently holds for this attempt: the contiguous run of sequences
/// 1..=N present in `task_events`. A client that batched up to S and gets back
/// `highest_contiguous_sequence < S` knows the CP has a gap (some earlier batch
/// did not land); one that gets `>= S` knows the full prefix landed. This is
/// purely advisory today (hardening P1 item 14): the durable outbox still
/// drives redelivery, so a client may safely ignore it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct IngestEventsAck {
    pub accepted: u64,
    pub highest_contiguous_sequence: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CompleteAttemptRequest {
    pub exit_code: i32,
    /// Commit SHA produced by the attempt, if it ran in a git worktree.
    #[serde(default)]
    pub commit_sha: Option<String>,
    /// Hardening P2 item 32-5: the exact upstream commit this attempt started
    /// from (the resolved base). Persisted on the attempt row so the prepared
    /// base can be reconstructed later. Populated by the node daemon; NULL when
    /// the node did not pin/report a base (default-branch checkout, or plain
    /// non-git tasks).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_base_sha: Option<String>,
    /// Hardening P1 item 32: the remote HEAD SHA captured at attempt *start*
    /// (before the agent ran), so audits/diffs can reconstruct what upstream
    /// looked like when the attempt began — independent of the resolved base.
    /// Populated by the node daemon; NULL when not a git repo / not reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_head_at_start: Option<String>,
    /// Hardening P1 item 32: the remote HEAD SHA captured at attempt *finish*
    /// (after the agent ran / before completion). Captures upstream moves that
    /// happened during the attempt; useful for quarantine / re-run decisions.
    /// Populated by the node daemon; NULL when not a git repo / not reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_head_at_finish: Option<String>,
    /// Distinct failure category: `agent_failed` vs `validation_failed` etc.
    #[serde(default)]
    pub error_code: Option<String>,
    /// ACP session id returned by `session/new`, so the control plane can offer
    /// it as `parent_acp_session_id` for a follow-up task (Stage 11.5).
    #[serde(default)]
    pub acp_session_id: Option<String>,
    /// Stage 13 plan expansion: an `expandable` architect step may emit a
    /// machine-readable plan (YAML/JSON, an array of worker steps). Persisted on
    /// the attempt row; when the architect step succeeds, the run pauses in
    /// `PlanReady` and awaits approval before the plan is parsed (via
    /// `parse_plan_steps`) and expanded into new workflow steps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Stage 13: optional provenance record — an external id that links
    /// this attempt's outcome back to the system that requested it
    /// (Entire/h5i/Guild). Carried through to the attempt row so operators
    /// can trace a run back to its external origin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<ProvenanceRecord>,
    /// Hardening P1 item 11: artifact names this attempt staged locally but
    /// could not deliver before completion (control plane was down). The node
    /// retries them on the next startup; the CP records the list so operators
    /// can see which artifacts are still owed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_artifacts: Vec<String>,
    /// Competitor-gap feature (convergence metrics, loop-engineering): how
    /// many feedback-loop rounds the node ran for this attempt (agent exit 0
    /// but validation failed -> re-spawn with the error). 0 = no feedback
    /// loop or the ACP path (single-shot). Lets operators see how hard a
    /// task had to fight to converge.
    #[serde(default)]
    pub validation_rounds: u32,
}

/// A provenance link between an attempt and the external system that
/// originated it (Entire/h5i/Guild MCP). Only carries identifiers — never
/// secrets — so it is safe to persist and surface in the UI/API.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ProvenanceRecord {
    /// Which external system produced this run (`entire`/`h5i`/`guild`/...).
    pub originator: String,
    /// Opaque id in that system (e.g. a project/workflow id).
    pub external_id: String,
    /// Optional human-readable label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Security profile used for this attempt (Stage 4.2 hardening).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security_profile: Option<String>,
}

/// Upload a text artifact (e.g. `changes.patch`) from a node to the control plane.
///
/// Legacy text path: `content` is UTF-8 text. Binary artifacts (binary diffs,
/// archives, images) must use the raw-bytes endpoint instead — a UTF-8 round
/// trip corrupts them. `media_type`/`sha256` are optional metadata honoured by
/// both paths so a downloader always gets the stored content type and a
/// caller can verify integrity.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UploadArtifactRequest {
    pub name: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// Metadata for a stored artifact (binary-safe path). `size_bytes` is the raw
/// byte length; `media_type` is the stored content type (default
/// `application/octet-stream`); `sha256` is the hex SHA-256 of the bytes, if
/// the uploader provided one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArtifactMeta {
    #[serde(default)]
    pub name: String,
    pub size_bytes: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// Hardening P0 item 3: the upload response carries back the artifact name,
/// stored size, media type and the server-computed SHA-256 so a client can
/// verify integrity without a separate GET. (Supersedes the old bare `200`.)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArtifactUploadResponse {
    pub name: String,
    pub size_bytes: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    pub sha256: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EventsQuery {
    /// Legacy per-attempt cursor (pre-0037 clients). Prefer `after_ingest`.
    #[serde(default)]
    pub after_sequence: u64,
    /// Hardening P0 item 9: resume after this global ingest cursor.
    #[serde(default)]
    pub after_ingest: Option<u64>,
    /// Hardening P0 item 9: server-side page size cap (default 1000).
    #[serde(default)]
    pub limit: Option<u64>,
    /// Plan 6.7 (#579): tail mode — return the LAST N events (ascending)
    /// instead of paging forward from a cursor, so Task details paints
    /// fast without walking the whole history. Applies only when no
    /// forward cursor is set (`after_ingest`/`after_sequence` win); the
    /// server clamps to 1..=2000. `None`/0 = forward paging (unchanged).
    #[serde(default)]
    pub tail: Option<u64>,
}

/// whole-file comment. Aggregated into a rework task prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchAnnotation {
    pub id: String,
    pub attempt_id: String,
    pub file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_start: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_end: Option<i64>,
    pub comment: String,
    pub created_at: String,
}

/// Plan 1.6 (#3b): create one inline annotation on an attempt's diff/plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateAnnotationRequest {
    pub file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_start: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_end: Option<i64>,
    pub comment: String,
}

/// Plan 1.6 (#3b): "send for rework" — start a new task that re-runs the
/// original work with the reviewer's inline annotations folded into the
/// prompt. The CP looks up the annotated attempt's owning task for the
/// original prompt + repo/adapter, appends an `[ANNOTATIONS]` block, and
/// creates a fresh task. Returns the new task id so the caller can poll.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReworkResponse {
    pub task_id: String,
}

/// Competitor-gap feature: one hit of `GET /v1/search/events` — a task event
/// whose payload matched the FTS5 query. `event_type` is the stored string
/// form of [`EventType`] (snake_case); the payload is the raw event JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventSearchHit {
    pub task_id: String,
    pub attempt_id: String,
    pub sequence: i64,
    pub event_type: String,
    pub payload: String,
}
