//! Attempt lifecycle: execution, event streaming, completion and the
//! durable stores those services share.

pub(crate) mod attempt_runner;
pub(crate) mod completion;
pub(crate) mod ctx;
pub(crate) mod disk_watch;
pub(crate) mod evals;
pub(crate) mod event_sink;
pub(crate) mod process_supervisor;
pub(crate) mod recovery;
pub(crate) mod skills;
pub(crate) mod validation;
