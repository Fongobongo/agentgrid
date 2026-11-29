//! Mutable consensus state shared by the election loop and the HA routes.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use anyhow::Result;

use super::state_file::{self, PersistedVote};

/// Process-wide monotonic clock, in milliseconds. Shared state, so it lives
/// with the rest of the consensus state rather than with the role that uses
/// it: election, replication and the gate all timestamp against the same
/// origin.
static MONO_START: OnceLock<Instant> = OnceLock::new();

pub(crate) fn mono_ms() -> u64 {
    MONO_START
        .get_or_init(Instant::now)
        .elapsed()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaderInfo {
    pub id: String,
    pub url: String,
}

/// What this node knows about one peer.
///
/// Recorded from the exchanges the protocol already performs — the leader's
/// heartbeat fan-out, an inbound heartbeat, a vote request — rather than from a
/// separate probe: a liveness check nobody uses to make a decision is a check
/// that reports whatever it happens to be configured to report.
#[derive(Clone, Debug)]
pub struct PeerSeen {
    /// Unix seconds of the last *successful* exchange. `None` means every
    /// attempt so far failed.
    pub last_ok_unix: Option<i64>,
    /// Unix seconds of the last attempt, successful or not.
    pub last_attempt_unix: i64,
    /// Whether that attempt succeeded.
    pub ok: bool,
    /// The peer's applied replication sequence, when it reported one.
    pub applied_seq: Option<u64>,
    /// Consecutive failed attempts. A single miss is noise on a busy link; a
    /// run of them is the peer being gone.
    pub consecutive_failures: u32,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Shared, non-DB consensus state. Guarded sections are short and never await.
pub struct HaShared {
    term: AtomicU64,
    voted_for: Mutex<Option<String>>,
    vote_path: Mutex<Option<PathBuf>>,
    leader: Mutex<Option<LeaderInfo>>,
    last_contact_ms: AtomicU64,
    applied_seq: AtomicU64,
    snapshot_id: Mutex<Option<String>>,
    snapshot_seq: AtomicU64,
    snapshot_created_unix: AtomicI64,
    last_error: Mutex<Option<String>>,
    /// Highest replication sequence a data quorum acknowledged while this node
    /// was leader. It is the rewind target after a demotion: everything above
    /// it may exist only here, so it is exactly what has to be undone.
    last_replicated_seq: AtomicU64,
    /// This node demoted after being leader: its local database may hold
    /// writes the rest of the cluster never acknowledged. It must restore the
    /// leader's snapshot before it may campaign again.
    need_full_snapshot: AtomicBool,
    /// A peer reported a sequence gap; the leader should cut a snapshot.
    snapshot_request: AtomicBool,
    /// Incremental replication fell behind the RPO budget; the leader loop
    /// demotes.
    replication_lost: AtomicBool,
    /// Serialises manual/automatic promotion attempts.
    pub promote_lock: tokio::sync::Mutex<()>,
    /// Serialises snapshot restores: the apply loop and an operator-driven
    /// catch-up must never rewrite the live database file at the same time.
    pub apply_lock: tokio::sync::Mutex<()>,
    /// Serialises snapshot creation (periodic loop + peer-requested).
    pub snapshot_lock: tokio::sync::Mutex<()>,
    /// Per-peer liveness, keyed by peer id. Filled by the exchanges the
    /// protocol already runs; see [`PeerSeen`] for why it is not a probe.
    peers_seen: Mutex<std::collections::HashMap<String, PeerSeen>>,
    pub manual_promote: tokio::sync::Notify,
}

impl Default for HaShared {
    fn default() -> Self {
        Self {
            term: AtomicU64::new(0),
            voted_for: Mutex::new(None),
            vote_path: Mutex::new(None),
            leader: Mutex::new(None),
            last_contact_ms: AtomicU64::new(mono_ms()),
            applied_seq: AtomicU64::new(0),
            snapshot_id: Mutex::new(None),
            snapshot_seq: AtomicU64::new(0),
            snapshot_created_unix: AtomicI64::new(0),
            last_error: Mutex::new(None),
            last_replicated_seq: AtomicU64::new(0),
            need_full_snapshot: AtomicBool::new(false),
            snapshot_request: AtomicBool::new(false),
            replication_lost: AtomicBool::new(false),
            promote_lock: tokio::sync::Mutex::new(()),
            apply_lock: tokio::sync::Mutex::new(()),
            snapshot_lock: tokio::sync::Mutex::new(()),
            peers_seen: Mutex::new(std::collections::HashMap::new()),
            manual_promote: tokio::sync::Notify::new(),
        }
    }
}

impl HaShared {
    pub fn term(&self) -> u64 {
        self.term.load(Ordering::Acquire)
    }

    pub fn set_term(&self, term: u64) {
        self.term.store(term, Ordering::Release);
    }

    pub fn voted_for(&self) -> Option<String> {
        lock(&self.voted_for).clone()
    }

    pub fn set_vote_path(&self, path: PathBuf) {
        *lock(&self.vote_path) = Some(path);
    }

    pub fn set_term_and_vote(&self, term: u64, vote: Option<&str>) -> Result<()> {
        self.term.store(term, Ordering::Release);
        *lock(&self.voted_for) = vote.map(str::to_string);
        self.persist_vote()
    }

    pub fn persist_vote(&self) -> Result<()> {
        let path = lock(&self.vote_path).clone();
        if let Some(path) = path {
            state_file::save(
                &path,
                &PersistedVote {
                    term: self.term(),
                    voted_for: self.voted_for(),
                },
            )?;
        }
        Ok(())
    }

    pub fn leader(&self) -> Option<LeaderInfo> {
        lock(&self.leader).clone()
    }

    pub fn leader_url(&self) -> Option<String> {
        lock(&self.leader).as_ref().map(|l| l.url.clone())
    }

    pub fn set_leader(&self, id: &str, url: &str) {
        *lock(&self.leader) = Some(LeaderInfo {
            id: id.to_string(),
            url: url.to_string(),
        });
    }

    pub fn clear_leader(&self) {
        *lock(&self.leader) = None;
    }

    pub fn touch_leader(&self) {
        self.last_contact_ms.store(mono_ms(), Ordering::Release);
    }

    pub fn last_contact_ms(&self) -> u64 {
        self.last_contact_ms.load(Ordering::Acquire)
    }

    pub fn applied_seq(&self) -> u64 {
        self.applied_seq.load(Ordering::Acquire)
    }

    pub fn set_applied_seq(&self, seq: u64) {
        // With group commit several writers ack out of order; a later wakeup
        // must not move the watermark back below changesets already applied.
        self.applied_seq.fetch_max(seq, Ordering::AcqRel);
    }

    /// Monotonic: a late batch acknowledgement must never move the watermark
    /// back below changesets a demotion already has to undo.
    pub fn advance_last_replicated_seq(&self, seq: u64) {
        self.last_replicated_seq.fetch_max(seq, Ordering::AcqRel);
    }

    pub fn last_replicated_seq(&self) -> u64 {
        self.last_replicated_seq.load(Ordering::Acquire)
    }

    pub fn snapshot_id(&self) -> Option<String> {
        lock(&self.snapshot_id).clone()
    }

    pub fn set_snapshot(&self, id: Option<String>, seq: u64, created_unix: i64) {
        *lock(&self.snapshot_id) = id;
        self.snapshot_seq.store(seq, Ordering::Release);
        self.snapshot_created_unix
            .store(created_unix, Ordering::Release);
    }

    pub fn snapshot_seq(&self) -> u64 {
        self.snapshot_seq.load(Ordering::Acquire)
    }

    pub fn snapshot_created_unix(&self) -> i64 {
        self.snapshot_created_unix.load(Ordering::Acquire)
    }

    pub fn set_need_full_snapshot(&self) {
        self.need_full_snapshot.store(true, Ordering::Release);
    }
    pub fn need_full_snapshot(&self) -> bool {
        self.need_full_snapshot.load(Ordering::Acquire)
    }

    pub fn clear_need_full_snapshot(&self) {
        self.need_full_snapshot.store(false, Ordering::Release);
    }

    pub fn request_snapshot(&self) {
        self.snapshot_request.store(true, Ordering::Release);
    }

    pub fn take_snapshot_request(&self) -> bool {
        self.snapshot_request.swap(false, Ordering::AcqRel)
    }

    pub fn set_replication_lost(&self) {
        self.replication_lost.store(true, Ordering::Release);
    }

    pub fn take_replication_lost(&self) -> bool {
        self.replication_lost.swap(false, Ordering::AcqRel)
    }

    pub fn set_error(&self, err: Option<String>) {
        *lock(&self.last_error) = err;
    }

    pub fn last_error(&self) -> Option<String> {
        lock(&self.last_error).clone()
    }

    // ----- per-peer liveness -----

    /// Record the outcome of one exchange with `peer_id`.
    ///
    /// `ok` with no `applied_seq` is a peer that answered but did not report a
    /// position (a witness, or a heartbeat response that carries the term but
    /// not the sequence). A failed attempt keeps the last known position: the
    /// peer is behind by at least that much, and the number is still the most
    /// recent fact about it.
    pub fn observe_peer(&self, peer_id: &str, ok: bool, applied_seq: Option<u64>) {
        let now = chrono::Utc::now().timestamp();
        let mut seen = lock(&self.peers_seen);
        let entry = seen.entry(peer_id.to_string()).or_insert(PeerSeen {
            last_ok_unix: None,
            last_attempt_unix: now,
            ok: false,
            applied_seq: None,
            consecutive_failures: 0,
        });
        entry.last_attempt_unix = now;
        entry.ok = ok;
        if ok {
            entry.last_ok_unix = Some(now);
            entry.consecutive_failures = 0;
            if applied_seq.is_some() {
                entry.applied_seq = applied_seq;
            }
        } else {
            entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        }
    }

    /// Everything observed so far, for the status route.
    pub fn peers_seen(&self) -> std::collections::HashMap<String, PeerSeen> {
        lock(&self.peers_seen).clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applied_seq_never_moves_backwards() {
        let shared = HaShared::default();
        shared.set_applied_seq(3);
        shared.set_applied_seq(1); // a late wakeup from an older batched writer
        assert_eq!(shared.applied_seq(), 3);
        shared.set_applied_seq(4);
        assert_eq!(shared.applied_seq(), 4);
    }
}
