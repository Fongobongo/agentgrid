//! Tests extracted from store.rs (mod layout preserved).

#![allow(unused_imports)]
pub use super::*;

#[cfg(test)]
mod opaque_id_tests;

#[cfg(test)]
mod workflow_tests;

#[cfg(test)]
mod agent_tests;

#[cfg(test)]
mod roles_tests;

#[cfg(test)]
mod conversation_model_tests;

#[cfg(test)]
mod timeout_tests;

#[cfg(test)]
mod fallback_tests;

#[cfg(test)]
mod route_health_tests;

#[cfg(test)]
mod project_chat_tests;

#[cfg(test)]
mod verifier_ro_tests;

#[cfg(test)]
mod proxy_tests;

#[cfg(test)]
mod adapter_env_tests;

#[cfg(test)]
mod cp_migration_tests;

#[cfg(test)]
mod mem_gate_tests;

#[cfg(test)]
mod ha_fencing_tests;

#[cfg(test)]
mod artifact_blob_tests;

#[cfg(test)]
mod rekey_tests;

#[cfg(test)]
mod artifact_root_tests;

#[cfg(test)]
mod idempotency_tests;

#[cfg(test)]
mod wal_checkpoint_tests;
