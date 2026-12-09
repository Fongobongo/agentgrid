//! Plan 0.3 stage 2: node WebSocket control channel (`/v1/node/ws`).
//!
//! Shared envelope types for the CP ↔ node WS channel (ADR 0009, message
//! table in `docs/node-ws-protocol.md`). The channel carries only control
//! messages — assignment push, ack, cancel, heartbeat; the data plane
//! (events, completion, artifacts) stays on the HTTP endpoints.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{Assignment, SealedAdapterEnvEntry, SttModelSpec};

/// JSON envelope on the node WS channel. Serialized as
/// `{"type": "<snake_case variant>", ...}`. One enum covers both directions;
/// each side only sends its own variants (the CP never sends `hello`, a node
/// never sends `assignment`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NodeWsMsg {
    /// Node → CP: session registration, sent first after the upgrade.
    /// Capability fields mirror `PollRequest` (same semantics).
    Hello {
        node_id: String,
        name: String,
        adapters: Vec<String>,
        repositories: Vec<String>,
        max_concurrency: u32,
        #[serde(default)]
        protocol_version: Option<String>,
        #[serde(default)]
        agent_version: String,
    },
    /// CP → node: session accepted; the node is in the push registry.
    HelloOk { server_time: i64 },
    /// CP → node: batch of fresh assignments (same payload as
    /// `PollResponse.assignments`, fencing tokens included).
    Assignment { assignments: Vec<Assignment> },
    /// Node → CP: received assignment(s). `ok=false` rejects the attempts
    /// (they are completed failed so the tasks requeue via retry).
    /// `fencing_tokens` parallels `attempt_ids` (plan 0.3 2.4: fencing on the
    /// WS path); legacy nodes omit it and are checked as token-less.
    Ack {
        attempt_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        fencing_tokens: Vec<String>,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// CP → node: cancel requested for an attempt (`cancel_requested` is
    /// already set in the store; the push only speeds up delivery).
    Cancel { attempt_id: String },
    /// Node → CP: cancel seen and acted upon.
    CancelAck { attempt_id: String },
    /// Node → CP: free slots changed; the CP may push more work.
    Heartbeat { free_slots: u32 },
    /// CP → node: an opencode profile relevant to this node changed (or was
    /// assigned). The node pulls `/v1/opencode-config/active` when its
    /// current profile+hash differ (feature "opencode profiles"); the node
    /// never trusts the push blindly — the hash round-trips from the pull.
    ConfigUpdate {
        profile_id: Option<String>,
        hash: Option<String>,
    },
    /// CP → node: the node's CP-managed adapter env, sealed to its key.
    ///
    /// Sent right after `hello_ok` and again whenever an entry changes.
    /// Without it the feature is dead on the default transport: `adapter_env`
    /// only ever travelled in a poll response, and a node on `ws`/`auto` never
    /// polls. Only protocol-2 connections receive it — a protocol-1 node would
    /// fail to deserialize `sealed` and drop the whole session.
    AdapterEnvUpdate {
        adapter_env: Vec<SealedAdapterEnvEntry>,
        /// True: this list is the node's whole set, so empty means "none"
        /// (revocation) rather than "nothing to say".
        adapter_env_complete: bool,
    },
    /// CP → node: the node's effective egress proxy pool (ADR 0012).
    ///
    /// Sent right after `hello_ok` and again whenever `/v1/proxies` changes.
    /// Without it the pool only ever travelled in a poll response, and a node
    /// on `ws`/`auto` never polls — so the CP-managed pool did nothing on the
    /// default transport and the node egressed **direct**, past the operator's
    /// proxy, for both agent traffic and its own WS upgrade.
    ProxyUpdate {
        proxy_urls: Vec<String>,
        /// True: this list is the node's whole set, so empty means "the pool
        /// is now empty" (the last proxy was removed) rather than "nothing to
        /// say". `ProxyPool::update_from_cp` cannot tell those apart without
        /// it, and a removed proxy stayed in rotation forever.
        proxy_urls_complete: bool,
    },
    /// Install/configure agent CLIs on the node from the operator's catalog.
    /// `env` contains only provider keys/base URLs/model ids derived from
    /// probe-verified catalog entries; no admin JWT or bot token is sent.
    AdapterSetup {
        job_id: String,
        adapters: Vec<String>,
        env: BTreeMap<String, String>,
        install: bool,
    },
    /// Install a local STT model on the node.
    SttSetup {
        job_id: String,
        model: SttModelSpec,
    },
    /// Transcribe one voice message; the node answers with `stt_result`.
    SttTranscribe {
        job_id: String,
        model: SttModelSpec,
        audio_b64: String,
        filename: String,
    },
    /// Node → CP answer for a transcription job.
    SttResult {
        job_id: String,
        text: String,
        error: Option<String>,
    },
    /// A message this build does not know: a newer control plane, or a variant
    /// added after this node was released.
    ///
    /// Ignored instead of being a parse error, because an unknown *control*
    /// message must not cost the node its session — and, on the CP side, a
    /// typo'd tag is now visible as `unknown` in the log rather than as a
    /// generic parse failure.
    #[serde(other)]
    Unknown,
}

/// WS close codes for the node channel (docs/node-ws-protocol.md).
pub const WS_CLOSE_UNAUTHORIZED: u16 = 4001;
pub const WS_CLOSE_BAD_PROTOCOL: u16 = 4002;
pub const WS_CLOSE_SUPERSEDED: u16 = 4003;
/// Control plane lost the leader lease / was demoted: reconnect promptly to
/// the new leader hinted by `X-AgentGrid-Leader`.
pub const WS_CLOSE_DEMOTED: u16 = 4004;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_tag_names() {
        let m = NodeWsMsg::Ack {
            attempt_ids: vec!["a1".into()],
            fencing_tokens: vec!["t1".into()],
            ok: true,
            error: None,
        };
        let j = serde_json::to_string(&m).unwrap();
        assert!(j.starts_with("{\"type\":\"ack\""), "got: {j}");
        let back: NodeWsMsg = serde_json::from_str(&j).unwrap();
        assert_eq!(back, m);

        let a = NodeWsMsg::Assignment {
            assignments: vec![Assignment::default()],
        };
        let j = serde_json::to_string(&a).unwrap();
        assert!(j.contains("\"type\":\"assignment\""));
        let back: NodeWsMsg = serde_json::from_str(&j).unwrap();
        assert_eq!(back, a);
    }

    #[test]
    fn legacy_hello_without_optional_fields_parses() {
        let j = r#"{"type":"hello","node_id":"n","name":"n","adapters":[],"repositories":[],"max_concurrency":1}"#;
        let m: NodeWsMsg = serde_json::from_str(j).unwrap();
        match m {
            NodeWsMsg::Hello {
                protocol_version,
                agent_version,
                ..
            } => {
                assert_eq!(protocol_version, None);
                assert_eq!(agent_version, "");
            }
            _ => panic!("expected hello"),
        }
    }

    #[test]
    fn proxy_update_round_trips_with_its_complete_flag() {
        let m = NodeWsMsg::ProxyUpdate {
            proxy_urls: vec!["http://p:3128".into()],
            proxy_urls_complete: true,
        };
        let j = serde_json::to_string(&m).unwrap();
        assert!(j.contains("\"type\":\"proxy_update\""), "got: {j}");
        assert_eq!(serde_json::from_str::<NodeWsMsg>(&j).unwrap(), m);

        // Empty + complete is the "the pool is now empty" delivery — it must
        // survive the round trip, or removing the last proxy is unrepresentable.
        let empty = NodeWsMsg::ProxyUpdate {
            proxy_urls: vec![],
            proxy_urls_complete: true,
        };
        let j = serde_json::to_string(&empty).unwrap();
        assert_eq!(serde_json::from_str::<NodeWsMsg>(&j).unwrap(), empty);
    }

    /// A control message from a newer CP must not fail the parse: the node
    /// would log a warning per frame, and the CP side would report a generic
    /// "bad ws message" instead of naming what it did not understand.
    #[test]
    fn unknown_tag_parses_as_unknown() {
        let j = r#"{"type":"proxy_update_v9","payload":{"anything":1}}"#;
        assert_eq!(
            serde_json::from_str::<NodeWsMsg>(j).unwrap(),
            NodeWsMsg::Unknown
        );
    }
}
