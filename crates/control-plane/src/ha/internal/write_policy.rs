//! HA's implementation of the store's `WritePolicy` interface.
//!
//! The store decides *when* to fence, record and ship writes. This module
//! decides *how*: through the local gate and (when configured) the incremental
//! replicator. Nothing here is visible to the store except the three traits it
//! implements.

use super::incremental::{Replicator, Session, SyncWait};
use super::role::HaGate;
use super::HaRuntime;
use crate::ha::FencedError;
use crate::store::{self, BoxFuture, ChangesetSession, PolicyFactory, WritePolicy};
use anyhow::Result;
use sqlx::SqlitePool;
use std::any::Any;
use std::sync::Arc;

struct SessionRecorder(Session);

impl ChangesetSession for SessionRecorder {
    fn take_changeset<'a>(
        &'a mut self,
        conn: &'a mut sqlx::SqliteConnection,
    ) -> BoxFuture<'a, Result<Option<Vec<u8>>>> {
        Box::pin(self.0.take_changeset(conn))
    }
}

/// HA write coordination behind the store's narrow interface.
pub struct HaWritePolicy {
    gate: Arc<HaGate>,
    repl: Option<Arc<Replicator>>,
}

impl HaWritePolicy {
    /// Gate-only policy: HA is on, but replication is snapshot-based or not
    /// attached yet. Writes are fenced but no changeset is recorded.
    pub fn gate_only(gate: Arc<HaGate>) -> Arc<Self> {
        Arc::new(Self { gate, repl: None })
    }

    fn new(gate: Arc<HaGate>, repl: Option<Arc<Replicator>>) -> Arc<Self> {
        Arc::new(Self { gate, repl })
    }
}

impl WritePolicy for HaWritePolicy {
    fn assert_writable(&self) -> Result<()> {
        self.gate.assert_writable().map_err(Into::into)
    }

    fn assert_still_writable(&self) -> Result<()> {
        self.gate.assert_still_writable().map_err(Into::into)
    }

    fn note_fenced_write(&self) {
        self.gate.note_fenced_write();
    }

    fn epoch(&self) -> u64 {
        self.gate.epoch()
    }

    fn is_leader(&self) -> bool {
        self.gate.is_leader()
    }

    fn epoch_mismatch(&self) -> anyhow::Error {
        FencedError {
            role: self.gate.role(),
            epoch: self.gate.epoch(),
        }
        .into()
    }

    fn attach_session<'a>(
        &'a self,
        tx: &'a mut sqlx::SqliteConnection,
    ) -> BoxFuture<'a, Result<Option<Box<dyn ChangesetSession>>>> {
        Box::pin(async move {
            let Some(repl) = self.repl.as_ref() else {
                return Ok(None);
            };
            let session = Session::attach(tx, repl.tables()).await?;
            Ok(Some(
                Box::new(SessionRecorder(session)) as Box<dyn ChangesetSession>
            ))
        })
    }

    fn has_replication(&self) -> bool {
        self.repl.is_some()
    }

    fn start_replication(&self) {
        if let Some(repl) = &self.repl {
            repl.start();
        }
    }

    fn max_changeset_bytes(&self) -> u64 {
        self.repl.as_ref().map_or(0, |r| r.max_changeset_bytes())
    }

    fn request_snapshot(&self) {
        if let Some(repl) = &self.repl {
            repl.request_snapshot();
        }
    }

    fn enqueue<'a>(
        &'a self,
        seq: u64,
        bytes: Vec<u8>,
    ) -> BoxFuture<'a, Result<Option<Box<dyn Any + Send>>>> {
        Box::pin(async move {
            let Some(repl) = self.repl.as_ref() else {
                return Ok(None);
            };
            Ok(repl
                .enqueue(seq, bytes)
                .await?
                .map(|wait| Box::new(wait) as Box<dyn Any + Send>))
        })
    }

    fn await_sync(&self, ticket: Box<dyn Any + Send>) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let Some(repl) = self.repl.as_ref() else {
                return Ok(());
            };
            let wait = *ticket
                .downcast::<SyncWait>()
                .expect("sync ticket issued by this policy");
            repl.await_sync(wait).await
        })
    }

    fn rewind_plan<'a>(
        &'a self,
        local: u64,
        hint: u64,
    ) -> BoxFuture<'a, Result<store::RewindPlan>> {
        Box::pin(async move {
            let Some(repl) = self.repl.as_ref() else {
                anyhow::bail!("this build has no incremental replicator to undo changesets with");
            };
            // Demotion takes this exclusive barrier before planning the rewind
            // so no late quorum ack can move the watermark past removed
            // changesets. The store then applies the returned plan.
            let _barrier = repl.sync_barrier().await;
            repl.rewind_plan(local, hint).await
        })
    }
}

/// Builds the replicated policy. A separate type keeps `HaRuntime` itself
/// independent of the replicator constructor.
pub struct HaPolicyFactory {
    runtime: Arc<HaRuntime>,
}

impl HaPolicyFactory {
    pub fn new(runtime: Arc<HaRuntime>) -> Self {
        Self { runtime }
    }
}

impl PolicyFactory for HaPolicyFactory {
    fn build<'a>(&'a self, pool: &'a SqlitePool) -> BoxFuture<'a, Result<Arc<dyn WritePolicy>>> {
        Box::pin(async move {
            let repl = Replicator::new(self.runtime.clone(), pool).await?;
            Ok(HaWritePolicy::new(self.runtime.gate.clone(), Some(repl)) as Arc<dyn WritePolicy>)
        })
    }
}

/// Gate-only policy for HA modes without incremental replication. `None`
/// means single mode, where the store needs no policy at all.
pub fn store_gate(rt: &HaRuntime) -> Option<Arc<dyn WritePolicy>> {
    rt.is_ha()
        .then(|| HaWritePolicy::gate_only(rt.gate.clone()) as Arc<dyn WritePolicy>)
}
