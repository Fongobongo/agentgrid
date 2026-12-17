//! Real adapter wrapper for Claude Code (Stage 3.2, ADR #12).
//!
//! Launches the `claude` CLI headless in `stream-json` mode and translates its
//! output into the agentgrid event contract (NDJSON on stdout). Unknown lines
//! fall back to a raw `log` event, so a future `claude` output-format change
//! cannot break the pipeline — the daemon also preserves the raw stdout as the
//! `agent-raw-output.log` artifact.
//!
//! Invocation contract (matches the daemon): `--prompt "<text>"`, run with cwd
//! = attempt worktree. API key is supplied via env (e.g. `ANTHROPIC_API_KEY`)
//! forwarded by the daemon through `AGENTGRID_ADAPTER_ENV`.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use serde_json::json;

/// Plan 3.5 (#13): classify a failed `result` line / observed stderr text
/// into a distinct failure subtype so `agent_failed` stops collapsing
/// rate-limit / auth / network / credit errors into one bucket. Pure and
/// unit-tested; unknown text → None (plain agent_failed, unchanged).
pub fn classify_error(text: &str) -> Option<&'static str> {
    let t = text.to_ascii_lowercase();
    // Rate limits: provider 429s / usage caps. Retryable upstream.
    if t.contains("rate limit")
        || t.contains("rate_limit")
        || t.contains("429")
        || t.contains("too many requests")
        || t.contains("usage limit reached")
        || t.contains("overloaded")
    {
        return Some("rate_limited");
    }
    // Auth: invalid/expired key or forbidden. Operator action needed.
    if t.contains("invalid api key")
        || t.contains("invalid x-api-key")
        || t.contains("authentication")
        || t.contains("unauthorized")
        || t.contains("401")
        || t.contains("403")
        || t.contains("permission denied")
    {
        return Some("auth_failed");
    }
    // Credit / billing: operator action needed, never auto-retry.
    if t.contains("credit") && (t.contains("balance") || t.contains("exhaust"))
        || t.contains("billing")
        || t.contains("payment")
        || t.contains("quota exceeded")
    {
        return Some("billing_exhausted");
    }
    // Network: DNS/proxy/gateway blips. Retryable upstream.
    if t.contains("connection reset")
        || t.contains("connection refused")
        || t.contains("timed out")
        || t.contains("timeout")
        || t.contains("network")
        || t.contains("dns")
        || t.contains("proxy")
        || t.contains("502")
        || t.contains("503")
        || t.contains("504")
    {
        return Some("network_error");
    }
    None
}

fn emit_event(ev: serde_json::Value) {
    let line = serde_json::to_string(&ev).unwrap();
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// When the node selected a catalog OpenRouter model for Claude Code, route
/// the Anthropic-compatible CLI through OpenRouter and pin all model slots to
/// the selected model. The OpenRouter key and endpoint arrive on Claude's
/// adapter-scoped env; no Anthropic login is involved.
fn configure_openrouter_model() {
    let base_url = std::env::var("ANTHROPIC_BASE_URL").unwrap_or_default();
    if !base_url.to_ascii_lowercase().contains("openrouter.ai") {
        return;
    }
    let Some(model) = std::env::var("ANTHROPIC_MODEL")
        .ok()
        .filter(|model| !model.trim().is_empty())
    else {
        return;
    };
    for key in [
        "ANTHROPIC_DEFAULT_OPUS_MODEL",
        "ANTHROPIC_DEFAULT_SONNET_MODEL",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
        "CLAUDE_CODE_SUBAGENT_MODEL",
    ] {
        std::env::set_var(key, &model);
    }
}

/// Translate one `claude` `stream-json` line into agentgrid events.
fn translate(line: &str, saw_error: &mut bool) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    let v: serde_json::Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(_) => {
            out.push(json!({ "type": "log", "payload": { "text": line } }));
            return out;
        }
    };
    let t = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
    match t {
        "assistant" => {
            if let Some(arr) = v
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(|c| c.as_array())
            {
                for block in arr {
                    match block.get("type").and_then(|x| x.as_str()) {
                        Some("text") => {
                            if let Some(text) = block.get("text").and_then(|x| x.as_str()) {
                                out.push(json!({ "type": "log", "payload": { "text": text } }));
                            }
                        }
                        Some("tool_use") => {
                            let name = block.get("name").and_then(|x| x.as_str()).unwrap_or("");
                            let input = block
                                .get("input")
                                .cloned()
                                .unwrap_or(serde_json::Value::Null);
                            out.push(json!({ "type": "tool_call", "payload": { "name": name, "input": input } }));
                        }
                        _ => {}
                    }
                }
            }
        }
        "user" => {
            if let Some(content) = v.get("content") {
                if let Some(arr) = content.as_array() {
                    for block in arr {
                        if block.get("type").and_then(|x| x.as_str()) == Some("tool_result") {
                            let res = block
                                .get("content")
                                .cloned()
                                .unwrap_or(serde_json::Value::Null);
                            out.push(json!({ "type": "tool_call", "payload": { "result": res } }));
                        }
                    }
                } else if let Some(s) = content.as_str() {
                    if !s.is_empty() {
                        out.push(json!({ "type": "log", "payload": { "text": s } }));
                    }
                }
            }
        }
        "result" => {
            if v.get("is_error").and_then(|x| x.as_bool()) == Some(true) {
                *saw_error = true;
            }
            let text = v.get("result").and_then(|x| x.as_str()).unwrap_or("");
            out.push(json!({ "type": "result", "payload": { "text": text } }));
            // Plan 3.5 (#13): a failed result carries a classified subtype
            // (`rate_limited` / `auth_failed` / …) so the CP-side error trail
            // and metrics can split failure causes without parsing prose.
            if v.get("is_error").and_then(|x| x.as_bool()) == Some(true) {
                if let Some(subtype) = classify_error(text) {
                    out.push(json!({
                        "type": "error",
                        "payload": { "subtype": subtype, "text": text }
                    }));
                }
            }
            // Stage 13 plan approval: surface fenced ```plan blocks from the
            // final answer as `plan` events.
            for plan in agentgrid_adapters::plan_blocks(text) {
                out.push(json!({ "type": "plan", "payload": { "text": plan } }));
            }
            // `claude -p` result lines carry usage + cost; surface them as
            // `progress` (stored as `metric`) so workflow token budgets fire.
            let mut tokens = 0u64;
            if let Some(usage) = v.get("usage") {
                for k in [
                    "input_tokens",
                    "output_tokens",
                    "cache_creation_input_tokens",
                    "cache_read_input_tokens",
                ] {
                    tokens += usage.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
                }
            }
            let cost_cents = v
                .get("total_cost_usd")
                .and_then(|x| x.as_f64())
                .map(|c| (c * 100.0).round() as u64)
                .unwrap_or(0);
            if tokens > 0 || cost_cents > 0 {
                out.push(json!({
                    "type": "progress",
                    "payload": { "tokens": tokens, "cost_cents": cost_cents }
                }));
            }
        }
        // `system` and anything else: keep as a raw log line.
        _ => out.push(json!({ "type": "log", "payload": { "text": line } })),
    }
    out
}

fn main() {
    let mut prompt = String::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            // Release smoke test invokes --version; without this branch the
            // adapter started as an agent and exited non-zero trying to
            // spawn `claude` on a machine that doesn't have it.
            "--version" | "-v" => {
                println!("adapter-claude {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "--prompt" => prompt = args.next().unwrap_or_default(),
            _ => {}
        }
    }

    let bin = std::env::var("AGENTGRID_CLAUDE_BIN").unwrap_or_else(|_| "claude".into());
    configure_openrouter_model();
    // Hardening P0 (unsafe adapter defaults): `--dangerously-skip-permissions`
    // is gated on `AGENTGRID_UNSAFE_UNATTENDED=1`; default off = safe.
    let unsafe_unattended = agentgrid_adapters::unsafe_unattended_from_env();
    agentgrid_adapters::warn_unsafe("adapter-claude", unsafe_unattended, false);
    let args = agentgrid_adapters::claude_args(&prompt, unsafe_unattended);
    let mut cmd = Command::new(&bin);
    cmd.args(&args);
    let mut child = match cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("adapter-claude: failed to spawn {bin}: {e}");
            std::process::exit(127);
        }
    };

    // Drain stderr in a thread so it cannot block the child on a full pipe.
    let stderr = child.stderr.take().unwrap();
    let err_thread = std::thread::spawn(move || {
        let reader = BufReader::new(stderr);
        for line in reader.lines().map_while(Result::ok) {
            eprintln!("{line}");
        }
    });

    let stdout = child.stdout.take().unwrap();
    let reader = BufReader::new(stdout);
    let mut saw_error = false;
    for line in reader.lines().map_while(Result::ok) {
        for ev in translate(&line, &mut saw_error) {
            emit_event(ev);
        }
    }

    let status = match child.wait() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("adapter-claude: wait for {bin} failed: {e}");
            std::process::exit(1);
        }
    };
    let _ = err_thread.join();
    let code = status.code().unwrap_or(1);
    std::process::exit(if saw_error && code == 0 { 1 } else { code });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn types(events: &[serde_json::Value]) -> Vec<&str> {
        events
            .iter()
            .map(|e| e.get("type").and_then(|t| t.as_str()).unwrap_or(""))
            .collect()
    }

    #[test]
    fn translate_unparseable_line_becomes_log() {
        let mut err = false;
        let evs = translate("not json at all", &mut err);
        assert_eq!(types(&evs), vec!["log"]);
        assert!(!err);
    }

    #[test]
    fn translate_assistant_text_and_tool_use() {
        let mut err = false;
        let line = json!({
            "type": "assistant",
            "message": {
                "content": [
                    { "type": "text", "text": "editing file" },
                    { "type": "tool_use", "name": "Edit", "input": { "file": "a.rs" } }
                ]
            }
        })
        .to_string();
        let evs = translate(&line, &mut err);
        assert_eq!(types(&evs), vec!["log", "tool_call"]);
        assert_eq!(evs[1]["payload"]["name"], "Edit");
        assert!(!err);
    }

    #[test]
    fn translate_result_marks_error() {
        let mut err = false;
        let line = json!({ "type": "result", "result": "done", "is_error": true }).to_string();
        let evs = translate(&line, &mut err);
        assert_eq!(types(&evs), vec!["result"]);
        assert!(err);
    }

    #[test]
    fn classify_error_splits_failure_causes() {
        assert_eq!(
            classify_error("API Error: 429 rate limit exceeded"),
            Some("rate_limited")
        );
        assert_eq!(
            classify_error("usage limit reached for this org"),
            Some("rate_limited")
        );
        assert_eq!(
            classify_error("invalid x-api-key provided"),
            Some("auth_failed")
        );
        assert_eq!(
            classify_error("401 unauthorized: bad token"),
            Some("auth_failed")
        );
        assert_eq!(
            classify_error("your credit balance is too low"),
            Some("billing_exhausted")
        );
        assert_eq!(
            classify_error("billing hard limit reached"),
            Some("billing_exhausted")
        );
        assert_eq!(
            classify_error("Connection reset by peer"),
            Some("network_error")
        );
        assert_eq!(
            classify_error("503 service unavailable upstream"),
            Some("network_error")
        );
        assert_eq!(
            classify_error("dns resolution failed"),
            Some("network_error")
        );
        assert_eq!(classify_error("the model produced a bad edit"), None);
        assert_eq!(classify_error(""), None);
    }

    #[test]
    fn translate_failed_result_emits_classified_error_event() {
        let mut err = false;
        let line = json!({
            "type": "result",
            "result": "API Error: 429 {\"type\":\"rate_limit_error\"}",
            "is_error": true
        })
        .to_string();
        let evs = translate(&line, &mut err);
        assert_eq!(types(&evs), vec!["result", "error"]);
        assert_eq!(evs[1]["payload"]["subtype"], "rate_limited");
        assert!(err);
    }

    #[test]
    fn translate_ok_result_emits_no_error_event() {
        let mut err = false;
        let line = json!({ "type": "result", "result": "all good", "is_error": false }).to_string();
        let evs = translate(&line, &mut err);
        assert_eq!(types(&evs), vec!["result"]);
        assert!(!err);
    }

    #[test]
    fn translate_result_emits_token_metric() {
        let mut err = false;
        let line = json!({
            "type": "result",
            "result": "done",
            "usage": { "input_tokens": 100, "output_tokens": 20, "cache_read_input_tokens": 5 },
            "total_cost_usd": 0.0123
        })
        .to_string();
        let evs = translate(&line, &mut err);
        assert_eq!(types(&evs), vec!["result", "progress"]);
        assert_eq!(evs[1]["payload"]["tokens"], 125);
        assert_eq!(evs[1]["payload"]["cost_cents"], 1);
        assert!(!err);
    }

    #[test]
    fn translate_result_with_plan_fence_emits_plan_event() {
        let mut err = false;
        let line = json!({
            "type": "result",
            "result": "ok\n```plan\n- id: w\n  prompt: work\n  role: worker\n```"
        })
        .to_string();
        let evs = translate(&line, &mut err);
        assert_eq!(types(&evs), vec!["result", "plan"]);
        assert_eq!(
            evs[1]["payload"]["text"],
            "- id: w\n  prompt: work\n  role: worker"
        );
        assert!(!err);
    }

    // Real-adapter smoke test: requires the `claude` CLI and ANTHROPIC_API_KEY.
    // Ignored by default; run manually or in nightly CI (spec: real-agent tests
    // need keys, so they are `#[ignore]`).
    #[test]
    #[ignore = "needs claude CLI + ANTHROPIC_API_KEY"]
    fn real_claude_emits_events() {
        let bin = std::env::var("AGENTGRID_CLAUDE_BIN").unwrap_or_else(|_| "claude".into());
        if std::env::var("ANTHROPIC_API_KEY").is_err() {
            eprintln!("ANTHROPIC_API_KEY unset; skipping");
            return;
        }
        let child = match Command::new(&bin)
            .arg("-p")
            .arg("reply with exactly the word: ok")
            .arg("--output-format")
            .arg("stream-json")
            .arg("--verbose")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                eprintln!("cannot spawn {bin}: {e}; skipping");
                return;
            }
        };
        let mut saw_error = false;
        let mut all = Vec::new();
        let reader = BufReader::new(child.stdout.unwrap());
        for line in reader.lines().map_while(Result::ok) {
            all.extend(translate(&line, &mut saw_error));
        }
        assert!(!all.is_empty(), "claude produced no translatable events");
        assert!(
            all.iter()
                .any(|e| e.get("type").and_then(|t| t.as_str()) == Some("result")),
            "claude stream should end with a result event"
        );
    }
}
