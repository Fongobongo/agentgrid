//! Runtime role and the write-fencing gate.
//!
//! The gate is the single in-process authority for "may this node accept a
//! write right now". It is consulted before every `BEGIN IMMEDIATE`; HA also
//! re-checks the replicated epoch inside the transaction. A standby, or a
//! leader past its quorum lease, is fenced with a typed error that the HTTP
//! layer maps to 503.

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;

use super::backend::S3Client;
use super::config::{ArtifactSync, HaConfig, HaMode, HaPeer, NodeRole, ReplBackend, RpoMode};
use super::shared::{mono_ms, HaShared, LeaderInfo, PeerSeen};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum HaRole {
    Single = 0,
    Standby = 1,
    Leader = 2,
    Witness = 3,
}

impl HaRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Standby => "standby",
            Self::Leader => "leader",
            Self::Witness => "witness",
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Standby,
            2 => Self::Leader,
            3 => Self::Witness,
            _ => Self::Single,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FencedError {
    pub role: HaRole,
    pub epoch: u64,
}

impl fmt::Display for FencedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "control plane is not writable (role={}, epoch={})",
            self.role.as_str(),
            self.epoch
        )
    }
}

impl std::error::Error for FencedError {}

/// Lease deadline `ttl` from now (monotonic milliseconds).
pub(crate) fn lease_deadline(ttl: Duration) -> u64 {
    mono_ms().saturating_add(ttl.as_millis().min(u128::from(u64::MAX)) as u64)
}

/// Fencing authority shared by the store, scheduler and HTTP middleware.
pub struct HaGate {
    role: AtomicU8,
    epoch: AtomicU64,
    /// How many times the epoch was adopted from durable state. Epoch moves
    /// are rare and security-relevant (a wrong epoch fences every writer), so
    /// they are counted rather than being a silent field write.
    epoch_adoptions: AtomicU64,
    /// Monotonic milliseconds; `u64::MAX` means "no lease required" (single).
    lease_until_ms: AtomicU64,
    fenced_writes: AtomicU64,
    /// Writes admitted while this node was leader, reset on every promotion.
    /// A leader that demotes without ever admitting a write has nothing the
    /// rest of the cluster could have missed, so it must not be condemned to
    /// a full snapshot (and with it, permanent ineligibility to campaign).
    admitted_writes: AtomicU64,
    /// Set when a write was committed locally and could not be confirmed by a
    /// data quorum. The role may still say `leader` for a tick, but the log is
    /// no longer cluster history: it is about to be rewound, so accepting
    /// another write into it would put a second row on a log that is about to
    /// disappear. Cleared by [`HaGate::promote`].
    writes_suspended: AtomicBool,
}

impl HaGate {
    pub fn single() -> Arc<Self> {
        Arc::new(Self {
            role: AtomicU8::new(HaRole::Single as u8),
            epoch: AtomicU64::new(0),
            epoch_adoptions: AtomicU64::new(0),
            lease_until_ms: AtomicU64::new(u64::MAX),
            fenced_writes: AtomicU64::new(0),
            admitted_writes: AtomicU64::new(0),
            writes_suspended: AtomicBool::new(false),
        })
    }

    pub fn new(role: HaRole, epoch: u64) -> Arc<Self> {
        let lease = if role == HaRole::Single { u64::MAX } else { 0 };
        Arc::new(Self {
            role: AtomicU8::new(role as u8),
            epoch: AtomicU64::new(epoch),
            epoch_adoptions: AtomicU64::new(0),
            lease_until_ms: AtomicU64::new(lease),
            fenced_writes: AtomicU64::new(0),
            admitted_writes: AtomicU64::new(0),
            writes_suspended: AtomicBool::new(false),
        })
    }

    pub fn role(&self) -> HaRole {
        HaRole::from_u8(self.role.load(Ordering::Acquire))
    }

    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    pub fn is_leader(&self) -> bool {
        matches!(self.role(), HaRole::Single | HaRole::Leader)
    }

    pub fn lease_until_ms(&self) -> u64 {
        self.lease_until_ms.load(Ordering::Acquire)
    }

    pub fn lease_remaining(&self) -> Duration {
        let until = self.lease_until_ms();
        if until == u64::MAX {
            return Duration::from_secs(u64::MAX / 1000);
        }
        Duration::from_millis(until.saturating_sub(mono_ms()))
    }

    pub fn assert_writable(&self) -> Result<(), FencedError> {
        self.check_writable()?;
        self.admitted_writes.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// The same predicate as [`HaGate::assert_writable`] without counting an
    /// admitted write.
    ///
    /// Called again immediately before `COMMIT`, after the transaction has
    /// done its work: the lease can expire, or replication can be lost, while
    /// a transaction runs, and a leader that has stopped being the leader must
    /// not commit — a new leader may already be writing the same rows. Without
    /// this the only check was at `BEGIN`, which is the whole duration of the
    /// transaction too early.
    pub fn assert_still_writable(&self) -> Result<(), FencedError> {
        self.check_writable()
    }

    fn check_writable(&self) -> Result<(), FencedError> {
        let role = self.role();
        let ok = match role {
            HaRole::Single => true,
            HaRole::Leader => mono_ms() < self.lease_until_ms(),
            HaRole::Standby | HaRole::Witness => false,
        } && !self.writes_suspended.load(Ordering::Acquire);
        if ok {
            Ok(())
        } else {
            self.fenced_writes.fetch_add(1, Ordering::Relaxed);
            Err(FencedError {
                role,
                epoch: self.epoch(),
            })
        }
    }

    /// Stop accepting writes because this leader can no longer confirm that a
    /// write it already committed reached a data quorum.
    ///
    /// The local commit stands for now (it was durable before the peer
    /// acknowledgement was attempted, which is the ordering that makes a
    /// quorum-acked write safe), but it is not cluster history: the election
    /// loop demotes on the same signal and the write is rewound out of the log.
    /// Between those two moments the role still reads `leader`, so anything
    /// admitted in that window would be a second row on a log that is about to
    /// be discarded — and, from the client's side, the duplicate the reviewer
    /// described. Cleared only by [`HaGate::promote`], because a fresh
    /// leadership starts from a log the cluster agreed on.
    pub fn suspend_writes(&self) {
        self.writes_suspended.store(true, Ordering::Release);
    }

    pub fn writes_suspended(&self) -> bool {
        self.writes_suspended.load(Ordering::Acquire)
    }

    /// Become leader for `epoch` with a lease valid until `lease_until_ms`.
    pub fn promote(&self, epoch: u64, lease_until_ms: u64) {
        self.epoch.store(epoch, Ordering::Release);
        self.lease_until_ms.store(lease_until_ms, Ordering::Release);
        self.admitted_writes.store(0, Ordering::Release);
        // A new leadership starts from a log the cluster agreed on, so a
        // suspension left over from the previous term does not apply to it.
        self.writes_suspended.store(false, Ordering::Release);
        self.role.store(HaRole::Leader as u8, Ordering::Release);
    }

    pub fn promote_for(&self, epoch: u64, ttl: Duration) {
        self.promote(epoch, lease_deadline(ttl));
    }

    pub fn renew_lease(&self, lease_until_ms: u64) {
        self.lease_until_ms.store(lease_until_ms, Ordering::Release);
    }

    pub fn renew_for(&self, ttl: Duration) {
        self.renew_lease(lease_deadline(ttl));
    }

    /// True while this node may still serve as leader (single counts).
    pub fn lease_live(&self) -> bool {
        self.is_leader() && (self.role() == HaRole::Single || mono_ms() < self.lease_until_ms())
    }

    pub fn demote(&self) {
        self.lease_until_ms.store(0, Ordering::Release);
        self.role.store(HaRole::Standby as u8, Ordering::Release);
    }

    /// Adopt an epoch from durable cluster state. A restore can move the
    /// epoch backwards; that is recorded so an unexpected rewind is visible.
    pub fn adopt_epoch(&self, epoch: u64) {
        let previous = self.epoch.swap(epoch, Ordering::AcqRel);
        if previous != epoch {
            self.epoch_adoptions.fetch_add(1, Ordering::Relaxed);
            if epoch < previous {
                tracing::warn!(previous, epoch, "HA epoch moved backwards on restore");
            }
        }
    }

    /// Observe an epoch learned from a peer or an S3 object. Only a strictly
    /// newer epoch wins: an old message must never roll the gate back.
    pub fn observe_epoch(&self, epoch: u64) -> bool {
        if epoch > self.epoch.load(Ordering::Acquire) {
            self.adopt_epoch(epoch);
            true
        } else {
            false
        }
    }

    /// How many epochs were adopted since this gate was created (ops).
    pub fn epoch_adoptions(&self) -> u64 {
        self.epoch_adoptions.load(Ordering::Relaxed)
    }

    pub fn note_fenced_write(&self) {
        self.fenced_writes.fetch_add(1, Ordering::Relaxed);
    }

    pub fn fenced_writes(&self) -> u64 {
        self.fenced_writes.load(Ordering::Relaxed)
    }

    /// Writes admitted since the last promotion (see `admitted_writes`).
    pub fn admitted_writes(&self) -> u64 {
        self.admitted_writes.load(Ordering::Relaxed)
    }
}

/// HA configuration plus the shared gate. Present in every process; in single
/// mode it is inert.
pub struct HaRuntime {
    config: HaConfig,
    gate: Arc<HaGate>,
    shared: HaShared,
    /// Peer HTTP client. Built only in HA mode.
    client: Option<reqwest::Client>,
    /// Object-storage data plane, when `AGENTGRID_HA_REPL_BACKEND=s3`.
    s3: Option<S3Client>,
    /// SHA-256 of the shared JWT secret. Compared during peer handshakes so a
    /// host with a different secret cannot silently serve a split brain.
    jwt_fingerprint: Mutex<Option<String>>,
    /// The shared JWT secret itself, kept only for the opt-in one-time
    /// provisioning endpoint. Never persisted to SQLite.
    jwt_secret: Mutex<Option<String>>,
}

impl HaRuntime {
    pub fn single() -> Arc<Self> {
        Arc::new(Self {
            config: HaConfig::single(),
            gate: HaGate::single(),
            shared: HaShared::default(),
            client: None,
            s3: None,
            jwt_fingerprint: Mutex::new(None),
            jwt_secret: Mutex::new(None),
        })
    }

    pub fn from_env() -> Result<Arc<Self>> {
        Self::new(HaConfig::from_env()?)
    }

    pub fn new(config: HaConfig) -> Result<Arc<Self>> {
        let gate = match (config.mode, config.role) {
            (HaMode::Single, _) => HaGate::single(),
            // `config.role` is the topology role (data host); the runtime
            // starts passive until election promotes it.
            (HaMode::Ha, NodeRole::Data) => HaGate::new(HaRole::Standby, 0),
            (HaMode::Ha, NodeRole::Witness) => HaGate::new(HaRole::Witness, 0),
        };
        let shared = HaShared::default();
        if config.is_ha() && config.role == NodeRole::Witness {
            // A witness has no database; its durable vote lives next to the
            // witness directory from the first start.
            shared.set_vote_path(config.witness_dir.join("ha-witness-state.json"));
        }
        // No redirects: a peer header carries the cluster token and must not
        // be replayed to a different host.
        let client = if config.is_ha() {
            Some(
                reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .build()?,
            )
        } else {
            None
        };
        let s3 = match (&config.repl_backend, config.s3.as_ref()) {
            (ReplBackend::S3, Some(cfg)) => Some(S3Client::new(
                cfg,
                &config.cluster_id,
                config.allow_plaintext,
            )?),
            _ => None,
        };
        Ok(Arc::new(Self {
            config,
            gate,
            shared,
            client,
            s3,
            jwt_fingerprint: Mutex::new(None),
            jwt_secret: Mutex::new(None),
        }))
    }

    /// Load persisted term/vote from `path` and adopt it (data nodes only;
    /// the path is the DB directory, which is known after `AppState::open`).
    pub fn init_data_state(&self, path: std::path::PathBuf) -> Result<()> {
        let persisted = super::state_file::load(&path);
        self.shared.set_vote_path(path);
        self.shared
            .set_term_and_vote(persisted.term, persisted.voted_for.as_deref())?;
        Ok(())
    }

    /// Read-only view of the cluster configuration. Config is public data;
    /// callers read values from it, they do not help manage it.
    pub fn config(&self) -> &HaConfig {
        &self.config
    }

    pub fn node_id(&self) -> &str {
        &self.config.node_id
    }

    pub fn cluster_id(&self) -> &str {
        &self.config.cluster_id
    }

    pub fn cluster_token(&self) -> &str {
        &self.config.cluster_token
    }

    pub fn advertise_url(&self) -> &str {
        &self.config.advertise_url
    }

    pub fn peers(&self) -> &[HaPeer] {
        &self.config.peers
    }

    pub fn witnesses(&self) -> &[HaPeer] {
        &self.config.witnesses
    }

    pub fn witness_dir(&self) -> &std::path::Path {
        &self.config.witness_dir
    }

    pub fn data_replicas(&self) -> usize {
        self.config.data_replicas
    }

    pub fn witnesses_count(&self) -> usize {
        self.config.witnesses_count
    }

    pub fn changeset_retention(&self) -> usize {
        self.config.changeset_retention
    }

    pub fn max_changeset_bytes(&self) -> u64 {
        self.config.max_changeset_bytes
    }

    pub fn election_timeout(&self) -> Duration {
        self.config.election_timeout
    }

    pub fn lease_ttl(&self) -> Duration {
        self.config.lease_ttl
    }

    pub fn snapshot_interval(&self) -> Duration {
        self.config.snapshot_interval
    }

    pub fn apply_timeout(&self) -> Duration {
        self.config.apply_timeout
    }

    pub fn async_max_lag(&self) -> Duration {
        self.config.async_max_lag
    }

    pub fn secret_fetch(&self) -> bool {
        self.config.secret_fetch
    }

    pub fn allow_plaintext(&self) -> bool {
        self.config.allow_plaintext
    }

    pub fn rpo_mode(&self) -> RpoMode {
        self.config.rpo_mode
    }

    pub fn artifact_sync(&self) -> ArtifactSync {
        self.config.artifact_sync
    }

    /// Optional path to the JWT secret file (one-time provisioning only).
    pub fn jwt_secret_file(&self) -> Option<&std::path::Path> {
        self.config.jwt_secret_file.as_deref()
    }

    pub fn topology_role(&self) -> NodeRole {
        self.config.role
    }

    pub fn is_ha(&self) -> bool {
        self.config.mode == HaMode::Ha
    }

    pub fn is_leader(&self) -> bool {
        self.gate.is_leader()
    }

    pub fn role(&self) -> HaRole {
        self.gate.role()
    }

    // ----- fencing gate -----
    //
    // Callers need the gate's decisions and state changes, not the gate
    // itself. These operations keep the gate behind the runtime's interface.

    pub fn epoch(&self) -> u64 {
        self.gate.epoch()
    }

    pub fn adopt_epoch(&self, epoch: u64) {
        self.gate.adopt_epoch(epoch);
    }

    pub fn observe_epoch(&self, epoch: u64) -> bool {
        self.gate.observe_epoch(epoch)
    }

    pub fn admitted_writes(&self) -> u64 {
        self.gate.admitted_writes()
    }

    pub fn fenced_writes(&self) -> u64 {
        self.gate.fenced_writes()
    }

    pub fn lease_remaining(&self) -> Duration {
        self.gate.lease_remaining()
    }

    pub fn lease_live(&self) -> bool {
        self.gate.lease_live()
    }

    pub fn suspend_writes(&self) {
        self.gate.suspend_writes();
    }

    pub fn promote_for(&self, epoch: u64, ttl: Duration) {
        self.gate.promote_for(epoch, ttl);
    }

    pub fn renew_for(&self, ttl: Duration) {
        self.gate.renew_for(ttl);
    }

    /// Step this node down from leader at the gate (the full demotion flow,
    /// including snapshot reconciliation, lives in `election`).
    pub fn step_down(&self) {
        self.gate.demote();
    }

    /// The gate itself, only for callers that must hand it to the store.
    pub fn gate(&self) -> std::sync::Arc<HaGate> {
        self.gate.clone()
    }

    // ----- object-storage data plane -----
    //
    // The S3 client stays behind the runtime: callers ask for an operation,
    // never for the client, so the transport cannot leak into election or
    // artifact code.

    /// True when this runtime has an object-storage data plane.
    pub fn has_s3(&self) -> bool {
        self.s3.is_some()
    }

    pub async fn s3_put_snapshot(
        &self,
        id: &str,
        path: &std::path::Path,
        manifest: &[u8],
    ) -> Result<()> {
        let Some(s3) = self.s3.as_ref() else {
            return Ok(());
        };
        s3.put_snapshot(id, path, manifest).await
    }

    pub async fn s3_download_snapshot(&self, id: &str, dest: &std::path::Path) -> Result<u64> {
        let Some(s3) = self.s3.as_ref() else {
            anyhow::bail!("object-storage data plane is not configured");
        };
        s3.download_snapshot(id, dest).await
    }

    pub async fn s3_latest_snapshot_manifest(&self) -> Result<Option<Vec<u8>>> {
        let Some(s3) = self.s3.as_ref() else {
            return Ok(None);
        };
        s3.latest_snapshot_manifest().await
    }

    pub async fn s3_prune_changesets(&self, below_seq: u64, keep: usize) -> Result<usize> {
        let Some(s3) = self.s3.as_ref() else {
            return Ok(0);
        };
        s3.prune_changesets(below_seq, keep).await
    }

    pub async fn s3_put_changeset(
        &self,
        epoch: u64,
        schema_version: i64,
        first_seq: u64,
        last_seq: u64,
        bytes: &[u8],
    ) -> Result<()> {
        let Some(s3) = self.s3.as_ref() else {
            return Ok(());
        };
        s3.put_changeset(epoch, schema_version, first_seq, last_seq, bytes)
            .await
    }

    pub async fn s3_list_changesets_after(&self, after_seq: u64) -> Result<Vec<String>> {
        let Some(s3) = self.s3.as_ref() else {
            return Ok(Vec::new());
        };
        s3.list_changesets_after(after_seq).await
    }

    pub async fn s3_get_changeset(
        &self,
        key: &str,
    ) -> Result<Option<super::backend::s3::ChangesetObject>> {
        let Some(s3) = self.s3.as_ref() else {
            return Ok(None);
        };
        s3.get_changeset(key).await
    }

    pub async fn s3_put_artifact(&self, sha256: &str, bytes: &[u8]) -> Result<()> {
        let Some(s3) = self.s3.as_ref() else {
            return Ok(());
        };
        s3.put_artifact(sha256, bytes).await
    }

    pub async fn s3_get_artifact(&self, sha256: &str) -> Result<Option<Vec<u8>>> {
        let Some(s3) = self.s3.as_ref() else {
            return Ok(None);
        };
        s3.get_artifact(sha256).await
    }

    // ----- shared consensus state -----
    //
    // Submodules call these operations instead of reaching into `shared`.
    // Locks are exposed only as guards, never as fields.

    pub async fn apply_guard(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.shared.apply_lock.lock().await
    }

    pub fn try_snapshot_guard(&self) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        self.shared.snapshot_lock.try_lock().ok()
    }

    pub async fn snapshot_guard(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.shared.snapshot_lock.lock().await
    }

    pub async fn promote_guard(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.shared.promote_lock.lock().await
    }

    pub fn manual_promote_notified(&self) -> impl std::future::Future<Output = ()> + '_ {
        self.shared.manual_promote.notified()
    }

    pub fn term(&self) -> u64 {
        self.shared.term()
    }
    pub fn set_term(&self, term: u64) {
        self.shared.set_term(term);
    }
    pub fn voted_for(&self) -> Option<String> {
        self.shared.voted_for()
    }
    pub fn set_vote_path(&self, path: std::path::PathBuf) {
        self.shared.set_vote_path(path);
    }
    pub fn set_term_and_vote(&self, term: u64, vote: Option<&str>) -> Result<()> {
        self.shared.set_term_and_vote(term, vote)
    }
    pub fn persist_vote(&self) -> Result<()> {
        self.shared.persist_vote()
    }
    pub fn leader(&self) -> Option<LeaderInfo> {
        self.shared.leader()
    }
    pub fn leader_url(&self) -> Option<String> {
        self.shared.leader_url()
    }
    pub fn set_leader(&self, id: &str, url: &str) {
        self.shared.set_leader(id, url);
    }
    pub fn clear_leader(&self) {
        self.shared.clear_leader();
    }
    pub fn touch_leader(&self) {
        self.shared.touch_leader();
    }
    pub fn last_contact_ms(&self) -> u64 {
        self.shared.last_contact_ms()
    }
    pub fn applied_seq(&self) -> u64 {
        self.shared.applied_seq()
    }
    pub fn set_applied_seq(&self, seq: u64) {
        self.shared.set_applied_seq(seq);
    }
    pub fn advance_last_replicated_seq(&self, seq: u64) {
        self.shared.advance_last_replicated_seq(seq);
    }
    pub fn last_replicated_seq(&self) -> u64 {
        self.shared.last_replicated_seq()
    }
    pub fn snapshot_id(&self) -> Option<String> {
        self.shared.snapshot_id()
    }
    pub fn set_snapshot(&self, id: Option<String>, seq: u64, created_unix: i64) {
        self.shared.set_snapshot(id, seq, created_unix);
    }
    pub fn snapshot_seq(&self) -> u64 {
        self.shared.snapshot_seq()
    }
    pub fn snapshot_created_unix(&self) -> i64 {
        self.shared.snapshot_created_unix()
    }
    pub fn set_need_full_snapshot(&self) {
        self.shared.set_need_full_snapshot();
    }
    pub fn need_full_snapshot(&self) -> bool {
        self.shared.need_full_snapshot()
    }
    pub fn clear_need_full_snapshot(&self) {
        self.shared.clear_need_full_snapshot();
    }
    pub fn request_snapshot(&self) {
        self.shared.request_snapshot();
    }
    pub fn take_snapshot_request(&self) -> bool {
        self.shared.take_snapshot_request()
    }
    pub fn set_replication_lost(&self) {
        self.shared.set_replication_lost();
    }
    pub fn take_replication_lost(&self) -> bool {
        self.shared.take_replication_lost()
    }
    pub fn set_error(&self, err: Option<String>) {
        self.shared.set_error(err);
    }
    pub fn last_error(&self) -> Option<String> {
        self.shared.last_error()
    }
    pub fn observe_peer(&self, peer_id: &str, ok: bool, applied_seq: Option<u64>) {
        self.shared.observe_peer(peer_id, ok, applied_seq);
    }
    pub fn peers_seen(&self) -> std::collections::HashMap<String, PeerSeen> {
        self.shared.peers_seen()
    }

    pub fn client(&self) -> Result<&reqwest::Client> {
        self.client
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("HA peer client is unavailable in single mode"))
    }

    /// Record the shared JWT secret and publish its fingerprint to peers.
    pub fn set_jwt_secret(&self, secret: &[u8]) {
        let fingerprint = agentgrid_common::sha256_hex(secret);
        *self
            .jwt_fingerprint
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(fingerprint);
        *self.jwt_secret.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(String::from_utf8_lossy(secret).into_owned());
    }

    pub fn jwt_fingerprint(&self) -> Option<String> {
        self.jwt_fingerprint
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Only the opt-in `GET /v1/ha/secret` handler reads this.
    pub fn jwt_secret(&self) -> Option<String> {
        self.jwt_secret
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jwt_fingerprint_tracks_the_secret() {
        let rt = HaRuntime::single();
        assert!(rt.jwt_fingerprint().is_none());
        let secret = b"0123456789abcdef0123456789abcdef";
        rt.set_jwt_secret(secret);
        assert_eq!(
            rt.jwt_fingerprint().unwrap(),
            agentgrid_common::sha256_hex(secret)
        );
        assert_eq!(rt.jwt_secret().unwrap(), String::from_utf8_lossy(secret));
        rt.set_jwt_secret(b"fedcba9876543210fedcba9876543210");
        assert_ne!(
            rt.jwt_fingerprint().unwrap(),
            agentgrid_common::sha256_hex(secret)
        );
    }

    #[test]
    fn single_is_always_writable() {
        let g = HaGate::single();
        assert_eq!(g.role(), HaRole::Single);
        assert!(g.assert_writable().is_ok());
        assert_eq!(g.fenced_writes(), 0);
    }

    #[test]
    fn standby_is_fenced() {
        let g = HaGate::new(HaRole::Standby, 4);
        let err = g.assert_writable().unwrap_err();
        assert_eq!(err.role, HaRole::Standby);
        assert_eq!(err.epoch, 4);
        assert_eq!(g.fenced_writes(), 1);
    }

    #[test]
    fn leader_needs_a_live_lease() {
        let g = HaGate::new(HaRole::Leader, 7);
        assert!(g.assert_writable().is_err());
        g.promote(7, u64::MAX - 1);
        assert!(g.assert_writable().is_ok());
        g.demote();
        assert!(g.assert_writable().is_err());
    }

    #[test]
    fn promotion_advances_epoch() {
        let g = HaGate::new(HaRole::Standby, 0);
        g.promote(3, u64::MAX - 1);
        assert_eq!(g.epoch(), 3);
        assert_eq!(g.role(), HaRole::Leader);
    }

    #[test]
    fn admitted_writes_are_per_leadership_term() {
        // `demote` uses this to decide whether the local copy is trustworthy:
        // a node that won an election and lost a same-term race milliseconds
        // later admitted nothing, so it must stay electable.
        let g = HaGate::new(HaRole::Standby, 1);
        g.promote(2, u64::MAX - 1);
        assert_eq!(g.admitted_writes(), 0);
        assert!(g.assert_writable().is_ok());
        assert!(g.assert_writable().is_ok());
        assert_eq!(g.admitted_writes(), 2);
        g.demote();
        assert_eq!(
            g.admitted_writes(),
            2,
            "demote keeps the count for the check"
        );
        g.promote(3, u64::MAX - 1);
        assert_eq!(g.admitted_writes(), 0, "a new term starts clean");
    }

    #[test]
    fn a_leader_without_a_lease_admits_nothing() {
        let g = HaGate::new(HaRole::Leader, 5);
        assert!(g.assert_writable().is_err());
        assert_eq!(g.admitted_writes(), 0);
    }
}
