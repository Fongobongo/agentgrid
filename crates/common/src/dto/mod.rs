//! API DTOs and shared helpers. Re-exported at the crate root.

use super::*;

/// Header the node must present on every attempt mutation (hardening P0
mod auth;
mod events;
mod nodes;
mod repo;
mod tasks;

pub use auth::*;
pub use events::*;
pub use nodes::*;
pub use repo::*;
pub use tasks::*;

/// item 8). One shared literal — a typo in a per-site copy would silently
/// bypass fencing (audit X-D3).
pub const FENCING_TOKEN_HEADER: &str = "x-agentgrid-fencing-token";

/// Lowercase-hex SHA-256 of `data`. Single shared implementation: the
/// opencode-profile hash round-trips CP↔node to detect config drift, so
/// every hashing site must agree on canonicalization (audit X-D1).
pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(data);
    // digest 0.11 dropped LowerHex on the output array — hex-encode by hand
    // (same canonicalization, pinned by the FIPS vector test below).
    let out = h.finalize();
    let mut s = String::with_capacity(out.len() * 2);
    for b in out {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

pub fn default_permission_interception() -> String {
    "wrapper".to_string()
}

fn default_sandbox_backend() -> String {
    "none".to_string()
}

// ----- API DTOs -----

fn default_task_max_attempts() -> u32 {
    1
}

/// Constant-time byte comparison for tokens and capabilities. Both the HA
/// cluster token and the credential gateway's admin token used to carry
/// their own copy of this loop; a length mismatch returns early because the
/// length of a secret is not secret.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

fn default_network_mode() -> String {
    "none".to_string()
}

/// Plan 5.2: roles for RBAC. `admin` = full access; `operator` = view +
/// approvals only (enforced by the control-plane middleware).
pub const ROLE_ADMIN: &str = "admin";
pub const ROLE_OPERATOR: &str = "operator";

pub fn is_valid_role(role: &str) -> bool {
    role == ROLE_ADMIN || role == ROLE_OPERATOR
}

fn default_role() -> String {
    ROLE_OPERATOR.to_string()
}

/// Node→control-plane protocol version (Stage 2.5). Bump the major on any
/// incompatible change to enroll/heartbeat/poll; a node advertising a
/// different major is marked `degraded(incompatible_protocol)`.
///
/// **2** (ADR 0028): `adapter_env` in a poll response carries sealed values
/// and the CP needs the node's X25519 public key to produce them. A protocol-1
/// node would deserialize a sealed blob into the variable it expects to be a
/// key, so it is served no CP-managed adapter env at all and keeps whatever
/// `AGENTGRID_ADAPTER_ENV` gave it locally.
pub const NODE_PROTOCOL_VERSION: &str = "2";

/// Plan 6.12: schema version of the `capabilities` array a node reports in
/// each heartbeat (what fields an `AdapterCapability` carries). Absent on
/// legacy nodes; the CP currently accepts any value and logs a mismatch —
/// the field is observability for rolling upgrades, not a gate.
pub const CAPABILITIES_SCHEMA_VERSION: &str = "1";

/// Plan 6.12: event-version contract — the envelope shape of the NDJSON
/// events a node ingests (`POST /v1/node/attempts/{id}/events`). Absent on
/// legacy nodes; unknown event kinds already fall back to a raw `log` event,
/// so a newer minor stays forward-compatible.
pub const SUPPORTED_EVENT_VERSIONS: &str = "1";

/// Plan 6.12 / 2.6: what `GET /v1/version` reports — the CP's own crate
/// version plus the node-facing contract versions, so `ag doctor` and the
/// release smoke test can assert daemon↔CP compatibility without a task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VersionInfo {
    pub control_plane: String,
    pub node_protocol: String,
    pub capabilities_schema: String,
    pub supported_event_versions: String,
}

/// Plan 6.12: build the `/v1/version` body from the CP's compile-time crate
/// version and the shared contract constants.
pub fn version_info() -> VersionInfo {
    VersionInfo {
        control_plane: env!("CARGO_PKG_VERSION").to_string(),
        node_protocol: NODE_PROTOCOL_VERSION.into(),
        capabilities_schema: CAPABILITIES_SCHEMA_VERSION.into(),
        supported_event_versions: SUPPORTED_EVENT_VERSIONS.into(),
    }
}

/// True when a node-advertised `protocol_version` is incompatible with the
/// current major. `None` (legacy node) is treated as compatible.
pub fn is_incompatible_protocol(pv: &Option<String>) -> bool {
    match pv {
        None => false,
        Some(v) => v.split('.').next().unwrap_or("") != NODE_PROTOCOL_VERSION,
    }
}

fn default_max_concurrency() -> u32 {
    1
}

/// Validate structured requirements at the trust boundary (registration):
/// sane charset/length on names, parseable version requirements,
/// non-absurd resource floors. `Ok(())` = storable.
pub fn validate_repo_requirements(r: &RepoRequirements) -> Result<(), String> {
    fn token_ok(s: &str) -> bool {
        !s.is_empty()
            && s.len() <= 64
            && s.bytes().all(|b| {
                b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.' || b == b'/'
            })
    }
    if let Some(os) = &r.os {
        if !token_ok(os) {
            return Err(format!("invalid requirements.os: {os:?}"));
        }
    }
    if let Some(arch) = &r.arch {
        if !token_ok(arch) {
            return Err(format!("invalid requirements.arch: {arch:?}"));
        }
    }
    if r.tools.len() > 32 {
        return Err("requirements.tools: at most 32 entries".to_string());
    }
    for t in &r.tools {
        if !token_ok(&t.name) {
            return Err(format!("invalid tool name: {:?}", t.name));
        }
        if !valid_version_req(&t.version_req) {
            return Err(format!(
                "invalid version_req for tool {:?}: {:?}",
                t.name, t.version_req
            ));
        }
    }
    // Resource floors: >0 when present, below absurd (1 TiB) so a typo
    // like 999999999 cannot silently fence every node off.
    for (label, v) in [("memory_mb", r.memory_mb), ("disk_mb", r.disk_mb)] {
        if let Some(mb) = v {
            if mb == 0 || mb > 1_048_576 {
                return Err(format!("invalid requirements.{label}: {mb}"));
            }
        }
    }
    Ok(())
}

/// Validate GitHub write-back refs at the trust boundary (task/run create):
/// `owner/name` shape (same rules the node enforces before `git push`) and a
/// positive issue number. `github_push` without a repo, or `github_create`
/// without push+repo, is rejected — a malformed target must 400 here, not
/// die later in a `github_push_failed` log on a `succeeded` task.
pub fn validate_github_refs(
    github_push: bool,
    github_repo: Option<&str>,
    github_issue: Option<i64>,
    github_create: bool,
) -> Result<(), String> {
    let ok_part = |s: &str| {
        !s.is_empty()
            && s.len() <= 128
            && s.chars()
                .all(|c| c.is_alphanumeric() || c == '-' || c == '_' || c == '.')
    };
    match github_repo {
        Some(repo) => {
            let mut parts = repo.split('/');
            let (owner, name) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            if parts.next().is_some() || !ok_part(owner) || !ok_part(name) {
                return Err(format!("invalid github_repo (want owner/name): {repo:?}"));
            }
        }
        None if github_push || github_create => {
            return Err("github_push/github_create require github_repo".to_string());
        }
        None => {}
    }
    if let Some(n) = github_issue {
        if n <= 0 {
            return Err(format!("invalid github_issue: {n}"));
        }
    }
    if github_create && !github_push {
        return Err("github_create requires github_push".to_string());
    }
    Ok(())
}

fn default_agent_role() -> String {
    "worker".into()
}

/// Unified response envelope for list endpoints with keyset cursor pagination.
/// Returns `items` and optional `next_cursor` for the next page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListResponse<T> {
    pub items: Vec<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

impl<T> ListResponse<T> {
    pub fn new(items: Vec<T>, next_cursor: Option<String>) -> Self {
        Self { items, next_cursor }
    }
}

fn default_learning_confidence() -> f64 {
    0.5
}
