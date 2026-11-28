#![allow(unused_imports)]

//! Attempt runner: orchestrates a single task attempt end-to-end — workspace
//! preparation, adapter execution (ACP or wrapper), validation, artifact
//! upload, completion reporting, and cleanup.

use std::sync::Arc;
use std::time::Duration;

use agentgrid_adapters::SpawnRequest;
use agentgrid_common::{Assignment, CompleteAttemptRequest, EventKind};
use anyhow::Result;
use reqwest::Client;
use serde_json::json;
use tokio::sync::Mutex;

use crate::artifact_spool;
use crate::capabilities::resolve_adapter_bin;
use crate::completion::{ack_attempt, create_agent_session, report_complete, AckOutcome};
use crate::config::Config;
use crate::evals;
use crate::event_sink::EventSink;
use crate::git;
use crate::outbox;
use crate::polling::upload_if_exists;
use crate::process_supervisor;
use crate::profiles::{
    agent_profile, check_adapter_compatibility, fetch_agent_profile, native_projection_files,
    profile_limits, provenance_from_env,
};
use crate::sandbox;
use crate::validation::run_validation;

/// Run one task attempt assigned by the control plane.
/// Phase timings (ADR 0025, backlog item 6a).
///
/// The only timing that existed before this was `agentgrid_task_duration_seconds`
/// over whole task durations, so "this attempt took 40 minutes" could not be
/// decomposed into the phases an operator can act on. `close()` records the
/// elapsed time under a phase name; `flush()` emits each one as a `Metric`
/// event `{phase, ms}`. Buffered, because the workspace phase completes before
/// the event sink exists.
///
/// `ms` is not an aggregate: the control plane sums only the `tokens` /
/// `cost_cents` keys, so a phase duration can never inflate a budget.
pub(crate) struct PhaseClock {
    pub(crate) last: std::time::Instant,
    pub(crate) pending: Vec<(&'static str, u64)>,
}
impl PhaseClock {
    pub(crate) fn new() -> Self {
        Self {
            last: std::time::Instant::now(),
            pending: Vec::new(),
        }
    }

    /// Close the current phase and buffer it.
    pub(crate) fn close(&mut self, phase: &'static str) {
        self.pending
            .push((phase, self.last.elapsed().as_millis() as u64));
        self.last = std::time::Instant::now();
    }

    /// Emit every buffered phase as a metric event.
    pub(crate) async fn flush(&mut self, sink: &EventSink) {
        for (phase, ms) in self.pending.drain(..) {
            sink.push(
                agentgrid_common::EventType::Metric,
                json!({ "phase": phase, "ms": ms }),
            )
            .await;
        }
    }
}
