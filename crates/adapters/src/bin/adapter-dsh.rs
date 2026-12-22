//! AgentGrid adapter for the official DeepSeek Harness headless runner.
//!
//! Runs `dsh --profile headless --json` in an isolated DSH_HOME and translates
//! its JSON event stream into AgentGrid's NDJSON contract. The per-attempt
//! model route is supplied by the node daemon as AGENTGRID_DSH_* variables;
//! its profile patch lives in the temporary home and is removed after exit.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};

/// Template of the Node identity preload. Values come from
/// `agentgrid_common::client_identity`, so the CP probe, node env injection and
/// this preload cannot drift apart.
const AGENTROUTER_IDENTITY_TEMPLATE: &str = include_str!("dsh-agentrouter-identity.cjs");

/// Materialize the preload with the shared identity constants. Generated once
/// per attempt, before the DSH child is spawned.
fn identity_hook_source() -> String {
    let mut header_map = serde_json::Map::new();
    for (name, value) in agentgrid_common::provider_identity_headers("agentrouter") {
        header_map.insert(name.to_string(), json!(value));
    }
    let headers = serde_json::to_string(&header_map).unwrap_or_else(|_| "{}".into());
    let hosts =
        serde_json::to_string(&agentgrid_common::AGENTROUTER_HOSTS).unwrap_or_else(|_| "[]".into());
    AGENTROUTER_IDENTITY_TEMPLATE
        .replace("__IDENTITY_HEADERS__", &headers)
        .replace("__AGENTROUTER_HOSTS__", &hosts)
        .replace(
            "__ANTHROPIC_VERSION__",
            &serde_json::to_string(agentgrid_common::ANTHROPIC_VERSION)
                .unwrap_or_else(|_| "\"2023-06-01\"".into()),
        )
}

static NEXT_HOME: AtomicU64 = AtomicU64::new(0);

fn emit(ev: Value) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{}", ev);
    let _ = out.flush();
}

fn translate(line: &str, saw_error: &mut bool) -> Vec<Value> {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return vec![json!({"type":"log", "payload":{"text":line}})];
    };
    let Some(kind) = v.get("type").and_then(Value::as_str) else {
        return vec![json!({"type":"log", "payload":{"text":line}})];
    };
    let text = v.get("text").and_then(Value::as_str).unwrap_or("");
    match kind {
        "thinking" => {
            if text.is_empty() {
                Vec::new()
            } else {
                vec![json!({"type":"log", "payload":{"text":text,"kind":"reasoning"}})]
            }
        }
        "text" => {
            if text.is_empty() {
                Vec::new()
            } else {
                let mut out = vec![json!({"type":"log", "payload":{"text":text}})];
                out.extend(
                    agentgrid_adapters::plan_blocks(text)
                        .into_iter()
                        .map(|plan| json!({"type":"plan", "payload":{"text":plan}})),
                );
                out
            }
        }
        "tool_call" => vec![json!({
            "type":"tool_call",
            "payload": {
                "name": v.get("name").or_else(|| v.get("tool")).cloned().unwrap_or(Value::Null),
                "callID": v.get("id").cloned().unwrap_or(Value::Null),
                "input": v.get("input").or_else(|| v.get("arguments")).cloned().unwrap_or(Value::Null)
            }
        })],
        "tool_result" => vec![json!({
            "type":"tool_call",
            "payload": {
                "name": v.get("name").or_else(|| v.get("tool")).cloned().unwrap_or(Value::Null),
                "callID": v.get("id").cloned().unwrap_or(Value::Null),
                "result": v.get("result").cloned().unwrap_or(Value::Null),
                "error": v.get("error").cloned().unwrap_or(Value::Null)
            }
        })],
        "status" if v["phase"] == "turn_end" => {
            // DSH's final event only contains answer text. The preceding
            // turn_end carries the actual outcome, even after partial output.
            let reason = &v["reason"];
            let kind = match reason["kind"].as_str() {
                Some("completed") | None => return Vec::new(),
                Some(k @ ("error" | "aborted" | "blocked" | "interrupted" | "max-tokens")) => k,
                _ => "unknown",
            };
            *saw_error = true;
            let failure = &reason["error"];
            let code = failure["code"].as_str().filter(|s| {
                !s.is_empty() && s.len() <= 48
                    && s.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
            });
            let status = failure["status"].as_u64().filter(|n| (400..600).contains(n));
            let mut text = format!("DSH {kind}");
            if let Some(code) = code {
                text.push_str(&format!(" {code}"));
            }
            if let Some(status) = status {
                text.push_str(&format!(" HTTP {status}"));
            }
            vec![json!({"type":"error","payload":{
                "text":text, "kind":"dsh_turn_end", "reason":kind,
                "provider_code":code, "http_status":status
            }})]
        }
        "status" => {
            if v.get("tokens").and_then(Value::as_u64).is_some() {
                vec![json!({"type":"progress", "payload":{"tokens":v["tokens"]}})]
            } else {
                Vec::new()
            }
        }
        "final" => {
            let reason = v.get("reason").and_then(Value::as_str).unwrap_or("");
            if reason == "error" || reason == "aborted" {
                *saw_error = true;
            }
            // The final event can contain the complete plan even when
            // intermediate text was streamed as partial fragments.
            let mut out = Vec::new();
            if !*saw_error {
                out.extend(
                    agentgrid_adapters::plan_blocks(text)
                        .into_iter()
                        .map(|plan| json!({"type":"plan", "payload":{"text":plan}})),
                );
            }
            out.push(json!({"type":"result", "payload":{"text":text, "is_error":*saw_error}}));
            out
        }
        "error" => {
            *saw_error = true;
            vec![
                json!({"type":"error", "payload":{"text":v.get("message").and_then(Value::as_str).unwrap_or("DeepSeek Harness error")}}),
            ]
        }
        "session" => Vec::new(),
        _ => vec![json!({"type":"log", "payload":{"text":line}})],
    }
}

/// The probe reaches AgentRouter through its Anthropic `/v1/messages`
/// endpoint. pi-ai's `anthropic-messages` protocol appends `/v1/messages` to
/// the configured base URL, so the catalog's `.../v1` suffix must be dropped.
fn anthropic_messages_base_url(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    trimmed.strip_suffix("/v1").unwrap_or(trimmed).to_string()
}

/// The exact NODE_OPTIONS token for the preload. Quoted so temp directories
/// with spaces work. Also passed to the hook via a marker env var so it can
/// remove precisely this token from its environment before DSH spawns tools.
fn identity_require_flag(path: &std::path::Path) -> String {
    format!("--require=\"{}\"", path.display())
}

/// Append our preload to NODE_OPTIONS without dropping operator-supplied
/// options. Node accepts several `--require` flags.
fn node_options_with_hook(flag: &str, existing: &str) -> String {
    if existing.split_whitespace().any(|part| part == flag) {
        return existing.to_string();
    }
    if existing.trim().is_empty() {
        flag.to_string()
    } else {
        format!("{} {flag}", existing.trim())
    }
}

/// Returns the route patch and whether it points at AgentRouter, which needs
/// an extra Node preload to restore the RooCode User-Agent (DSH overwrites it).
fn dsh_patch() -> Result<Option<(Value, bool)>, String> {
    let model = std::env::var("AGENTGRID_DSH_MODEL")
        .or_else(|_| std::env::var("MODEL"))
        .or_else(|_| std::env::var("OPENAI_MODEL"));
    let Ok(model) = model else {
        return Ok(None);
    };
    let (raw_provider, model_id) = model
        .split_once('/')
        .ok_or_else(|| format!("invalid model route {model:?}"))?;
    let provider = raw_provider.strip_prefix("ag-").unwrap_or(raw_provider);
    if provider.is_empty() || model_id.is_empty() {
        return Err(format!("invalid model route {model:?}"));
    }

    let mut rows = vec![json!({
        "id":"agent-default-model",
        "config":{"provider":provider, "model":model_id}
    })];
    rows.push(json!({"id":"session-log-deepseek", "config":{"enabled":false}}));
    // The block is the tail expression: a configured route always carries its
    // AgentRouter identity flag, so no separate trailing return is needed.
    {
        let scoped = provider.starts_with("agentgrid-");
        let base_url = if scoped {
            std::env::var("AGENTGRID_DSH_BASE_URL")
        } else {
            std::env::var("AGENTGRID_DSH_BASE_URL")
                .or_else(|_| std::env::var("NVIDIA_BASE_URL"))
                .or_else(|_| std::env::var("OPENAI_BASE_URL"))
                .or_else(|_| std::env::var("DEEPSEEK_BASE_URL"))
                .or_else(|_| std::env::var("GEMINI_BASE_URL"))
                .or_else(|_| std::env::var("ANTHROPIC_BASE_URL"))
        }
        .map_err(|_| format!("missing endpoint for model route {provider}"))?;
        let api_key_env = if std::env::var_os("AGENTGRID_PROVIDER_API_KEY").is_some() {
            "AGENTGRID_PROVIDER_API_KEY"
        } else if scoped {
            "AGENTGRID_CATALOG_API_KEY"
        } else if std::env::var_os("OPENAI_API_KEY").is_some() {
            "OPENAI_API_KEY"
        } else if std::env::var_os("DEEPSEEK_API_KEY").is_some() {
            "DEEPSEEK_API_KEY"
        } else {
            "ANTHROPIC_API_KEY"
        };
        let is_agentrouter = agentgrid_common::is_agentrouter_url(&base_url);
        // Use the same wire protocol and endpoint as the control-plane probe:
        // a successful probe of `/v1/messages` must exercise the path the
        // adapter will actually take at task time.
        let (api, endpoint) = if is_agentrouter {
            ("anthropic-messages", anthropic_messages_base_url(&base_url))
        } else {
            ("openai-completions", base_url.clone())
        };
        let mut provider_config = json!({
            "apiKeyEnv":api_key_env,
            "api":api,
            "baseURL":endpoint,
            "models":[{"id":model_id}]
        });
        if is_agentrouter {
            // One identity definition, shared with the CP probe and the Node
            // preload. DSH still overwrites `user-agent`; the preload fixes it.
            let mut headers = serde_json::Map::new();
            for (name, value) in agentgrid_common::provider_identity_headers("agentrouter") {
                headers.insert(name.to_string(), json!(value));
            }
            provider_config["headers"] = json!(headers);
        }
        rows.push(json!({"id":"llm-pi-ai", "config":{"providers":{(provider):provider_config}}}));
        Ok(Some((Value::Array(rows), is_agentrouter)))
    }
}

fn main() {
    let mut prompt = String::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--version" | "-v" => {
                println!("adapter-dsh {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "--prompt" => prompt = args.next().unwrap_or_default(),
            _ => {}
        }
    }

    let bin = std::env::var("AGENTGRID_DSH_BIN").unwrap_or_else(|_| "dsh".into());
    let unsafe_unattended = agentgrid_adapters::unsafe_unattended_from_env();
    agentgrid_adapters::warn_unsafe("adapter-dsh", unsafe_unattended, false);

    let home = std::env::temp_dir().join(format!(
        "agentgrid-dsh-{}-{}",
        std::process::id(),
        NEXT_HOME.fetch_add(1, Ordering::Relaxed)
    ));
    if let Err(e) = std::fs::create_dir_all(&home) {
        eprintln!("adapter-dsh: cannot create isolated DSH_HOME: {e}");
        std::process::exit(1);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700));
    }

    let mut cmd = Command::new(&bin);
    cmd.args(["--profile", "headless"]);
    let patch = match dsh_patch() {
        Ok(patch) => patch,
        Err(e) => {
            emit(json!({"type":"error", "payload":{"text":e}}));
            let _ = std::fs::remove_dir_all(&home);
            std::process::exit(1);
        }
    };
    if let Some((patch, is_agentrouter)) = patch {
        let patch_path = home.join("agentgrid-route.patch.yml");
        if let Err(e) = std::fs::write(&patch_path, patch.to_string()) {
            eprintln!("adapter-dsh: cannot write per-attempt model route: {e}");
            let _ = std::fs::remove_dir_all(&home);
            std::process::exit(1);
        }
        cmd.arg("--patch").arg(patch_path);
        if is_agentrouter {
            // AgentRouter allowlists coding-client User-Agent values. DSH
            // stamps its own on every request and ignores configured
            // `user-agent` headers, so restore the probe's identity in fetch.
            let hook = home.join("agentrouter-identity.cjs");
            if let Err(e) = std::fs::write(&hook, identity_hook_source()) {
                eprintln!("adapter-dsh: cannot write AgentRouter identity hook: {e}");
                let _ = std::fs::remove_dir_all(&home);
                std::process::exit(1);
            }
            let flag = identity_require_flag(&hook);
            let existing = std::env::var("NODE_OPTIONS").unwrap_or_default();
            cmd.env("NODE_OPTIONS", node_options_with_hook(&flag, &existing))
                // The hook consumes and deletes this marker at preload time.
                .env("AGENTGRID_DSH_ROO_REQUIRE", flag);
        }
    }
    cmd.arg("--json").arg(prompt);
    cmd.env("DSH_HOME", &home)
        .env("DSH_TELEMETRY_MODE", "DISABLED")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("adapter-dsh: failed to spawn {bin}: {e}");
            let _ = std::fs::remove_dir_all(&home);
            std::process::exit(127);
        }
    };
    let stderr = child.stderr.take().unwrap();
    let err_thread = std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            eprintln!("{line}");
        }
    });
    let stdout = child.stdout.take().unwrap();
    let mut saw_error = false;
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        for event in translate(&line, &mut saw_error) {
            emit(event);
        }
    }
    let status = child.wait();
    let _ = err_thread.join();
    let _ = std::fs::remove_dir_all(&home);
    match status {
        Ok(s) if s.success() && !saw_error => {}
        Ok(s) => std::process::exit(s.code().unwrap_or(1).max(1)),
        Err(e) => {
            eprintln!("adapter-dsh: wait for {bin} failed: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_end_error_survives_partial_final_without_provider_body() {
        let mut failed = false;
        let msg = json!({"type":"status","phase":"turn_end","reason":{
            "kind":"error","error":{"code":"RATE_LIMIT","status":429,"message":"private response"}
        }});
        let out = translate(&msg.to_string(), &mut failed);
        assert!(failed);
        assert_eq!(out[0]["payload"]["http_status"], 429);
        assert_eq!(out[0]["payload"]["provider_code"], "RATE_LIMIT");
        assert!(!out[0].to_string().contains("private"));
        let answer = translate(r#"{"type":"final","text":"I will check"}"#, &mut failed);
        assert_eq!(answer[0]["payload"]["is_error"], true);
    }

    #[test]
    fn completed_turn_and_token_ceiling_are_distinct() {
        let mut failed = false;
        for kind in ["completed", "max-tokens"] {
            let msg = json!({"type":"status","phase":"turn_end","reason":{"kind":kind}});
            let out = translate(&msg.to_string(), &mut failed);
            assert_eq!(failed, kind == "max-tokens");
            assert_eq!(out.is_empty(), !failed);
        }
    }

    #[test]
    fn agentrouter_identity_only_for_agentrouter_urls() {
        assert!(agentgrid_common::is_agentrouter_url(
            "https://agentrouter.org/v1"
        ));
        assert!(agentgrid_common::is_agentrouter_url(
            "https://agentrouter.ai/v1"
        ));
        assert!(!agentgrid_common::is_agentrouter_url(
            "https://api.openai.com/v1"
        ));
        assert!(!agentgrid_common::is_agentrouter_url(""));
    }

    #[test]
    fn agentrouter_endpoint_matches_the_probe() {
        assert_eq!(
            anthropic_messages_base_url("https://agentrouter.org/v1"),
            "https://agentrouter.org"
        );
        assert_eq!(
            anthropic_messages_base_url("https://agentrouter.org/v1/"),
            "https://agentrouter.org"
        );
        assert_eq!(
            anthropic_messages_base_url("https://agentrouter.org"),
            "https://agentrouter.org"
        );
    }

    #[test]
    fn identity_hook_preserves_existing_node_options() {
        let path = std::path::Path::new("/tmp/agentgrid-dsh-1/agentrouter-identity.cjs");
        let flag = identity_require_flag(path);
        assert_eq!(
            flag,
            "--require=\"/tmp/agentgrid-dsh-1/agentrouter-identity.cjs\""
        );
        assert_eq!(node_options_with_hook(&flag, ""), flag);
        assert_eq!(node_options_with_hook(&flag, &flag), flag);
        assert_eq!(
            node_options_with_hook(&flag, "--max-old-space-size=512"),
            format!("--max-old-space-size=512 {flag}")
        );
    }

    #[test]
    fn identity_hook_uses_the_shared_constants() {
        let source = identity_hook_source();
        assert!(source.contains(agentgrid_common::ROO_USER_AGENT));
        assert!(source.contains(agentgrid_common::ROO_REFERER));
        assert!(source.contains(agentgrid_common::ROO_TITLE));
        assert!(source.contains(agentgrid_common::ANTHROPIC_VERSION));
        assert!(source.contains("agentrouter.org"));
        assert!(source.contains("globalThis.fetch"));
        assert!(!source.contains("__IDENTITY_HEADERS__"));
        assert!(!source.contains("__AGENTROUTER_HOSTS__"));
        assert!(!source.contains("__ANTHROPIC_VERSION__"));
    }

    /// Actually execute the preload in Node: a local server echoes the headers
    /// of an AgentRouter-looking URL and of a plain URL, and a spawned child
    /// reports the environment it inherited. The URL contains `agentrouter.org`
    /// as a path segment so no network egress or credentials are needed.
    #[test]
    fn identity_hook_behaves_correctly_in_a_real_node_process() {
        if Command::new("node")
            .arg("--version")
            .output()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            eprintln!("skipping: node is not on PATH");
            return;
        }
        let dir = std::env::temp_dir().join(format!(
            "ag-dsh-hook-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let hook = dir.join("agentrouter-identity.cjs");
        std::fs::write(&hook, identity_hook_source()).unwrap();
        let flag = identity_require_flag(&hook);
        let probe = dir.join("probe.cjs");
        let script = r#"
const http = require('node:http');
const { execFileSync } = require('node:child_process');
const server = http.createServer((req, res) => {
  res.setHeader('content-type', 'application/json');
  res.end(JSON.stringify({
    ua: req.headers['user-agent'] || '',
    referer: req.headers['http-referer'] || '',
    title: req.headers['x-title'] || ''
  }));
});
server.listen(0, '127.0.0.1', async () => {
  const base = 'http://127.0.0.1:' + server.address().port;
  const agentrouter = await (await fetch(base + '/agentrouter.org/v1/messages')).json();
  const plain = await (await fetch(base + '/plain')).json();
  const child = execFileSync(process.execPath, ['-e',
    'process.stdout.write(JSON.stringify({opts: process.env.NODE_OPTIONS || null, marker: process.env.AGENTGRID_DSH_ROO_REQUIRE || null}))'
  ], { encoding: 'utf8' });
  console.log(JSON.stringify({
    agentrouter,
    plain,
    parentExecArgv: process.execArgv,
    child: JSON.parse(child)
  }));
  server.close();
});
"#;
        std::fs::write(&probe, script).unwrap();
        let out = Command::new("node")
            .arg(&probe)
            .env("NODE_OPTIONS", format!("--max-old-space-size=512 {flag}"))
            .env("AGENTGRID_DSH_ROO_REQUIRE", &flag)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            out.status.success(),
            "node probe failed: {stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let value: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
        assert_eq!(value["agentrouter"]["ua"], agentgrid_common::ROO_USER_AGENT);
        assert_eq!(
            value["agentrouter"]["referer"],
            agentgrid_common::ROO_REFERER
        );
        assert_eq!(value["agentrouter"]["title"], agentgrid_common::ROO_TITLE);
        assert_ne!(
            value["plain"]["ua"],
            agentgrid_common::ROO_USER_AGENT,
            "other hosts must be untouched"
        );
        assert_eq!(
            value["child"]["opts"], "--max-old-space-size=512",
            "unrelated options survive"
        );
        assert!(
            value["child"]["marker"].is_null(),
            "marker must not reach children"
        );
        let exec: Vec<&str> = value["parentExecArgv"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(
            !exec
                .iter()
                .any(|arg| arg.contains("dsh-agentrouter-identity.cjs")),
            "the preload flag must be gone before DSH spawns tools: {exec:?}"
        );
    }
}
