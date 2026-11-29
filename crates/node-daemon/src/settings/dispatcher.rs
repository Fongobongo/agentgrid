//! Narrow seam between the control channels and attempt orchestration.
//!
//! A channel is handed a batch of assignments and calls this; it never names
//! the runner, the completion reporter or the recovery logic. Encoding the
//! seam as a function pointer (rather than a path into a higher module) is
//! what keeps the channels independent of the layer above them.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use agentgrid_common::Assignment;
use anyhow::Result;
use reqwest::Client;
use tokio::sync::Semaphore;

use crate::settings::config::Config;

pub type Dispatcher = for<'a> fn(
    &'a Config,
    &'a Client,
    &'a Arc<Semaphore>,
    Vec<Assignment>,
) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;
