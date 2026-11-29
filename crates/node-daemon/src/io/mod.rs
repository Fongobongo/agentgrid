//! Deep I/O layer: durable stores, proxy routing, HTTP client construction
//! and bounded upload/send primitives. Nothing here knows how attempts run.

pub(crate) mod artifact_spool;
pub(crate) mod artifacts;
pub(crate) mod http;
pub(crate) mod outbox;
pub(crate) mod proxy;
pub(crate) mod sealed_env;
pub(crate) mod secret_redactor;

pub(crate) use artifacts::upload_if_exists;
pub(crate) use http::{authed_client, daemon_http_client, send_with_retry};
