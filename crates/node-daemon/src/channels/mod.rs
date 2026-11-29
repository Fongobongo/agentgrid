//! Control channels: long polling and WebSocket. They receive assignments
//! and delegate execution through the transport dispatcher seam.

pub(crate) mod polling;
pub(crate) mod ws;
