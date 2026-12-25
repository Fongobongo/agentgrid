//! Real adapter wrapper for the Pi coding agent (`pi`).
//!
//! Launches `pi --mode json -p "<prompt>"` and translates Pi's documented
//! `JsonAgentSessionEvent` stream (see `docs/json.md` in the Pi package)
//! into the agentgrid event contract (NDJSON on stdout). Unknown lines fall
//! back to raw `log` events, so Pi CLI format drift cannot break the
//! pipeline — the daemon also keeps the raw stdout as
//! `agent-raw-output.log`.
//!
//! Invocation contract (matches the daemon): `--prompt "<text>"`, cwd =
//! attempt worktree. Model/provider/api key come from Pi's own env /
//! config (`PI_...`, provider env vars); optionally `AGENTGRID_ADAPTER_ENV`
//! sets `PI_MODEL=<provider/model>` map — here surfaced as a plain
//! `--model` flag via `AGENTGRID_PI_MODEL`.
//!
//! Configuration:
//!   AGENTGRID_PI_BIN     binary (default `pi`)
//!   AGENTGRID_PI_MODEL   `--model` selector (e.g. "github-copilot/gpt-5.1")
//!   AGENTGRID_PI_THINK   `--thinking <level>` (optional)
//!
//! Note: Pi has no "dangerously bypass" switch in `--print` mode — it is a
//! coding agent with tools enabled; run it on sandboxed nodes with network
//! policy like any other real adapter. The unsafe/unattended banner is
//! still emitted for parity with the other adapters.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::json;

fn emit_event(ev: serde_json::Value) {
    let line = serde_json::to_string(&ev).unwrap();
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn pi_args(prompt: &str) -> Vec<String> {
    let mut args = vec!["--mode".into(), "json".into(), "-p".into()];
    let model = std::env::var("AGENTGRID_PI_MODEL").or_else(|_| std::env::var("MODEL"));
    if let Ok(m) = model {
        let m = m.trim().to_string();
        if !m.is_empty() {
            args.push("--model".into());
            args.push(m);
        }
    }
    if let Ok(t) = std::env::var("AGENTGRID_PI_THINK") {
        let t = t.trim().to_string();
        if !t.is_empty() {
            args.push("--thinking".into());
            args.push(t);
        }
    }
    args.push(prompt.to_string());
    args
}

// OMP otherwise defaults this custom route to 8192 tokens and high
// reasoning effort, which can exhaust several turns before a tool call.
const NEMOTRON_WORKER: &str = "nvidia/nvidia/nemotron-3.5-super-vl-120b-a12b";

fn yaml_string(value: &str) -> String {
    // JSON double-quoted scalars are valid YAML and avoid provider/model values
    // being interpreted as YAML syntax.
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into())
}

/// Build OMP's model registry from the selected CP task values. Keep a
/// separate registry per route so sessions and model metadata persist within
/// the project container without overwriting another provider's settings.
/// Only the environment variable name is written, never the API token.
fn omp_provider_config(route: &str) -> std::io::Result<Option<PathBuf>> {
    let Some((provider, model)) = route.split_once('/') else {
        return Ok(None);
    };
    if provider.is_empty() || model.is_empty() {
        return Ok(None);
    }
    let stem: String = provider
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    let (api_key, base_key) = match provider.to_ascii_lowercase().as_str() {
        "anthropic" => (
            "ANTHROPIC_API_KEY".to_string(),
            "ANTHROPIC_BASE_URL".to_string(),
        ),
        "openai" | "openrouter" | "azure" => {
            ("OPENAI_API_KEY".to_string(), "OPENAI_BASE_URL".to_string())
        }
        "google" | "gemini" => ("GEMINI_API_KEY".to_string(), "GEMINI_BASE_URL".to_string()),
        "deepseek" => (
            "DEEPSEEK_API_KEY".to_string(),
            "DEEPSEEK_BASE_URL".to_string(),
        ),
        "nvidia" => ("NVIDIA_API_KEY".to_string(), "NVIDIA_BASE_URL".to_string()),
        _ => (format!("{stem}_API_KEY"), format!("{stem}_BASE_URL")),
    };
    let base_url = std::env::var("AGENTGRID_PROVIDER_BASE_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| std::env::var(&base_key).ok().filter(|v| !v.trim().is_empty()));
    let Some(base_url) = base_url else {
        return Ok(None);
    };
    let api_key = if std::env::var("AGENTGRID_PROVIDER_API_KEY")
        .is_ok_and(|v| !v.trim().is_empty())
    {
        "AGENTGRID_PROVIDER_API_KEY".to_string()
    } else {
        api_key
    };
    if !std::env::var(&api_key).is_ok_and(|v| !v.trim().is_empty()) {
        return Err(std::io::Error::other(format!("missing API key environment variable {api_key} for {provider}")));
    }
    let api = match provider.to_ascii_lowercase().as_str() {
        "anthropic" => "anthropic-messages",
        "google" | "gemini" => "google-generative-ai",
        _ => "openai-completions",
    };
    let extra_type = if provider.eq_ignore_ascii_case("openrouter") {
        "    type: openrouter\n"
    } else {
        ""
    };
    let extra_headers = if provider.eq_ignore_ascii_case("nvidia") {
        "    headers:\n      NVCF-POLL-SECONDS: \"3600\"\n"
    } else {
        ""
    };
    let output_limit = if route == NEMOTRON_WORKER {
        "        maxTokens: 16384\n"
    } else {
        ""
    };
    let config = format!(
        "providers:\n  {}:\n    baseUrl: {}\n    apiKey: {}\n    api: {}\n{}{}    models:\n      - id: {}\n        name: {}\n{output_limit}",
        yaml_string(provider),
        yaml_string(base_url.trim_end_matches('/')),
        yaml_string(&api_key),
        api,
        extra_type,
        extra_headers,
        yaml_string(model),
        yaml_string(&format!("{provider}/{model}")),
    );
    let fingerprint = agentgrid_common::sha256_hex(config.as_bytes());
    let root = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(".omp")
        .join("agentgrid-models")
        .join(fingerprint);
    std::fs::create_dir_all(&root)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))?;
    }
    // models.yml is loaded by the active agent directory. --config only
    // loads general config.yml settings and cannot register a model.
    let path = root.join("models.yml");
    let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default().as_nanos();
    let temporary = root.join(format!(".models-{}-{nonce}.tmp", std::process::id()));
    std::fs::write(&temporary, config)?;
    if let Err(error) = std::fs::rename(&temporary, &path) {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(Some(root))
}

fn omp_args(prompt: &str, unsafe_unattended: bool) -> std::io::Result<(Vec<String>, Option<PathBuf>)> {
    let mut args = vec!["--mode".into(), "json".into(), "-p".into()];
    // OMP's approval prompt cannot be answered by AgentGrid's wrapper stream.
    // Permit it to run tools only when the node operator explicitly enables
    // unsafe unattended execution; the node's Docker sandbox confines that
    // execution to the mounted worktree.
    if unsafe_unattended {
        args.push("--approval-mode=yolo".into());
    }
    let mut config = None;
    if let Ok(model) = std::env::var("MODEL") {
        let model = model.trim();
        if !model.is_empty() {
            let model = model.strip_prefix("ag-").unwrap_or(model);
            config = omp_provider_config(model)?;
            if model == NEMOTRON_WORKER {
                args.extend(["--thinking".to_owned(), "medium".to_owned()]);
            }
            args.push("--model".into());
            args.push(model.to_string());
        }
    }
    args.push(prompt.to_string());
    Ok((args, config))
}

/// Text content of an assistant message (concatenate content blocks of the
/// form {type:"text", text:"..."}).
fn assistant_text(msg: &serde_json::Value) -> String {
    msg.get("content")
        .and_then(|c| c.as_array())
        .map(|arr| {
            arr.iter()
                .filter(|b| b.get("type").and_then(|x| x.as_str()) == Some("text"))
                .filter_map(|b| b.get("text").and_then(|x| x.as_str()))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}

fn assistant_error(message: &serde_json::Value) -> Option<&str> {
    message.get("errorMessage").and_then(|v| v.as_str()).filter(|v| !v.is_empty())
        .or_else(|| match message.get("stopReason").and_then(|v| v.as_str()) {
            Some("error") => Some("assistant stopped with an error"),
            Some("aborted") => Some("assistant aborted"),
            _ => None,
        })
}

/// Running aggregate over agent_end usage (when present).
#[derive(Default)]
struct Usage {
    total: u64,
}

fn add_usage(u: &mut Usage, message: &serde_json::Value) {
    if let Some(usage) = message.get("usage") {
        u.total += usage
            .get("totalTokens")
            .and_then(|x| x.as_u64())
            .unwrap_or(0);
    }
}

/// Translate one Pi `--mode json` event line into agentgrid events.
fn translate(line: &str, terminal_error: &mut bool, usage: &mut Usage) -> Vec<serde_json::Value> {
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
        "tool_execution_start" => {
            let name = v.get("toolName").and_then(|x| x.as_str()).unwrap_or("");
            let input = v.get("args").cloned().unwrap_or(serde_json::Value::Null);
            out.push(json!({ "type": "tool_call", "payload": { "name": name, "input": input } }));
        }
        "tool_execution_end" => {
            let name = v.get("toolName").and_then(|x| x.as_str()).unwrap_or("");
            let is_err = v.get("isError").and_then(|x| x.as_bool()).unwrap_or(false);
            // Tool errors are part of the agent's feedback loop. The
            // model may correct the call and finish successfully.
            out.push(json!({ "type": "tool_call", "payload": {
                "name": name, "result": v.get("result").cloned().unwrap_or(serde_json::Value::Null),
                "error": is_err } }));
        }
        "message_end" | "message_update" => {
            if let Some(m) = v.get("message") {
                if m.get("role").and_then(|x| x.as_str()) == Some("assistant") {
                    if t == "message_end" {
                        let error = assistant_error(m);
                        *terminal_error = error.is_some();
                        if let Some(error) = error {
                            out.push(json!({ "type": "error", "payload": { "text": error } }));
                        }
                    }
                    let text = assistant_text(m);
                    if !text.is_empty() {
                        for plan in agentgrid_adapters::plan_blocks(&text) {
                            out.push(json!({ "type": "plan", "payload": { "text": plan } }));
                        }
                        out.push(json!({ "type": "log", "payload": { "text": text } }));
                    }
                }
            }
        }
        "notice" if v["level"] == "error" && v["source"] == "compaction"
            && v["message"].as_str().is_some_and(|s| s.starts_with("Length-stop recovery gave up")) =>
        {
            *terminal_error = true;
            out.push(json!({"type":"error","payload":{
                "kind":"omp_output_limit", "text":"OMP exhausted the model output limit repeatedly"
            }}));
        }
        "agent_end" => {
            // Emit a result event with the last assistant text + aggregate
            // usage into a single progress event.
            if let Some(msgs) = v.get("messages").and_then(|x| x.as_array()) {
                // Only the final assistant message determines whether the
                // run recovered from earlier provider or tool failures.
                if let Some(last) = msgs.iter().rev().find(|m| m.get("role").and_then(|x| x.as_str()) == Some("assistant")) {
                    let error = assistant_error(last);
                    if let Some(error) = error {
                        if !*terminal_error {
                            out.push(json!({ "type": "error", "payload": { "text": error } }));
                        }
                    }
                    *terminal_error = error.is_some();
                }
                let mut answer = String::new();
                for m in msgs.iter().rev() {
                    if m.get("role").and_then(|x| x.as_str()) == Some("assistant") {
                        add_usage(usage, m);
                        if answer.is_empty() {
                            let t = assistant_text(m);
                            if !t.is_empty() {
                                answer = t;
                            }
                        }
                    }
                }
                if usage.total > 0 {
                    out.push(json!({ "type": "progress", "payload": { "tokens": usage.total } }));
                }
                out.push(json!({ "type": "result", "payload": { "text": answer } }));
            }
        }
        "compaction_start" | "compaction_end" | "teleport" | "turn_start" | "turn_end"
        | "agent_start" | "queue_update" | "message_start" | "auto_retry_start"
        | "auto_retry_end" => {}
        _ => out.push(json!({ "type": "log", "payload": { "text": line } })),
    }
    out
}

pub fn main() {
    let default_bin = if std::env::args()
        .next()
        .unwrap_or_default()
        .ends_with("adapter-omp")
    {
        "omp"
    } else {
        "pi"
    };
    let mut prompt = String::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--version" | "-v" => {
                println!("adapter-{default_bin} {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "--prompt" => prompt = args.next().unwrap_or_default(),
            _ => {}
        }
    }

    let is_omp = default_bin == "omp";
    let bin = std::env::var("AGENTGRID_PI_BIN").unwrap_or_else(|_| default_bin.into());
    let unsafe_unattended = agentgrid_adapters::unsafe_unattended_from_env();
    agentgrid_adapters::warn_unsafe("adapter-pi", unsafe_unattended, false);
    let (args, omp_config) = if is_omp {
        match omp_args(&prompt, unsafe_unattended) {
            Ok(value) => value,
            Err(error) => {
                emit_event(json!({ "type": "error", "payload": { "text": format!("OMP model registration failed: {error}") } }));
                std::process::exit(1);
            }
        }
    } else {
        (pi_args(&prompt), None)
    };
    let mut cmd = Command::new(&bin);
    cmd.args(&args);
    if let Some(directory) = omp_config.as_ref() {
        cmd.env("PI_CODING_AGENT_DIR", directory);
    }
    let mut child = match cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("adapter-pi: failed to spawn {bin}: {e}");
            std::process::exit(127);
        }
    };

    let stderr = child.stderr.take().unwrap();
    let err_thread = std::thread::spawn(move || {
        let reader = BufReader::new(stderr);
        for line in reader.lines().map_while(Result::ok) {
            eprintln!("{line}");
        }
    });

    let stdout = child.stdout.take().unwrap();
    let reader = BufReader::new(stdout);
    let mut terminal_error = false;
    let mut usage = Usage::default();
    for line in reader.lines().map_while(Result::ok) {
        for ev in translate(&line, &mut terminal_error, &mut usage) {
            emit_event(ev);
        }
    }

    let status = match child.wait() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("adapter-pi: wait for {bin} failed: {e}");
            std::process::exit(1);
        }
    };
    let _ = err_thread.join();
    let code = status.code().unwrap_or(1);
    std::process::exit(if terminal_error && code == 0 { 1 } else { code });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn types(evs: &[serde_json::Value]) -> Vec<&str> {
        evs.iter()
            .map(|e| e.get("type").and_then(|t| t.as_str()).unwrap_or(""))
            .collect()
    }

    #[test]
    fn translate_tool_execution_events() {
        let mut err = false;
        let mut u = Usage::default();
        let start = json!({"type":"tool_execution_start","toolCallId":"a","toolName":"write",
                           "args":{"path":"/tmp/x","text":"hi"}})
        .to_string();
        let evs = translate(&start, &mut err, &mut u);
        assert_eq!(types(&evs), vec!["tool_call"]);
        assert_eq!(evs[0]["payload"]["name"], "write");
        let end = json!({"type":"tool_execution_end","toolCallId":"a","toolName":"write",
                         "result":{"ok":true},"isError":false})
        .to_string();
        let evs = translate(&end, &mut err, &mut u);
        assert_eq!(types(&evs), vec!["tool_call"]);
        assert!(!err);
        let bad = json!({"type":"tool_execution_end","toolCallId":"b","toolName":"bash",
                         "result":{},"isError":true})
        .to_string();
        let evs = translate(&bad, &mut err, &mut u);
        assert_eq!(evs[0]["payload"]["error"], true);
        assert!(!err, "tool failures can be recovered by the agent");
    }

    #[test]
    fn translate_assistant_message_end() {
        let mut err = false;
        let mut u = Usage::default();
        let line = json!({"type":"message_end","message":{"role":"assistant",
            "content":[{"type":"text","text":"done"},{"type":"tool_use","id":"x","name":"bash","input":{}}],
            "usage":{"totalTokens":120}}})
        .to_string();
        let evs = translate(&line, &mut err, &mut u);
        assert_eq!(types(&evs), vec!["log"]);
        assert_eq!(evs[0]["payload"]["text"], "done");
    }

    #[test]
    fn exhausted_length_recovery_reports_a_safe_error() {
        let mut failed = false;
        let mut usage = Usage::default();
        let notice = json!({"type":"notice","level":"error","source":"compaction",
            "message":"Length-stop recovery gave up after 3 consecutive responses from private"});
        let events = translate(&notice.to_string(), &mut failed, &mut usage);
        assert!(failed);
        assert_eq!(events[0]["payload"]["kind"], "omp_output_limit");
        assert!(!events[0].to_string().contains("private"));
    }

    #[test]
    fn agent_end_carries_usage_and_result() {
        let mut err = false;
        let mut u = Usage::default();
        let line = json!({"type":"agent_end","messages":[
            {"role":"user","content":[{"type":"text","text":"hi"}]},
            {"role":"assistant","content":[{"type":"text","text":"all good"}],
             "usage":{"totalTokens":260}}
        ]})
        .to_string();
        let evs = translate(&line, &mut err, &mut u);
        assert_eq!(types(&evs), vec!["progress", "result"]);
        assert_eq!(evs[0]["payload"]["tokens"], 260);
        assert_eq!(evs[1]["payload"]["text"], "all good");
    }

    #[test]
    fn unknown_line_stays_a_log_event() {
        let mut err = false;
        let mut u = Usage::default();
        let evs = translate("not json", &mut err, &mut u);
        assert_eq!(types(&evs), vec!["log"]);
    }

    #[test]
    fn plan_fences_surface() {
        let mut err = false;
        let mut u = Usage::default();
        let line = json!({"type":"message_end","message":{"role":"assistant",
            "content":[{"type":"text","text":"```plan\n- id: w\n  prompt: work\n```"}]}})
        .to_string();
        let evs = translate(&line, &mut err, &mut u);
        assert!(evs.iter().any(|e| e["type"] == "plan"));
    }
}
