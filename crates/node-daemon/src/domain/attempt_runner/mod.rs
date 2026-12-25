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
use crate::io::upload_if_exists;
use crate::outbox;
use crate::process_supervisor;
use crate::profiles::{
    agent_profile, check_adapter_compatibility, fetch_agent_profile, native_projection_files,
    profile_limits, provenance_from_env,
};
use crate::sandbox;
use crate::validation::run_validation;

mod helpers;
mod output;
mod phase;
mod plans;
mod run;
mod worker_keys;

#[cfg(test)]
mod tests;

pub(crate) use helpers::*;
pub(crate) use output::*;
pub use run::*;
