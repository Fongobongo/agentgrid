//! Opt-in end-to-end check of the real adapter against AgentRouter.
//!
//! This exercises the exact path the catalog probe cannot: `adapter-dsh`
//! → DSH → pi-ai `anthropic-messages` → `/v1/messages`, with the RooCode
//! identity shim. Not run in CI because it needs a live provider key and the
//! DSH CLI. Run it after changing the route or the preload:
//!
//! ```text
//! AGENTGRID_DSH_BIN=/path/to/dsh \
//! AGENTGRID_PROVIDER_API_KEY=sk-... \
//! AGENTGRID_DSH_BASE_URL=https://agentrouter.org/v1 \
//! cargo test -p agentgrid-adapters --test real_agentrouter -- --ignored --nocapture
//! ```

use std::process::Command;

use serde_json::Value;

#[test]
#[ignore = "needs a real AgentRouter key and the DSH CLI"]
fn dsh_answers_through_agentrouter_messages() {
    let bin = std::env::var("AGENTGRID_DSH_BIN")
        .expect("set AGENTGRID_DSH_BIN to the installed dsh binary");
    let key = std::env::var("AGENTGRID_PROVIDER_API_KEY")
        .expect("set AGENTGRID_PROVIDER_API_KEY to a working AgentRouter key");
    let base_url = std::env::var("AGENTGRID_DSH_BASE_URL")
        .unwrap_or_else(|_| "https://agentrouter.org/v1".into());

    let out = Command::new(env!("CARGO_BIN_EXE_adapter-dsh"))
        .arg("--prompt")
        .arg("Reply with the single word: ok")
        .env("AGENTGRID_DSH_MODEL", "agentrouter/deepseek-v4.1-flash")
        .env("AGENTGRID_DSH_BASE_URL", base_url)
        .env("AGENTGRID_PROVIDER_API_KEY", key)
        .env("AGENTGRID_UNSAFE_UNATTENDED", "1")
        .env("AGENTGRID_I_UNDERSTAND_UNSAFE", "1")
        .env("AGENTGRID_DSH_BIN", bin)
        .output()
        .expect("adapter-dsh must run");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "adapter-dsh failed: {stderr}\n{stdout}"
    );
    let results: Vec<Value> = stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|event| event.get("type").and_then(Value::as_str) == Some("result"))
        .collect();
    let last = results.last().expect("a result event: {stdout}");
    assert_eq!(
        last["payload"]["is_error"].as_bool(),
        Some(false),
        "provider rejected the request: {stdout}{stderr}"
    );
    assert!(
        last["payload"]["text"]
            .as_str()
            .is_some_and(|text| !text.trim().is_empty()),
        "expected a real completion, got: {stdout}"
    );
}
