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

#[cfg(test)]
mod phase_tests {
    use super::super::phase::PhaseClock;

    /// ADR 0025: a phase is buffered with a duration and the clock resets, so
    /// consecutive phases never overlap or double-count.
    #[test]
    fn phase_clock_buffers_one_entry_per_phase() {
        let mut c = PhaseClock::new();
        std::thread::sleep(std::time::Duration::from_millis(2));
        c.close("workspace");
        c.close("agent");
        let names: Vec<&str> = c.pending.iter().map(|(p, _)| *p).collect();
        assert_eq!(names, vec!["workspace", "agent"]);
        assert!(
            c.pending[0].1 >= 2,
            "elapsed must be measured: {:?}",
            c.pending
        );
    }
}

#[cfg(test)]
mod digest_tests {
    use super::super::maybe_with_repo_digest;
    use super::super::render_digest;

    /// A packet with `files` files, each carrying `per_file` symbols.
    fn packet(files: usize, per_file: usize) -> serde_json::Value {
        let files: Vec<serde_json::Value> = (0..files)
            .map(|f| {
                let symbols: Vec<serde_json::Value> = (0..per_file)
                    .map(|s| serde_json::json!({ "kind": "function", "name": format!("s{s}"), "line": s + 1 }))
                    .collect();
                serde_json::json!({ "path": format!("src/f{f}.rs"), "symbols": symbols })
            })
            .collect();
        serde_json::json!({
            "commit": "abc123",
            "summary": { "total_files": files.len(), "total_symbols": files.len() * per_file },
            "files": files,
        })
    }

    #[test]
    fn digest_caps_files_and_names_per_file() {
        // Both caps exist for token cost: 30 files × 40 names would be a wall
        // of text in every system prompt.
        let d = render_digest(&packet(30, 40));
        assert_eq!(d.lines().filter(|l| l.starts_with("- `")).count(), 20);
        assert!(d.contains("src/f0.rs"), "{d}");
        assert!(!d.contains("src/f25.rs"), "file cap not applied: {d}");
        // 12 names listed, the other 28 counted.
        assert!(d.contains("s11"), "{d}");
        assert!(!d.contains("s12 "), "name cap not applied: {d}");
        assert!(d.contains("(+28 more)"), "{d}");
    }

    #[test]
    fn digest_does_not_claim_more_when_nothing_was_elided() {
        let d = render_digest(&packet(1, 3));
        assert!(d.contains("- `src/f0.rs`: s0 · s1 · s2"), "{d}");
        assert!(!d.contains("more)"), "{d}");
    }

    #[test]
    fn digest_survives_a_packet_missing_every_optional_field() {
        // The packet shape is written by another binary; a version skew must
        // degrade the digest, not panic the attempt.
        let d = render_digest(&serde_json::json!({}));
        assert!(d.starts_with("## Repo index"), "{d}");
        assert!(!d.contains("- `"), "{d}");
    }
    use std::sync::Mutex;

    // Both tests mutate `AGENTGRID_REPO_INDEX`, which is a process-global env
    // var. Serialize them so they don't race on the gate.
    static ENV_GUARD: Mutex<()> = Mutex::new(());

    #[test]
    fn digest_idempotent_when_env_off_by_default() {
        let _g = ENV_GUARD.lock().unwrap();
        // AGENTGRID_REPO_INDEX unset (or any value != "1") → text intact, no
        // spawn attempt, no `.idx.json` written.
        std::env::remove_var("AGENTGRID_REPO_INDEX");
        let dir = std::env::temp_dir().join(format!("digest-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = maybe_with_repo_digest("hello", &dir);
        assert_eq!(out, "hello");
        // `.idx.json` never created because the gate closed before spawn.
        assert!(!dir.join(".idx.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn digest_inlines_symbols_when_ag_present() {
        let _g = ENV_GUARD.lock().unwrap();
        // The harness runs the live debug `ag` binary from this workspace's
        // `target/debug/ag`; gating via `AGENTGRID_INDEX_BIN` lets the test
        // point to it without relying on PATH order.  Skipped no-op when the
        // binary is absent (CI runners without a freshly built `ag`).
        let ag = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target/debug/ag");
        if !ag.exists() {
            eprintln!(
                "skip digest inline test: {} missing (build `ag` first)",
                ag.display()
            );
            return;
        }
        // Build a tiny rust repo to index.
        let dir = std::env::temp_dir().join(format!("digest-repo-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("lib.rs"),
            "pub fn alpha() -> u32 { 1 }\nstruct Foo;\n",
        )
        .unwrap();

        // Gate on.
        std::env::set_var("AGENTGRID_REPO_INDEX", "1");
        std::env::set_var("AGENTGRID_INDEX_BIN", ag.to_str().unwrap());
        let out = maybe_with_repo_digest("PROMPT_BODY", &dir);
        std::env::remove_var("AGENTGRID_REPO_INDEX");
        std::env::remove_var("AGENTGRID_INDEX_BIN");

        // The original prompt stays (after the splice), the index header
        // came first, and the symbol `alpha` appeared in the digest.
        assert!(
            out.starts_with("## Repo index"),
            "header missing; got: {}",
            &out[..out.len().min(80)]
        );
        assert!(out.contains("PROMPT_BODY"), "original prompt dropped");
        assert!(out.contains("alpha"), "symbol `alpha` missing in digest");
        assert!(
            out.contains("---\n\nPROMPT_BODY"),
            "splice separator missing"
        );

        // `.idx.json` written (cache layer).
        let p = dir.join(".idx.json");
        assert!(p.exists(), "index packet .idx.json missing");
        let s = std::fs::read_to_string(&p).unwrap();
        assert!(
            s.contains("\"name\": \"alpha\""),
            "json packet missing symbol"
        );

        // Cleanup.
        let _ = std::fs::remove_dir_all(&dir);
    }
}
