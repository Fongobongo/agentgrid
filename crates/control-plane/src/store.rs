//! SQLite-backed storage for the control plane (Stage 2.1).
//!
//! WAL mode, `synchronous=NORMAL`, `busy_timeout=5000`, 4-connection pool.
//! Assignment is atomic: a short `BEGIN IMMEDIATE`-style write transaction
//! selects a queued task, conditionally `UPDATE ... WHERE status='queued'`,
//! and checks `rows_affected` so concurrent schedulers can never double-assign.

use std::any::Any;
use std::pin::Pin;
use std::time::Duration;

use agentgrid_common::{
    AgentProfile, ApprovalStatus, ApprovalView, AttemptStatus, EventType, InvalidTransition,
    McpServer, NodeStatus, NodeView, PollRequest, SkillTrustView, TaskStatus, TaskView,
    WorkflowBudget, WorkflowSchedule,
};
use anyhow::Result;
use sqlx::pool::PoolOptions;

use sqlx::sqlite::{
    Sqlite, SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqliteSynchronous,
};
use sqlx::Row;

/// A boxed future: the store's HA-facing traits must be object-safe so a
/// single `Arc<dyn WritePolicy>` can stand for single, gate-only and fully
/// replicated modes alike.
pub type BoxFuture<'a, T> = Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// Target sequence plus concatenated inverted changesets for a rewind.
pub type RewindPlan = Option<(u64, Vec<u8>)>;

/// What the store needs from HA write coordination. The store defines this
/// interface; HA implements it. That keeps persistence independent of
/// elections, replication transport and the runtime that owns them.
pub trait WritePolicy: Send + Sync {
    /// Check at `BEGIN` that this node may accept a write.
    fn assert_writable(&self) -> Result<()>;
    /// Check again at `COMMIT`, when the lease may have expired mid-write.
    fn assert_still_writable(&self) -> Result<()>;
    fn note_fenced_write(&self);
    fn epoch(&self) -> u64;
    fn is_leader(&self) -> bool;
    /// Typed fencing error for an epoch mismatch, without leaking HA's type.
    fn epoch_mismatch(&self) -> anyhow::Error;
    /// Attach a changeset recorder, if incremental replication is configured.
    fn attach_session<'a>(
        &'a self,
        tx: &'a mut sqlx::SqliteConnection,
    ) -> BoxFuture<'a, Result<Option<Box<dyn ChangesetSession>>>>;
    fn has_replication(&self) -> bool;
    /// Start shipping changesets to peers. Idempotent.
    fn start_replication(&self);
    fn max_changeset_bytes(&self) -> u64;
    fn request_snapshot(&self);
    fn enqueue<'a>(
        &'a self,
        seq: u64,
        bytes: Vec<u8>,
    ) -> BoxFuture<'a, Result<Option<Box<dyn Any + Send>>>>;
    fn await_sync(&self, ticket: Box<dyn Any + Send>) -> BoxFuture<'_, Result<()>>;
    /// Plan an undo of unreplicated writes: target sequence plus inverted
    /// changesets. Applying the plan is the store's job.
    fn rewind_plan<'a>(&'a self, local: u64, hint: u64) -> BoxFuture<'a, Result<RewindPlan>>;
}

/// One transaction's changeset recorder. Kept opaque so the store never names
/// a concrete SQLite session type.
pub trait ChangesetSession: Send {
    fn take_changeset<'a>(
        &'a mut self,
        conn: &'a mut sqlx::SqliteConnection,
    ) -> BoxFuture<'a, Result<Option<Vec<u8>>>>;
}

/// Builds the write policy for a store. HA implements this so the store can
/// ask for a policy without naming HA types or reaching for a connection pool.
pub trait PolicyFactory: Send + Sync {
    fn build<'a>(
        &'a self,
        pool: &'a sqlx::SqlitePool,
    ) -> BoxFuture<'a, Result<std::sync::Arc<dyn WritePolicy>>>;
}

#[path = "store/internal/adapter_env.rs"]
mod adapter_env;
#[path = "store/internal/agents.rs"]
mod agents;
mod cp_migrations;
pub use cp_migrations::{CpMigration, MigrationHost, MigrationState};
#[path = "store/internal/approvals.rs"]
mod approvals;
#[path = "store/internal/artifacts.rs"]
mod artifacts;
mod attempts;
#[path = "store/internal/audit.rs"]
mod audit;
#[path = "store/internal/changeset.rs"]
pub(crate) mod changeset;
#[path = "store/internal/conversations.rs"]
mod conversations;
mod event_codec;
mod events;
#[path = "store/internal/fallbacks.rs"]
pub(crate) mod fallbacks;
mod ha;
pub use ha::ApplyOutcome;
mod learnings;
mod maintenance;
#[path = "store/internal/model_catalog.rs"]
pub(crate) mod model_catalog;
#[path = "store/internal/model_route_health.rs"]
pub(crate) mod model_route_health;
// Plan 6.7: pure zstd-compression decision (routes tests prove the 30%
// floor + round-trip without touching the store internals) and the opened
// streaming-artifact handle the download handlers consume.
pub use artifacts::compress_if_worthwhile_pub;
pub use artifacts::{ArtifactBlob, OpenArtifact};
#[path = "store/internal/installs.rs"]
mod installs;
pub use installs::InstallRecord;
mod nodes;
pub(crate) mod opencode_profiles;
#[path = "store/internal/profiles.rs"]
mod profiles;
#[path = "store/internal/projects.rs"]
mod projects;
#[path = "store/internal/proxies.rs"]
mod proxies;
pub(crate) mod repositories;
#[path = "store/internal/roles.rs"]
pub(crate) mod roles;
mod scheduler;
mod shared_context;
#[path = "store/internal/stt.rs"]
pub(crate) mod stt;
#[path = "store/internal/skills.rs"]
mod skills;
#[path = "store/internal/telegram_integration.rs"]
pub(crate) mod telegram_integration;
mod tasks;
#[cfg(test)]
pub(crate) use tasks::resolved_timeout;
mod users;
mod workflows;

const ASSIGNMENT_LEASE_SECS: i64 = 30;
/// Window after assignment within which the node must ack (Stage 1.3). An
/// unacked assignment is reverted (returned to the queue) once this passes.
const ACK_DEADLINE_SECS: i64 = 30;
/// Hardening P0 item 9: server-side page size cap for `GET /v1/tasks/{id}/events`.
const DEFAULT_EVENT_PAGE: u64 = 1000;

/// Operator knobs that used to be re-read from the process environment on
/// every assignment (and on every eligibility query). Parsed once when the
/// store opens: a bad value falls back to the same default it used to, but
/// the fallback is now deterministic for the lifetime of the store.
#[derive(Clone, Debug)]
pub(crate) struct StoreLimits {
    pub(crate) critical_disk_mb: u64,
    pub(crate) capacity_pressure: bool,
    pub(crate) min_free_mem_mb: u64,
    pub(crate) min_free_disk_mb: u64,
    pub(crate) cpus_per_node: f64,
    pub(crate) max_load_per_cpu: f64,
    /// Default lifetime when the request does not set one.
    pub(crate) default_task_timeout_secs: u64,
    /// Optional wall-clock limit for implementation steps of an assembly.
    pub(crate) assembly_worker_timeout_secs: Option<u64>,
    pub(crate) reserve_front_slot: bool,
    pub(crate) worker_memory_mb: u64,
    pub(crate) worker_build_jobs: u64,
}

impl Default for StoreLimits {
    fn default() -> Self {
        Self {
            critical_disk_mb: 512,
            capacity_pressure: true,
            min_free_mem_mb: 1024,
            min_free_disk_mb: 2048,
            cpus_per_node: 0.0,
            max_load_per_cpu: 2.0,
            default_task_timeout_secs: 0,
            assembly_worker_timeout_secs: None,
            reserve_front_slot: false,
            worker_memory_mb: 0,
            worker_build_jobs: 0,
        }
    }
}

impl StoreLimits {
    fn from_env() -> Self {
        let defaults = Self::default();
        let u64_env = |name: &str, fallback: u64| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(fallback)
        };
        let f64_env = |name: &str, fallback: f64| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(fallback)
        };
        Self {
            critical_disk_mb: u64_env("AGENTGRID_DISK_CRITICAL_MB", defaults.critical_disk_mb),
            capacity_pressure: std::env::var("AGENTGRID_CAPACITY_PRESSURE")
                .map(|v| v != "0")
                .unwrap_or(defaults.capacity_pressure),
            min_free_mem_mb: u64_env("AGENTGRID_MIN_FREE_MEM_MB", defaults.min_free_mem_mb),
            min_free_disk_mb: u64_env("AGENTGRID_MIN_FREE_DISK_MB", defaults.min_free_disk_mb),
            cpus_per_node: f64_env("AGENTGRID_CPUS_PER_NODE", defaults.cpus_per_node),
            max_load_per_cpu: f64_env("AGENTGRID_MAX_LOAD_PER_CPU", defaults.max_load_per_cpu),
            worker_memory_mb: u64_env("AGENTGRID_WORKER_MEMORY_MB", 0),
            worker_build_jobs: u64_env("AGENTGRID_WORKER_BUILD_JOBS", 0),
            reserve_front_slot: u64_env("AGENTGRID_RESERVE_FRONT_SLOT", 0) == 1,
            assembly_worker_timeout_secs: std::env::var("AGENTGRID_ASSEMBLY_WORKER_TIMEOUT_SECS")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .filter(|&secs| secs > 0)
                .map(|secs| secs.clamp(60, 86_400)),
            default_task_timeout_secs: match u64_env(
                "AGENTGRID_DEFAULT_TASK_TIMEOUT_SECS",
                defaults.default_task_timeout_secs,
            ) {
                0 => 0,
                secs => secs.clamp(60, 86_400),
            },
        }
    }
}

#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
    /// Capacity/health thresholds, parsed once at open (hot-path env reads
    /// used to happen on every assignment and every eligibility query).
    limits: std::sync::Arc<StoreLimits>,
    /// Database file path (metrics, HA snapshots, in-place restore).
    db_path: std::path::PathBuf,
    artifact_root: std::path::PathBuf,
    /// `None` in single mode. In HA mode the policy fences every write and,
    /// once replication is attached, records a changeset for it. HA supplies
    /// the implementation; the store only knows the trait.
    policy: Option<std::sync::Arc<dyn WritePolicy>>,
    /// Observability: last scheduler latency (queued→assigned) in ms and total
    /// assignments (Stage 2.5 ops). Wrapped in Arc so `Store` can derive Clone.
    pub(crate) scheduler_latency_ms: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub(crate) scheduler_assignments: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Stage 2.5 ops: last `PRAGMA wal_checkpoint(TRUNCATE)` duration in ms.
    pub(crate) checkpoint_ms: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Stage 2.5 ops: cumulative count of `SQLITE_BUSY`-class failures.
    pub(crate) sqlite_busy: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Write transactions begun by THIS store (per-instance counterpart of
    /// the process-wide `write_txn_stats` counter; tests that assert an exact
    /// transaction count need per-store isolation because the lib suites run
    /// tests in parallel).
    pub(crate) write_txn_count: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Unix timestamp of the last successful automatic backup (0 = never).
    pub(crate) last_backup_at: std::sync::Arc<std::sync::atomic::AtomicI64>,
    /// Cumulative count of failed automatic backups.
    pub(crate) backup_errors: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Hardening P2 item 35: cumulative count of expired-lease reverts
    /// (the lease/ACK race path that re-queues an unconfirmed assignment).
    pub(crate) lease_reverts: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Hardening P2 item 35: cumulative count of nodes whose `active_attempts`
    /// counter was found drifted from the live attempt rows on a reconcile.
    pub(crate) active_attempt_drift: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Hardening P2 item 35: cumulative bytes reclaimed by artifact retention.
    pub(crate) artifact_cleanup_bytes: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Number of artifact cleanup runs.
    pub(crate) artifact_cleanup_runs: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Number of artifact cleanup failures.
    pub(crate) artifact_cleanup_failures: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Total duration of artifact cleanup runs in seconds.
    pub(crate) artifact_cleanup_duration_secs: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Hardening P2 item 35: validation duration histogram (CP-computed from
    /// the `validating`-state window) and outcome distribution.
    pub(crate) validation_duration_sum: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub(crate) validation_duration_count: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub(crate) validation_outcomes:
        std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, u64>>>,
    /// Hardening P2 item 35: security-profile distribution across attempts
    /// (from provenance).
    pub(crate) security_profile_attempts:
        std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, u64>>>,
    /// Circuit breaker for the shared maintenance pipeline. After three
    /// consecutive failures, skip maintenance for one minute instead of
    /// hammering a broken database every 15 seconds.
    pub(crate) maintenance_circuit:
        std::sync::Arc<std::sync::Mutex<maintenance::MaintenanceCircuit>>,
    /// TTL cache of the statvfs result: free_bytes() is called on every
    /// try_assign (async hot path) and the syscall must not run each time.
    pub(crate) free_bytes_cache:
        std::sync::Arc<std::sync::Mutex<Option<(std::time::Instant, u64)>>>,
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// Audit X-D3: shared keyset-pagination scaffolding. Six list queries used to
/// carry copy-pasted copies of the cursor predicate / order clause / page
/// cap, which had already drifted (only tasks.rs carried the binding-order
/// comment). A cursor-semantics fix now lands once.
pub(super) const KEYSET_PREDICATE: &str = " AND (created_at > ? OR (created_at = ? AND id > ?))";
pub(super) const KEYSET_ORDER: &str = " ORDER BY created_at ASC, id ASC LIMIT ?";

/// Server-side page cap + default for every keyset list (hardening P2 item 20).
pub(super) fn page_limit(limit: Option<u64>) -> i64 {
    limit.unwrap_or(100).min(1000) as i64
}

/// True when an sqlx error is a SQLite lock-contention failure (`database is
/// locked` / `database table is locked`), which is safe to retry with backoff.
fn is_locked_err(e: &anyhow::Error) -> bool {
    if let Some(sqlx::Error::Database(dberr)) = e.downcast_ref::<sqlx::Error>() {
        let m = dberr.message().to_ascii_lowercase();
        return m.contains("database is locked") || m.contains("database table is locked");
    }
    false
}

/// Plan 0.3 stage 0: write-path counters for load observability. `busy` is
/// incremented when a `BEGIN IMMEDIATE` still cannot take the write lock
/// after the 5s `busy_timeout` — a direct signal of writer contention.
static WRITE_TXNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static WRITE_BUSY_FAILURES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Plan 0.3 item 1.1: single-writer gate. SQLite allows one writer at a
/// time; letting many tasks race `BEGIN IMMEDIATE` burns time on lock
/// waits (`busy_timeout` backoff) under load. Holding one permit across
/// the whole transaction serializes writers in FIFO order, so the lock is
/// never contended and `busy_timeout` is only a safety net.
static WRITE_GATE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

/// (write transactions begun, write-lock failures) since process start.
pub fn write_txn_stats() -> (u64, u64) {
    (
        WRITE_TXNS.load(std::sync::atomic::Ordering::Relaxed),
        WRITE_BUSY_FAILURES.load(std::sync::atomic::Ordering::Relaxed),
    )
}

/// A write transaction holding the single-writer gate permit (plan 0.3 1.1).
/// Derefs to `SqliteConnection` (same as `sqlx::Transaction` does), so query
/// call sites work unchanged; the gate permit is released when the
/// transaction commits, rolls back, or is dropped. Never acquire two of
/// these in the same task (the gate is non-reentrant and would deadlock).
pub struct WriteTxn<'a> {
    /// Session recording changes for incremental replication. Declared before
    /// `tx` so it is deleted before the connection is released on drop.
    session: Option<Box<dyn ChangesetSession>>,
    tx: sqlx::Transaction<'a, sqlx::Sqlite>,
    _permit: tokio::sync::SemaphorePermit<'static>,
    /// Re-checked at commit: the lease can expire, or replication can be lost,
    /// while the transaction runs.
    policy: Option<std::sync::Arc<dyn WritePolicy>>,
}

impl std::ops::Deref for WriteTxn<'_> {
    type Target = sqlx::SqliteConnection;
    fn deref(&self) -> &Self::Target {
        &self.tx
    }
}

impl std::ops::DerefMut for WriteTxn<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.tx
    }
}

impl<'a> WriteTxn<'a> {
    pub async fn commit(self) -> Result<()> {
        let Self {
            mut session,
            mut tx,
            _permit,
            policy,
        } = self;
        // Last check before the row becomes durable. `begin_checked` asked the
        // same question at BEGIN, but the answer can change while the
        // transaction runs: a lease that expires mid-transaction means another
        // replica may already have been elected and be writing the same rows.
        // A refusal here rolls back, so the write never happened — which is
        // what makes it safe to answer an error.
        if let Some(policy) = policy.as_deref() {
            if let Err(e) = policy.assert_still_writable() {
                drop(session.take());
                tx.rollback().await?;
                return Err(e);
            }
        }
        let (Some(policy), Some(mut session)) = (policy.as_deref(), session.take()) else {
            return Ok(tx.commit().await?);
        };
        let changes = session.take_changeset(&mut tx).await?;
        drop(session);
        let Some(bytes) = changes else {
            return Ok(tx.commit().await?);
        };
        if bytes.len() as u64 > policy.max_changeset_bytes() {
            tx.commit().await?;
            tracing::warn!(
                bytes = bytes.len(),
                cap = policy.max_changeset_bytes(),
                "write transaction exceeds the incremental changeset cap; \
                 requesting a snapshot instead of shipping it"
            );
            policy.request_snapshot();
            return Ok(());
        }
        // The sequence bump is part of the transaction, so an increment can
        // never be lost or reordered relative to the data it carries.
        let seq: i64 = sqlx::query_scalar(
            "UPDATE ha_cluster_state SET repl_seq = repl_seq + 1, updated_at = ? \
             WHERE id = 1 RETURNING repl_seq",
        )
        .bind(now_iso())
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        // Group commit: the job is enqueued in sequence order while the gate
        // is still held, then the permit is released before the quorum round
        // trip. The worker may batch this job with later ones, but each writer
        // still waits for its own acknowledgement before answering the client.
        let wait = policy.enqueue(seq.max(0) as u64, bytes).await?;
        drop(_permit);
        match wait {
            Some(wait) => policy.await_sync(wait).await,
            None => Ok(()),
        }
    }

    pub async fn rollback(self) -> Result<()> {
        let Self { session, tx, .. } = self;
        drop(session);
        Ok(tx.rollback().await?)
    }
}

/// Begin a `BEGIN IMMEDIATE` write transaction. The default `pool.begin()` uses
/// a deferred BEGIN that takes the write lock only at the first UPDATE, so two
/// readers can both pass a `SELECT ... WHERE status=...` guard and then race
/// on the flip. `BEGIN IMMEDIATE` takes the RESERVED lock up front, serializing
/// the flip and making compare-and-set guards sound (hardening P0 item 7).
/// The returned [`WriteTxn`] holds the process-wide write gate (plan 0.3 1.1),
/// so writers queue in FIFO instead of contending on the SQLite lock.
async fn begin_immediate(pool: &sqlx::SqlitePool) -> Result<WriteTxn<'static>> {
    let permit = WRITE_GATE
        .acquire()
        .await
        .expect("write gate semaphore closed");
    match pool.begin_with("BEGIN IMMEDIATE").await {
        Ok(tx) => {
            WRITE_TXNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(WriteTxn {
                session: None,
                tx,
                _permit: permit,
                policy: None,
            })
        }
        Err(e) => {
            let msg = format!("{e}").to_ascii_lowercase();
            if msg.contains("busy") || msg.contains("locked") {
                WRITE_BUSY_FAILURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            Err(e.into())
        }
    }
}

/// HA-fenced variant of [`begin_immediate`]. In HA mode it refuses writes on a
/// standby or past-lease leader, then re-reads the replicated epoch inside the
/// transaction so an old leader that missed a promotion cannot commit. With
/// incremental replication configured, the transaction also records a SQLite
/// changeset for the peer replicas.
async fn begin_checked(
    pool: &SqlitePool,
    policy: Option<&std::sync::Arc<dyn WritePolicy>>,
) -> Result<WriteTxn<'static>> {
    let mut tx = match policy {
        Some(policy) => {
            policy.assert_writable()?;
            let mut tx = begin_immediate(pool).await?;
            // The lease can expire while queued on the write gate. Not counted
            // as an admitted write twice — the admission was the check above.
            if let Err(e) = policy.assert_still_writable() {
                tx.rollback().await?;
                return Err(e);
            }
            let epoch: i64 = sqlx::query_scalar("SELECT epoch FROM ha_cluster_state WHERE id = 1")
                .fetch_one(&mut *tx)
                .await?;
            if epoch as u64 != policy.epoch() {
                policy.note_fenced_write();
                let err = policy.epoch_mismatch();
                tx.rollback().await?;
                return Err(err);
            }
            // Kept on the transaction so `commit` can ask the same question
            // again, after the handler has done its work.
            tx.policy = Some(policy.clone());
            tx
        }
        None => begin_immediate(pool).await?,
    };
    if let Some(policy) = policy {
        match policy.attach_session(&mut tx).await {
            Ok(session) => tx.session = session,
            Err(e) => {
                tx.rollback().await?;
                return Err(e);
            }
        }
    }
    Ok(tx)
}

/// Parse a profile autonomy string (`l0`..`l4`) into an `AutonomyLevel`.
fn parse_autonomy_level(s: &str) -> Option<agentgrid_common::AutonomyLevel> {
    serde_json::from_value(serde_json::Value::String(s.trim().to_ascii_lowercase())).ok()
}

/// Parse an RFC3339 timestamp into a unix epoch seconds.
fn iso_to_unix(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.timestamp())
}

/// Format a unix epoch seconds as RFC3339 (UTC).
fn unix_to_iso(unix: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(unix, 0)
        .map(|d| d.to_rfc3339())
        .unwrap_or_default()
}

/// Build a `WorkflowSchedule` from a row.
fn schedule_from_row(r: &sqlx::sqlite::SqliteRow) -> WorkflowSchedule {
    WorkflowSchedule {
        id: r.try_get("id").unwrap_or_default(),
        template_id: r.try_get("template_id").unwrap_or_default(),
        interval_seconds: r.try_get("interval_seconds").unwrap_or(60),
        autonomy: r.try_get("autonomy").unwrap_or_else(|_| "l2".to_string()),
        last_run_at: r.try_get("last_run_at").unwrap_or_default(),
        enabled: r.try_get::<i64, _>("enabled").unwrap_or(1) != 0,
        created_at: r.try_get("created_at").unwrap_or_default(),
    }
}

fn iso_plus_secs(secs: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::seconds(secs)).to_rfc3339()
}

fn event_type_str(e: EventType) -> String {
    serde_json::to_value(e)
        .ok()
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap_or_default()
}

fn from_snake<T: serde::de::DeserializeOwned>(s: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(s.to_string())).ok()
}

/// Hardening P0: an opaque ID (attempt/node/task/session id) is a short token
/// of `[A-Za-z0-9_-]` only. No path separators, no dots, no control chars, no
/// traversal — safe to join into a filesystem path or interpolate into a SQL
/// bound parameter. UUIDv4 / ULID / nanoid all fit; anything else is rejected.
pub fn is_safe_opaque_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Plan 535: artifact name safety (no traversal, no control chars) — shared by
/// the routes and the artifact service. A crafted name must never escape the
/// artifact root via a path join; reject early as 404/400 so a denial does not
/// disclose whether the task/artifact exists.
pub fn is_safe_artifact_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 255 {
        return false;
    }
    if name.contains('/') || name.contains('\\') || name.contains('\0') {
        return false;
    }
    if name == "." || name == ".." || name.starts_with("../") || name.starts_with("..\\") {
        return false;
    }
    name.chars().all(|c| !c.is_control())
}

#[cfg(test)]
#[path = "store/tests/mod.rs"]
mod store_tests;
fn sha256_hex(s: &str) -> String {
    agentgrid_common::sha256_hex(s.as_bytes())
}

/// SHA-256 of raw bytes as lowercase hex (used for artifact integrity).
fn sha256_bytes_hex(b: &[u8]) -> String {
    agentgrid_common::sha256_hex(b)
}

/// Error from [`Store::save_artifact_bytes`]. `HashMismatch` means the
/// caller-supplied sha256 hint disagrees with the server-computed SHA-256
/// of the uploaded bytes; the handler maps it to `422`.
#[derive(Debug)]
pub enum StoreArtifactError {
    HashMismatch { expected: String, computed: String },
    InvalidAttemptId,
    Other(anyhow::Error),
}

impl std::fmt::Display for StoreArtifactError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreArtifactError::HashMismatch { expected, computed } => {
                write!(
                    f,
                    "artifact sha256 mismatch: header={expected} computed={computed}"
                )
            }
            StoreArtifactError::InvalidAttemptId => write!(f, "invalid attempt_id"),
            StoreArtifactError::Other(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for StoreArtifactError {}

impl From<anyhow::Error> for StoreArtifactError {
    fn from(e: anyhow::Error) -> Self {
        StoreArtifactError::Other(e)
    }
}

impl From<std::io::Error> for StoreArtifactError {
    fn from(e: std::io::Error) -> Self {
        StoreArtifactError::Other(e.into())
    }
}

impl From<sqlx::Error> for StoreArtifactError {
    fn from(e: sqlx::Error) -> Self {
        StoreArtifactError::Other(e.into())
    }
}

/// Error from a state-machine transition in the store. Returned when an
/// operation attempts an invalid status transition (e.g., completing an
/// already-terminal attempt, retrying a non-terminal task). Mapped to 409
/// Conflict by the HTTP layer.
#[derive(Debug, thiserror::Error)]
#[error("invalid transition: {0}")]
pub struct StoreTransitionError(pub InvalidTransition);

impl From<InvalidTransition> for StoreTransitionError {
    fn from(e: InvalidTransition) -> Self {
        StoreTransitionError(e)
    }
}

/// Argon2id hash of a password (Stage 4.1).
fn event_type_of(s: &str) -> EventType {
    from_snake(s).unwrap_or(EventType::Stdout)
}

fn status_str(s: TaskStatus) -> String {
    serde_json::to_value(s)
        .ok()
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap_or_default()
}

fn attempt_status_str(s: AttemptStatus) -> String {
    serde_json::to_value(s)
        .ok()
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap_or_default()
}

fn node_status_str(s: NodeStatus) -> String {
    serde_json::to_value(s)
        .ok()
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap_or_default()
}

impl Store {
    /// The underlying pool, for callers that need raw SQL (ops/tests).
    /// Online, transactionally consistent copy of the database to `path`.
    /// `VACUUM INTO` works while the CP is serving traffic (unlike a raw file
    /// copy of a WAL database), so migration does not need a maintenance stop.
    pub async fn backup_db_to(&self, path: &str) -> Result<()> {
        sqlx::query("VACUUM INTO ?")
            .bind(path)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Begin a write transaction on this store, counting it in the
    /// per-instance [`Self::write_txn_count`] (see the field doc: exact-count
    /// test assertions need per-store isolation under parallel test runs).
    pub(crate) async fn write_txn(&self) -> Result<WriteTxn<'static>> {
        let tx = self.fenced_txn().await?;
        self.write_txn_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(tx)
    }

    /// Fenced write transaction without bumping the per-store counter.
    pub(crate) async fn fenced_txn(&self) -> Result<WriteTxn<'static>> {
        begin_checked(&self.pool, self.policy.as_ref()).await
    }

    /// Execute one statement as a fenced, replicated write transaction.
    /// Single-statement writes use this instead of hitting the pool directly:
    /// on a standby the write is refused, and with incremental replication the
    /// statement is captured in a changeset for the data replicas.
    pub(crate) async fn write_one<'q>(
        &self,
        query: sqlx::query::Query<'q, Sqlite, sqlx::sqlite::SqliteArguments>,
    ) -> Result<sqlx::sqlite::SqliteQueryResult> {
        let mut tx = self.write_txn().await?;
        let res = query.execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(res)
    }

    /// True in single mode or on the current leader. Background loops use this
    /// to idle on standbys without touching the database.
    pub(crate) fn ha_allows_work(&self) -> bool {
        self.policy.as_ref().map(|p| p.is_leader()).unwrap_or(true)
    }

    /// Assert that this store may accept a write right now. Callers ask the
    /// store whether it is writable instead of reaching for its gate: single
    /// mode has no policy and must stay writable.
    pub fn assert_writable(&self) -> Result<()> {
        if let Some(policy) = &self.policy {
            policy.assert_writable()?;
        }
        Ok(())
    }

    /// Ask HA to build the write policy from this store's own pool, then
    /// install it. The store passes the pool in; HA never borrows it out.
    pub(crate) async fn attach_policy(&mut self, factory: &dyn PolicyFactory) -> Result<()> {
        self.policy = Some(factory.build(&self.pool).await?);
        Ok(())
    }

    /// True when writes are recorded as incremental changesets for peers.
    pub(crate) fn has_incremental_repl(&self) -> bool {
        self.policy.as_ref().is_some_and(|p| p.has_replication())
    }

    /// Undo changesets that were committed locally but never acknowledged by
    /// a data quorum. The policy owns the barrier that keeps late acks from
    /// moving the watermark past the changesets being removed.
    pub(crate) async fn rewind_unreplicated(&self, last_replicated_seq: u64) -> Result<u64> {
        let Some(policy) = self.policy.as_ref() else {
            anyhow::bail!("this build has no incremental replicator to undo changesets with");
        };
        let local = self.ha_repl_seq().await?;
        let Some((target, inverted)) = policy.rewind_plan(local, last_replicated_seq).await? else {
            return Ok(local);
        };
        self.apply_rewind(local, target, &inverted).await?;
        tracing::info!(
            from = local,
            to = target,
            undone = local - target,
            "undid un-replicated writes from the demoted leadership"
        );
        Ok(target)
    }

    /// Fencing token stored for one attempt, if the attempt exists.
    pub(crate) async fn attempt_fencing_token(&self, attempt_id: &str) -> Result<Option<String>> {
        sqlx::query_scalar::<_, String>("SELECT fencing_token FROM attempts WHERE id = ?")
            .bind(attempt_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(Into::into)
    }

    /// Close the pool deterministically at shutdown so file locks are released
    /// before the process exits.
    pub(crate) async fn close(&self) {
        self.pool.close().await;
    }

    /// Start the peer push worker. Idempotent; a no-op without a replicator.
    pub fn start_replicator(&self) {
        if let Some(policy) = &self.policy {
            policy.start_replication();
        }
    }

    /// Write transactions begun by this store instance (tests/ops).
    pub fn write_txn_count(&self) -> u64 {
        self.write_txn_count
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub async fn open(db_path: &str) -> Result<Self> {
        Self::open_with_gate(db_path, None).await
    }

    pub async fn open_with_gate(
        db_path: &str,
        policy: Option<std::sync::Arc<dyn WritePolicy>>,
    ) -> Result<Self> {
        Self::open_with_gate_and_root(db_path, policy, None).await
    }

    /// `artifact_root` overrides the default `<db dir>/artifacts`.
    ///
    /// `AGENTGRID_ARTIFACT_ROOT` was documented in both Dockerfiles, both
    /// install scripts, every HA compose file and the README long before
    /// anything read it, so the derivation below always won: an operator who
    /// pointed artifacts at a dedicated volume silently got them next to the
    /// database instead, and the critical-disk watermark then watched the
    /// database volume. The environment is read in `main.rs` and passed in
    /// here, never read from inside the store: env is process-global and the
    /// `tests/api` binary runs ~170 tests in one process, so a knob read here
    /// would leak between them.
    pub async fn open_with_gate_and_root(
        db_path: &str,
        policy: Option<std::sync::Arc<dyn WritePolicy>>,
        artifact_root: Option<std::path::PathBuf>,
    ) -> Result<Self> {
        let opts = SqliteConnectOptions::new()
            .filename(db_path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(Duration::from_secs(5))
            .foreign_keys(true);
        let pool = PoolOptions::<Sqlite>::new()
            .max_connections(4)
            .after_connect(|conn, _| Box::pin(event_codec::register(conn)))
            .connect_with(opts)
            .await?;
        sqlx::migrate!("./migrations").run(&pool).await?;
        // Stage 2.5: fail fast on a corrupt database rather than serving bad state.
        sqlx::query("PRAGMA quick_check")
            .execute(&pool)
            .await
            .map_err(|e| anyhow::anyhow!("sqlite quick_check failed: {e}"))?;
        // A job left `running` by a restart must not wedge the one-at-a-time
        // guard forever. The old process is gone, so the migration is over —
        // the operator has to inspect and start a new one.
        sqlx::query(
            "UPDATE cp_migrations SET state = 'failed', \
             error = 'interrupted by control-plane restart', \
             finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE state = 'running'",
        )
        .execute(&pool)
        .await?;
        // Warm the schema cookie on every pooled connection. A connection
        // opened after the migrations ran still recompiles statements against
        // migrated tables on first use, which is slow and briefly locks; a
        // throwaway read on each connection avoids that cost on hot paths.
        for _ in 0..4 {
            let mut c = pool.acquire().await?;
            sqlx::query("SELECT name FROM sqlite_master WHERE type = 'table'")
                .execute(&mut *c)
                .await?;
        }
        let artifact_root = artifact_root.unwrap_or_else(|| {
            std::path::Path::new(db_path)
                .parent()
                .unwrap_or_else(|| std::path::Path::new("."))
                .join("artifacts")
        });
        // Hardening P1 item 15: create the artifact root eagerly so the
        // critical-disk watermark (statvfs on the root) is meaningful from the
        // first assignment, even before any artifact is written.
        let _ = std::fs::create_dir_all(&artifact_root);
        let store = Self {
            pool,
            limits: std::sync::Arc::new(StoreLimits::from_env()),
            db_path: std::path::PathBuf::from(db_path),
            artifact_root,
            policy,
            scheduler_latency_ms: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            scheduler_assignments: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            checkpoint_ms: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            sqlite_busy: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            write_txn_count: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            last_backup_at: std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0)),
            backup_errors: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            lease_reverts: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            active_attempt_drift: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            artifact_cleanup_bytes: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            artifact_cleanup_runs: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            artifact_cleanup_failures: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            artifact_cleanup_duration_secs: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(
                0,
            )),
            validation_duration_sum: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            validation_duration_count: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            validation_outcomes: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            security_profile_attempts: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            maintenance_circuit: std::sync::Arc::new(std::sync::Mutex::new(
                maintenance::MaintenanceCircuit::default(),
            )),
            free_bytes_cache: std::sync::Arc::new(std::sync::Mutex::new(None)),
        };
        // Stage 20: seed the specialized-role catalogue (programmer, tester,
        // ...) once. `OR IGNORE` keeps operator edits intact on every restart.
        if let Err(e) = store.seed_default_roles().await {
            tracing::warn!("could not seed default agent roles: {e}");
        }
        Ok(store)
    }

    pub async fn health_check(&self) -> bool {
        sqlx::query("SELECT 1").execute(&self.pool).await.is_ok()
    }

    // ----- users + auth (Stage 4.1) -----

    pub async fn list_nodes(
        &self,
        after: Option<(String, String)>,
        limit: Option<u64>,
    ) -> Result<Vec<NodeView>> {
        const MAX_NODES: i64 = 1000;
        let limit = limit.unwrap_or(100).min(MAX_NODES as u64) as i64;
        let mut sql = String::from(
            "SELECT id, name, status, adapters, repositories, max_concurrency, active_attempts, last_heartbeat_at, agent_version, load_avg, free_disk_mb, free_memory_mb, cpu_count, mem_available_mb, unsafe_active, permission_interception, outbox_bytes, artifact_spool_bytes, outbox_rows, outbox_oldest_pending_age_ms, outbox_corruption_count, outbox_completion_rows, repo_lock_wait_ms, sandbox_backend, enforced_limits, drained, created_at, systemd_scope_supported, repo_states, adapter_env_delivery, relay_hops, egress_proxy, relay_url, relay_listen \
             FROM nodes WHERE 1=1",
        );
        if after.is_some() {
            sql.push_str(" AND (created_at > ? OR (created_at = ? AND id > ?))");
        }
        sql.push_str(" ORDER BY created_at ASC, id ASC LIMIT ?");
        // audited: clauses are compile-time constants; values are bound
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()));
        if let Some((created_at, id)) = &after {
            q = q.bind(created_at).bind(created_at).bind(id);
        }
        let rows = q.bind(limit).fetch_all(&self.pool).await?;
        Ok(rows.iter().map(row_to_node_view).collect())
    }

    /// Single node by id (`GET /v1/nodes/{id}`, read by `ag node doctor`).
    /// `None` when the id is unknown.
    pub async fn get_node(&self, node_id: &str) -> Result<Option<NodeView>> {
        let row = sqlx::query(
            "SELECT id, name, status, adapters, repositories, max_concurrency, active_attempts, last_heartbeat_at, agent_version, load_avg, free_disk_mb, free_memory_mb, cpu_count, mem_available_mb, unsafe_active, permission_interception, outbox_bytes, artifact_spool_bytes, outbox_rows, outbox_oldest_pending_age_ms, outbox_corruption_count, outbox_completion_rows, repo_lock_wait_ms, sandbox_backend, enforced_limits, drained, created_at, systemd_scope_supported, repo_states, adapter_env_delivery, relay_hops, egress_proxy, relay_url, relay_listen \
             FROM nodes WHERE id = ?",
        )
        .bind(node_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.as_ref().map(row_to_node_view))
    }

    /// Single node by name, for the selectors that accept "id or name".
    ///
    /// `nodes.name` is not unique — enrollment matches on it, so duplicates are
    /// practically impossible but not enforced — and a selector that silently
    /// picked one of two would be a guess. The freshest heartbeat is the
    /// defensible pick: of two nodes with the same name, that is the one most
    /// likely to answer. An id remains the unambiguous way to name a node.
    ///
    /// Exists instead of scanning `list_nodes`: that call caps at `MAX_NODES`
    /// (1000), so a fleet larger than that turned a perfectly valid `--via`
    /// selector into a 404 that read as "no such node".
    pub async fn get_node_by_name(&self, name: &str) -> Result<Option<NodeView>> {
        let row = sqlx::query(
            "SELECT id, name, status, adapters, repositories, max_concurrency, active_attempts, last_heartbeat_at, agent_version, load_avg, free_disk_mb, free_memory_mb, cpu_count, mem_available_mb, unsafe_active, permission_interception, outbox_bytes, artifact_spool_bytes, outbox_rows, outbox_oldest_pending_age_ms, outbox_corruption_count, outbox_completion_rows, repo_lock_wait_ms, sandbox_backend, enforced_limits, drained, created_at, systemd_scope_supported, repo_states, adapter_env_delivery, relay_hops, egress_proxy, relay_url, relay_listen \
             FROM nodes WHERE name = ? \
             ORDER BY COALESCE(last_heartbeat_at, '') DESC, created_at DESC LIMIT 1",
        )
        .bind(name)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.as_ref().map(row_to_node_view))
    }

    /// Register a newly seen node or refresh an existing one (acts as heartbeat).
    pub async fn register_or_touch_node(&self, req: &PollRequest) -> Result<()> {
        let now = now_iso();
        let adapters = serde_json::to_string(&req.adapters)?;
        let repositories = serde_json::to_string(&req.repositories)?;
        self.write_one(
            sqlx::query(
                "INSERT INTO nodes (id, name, status, max_concurrency, adapters, repositories, active_attempts, last_heartbeat_at, created_at, outbox_rows, outbox_oldest_pending_age_ms, outbox_corruption_count, outbox_completion_rows) \
                 VALUES (?, ?, 'online', ?, ?, ?, 0, ?, ?, 0, 0, 0, 0) \
                 ON CONFLICT(id) DO UPDATE SET \
                    name = excluded.name, \
                    max_concurrency = excluded.max_concurrency, \
                    adapters = excluded.adapters, \
                    repositories = excluded.repositories, \
                    last_heartbeat_at = excluded.last_heartbeat_at, \
                    status = CASE WHEN nodes.status IN ('offline','pending') THEN 'online' ELSE nodes.status END",
            )
            .bind(&req.node_id)
            .bind(&req.name)
            .bind(req.max_concurrency as i64)
            .bind(&adapters)
            .bind(&repositories)
            .bind(&now)
            .bind(&now),
        )
        .await?;
        Ok(())
    }
}

async fn revert_expired_leases(
    pool: &SqlitePool,
    now: &str,
    policy: Option<&std::sync::Arc<dyn WritePolicy>>,
) -> Result<usize> {
    // Race-safe (hardening P0 item 7): a single `BEGIN IMMEDIATE` transaction
    // selects AND cancels expired leases so a concurrent `ack_attempt` cannot
    // double-flip. The per-attempt cancel is CAS (`status = 'assigned'`), and we
    // only requeue the task / decrement `active_attempts` for rows we actually
    // moved — never for an attempt that was already ACKed or terminal.
    let mut tx = begin_checked(pool, policy).await?;
    let rows = sqlx::query(
        "SELECT id, task_id, node_id FROM attempts WHERE status = 'assigned' AND ack_deadline < ?",
    )
    .bind(now)
    .fetch_all(&mut *tx)
    .await?;
    let mut reverted = 0usize;
    for r in rows {
        use uuid::Uuid;
        let attempt_id: String = r.try_get("id")?;
        let task_id: String = r.try_get("task_id")?;
        let node_id: String = r.try_get("node_id")?;
        // Fencing: rotate the token together with the cancel so any later
        // mutation from the stale holder (artifact/event uploads still
        // presenting the old token) is rejected with 409 instead of being
        // attributed to the reverted attempt.
        let stale_fence = Uuid::new_v4().to_string();
        let moved = sqlx::query(
            "UPDATE attempts SET status = 'cancelled', finished_at = ?, fencing_token = ? \
             WHERE id = ? AND status = 'assigned'",
        )
        .bind(now)
        .bind(&stale_fence)
        .bind(&attempt_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if moved != 1 {
            continue;
        }
        reverted += 1;
        sqlx::query(
            "UPDATE tasks SET status = 'queued', assigned_attempt_id = NULL \
             WHERE id = ? AND assigned_attempt_id = ? AND status = 'assigned'",
        )
        .bind(&task_id)
        .bind(&attempt_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE nodes SET active_attempts = MAX(0, active_attempts - 1) WHERE id = ?")
            .bind(&node_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(reverted)
}

async fn mark_offline_nodes(
    pool: &SqlitePool,
    now: &str,
    policy: Option<&std::sync::Arc<dyn WritePolicy>>,
) -> Result<()> {
    // Race-safe (hardening P0 item 7): CAS `online` -> `offline` under a single
    // write transaction and only run `lose_node_attempts` for nodes we actually
    // flipped. A concurrent heartbeat re-asserting `online` (via
    // upsert_heartbeat's own CAS) therefore never loses to this sweep.
    let cutoff = chrono::DateTime::parse_from_rfc3339(now)
        .map(|d| (d - chrono::Duration::seconds(30)).to_rfc3339())
        .unwrap_or_else(|_| (chrono::Utc::now() - chrono::Duration::seconds(30)).to_rfc3339());
    let mut tx = begin_checked(pool, policy).await?;
    let rows = sqlx::query(
        "SELECT id FROM nodes WHERE status = 'online' AND (last_heartbeat_at IS NULL OR last_heartbeat_at < ?)",
    )
    .bind(&cutoff)
    .fetch_all(&mut *tx)
    .await?;
    for row in &rows {
        let id: String = row.try_get("id")?;
        let moved =
            sqlx::query("UPDATE nodes SET status = 'offline' WHERE id = ? AND status = 'online'")
                .bind(&id)
                .execute(&mut *tx)
                .await?
                .rows_affected();
        if moved != 1 {
            continue;
        }
        lose_node_attempts(&mut tx, &id).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Per-task policy for spending retry budget on a lost attempt, read off the
/// `tasks` row (`max_attempts` + `retry_on_node_loss`).
///
/// Bundled into one value on purpose: both loss causes (node death, assignment
/// refusal) used to read these two columns with their own `unwrap_or`
/// defaults, which is exactly how the two paths could drift apart.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LossRetryPolicy {
    /// Total attempts the task may run (`tasks.max_attempts`).
    pub max_attempts: i64,
    /// Whether a node loss may spend that budget (`tasks.retry_on_node_loss`).
    pub retry_allowed: bool,
}

impl LossRetryPolicy {
    /// Policy from the two columns, falling back to the schema defaults
    /// (`max_attempts = 1`, `retry_on_node_loss = 1`) when a column is missing.
    pub(crate) fn from_columns(max_attempts: i64, retry_on_node_loss: i64) -> Self {
        Self {
            max_attempts,
            retry_allowed: retry_on_node_loss != 0,
        }
    }

    /// No budget and no permission: a lost attempt fails the task.
    pub(crate) fn terminal() -> Self {
        Self {
            max_attempts: 1,
            retry_allowed: false,
        }
    }
}

/// Apply the task-level retry decision after one of its attempts was lost —
/// the node died mid-run, or it refused the assignment. Returns `true` when
/// the task went back to the queue.
///
/// Both causes share this path on purpose: the question "may this failure
/// spend another attempt?" is the same one, and the answer is the task's
/// `retry_on_node_loss` policy plus the `max_attempts` budget.
/// `complete_attempt` applies the identical rule to a *reported* failure;
/// this is the branch for the failures that arrive without a report.
///
/// The requeued task carries `avoid_node_id = node_id`, so the scheduler puts
/// the retry on another node. That is also why a refused assignment no longer
/// has to be terminal to avoid a hot-loop: the refusing node is skipped.
pub(crate) async fn requeue_lost_attempt(
    tx: &mut sqlx::SqliteConnection,
    task_id: &str,
    attempt_id: &str,
    node_id: &str,
    now: &str,
    reason: &str,
    policy: LossRetryPolicy,
) -> Result<bool> {
    if !policy.retry_allowed {
        return Ok(false);
    }
    let attempt_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM attempts WHERE task_id = ?")
        .bind(task_id)
        .fetch_one(&mut *tx)
        .await?;
    if attempt_count >= policy.max_attempts {
        return Ok(false);
    }
    // The task lands in the state the legal `(Failed, Retry) -> Queued` pair
    // names, written directly inside the transaction rather than through
    // `next_task_status` (the terminal guard is what makes the write safe). A
    // task that raced to `succeeded` on a late completion is not resurrected.
    let affected = sqlx::query(
        "UPDATE tasks SET status = 'queued', finished_at = NULL, error_code = NULL, \
         assigned_attempt_id = NULL, avoid_node_id = ? \
         WHERE id = ? AND status NOT IN ('succeeded', 'failed', 'cancelled')",
    )
    .bind(node_id)
    .bind(task_id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if affected != 1 {
        return Ok(false);
    }
    let payload = serde_json::json!({
        "reason": reason,
        "node_id": node_id,
        "attempt_id": attempt_id,
    })
    .to_string();
    sqlx::query(
        "INSERT INTO audit_events (id, actor_type, actor_id, action, subject, payload, created_at) \
         VALUES (?, 'system', NULL, 'task.retry.auto', ?, ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(task_id)
    .bind(&payload)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    Ok(true)
}

/// Atomically mark a node's non-terminal attempts as `lost`, free its
/// concurrency capacity, and either retry the owning task on another node or
/// fail it with `error_code = node_lost`.
///
/// A lost attempt is the one failure the control plane has no evidence about:
/// the node died mid-run, so there is no completion report and nothing is
/// known about what the agent already did. Whether that spends the task's
/// retry budget is a per-task decision (`retry_on_node_loss`), because the
/// answer depends on whether the work is idempotent. When it does retry, the
/// node that lost the attempt is written to `avoid_node_id` so the scheduler
/// steers the new attempt elsewhere — "retry" here means a *different* node,
/// not the same one getting another go.
///
/// Idempotent: a node with no in-flight attempts is a no-op. Runs inside the
/// caller's `BEGIN IMMEDIATE` transaction (no cascade races).
async fn lose_node_attempts(tx: &mut sqlx::SqliteConnection, node_id: &str) -> Result<()> {
    let now = now_iso();
    let rows = sqlx::query(
        "SELECT a.id, a.task_id, t.max_attempts, t.retry_on_node_loss \
         FROM attempts a JOIN tasks t ON t.id = a.task_id \
         WHERE a.node_id = ? AND a.status IN ('assigned', 'running', 'validating')",
    )
    .bind(node_id)
    .fetch_all(&mut *tx)
    .await?;
    if rows.is_empty() {
        return Ok(());
    }
    let count = rows.len() as i64;
    for r in &rows {
        let aid: String = r.try_get("id")?;
        let tid: String = r.try_get("task_id")?;
        sqlx::query("UPDATE attempts SET status = 'lost', finished_at = ? WHERE id = ?")
            .bind(&now)
            .bind(&aid)
            .execute(&mut *tx)
            .await?;
        // Retry budget: `max_attempts` is the total number of attempts the
        // task may run, so the comparison counts the attempt just lost. This
        // is the same rule `complete_attempt` applies to a reported failure —
        // a node loss is simply the failure that arrives without a report.
        let policy = LossRetryPolicy::from_columns(
            r.try_get("max_attempts").unwrap_or(1),
            r.try_get("retry_on_node_loss").unwrap_or(1),
        );
        if requeue_lost_attempt(&mut *tx, &tid, &aid, node_id, &now, "node_lost", policy).await? {
            continue;
        }
        // Fail the task only if it has not already reached a terminal state.
        // Hardening P1 item 13: clear assigned_attempt_id so a terminal task
        // has no active attempt.
        sqlx::query(
            "UPDATE tasks SET status = 'failed', error_code = 'node_lost', finished_at = ?, assigned_attempt_id = NULL \
             WHERE id = ? AND status NOT IN ('succeeded', 'failed', 'cancelled')",
        )
        .bind(&now)
        .bind(&tid)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query("UPDATE nodes SET active_attempts = MAX(0, active_attempts - ?) WHERE id = ?")
        .bind(count)
        .bind(node_id)
        .execute(&mut *tx)
        .await?;
    Ok(())
}

fn row_to_task_view(r: &sqlx::sqlite::SqliteRow) -> TaskView {
    // Hardening P2 item 36: extract the security profile from the latest
    // attempt's provenance JSON (ProvenanceRecord.security_profile), if any.
    let security_profile: Option<String> = r
        .try_get::<Option<String>, _>("attempt_provenance")
        .ok()
        .flatten()
        .and_then(|json| {
            serde_json::from_str::<serde_json::Value>(&json)
                .ok()
                .and_then(|v| {
                    v.get("security_profile")
                        .and_then(|s| s.as_str())
                        .map(String::from)
                })
        });
    TaskView {
        id: r.try_get("id").unwrap_or_default(),
        repository: r.try_get("repository").unwrap_or_default(),
        prompt: r.try_get("prompt").unwrap_or_default(),
        adapter: r.try_get("adapter").unwrap_or_default(),
        role_id: r.try_get::<Option<i64>, _>("role_id").ok().flatten(),
        status: from_snake(&r.try_get::<String, _>("status").unwrap_or_default())
            .unwrap_or(TaskStatus::Queued),
        created_at: r.try_get("created_at").unwrap_or_default(),
        finished_at: r.try_get("finished_at").unwrap_or_default(),
        assigned_attempt_id: r.try_get("assigned_attempt_id").unwrap_or_default(),
        validation_command: r.try_get("validation_command").unwrap_or_default(),
        error_code: r.try_get("error_code").unwrap_or_default(),
        requested_node_id: r.try_get("requested_node_id").unwrap_or_default(),
        base_commit: r.try_get("base_commit").unwrap_or_default(),
        parent_acp_session_id: r.try_get("parent_acp_session_id").unwrap_or_default(),
        network_mode: r.try_get("network_mode").unwrap_or_default(),
        // Fall back to the profile the task *requested* while no attempt has
        // recorded provenance: without it a queued task reads back as "no
        // profile" even though `POST /v1/tasks` just echoed one, and the
        // create response and the next GET disagree about the same row.
        security_profile: security_profile.or_else(|| {
            r.try_get::<Option<String>, _>("security_profile")
                .ok()
                .flatten()
        }),
        group_id: r.try_get("group_id").unwrap_or_default(),
        agent_id: r.try_get("agent_id").unwrap_or_default(),
        // Plan 2.9 (#20): consensus-run tag (None when this task is not part
        // of a consensus batch — older rows never saw the columns).
        consensus_group_id: r
            .try_get::<Option<String>, _>("consensus_group_id")
            .ok()
            .flatten(),
        consensus_member: r
            .try_get::<Option<String>, _>("consensus_member")
            .ok()
            .flatten(),
        // Feature "opencode profiles": stored as JSON text; parse failures
        // are tolerated as None (a dashboard cannot render a malformed blob,
        // but the assignment path re-reads it fresh).
        opencode_override: r
            .try_get::<Option<String>, _>("opencode_override")
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str::<agentgrid_common::OpencodeOverride>(&s).ok()),
        adapter_env_overrides: r
            .try_get::<Option<String>, _>("adapter_env_overrides")
            .ok()
            .flatten()
            .and_then(|s| {
                serde_json::from_str::<std::collections::BTreeMap<String, String>>(&s).ok()
            })
            .unwrap_or_default(),
        // Competitor-gap feature (GitHub write-back): informational echo.
        github_repo: r.try_get::<Option<String>, _>("github_repo").ok().flatten(),
        github_issue: r.try_get::<Option<i64>, _>("github_issue").ok().flatten(),
        github_base_ref: r
            .try_get::<Option<String>, _>("github_base_ref")
            .ok()
            .flatten(),
        github_create: r.try_get::<bool, _>("github_create").unwrap_or_default(),
        max_tokens: r
            .try_get::<Option<i64>, _>("max_tokens")
            .ok()
            .flatten()
            .map(|v| v.max(0) as u64),
        max_cost_cents: r
            .try_get::<Option<i64>, _>("max_cost_cents")
            .ok()
            .flatten()
            .map(|v| v.max(0) as u64),
        // Competitor-gap feature (convergence metrics): the attempt this task
        // was reworked from, if any.
        rework_of: r.try_get::<Option<String>, _>("rework_of").ok().flatten(),
        // Competitor-gap feature (task-level auto-retry): total attempts
        // allowed (1 = no auto-retry; older rows carry the column default).
        max_attempts: r
            .try_get::<Option<i64>, _>("max_attempts")
            .ok()
            .flatten()
            .unwrap_or(1) as u32,
        // Competitor-gap feature (consensus patch review): solve|review mode
        // and the reviewed task id (both absent on older rows).
        consensus_mode: r
            .try_get::<Option<String>, _>("consensus_mode")
            .ok()
            .flatten()
            .filter(|m| m != "solve"),
        review_of: r.try_get::<Option<String>, _>("review_of").ok().flatten(),
    }
}

/// Stage 2.4 scheduler filter. Returns every reason `node` cannot run a task
/// for `(repository, adapter)`; empty => eligible. Shared by [`Store::try_assign`]
/// (per-node assignment) and [`Store::task_eligibility`] (visibility).
/// `repo_requirements` carries the task repository's structured requirements
/// (None for plain-dir/unregistered repos — no requirement gates apply).
fn node_ineligibility(
    node: &NodeView,
    repository: &str,
    adapter: &str,
    security_profile: Option<&str>,
    task_network_mode: Option<&str>,
    repo_requirements: Option<&agentgrid_common::RepoRequirements>,
    limits: &StoreLimits,
) -> Vec<String> {
    let mut reasons = Vec::new();
    if node.status != NodeStatus::Online {
        reasons.push(format!("node {} is {}", node.id, node.status));
    }
    if !node.adapters.iter().any(|a| a == adapter) {
        reasons.push(format!("missing adapter {adapter}"));
    }
    if !node
        .repositories
        .iter()
        .any(|r| r == "*" || r == repository)
    {
        reasons.push(format!("missing repository {repository}"));
    }
    // Resource gates (mirror of the scheduler's hard gates; these make the
    // skip visible instead of a silently idle queue): 0 = not reported ->
    // we do not emit a reason for legacy nodes. Plan 6.10: `free_memory_mb`
    // (MemAvailable minus the reserved slice) wins over raw
    // `mem_available_mb` when the node reports it.
    let node_free_mem: u64 = if node.free_memory_mb > 0 {
        node.free_memory_mb
    } else {
        node.mem_available_mb
    };
    let min_mem: u64 = limits.min_free_mem_mb;
    if node_free_mem > 0 && node_free_mem < min_mem {
        reasons.push(format!(
            "low host memory ({} MiB free < {} MiB)",
            node_free_mem, min_mem
        ));
    }
    let min_disk: u64 = limits.min_free_disk_mb;
    if node.free_disk_mb > 0 && node.free_disk_mb < min_disk {
        reasons.push(format!(
            "low disk on workspace root ({} MiB free < {} MiB)",
            node.free_disk_mb, min_disk
        ));
    }
    // Plan 6.9: repository resource floors — a task whose repo declares
    // `memory_mb`/`disk_mb` needs a host with at least that much RAM/free
    // disk. Same 0/unknown-admits contract as the host gates above; only
    // a known-below-floor value rejects.
    if let Some(req) = repo_requirements {
        if let Some(min_mb) = req.memory_mb {
            if node_free_mem > 0 && node_free_mem < min_mb {
                reasons.push(format!(
                    "repository requires {min_mb} MiB host memory ({node_free_mem} MiB free)"
                ));
            }
        }
        if let Some(min_disk) = req.disk_mb {
            if node.free_disk_mb > 0 && node.free_disk_mb < min_disk {
                reasons.push(format!(
                    "repository requires {min_disk} MiB free disk ({} MiB free)",
                    node.free_disk_mb
                ));
            }
        }
    }
    // Plan 6.10 load gate mirror: load per CPU above
    // AGENTGRID_MAX_LOAD_PER_CPU (default 2.0) is visible pressure. cpu_count
    // 0 = legacy node -> assume 1 CPU (conservative: a busy single-core
    // host shows up instead of silently queueing more work).
    let max_per_cpu: f64 = limits.max_load_per_cpu;
    if max_per_cpu > 0.0 && node.load_avg > 0.0 {
        let cpus = if node.cpu_count > 0 {
            node.cpu_count
        } else {
            1
        } as f64;
        if node.load_avg / cpus > max_per_cpu {
            reasons.push(format!(
                "high load (avg {:.2} on {} cpus > {:.2}/cpu)",
                node.load_avg, cpus, max_per_cpu
            ));
        }
    }
    if node.active_attempts >= node.max_concurrency {
        reasons.push(format!(
            "at capacity ({} >= {})",
            node.active_attempts, node.max_concurrency
        ));
    }
    // Hardening P0 item 5: strict security profile (ending in -strict) requires
    // structured permission interception (not wrapper).
    if let Some(profile) = security_profile {
        if profile.ends_with("-strict") && node.permission_interception == "wrapper" {
            reasons.push("requires structured permission interception".to_string());
        }
    }
    // Hardening P2 item 659: task network mode must not exceed node network mode.
    // Order: none < restricted < unrestricted
    let task_mode = task_network_mode.unwrap_or("none");
    let node_mode = node.network_mode.as_str();
    let mode_rank = |m: &str| match m {
        "none" => 0,
        "restricted" => 1,
        "unrestricted" => 2,
        _ => 0,
    };
    if mode_rank(task_mode) > mode_rank(node_mode) {
        reasons.push(format!(
            "task network_mode '{task_mode}' exceeds node max '{node_mode}'"
        ));
    }
    reasons
}

fn row_to_node_view(r: &sqlx::sqlite::SqliteRow) -> NodeView {
    let adapters: String = r.try_get("adapters").unwrap_or_default();
    let repositories: String = r.try_get("repositories").unwrap_or_default();
    NodeView {
        id: r.try_get("id").unwrap_or_default(),
        name: r.try_get("name").unwrap_or_default(),
        status: from_snake(&r.try_get::<String, _>("status").unwrap_or_default())
            .unwrap_or(NodeStatus::Pending),
        adapters: serde_json::from_str(&adapters).unwrap_or_default(),
        repositories: serde_json::from_str(&repositories).unwrap_or_default(),
        max_concurrency: r.try_get::<i64, _>("max_concurrency").unwrap_or(1) as u32,
        active_attempts: r.try_get::<i64, _>("active_attempts").unwrap_or(0) as u32,
        last_heartbeat_at: r.try_get("last_heartbeat_at").unwrap_or_default(),
        agent_version: r.try_get("agent_version").unwrap_or_default(),
        load_avg: r.try_get::<f64, _>("load_avg").unwrap_or(0.0),
        cpu_count: r.try_get::<i64, _>("cpu_count").unwrap_or(0) as u32,
        free_disk_mb: r.try_get::<i64, _>("free_disk_mb").unwrap_or(0) as u64,
        free_memory_mb: r.try_get::<i64, _>("free_memory_mb").unwrap_or(0) as u64,
        mem_available_mb: r.try_get::<i64, _>("mem_available_mb").unwrap_or(0) as u64,
        unsafe_active: r.try_get::<i64, _>("unsafe_active").unwrap_or(0) != 0,
        permission_interception: r.try_get("permission_interception").unwrap_or_default(),
        outbox_bytes: r.try_get::<i64, _>("outbox_bytes").unwrap_or(0) as u64,
        artifact_spool_bytes: r.try_get::<i64, _>("artifact_spool_bytes").unwrap_or(0) as u64,
        outbox_rows: r.try_get::<i64, _>("outbox_rows").unwrap_or(0) as u64,
        outbox_oldest_pending_age_ms: r
            .try_get::<i64, _>("outbox_oldest_pending_age_ms")
            .unwrap_or(0) as u64,
        outbox_corruption_count: r.try_get::<i64, _>("outbox_corruption_count").unwrap_or(0) as u64,
        outbox_completion_rows: r.try_get::<i64, _>("outbox_completion_rows").unwrap_or(0) as u64,
        repo_lock_wait_ms: r.try_get::<i64, _>("repo_lock_wait_ms").unwrap_or(0) as u64,
        sandbox_backend: r
            .try_get::<String, _>("sandbox_backend")
            .unwrap_or_else(|_| "none".to_string()),
        enforced_limits: r.try_get::<i64, _>("enforced_limits").unwrap_or(0) != 0,
        // Plan 6.11: optional systemd transient-scope capability.
        systemd_scope_supported: r.try_get::<i64, _>("systemd_scope_supported").unwrap_or(0) != 0,
        // Plan 2.5 (#204): per-repository attach state (JSON array; empty
        // when unknown). A corrupt blob degrades to empty, never to a
        // failed node listing.
        repo_states: r
            .try_get::<String, _>("repo_states")
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default(),
        drained: r.try_get::<i64, _>("drained").unwrap_or(0) != 0,
        repo_cache_bytes: r.try_get::<i64, _>("repo_cache_bytes").unwrap_or(0) as u64,
        workspace_bytes: r.try_get::<i64, _>("workspace_bytes").unwrap_or(0) as u64,
        network_mode: r
            .try_get::<String, _>("network_mode")
            .unwrap_or_else(|_| "none".to_string()),
        // ADR 0029: `None` when the node has never reported, and also when the
        // blob is unreadable — a corrupt count must not fail a node listing,
        // and "unknown" is the safe direction (the panel then says "not
        // reported" instead of claiming the node is clean).
        adapter_env_delivery: r
            .try_get::<Option<String>, _>("adapter_env_delivery")
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok()),
        // ADR 0026 / ADR 0012 reachability. Both NULL-able: a row that has not
        // beaten since the columns existed knows neither, and a node without
        // the `egress_proxy` field never says. `relay_hops = 0` is a real
        // observation (the heartbeat arrived with no hop counter), so the
        // panel must be able to tell it from `None`.
        relay_hops: r
            .try_get::<Option<i64>, _>("relay_hops")
            .ok()
            .flatten()
            .and_then(|n| u32::try_from(n).ok()),
        egress_proxy: r
            .try_get::<Option<i64>, _>("egress_proxy")
            .ok()
            .flatten()
            .map(|n| n != 0),
        // The node's relay announcement. Not defaulted to an empty string: the
        // panel has to be able to say "not a relay" differently from "a relay
        // that never said where".
        relay_url: r
            .try_get::<Option<String>, _>("relay_url")
            .ok()
            .flatten()
            .filter(|s| !s.is_empty()),
        // ...and where it listens, so "never said where" is distinguishable
        // from "never listened at all". Same empty-string treatment: a blank
        // bind address is not an address.
        relay_listen: r
            .try_get::<Option<String>, _>("relay_listen")
            .ok()
            .flatten()
            .filter(|s| !s.is_empty()),
        created_at: r.try_get("created_at").unwrap_or_default(),
    }
}

// ---- Approvals (Stage 5 durable approval flow) ----

#[derive(Debug, Clone, serde::Serialize)]
pub struct AuditEvent {
    pub id: String,
    pub actor_type: String,
    pub actor_id: Option<String>,
    pub action: String,
    pub subject: Option<String>,
    pub payload: Option<String>,
    pub created_at: String,
}

fn approval_from_row(r: &sqlx::sqlite::SqliteRow) -> ApprovalView {
    ApprovalView {
        id: r.try_get("id").unwrap_or_default(),
        task_id: r.try_get("task_id").unwrap_or_default(),
        attempt_id: r.try_get("attempt_id").unwrap_or_default(),
        session_id: r.try_get("session_id").ok(),
        permission: r.try_get("permission").unwrap_or_default(),
        status: serde_json::from_value(serde_json::Value::String(
            r.try_get::<String, _>("status").unwrap_or_default(),
        ))
        .unwrap_or(ApprovalStatus::Pending),
        reason: r.try_get("reason").ok(),
        created_at: r.try_get("created_at").unwrap_or_default(),
        expires_at: r.try_get("expires_at").unwrap_or_default(),
        decided_at: r.try_get("decided_at").ok(),
        scope: r.try_get("scope").unwrap_or_else(|_| "session".to_string()),
    }
}

fn mcp_server_from_row(r: &sqlx::sqlite::SqliteRow) -> McpServer {
    let args: Vec<String> =
        serde_json::from_str(r.try_get::<String, _>("args").as_deref().unwrap_or("[]"))
            .unwrap_or_default();
    let env_requirements: Vec<String> = serde_json::from_str(
        r.try_get::<String, _>("env_requirements")
            .as_deref()
            .unwrap_or("[]"),
    )
    .unwrap_or_default();
    McpServer {
        id: r.try_get("id").unwrap_or_default(),
        name: r.try_get("name").unwrap_or_default(),
        command: r.try_get("command").unwrap_or_default(),
        args,
        env_requirements,
        enabled: r.try_get::<i64, _>("enabled").unwrap_or(1) != 0,
        created_at: r.try_get("created_at").unwrap_or_default(),
    }
}

/// Stage 13: decode the optional budget JSON column for a workflow template. A
/// NULL column is preserved as `None` (unbounded) — never synthesized.
fn workflow_budget_from_col(col: &str, r: &sqlx::sqlite::SqliteRow) -> Option<WorkflowBudget> {
    r.try_get::<Option<String>, _>(col)
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str(&s).ok())
}

fn skill_trust_from_row(r: &sqlx::sqlite::SqliteRow) -> SkillTrustView {
    SkillTrustView {
        name: r.try_get("name").unwrap_or_default(),
        source: r.try_get("source").unwrap_or_default(),
        trusted: r.try_get::<i64, _>("trusted").unwrap_or(0) != 0,
        decided_by: r.try_get("decided_by").ok(),
        decided_at: r.try_get("decided_at").ok(),
    }
}

fn profile_from_row(r: &sqlx::sqlite::SqliteRow) -> AgentProfile {
    let secret_requirements: Vec<agentgrid_common::SecretRequirement> = serde_json::from_str(
        r.try_get::<String, _>("secret_requirements")
            .as_deref()
            .unwrap_or("[]"),
    )
    .unwrap_or_default();
    AgentProfile {
        id: r.try_get("id").unwrap_or_default(),
        revision: r.try_get("revision").unwrap_or(0),
        system_prompt: r.try_get("system_prompt").unwrap_or_default(),
        autonomy: r.try_get("autonomy").unwrap_or_else(|_| "l2".to_string()),
        memory_max: r.try_get("memory_max").ok(),
        cpu_quota: r.try_get("cpu_quota").ok(),
        tasks_max: r.try_get("tasks_max").ok(),
        created_at: r.try_get("created_at").unwrap_or_default(),
        created_by: r.try_get("created_by").ok(),
        active: r.try_get::<bool, _>("active").unwrap_or(false),
        secret_requirements,
        adapter_version: r.try_get("adapter_version").ok(),
        mcp_server_ids: serde_json::from_str(
            r.try_get::<String, _>("mcp_server_ids")
                .as_deref()
                .unwrap_or("[]"),
        )
        .unwrap_or_default(),
    }
}

// ----- workflows (Stage 7) -----

/// Serialize a role/status enum to its `snake_case` string for storage.
fn role_str_status<T: serde::Serialize>(t: T) -> String {
    serde_json::to_value(t)
        .ok()
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap_or_default()
}
