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
                out.extend(agentgrid_adapters::plan_blocks(text)
                    .into_iter()
                    .map(|plan| json!({"type":"plan", "payload":{"text":plan}})));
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

fn dsh_patch() -> Result<Option<Value>, String> {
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
        let mut provider_config = json!({
            "apiKeyEnv":api_key_env,
            "api":"openai-completions",
            "baseURL":base_url,
            "models":[{"id":model_id}]
        });
        if base_url.contains("agentrouter.org") || base_url.contains("agentrouter.ai") {
            provider_config["headers"] = json!({
                "User-Agent":"RooCode/3.53.0",
                "HTTP-Referer":"https://github.com/RooVetGit/Roo-Cline",
                "X-Title":"Roo Code",
                "x-stainless-lang":"js",
                "x-stainless-os":"Linux",
                "x-stainless-arch":"x64",
                "x-stainless-runtime":"node",
                "x-stainless-runtime-version":"v22.22.1"
            });
        }
        rows.push(json!({"id":"llm-pi-ai", "config":{"providers":{(provider):provider_config}}}));
    }
    Ok(Some(Value::Array(rows)))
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
    if let Some(patch) = patch {
        let patch_path = home.join("agentgrid-route.patch.yml");
        if let Err(e) = std::fs::write(&patch_path, patch.to_string()) {
            eprintln!("adapter-dsh: cannot write per-attempt model route: {e}");
            let _ = std::fs::remove_dir_all(&home);
            std::process::exit(1);
        }
        cmd.arg("--patch").arg(patch_path);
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
