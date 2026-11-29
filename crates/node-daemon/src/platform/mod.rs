//! External integrations and process/environment plumbing (git, sandboxes,
//! credentials, proxies, secrets). These depend only on foundation helpers.

pub(crate) mod capabilities;
pub(crate) mod command_guard;
pub(crate) mod git;
pub(crate) mod github;
pub(crate) mod mcp;
pub(crate) mod notes;
pub(crate) mod sandbox;
pub(crate) mod zeroshot;
