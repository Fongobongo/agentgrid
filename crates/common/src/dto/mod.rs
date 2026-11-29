//! Wire vocabulary only. Protocol rules and validation live in `crate::contracts`.

use super::*;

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

pub fn default_permission_interception() -> String {
    "wrapper".to_string()
}

fn default_sandbox_backend() -> String {
    "none".to_string()
}

fn default_task_max_attempts() -> u32 {
    1
}

fn default_network_mode() -> String {
    "none".to_string()
}

fn default_max_concurrency() -> u32 {
    1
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
