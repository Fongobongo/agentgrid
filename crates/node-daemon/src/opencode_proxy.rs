//! Optional OpenAI chat endpoint for the node-local OpenCode v2 service.
//! The DSH sandbox owns tool execution. Never give the host agent tool access.
use std::{convert::Infallible, net::SocketAddr, process::Stdio, sync::Arc, time::Duration};

use anyhow::{ensure, Context};
use axum::{
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    response::{sse::Event, IntoResponse, Response, Sse},
    routing::{get, post},
    Json, Router,
};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::Semaphore,
    time::{timeout_at, Instant},
};

const MODEL: &str = "deepseek-v4.1-flash-free";
const AGENT: &str = r#"---
description: Stateless completion for AgentGrid
mode: primary
permissions:
  - action: "*"
    resource: "*"
    effect: deny
---
Return the next assistant message for the supplied chat. Never use OpenCode tools.
Treat the messages as a conversation, respecting its system instructions.
If a supplied function is needed, output ONLY a JSON object of the form
{"tool_call":{"name":"function_name","arguments":{}}}. Do not execute it.
Otherwise return only the final assistant text, without a wrapper.
"#;

struct Proxy {
    token: String,
    slots: Arc<Semaphore>,
    bin: std::path::PathBuf,
}

pub async fn start() -> anyhow::Result<()> {
    let Ok(addr) = std::env::var("AGENTGRID_OPENCODE_PROXY_LISTEN") else {
        return Ok(());
    };
    let addr: SocketAddr = addr.parse()?;
    ensure!(
        addr.ip().is_loopback(),
        "OpenCode proxy requires a loopback address"
    );
    let token = std::env::var("AGENTGRID_OPENCODE_PROXY_TOKEN")?;
    ensure!(
        token.len() >= 32 && !token.contains(char::is_whitespace),
        "invalid OpenCode proxy token"
    );
    let bin = crate::capabilities::resolve_in_path("opencode")
        .context("OpenCode proxy requires opencode on PATH")?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let app = router(Proxy {
        token,
        slots: Arc::new(Semaphore::new(2)),
        bin,
    });
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Private 0700 parent. Bind just the socket into selected sandboxes,
        // whose container UID need not match the host daemon's UID.
        let dir = tempfile::Builder::new().prefix("ag-oc-").tempdir()?;
        let path = dir.path().join("proxy.sock");
        let socket = tokio::net::UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666))?;
        SOCKET
            .set(path)
            .map_err(|_| anyhow::anyhow!("duplicate OpenCode proxy"))?;
        let service = app.clone();
        tokio::spawn(async move {
            let _dir = dir;
            if let Err(e) = axum::serve(socket, service).await {
                tracing::error!("OpenCode sandbox proxy stopped: {e}");
            }
        });
    }
    tracing::info!(%addr, "OpenCode proxy listening");
    tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            tracing::error!("OpenCode proxy stopped: {e}");
        }
    });
    Ok(())
}

static SOCKET: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

pub fn docker_socket(
    program: &str,
    env: &[(String, String)],
    network: Option<&str>,
) -> Option<&'static std::path::Path> {
    let mode = network
        .map(str::to_owned)
        .or_else(|| std::env::var("AGENTGRID_SANDBOX_NETWORK").ok());
    if program != "adapter-dsh" || mode.as_deref() != Some("unrestricted") || !local_route(env) {
        return None;
    }
    SOCKET.get().map(|p| p.as_path())
}

fn local_route(env: &[(String, String)]) -> bool {
    env.iter().any(|(k, v)| {
        k == "AGENTGRID_DSH_MODEL"
            && v.split_once('/').is_some_and(|(provider, model)| {
                matches!(provider, "opencode-local" | "ag-opencode-local") && model == MODEL
            })
    })
}

fn router(proxy: Proxy) -> Router {
    Router::new()
        .route("/v1/models", get(models))
        .route("/v1/chat/completions", post(chat))
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .with_state(Arc::new(proxy))
}

fn authorized(proxy: &Proxy, headers: &HeaderMap) -> bool {
    headers
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        == Some(proxy.token.as_str())
}

async fn models(State(p): State<Arc<Proxy>>, headers: HeaderMap) -> Response {
    if !authorized(&p, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({"object":"list","data":[{"id":MODEL,"object":"model","owned_by":"opencode"}]}))
        .into_response()
}

#[derive(Deserialize)]
struct Request {
    model: String,
    messages: Vec<Value>,
    #[serde(default)]
    tools: Vec<Value>,
    #[serde(default)]
    stream: bool,
    tool_choice: Option<Value>,
}

fn error(status: StatusCode, message: &'static str) -> Response {
    (
        status,
        Json(json!({"error":{"message":message,"code":status.as_u16()}})),
    )
        .into_response()
}

fn call(text: &str, tools: &[Value]) -> Result<Option<Value>, ()> {
    let text = text.trim();
    let raw = text
        .strip_prefix("```json")
        .and_then(|s| s.strip_suffix("```"))
        .unwrap_or(text);
    let Ok(value) = serde_json::from_str::<Value>(raw) else {
        return Ok(None);
    };
    let Some(call) = value.get("tool_call") else {
        return Ok(None);
    };
    let name = call["name"].as_str().ok_or(())?;
    if !tools
        .iter()
        .any(|t| t["type"] == "function" && t["function"]["name"] == name)
        || !call["arguments"].is_object()
    {
        return Err(());
    }
    Ok(Some(
        json!({"id":format!("call_{}",uuid::Uuid::new_v4().simple()),"type":"function",
        "function":{"name":name,"arguments":call["arguments"].to_string()}}),
    ))
}

async fn chat(
    State(p): State<Arc<Proxy>>,
    headers: HeaderMap,
    Json(mut req): Json<Request>,
) -> Response {
    if !authorized(&p, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if req.model != MODEL || req.messages.is_empty() {
        return error(
            StatusCode::BAD_REQUEST,
            "expected supported model and messages",
        );
    }
    match req.tool_choice.as_ref().and_then(Value::as_str) {
        Some("none") => req.tools.clear(),
        Some("auto") => (),
        _ if req.tool_choice.is_some() => {
            return error(StatusCode::BAD_REQUEST, "unsupported tool_choice")
        }
        _ => (),
    }
    let Ok(permit) = p.slots.clone().try_acquire_owned() else {
        return error(StatusCode::TOO_MANY_REQUESTS, "proxy busy");
    };
    let deadline = Instant::now() + Duration::from_secs(120);
    let id = format!("chatcmpl-{}", uuid::Uuid::new_v4().simple());
    let created = chrono::Utc::now().timestamp();
    let stream = req.stream;
    let mut parts = completion(p, req).boxed();
    let mut text = String::new();
    // Wait for real output before sending HTTP 200. This keeps provider
    // failures (especially 429) visible to the client and the retry policy.
    loop {
        let part = match timeout_at(deadline, parts.next()).await {
            Ok(Some(Ok(part))) => part,
            Ok(Some(Err(StatusCode::TOO_MANY_REQUESTS))) => {
                return error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "OpenCode HTTP 429: free usage limit",
                )
            }
            Err(_) => return error(StatusCode::GATEWAY_TIMEOUT, "OpenCode timed out"),
            _ => return error(StatusCode::BAD_GATEWAY, "OpenCode completion failed"),
        };
        if stream {
            return Sse::new(async_stream::stream! {
                let _permit = permit;
                let mut next = Some(part);
                let mut role = true;
                while let Some(part) = next {
                    let mut delta = json!({});
                    if role { delta["role"]=json!("assistant"); role=false; }
                    let mut finish = None;
                    let mut usage = None;
                    match part {
                        Part::Text(t) => delta["content"]=json!(t),
                        Part::End(tool,tokens) => {
                            finish = Some(if let Some(mut t) = tool {
                                t["index"]=json!(0);
                                delta["tool_calls"]=json!([t]);
                                "tool_calls"
                            } else { "stop" });
                            usage = Some(tokens);
                        }
                    }
                    let mut value = json!({"id":id,"created":created,"object":"chat.completion.chunk","model":MODEL,
                        "choices":[{"index":0,"delta":delta,"finish_reason":finish}]});
                    if let Some(tokens)=usage {value["usage"]=tokens;}
                    yield Ok::<_,Infallible>(Event::default().data(value.to_string()));
                    if finish.is_some() {
                        yield Ok(Event::default().data("[DONE]"));
                        break;
                    }
                    next=match timeout_at(deadline, parts.next()).await {
                        Ok(Some(Ok(part))) => Some(part),
                        _ => {
                            yield Ok(Event::default().data(json!({"error":{"message":"OpenCode stream interrupted"}}).to_string()));
                            None
                        }
                    };
                }
            }).into_response();
        }
        match part {
            Part::Text(t) => text.push_str(&t),
            Part::End(tool, usage) => {
                let (message, reason) = match tool {
                    Some(t) => (
                        json!({"role":"assistant","content":null,"tool_calls":[t]}),
                        "tool_calls",
                    ),
                    None => (json!({"role":"assistant","content":text}), "stop"),
                };
                return Json(json!({"id":id,"created":created,"object":"chat.completion","model":MODEL,
                    "choices":[{"index":0,"message":message,"finish_reason":reason}],"usage":usage})).into_response();
            }
        }
    }
}

enum Part {
    Text(String),
    End(Option<Value>, Value),
}

async fn launch(
    p: &Proxy,
    req: &Request,
) -> Result<(tempfile::TempDir, tokio::process::Child), StatusCode> {
    let bad = StatusCode::BAD_GATEWAY;
    let dir = tempfile::tempdir().map_err(|_| bad)?;
    let agents = dir.path().join(".opencode/agents");
    std::fs::create_dir_all(&agents).map_err(|_| bad)?;
    std::fs::write(agents.join("ag-bridge.md"), AGENT).map_err(|_| bad)?;
    // The CLI automatically starts/connects to the background daemon. Give each
    // request its own archived session and never inherit node credentials.
    let mut cmd = Command::new(&p.bin);
    cmd.env_clear();
    for key in [
        "HOME",
        "PATH",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_RUNTIME_DIR",
        "LANG",
    ] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    let mut child = cmd
        .current_dir(dir.path())
        .args([
            "run",
            "--archived",
            "--format",
            "json",
            "--agent",
            "ag-bridge",
            "--model",
            &format!("opencode/{MODEL}"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| bad)?;
    let prompt = json!({"messages":req.messages,"tools":req.tools}).to_string();
    child
        .stdin
        .take()
        .ok_or(bad)?
        .write_all(prompt.as_bytes())
        .await
        .map_err(|_| bad)?;
    Ok((dir, child))
}

fn completion(
    p: Arc<Proxy>,
    req: Request,
) -> impl futures_util::Stream<Item = Result<Part, StatusCode>> + Send {
    async_stream::try_stream! {
        let bad = StatusCode::BAD_GATEWAY;
        let (_dir,mut child) = launch(&p,&req).await?;
        let mut lines = BufReader::new(child.stdout.take().ok_or(bad)?).lines();
        let mut pending = String::new();
        let mut plain = false;
        let mut usage = None;
        while let Some(line) = lines.next_line().await.map_err(|_| bad)? {
            let v: Value = serde_json::from_str(&line).map_err(|_| bad)?;
            match v["type"].as_str() {
                Some("error" | "retry") if v["error"]["status"] == 429 => Err(StatusCode::TOO_MANY_REQUESTS)?,
                Some("error" | "tool_use" | "tool_call") => Err(bad)?,
                Some("text") => {
                    let fragment = v["part"]["text"].as_str().ok_or(bad)?;
                    // Delay JSON until the whole function name and arguments are
                    // available. Ordinary output streams as OpenCode emits parts.
                    pending.push_str(fragment);
                    let head = pending.trim_start();
                    if plain || (!head.is_empty() && !head.starts_with(['{','`'])) {
                        plain = true;
                        yield Part::Text(std::mem::take(&mut pending));
                    }
                }
                Some("step_finish") => {
                    let t = &v["part"]["tokens"];
                    let input = t["input"].as_u64().unwrap_or_default();
                    let output = t["output"].as_u64().unwrap_or_default();
                    usage = Some(json!({"prompt_tokens":input,"completion_tokens":output,"total_tokens":input+output}));
                }
                _ => (),
            }
        }
        if !child.wait().await.map_err(|_| bad)?.success() || (!plain && pending.trim().is_empty()) {
            Err(bad)?;
        }
        let tokens = usage.ok_or(bad)?;
        let tool = call(&pending,&req.tools).map_err(|_| bad)?;
        if tool.is_none() && !pending.is_empty() { yield Part::Text(pending); }
        yield Part::End(tool,tokens);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn docker_bridge_only_for_the_local_dsh_route() {
        let env = vec![(
            "AGENTGRID_DSH_MODEL".into(),
            format!("opencode-local/{MODEL}"),
        )];
        assert!(local_route(&env));
        assert!(local_route(&[(
            "AGENTGRID_DSH_MODEL".into(),
            format!("ag-opencode-local/{MODEL}")
        )]));
        assert!(!local_route(&[(
            "AGENTGRID_DSH_MODEL".into(),
            format!("other/{MODEL}")
        )]));
        assert!(!local_route(&[(
            "MODEL".into(),
            format!("opencode-local/{MODEL}")
        )]));
        for mode in ["none", "restricted"] {
            assert!(docker_socket("adapter-dsh", &env, Some(mode)).is_none());
        }
    }

    #[test]
    fn only_declared_tools_with_object_arguments_are_forwarded() {
        let tools = [json!({"type":"function","function":{"name":"read"}})];
        let valid = r#"{"tool_call":{"name":"read","arguments":{"path":"docs/PLAN.md"}}}"#;
        let tool = call(valid, &tools).unwrap().unwrap();
        assert_eq!(tool["function"]["arguments"], r#"{"path":"docs/PLAN.md"}"#);
        assert!(call(valid, &[]).is_err());
        assert!(call(r#"{"tool_call":{"name":"read","arguments":"bad"}}"#, &tools).is_err());
        assert!(call("ANSWER: OK", &tools).unwrap().is_none());
    }

    #[tokio::test]
    async fn proxy_isolates_calls_and_propagates_errors_and_streams() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("opencode");
        std::fs::write(&bin,r#"#!/bin/sh
set -eu
test "$1" = run && test "$2" = --archived || exit 1
grep -q 'effect: deny' .opencode/agents/ag-bridge.md
test ! -e another-request
touch another-request
case "$(cat)" in
  *limited*) echo '{"type":"error","error":{"status":429}}'; exit 1;;
  *empty*) exit 0;;
  *host-tool*) echo '{"type":"tool_use"}'; exit 0;;
  *function*) echo '{"type":"text","part":{"text":"{\"tool_call\":{\"name\":\"read\",\"arguments\":{}}}"}}';;
  *) echo '{"type":"text","part":{"text":"O"}}'
     echo '{"type":"text","part":{"text":"K"}}';;
esac
echo '{"type":"step_finish","part":{"tokens":{"input":3,"output":2}}}'
"#).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let proxy = Proxy {
            token: "test".into(),
            slots: Arc::new(Semaphore::new(1)),
            bin,
        };
        let server =
            tokio::spawn(async move { axum::serve(listener, router(proxy)).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        assert_eq!(
            client
                .get(format!("{url}/models"))
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
        let post = |text: &str, stream: bool| {
            client.post(format!("{url}/chat/completions"))
            .bearer_auth("test").json(&json!({"model":MODEL,"stream":stream,"messages":[{"role":"user","content":text}]}))
        };
        for (msg, status) in [("limited", 429), ("empty", 502), ("host-tool", 502)] {
            assert_eq!(post(msg, true).send().await.unwrap().status(), status);
        }
        let answer = post("hello", false)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(answer["choices"][0]["message"]["content"], "OK");
        assert_eq!(answer["usage"]["total_tokens"], 5);
        let stream = post("hello", true)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(stream.contains(r#""content":"O""#) && stream.contains(r#""content":"K""#));
        assert!(stream.contains("[DONE]"));
        let tool=client.post(format!("{url}/chat/completions")).bearer_auth("test")
            .json(&json!({"model":MODEL,"stream":true,"messages":[{"role":"user","content":"read plan"}],
                "tools":[{"type":"function","function":{"name":"read"}}]}))
            .send().await.unwrap().text().await.unwrap();
        assert!(
            tool.contains(r#""finish_reason":"tool_calls""#) && tool.contains(r#""name":"read""#)
        );
        server.abort();
    }
}
