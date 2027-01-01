//! Node daemon: long-polls the control plane, runs the adapter as a separate
//! process group in a per-attempt worktree, streams stdout/stderr as events,
//! and reports completion. Stage-1 version: in-memory, mock adapter only.

use std::sync::Arc;
use std::time::Duration;

use agentgrid_acp::{
    map_session_update, AcpError, InitializeParams, Message, SessionCancelParams, SessionNewParams,
    SessionPromptParams,
};
use agentgrid_common::{
    policy::{AutonomyLevel, BuiltinPolicyProvider, CommandPolicyProvider, PolicyDecision},
    ApprovalStatus, ApprovalView, Assignment, EventKind, EventType, NoopContextProvider,
};
use anyhow::Result;

use serde_json::{json, Value};

mod channels;
mod coordinator;
mod domain;
mod io;
mod opencode_proxy;
mod platform;
mod settings;
mod setup_adapters;
mod stt;
mod toolchain;

// Facade: keep the crate-relative module paths stable while the files are
// grouped by layer on disk. Descendant modules can see these private imports.
pub(crate) use domain::evals;
use domain::{
    attempt_runner, completion, ctx, event_sink, process_supervisor, recovery, skills, validation,
};
use io::{artifact_spool, outbox, proxy, sealed_env, secret_redactor};
use platform::{capabilities, command_guard, git, github, mcp, notes, sandbox, zeroshot};
#[cfg(test)]
use settings::test_support;
use settings::{
    account_usage, config, config_error, cred_gateway, enrollment, opencode_config, probe,
    profiles, relay,
};

use capabilities::{probe_adapter, probe_cluster_adapter, resolve_acp_launch, resolve_adapter_bin};
use completion::{terminate_group, wait_for_cancel};
use config::{config_from_env, Config};
use enrollment::load_or_enroll;
use event_sink::EventSink;
use mcp::mcp_servers_payload;
use profiles::{
    agent_profile, check_adapter_compatibility, check_profile_secrets, effective_autonomy,
    fetch_agent_profile,
};
use skills::{compose_brain_block, compose_context_block, compose_skills_block};

/// Stable, non-secret code for an ACP failure. `AcpError::Rpc` prints the
/// agent's `RpcError` with `{:?}`, including its free-form `data` field; that
/// text must never be persisted as an attempt's `error_code` (or written to
/// the log), because a hostile agent can put credentials there.
fn acp_error_code(error: &AcpError) -> &'static str {
    match error {
        AcpError::Io(_) => "io",
        AcpError::Codec(_) => "codec",
        AcpError::Rpc(_) => "rpc_error",
        AcpError::ChannelClosed => "transport_closed",
        AcpError::Unexpected => "unexpected_message",
        AcpError::Json(_) => "invalid_json",
    }
}

/// Terminal outcome of an ACP-driven attempt.
struct AcpResult {
    success: bool,
    error_code: Option<String>,
    /// ACP session id from `session/new`, reported back so the control plane
    /// can resume it on a follow-up task (Stage 11.5).
    session_id: Option<String>,
    /// Plan 1.8 (#15): the provider answered 429 / rate limit — the attempt
    /// should be retried on the next account in the pool (rotate the token).
    rate_limited: bool,
}

/// Stage 5: drive an ACP agent over stdio (JSON-RPC 2.0). Spawns
/// `adapter-<id>`, runs initialize/new/prompt, forwards `session/update` into
/// the event sink, answers `session/request_permission` via the durable
/// approval flow, and returns the terminal outcome. Cancellation/timeout are
/// handled here (the wrapper path keeps those in run_attempt's select!).
async fn drive_acp_session(
    cfg: &Config,
    client: &reqwest::Client,
    assignment: &Assignment,
    ws_path: &std::path::Path,
    sink: Arc<EventSink>,
) -> Result<AcpResult> {
    // Native ACP launcher (direct CLI, e.g. `claude --acp`) takes priority
    // over the `adapter-<id>` wrapper binary.
    let (program, args) = match resolve_acp_launch(&assignment.adapter) {
        Some((program, args)) => (program, args),
        None => match resolve_adapter_bin(&assignment.adapter) {
            Some(b) => (b, vec![]),
            None => {
                tracing::error!(adapter = %assignment.adapter, "ACP adapter binary not found");
                return Ok(AcpResult {
                    success: false,
                    error_code: Some("infrastructure_failed".into()),
                    session_id: None,
                    rate_limited: false,
                });
            }
        },
    };
    // Stage 20: a specialized role's prompt wins over the adapter-wide
    // profile. The role is shipped inside the assignment, so an executor
    // never has to guess which actor it is running as.
    let role_profile = assignment
        .role
        .as_ref()
        .map(|r| r.effective_system_prompt())
        .filter(|s| !s.is_empty());
    // Stage 13: prefer the control-plane active profile; fall back to env.
    let cp_profile = fetch_agent_profile(client, &cfg.base(), &assignment.adapter).await;
    let project_prompt = assignment
        .project_prompt
        .clone()
        .filter(|s| !s.is_empty());
    let profile_text = role_profile.or(project_prompt).or_else(|| {
        cp_profile
            .as_ref()
            .map(|p| p.system_prompt.clone())
            .filter(|s| !s.is_empty())
            .or_else(|| agent_profile(&assignment.adapter))
    });
    // Audit X-N4: the env the agent MUST see even inside a container (ACP /
    // wrapper parity). The backend applies env only to the `docker` client
    // process, so without forwarding here sandboxed ACP agents lost
    // credentials, proxy pool entries and managed env entirely.
    let mut container_env: Vec<(String, String)> = cfg.adapter_env.clone();
    // Egress proxy (pool with failover): route agent/LLM traffic through it.
    if let Some(proxy) = cfg.proxies.current() {
        for k in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            container_env.push((k.to_string(), proxy.clone()));
        }
    }
    // CP-managed adapter env (e.g. a custom base URL). Local
    // AGENTGRID_ADAPTER_ENV wins: only inject operator-unset keys.
    for e in cfg.managed_adapter_env.lock().unwrap().iter() {
        let matches = e.adapter == "*"
            || assignment.adapter == e.adapter
            || assignment.adapter.starts_with(&format!("{}:", e.adapter));
        if matches && !container_env.iter().any(|(k, _)| k == &e.key) {
            container_env.push((e.key.clone(), e.value.clone()));
        }
    }
    opencode_config::apply_override_env(
        &assignment.adapter,
        assignment.opencode_override.as_ref(),
        &cfg.managed_adapter_env,
        &mut container_env,
    )
    .await;
    // Stage 24: AgentRouter needs a RooCode-looking client; the base URL is
    // enough to detect it without leaking or storing extra credentials.
    let base_url = container_env
        .iter()
        .find(|(k, _)| k.to_ascii_uppercase().contains("BASE_URL"))
        .map(|(_, v)| v.as_str());
    for (k, v) in agentgrid_common::roo_identity_for_base_url(base_url) {
        if !container_env.iter().any(|(ek, _)| ek == &k) {
            container_env.push((k, v));
        }
    }
    // Forward the agent profile as an env hint for agents that read it.
    if let Some(text) = &profile_text {
        container_env.push(("AGENTGRID_SYSTEM_PROMPT".to_string(), text.clone()));
    }
    // Stage 23: project toolchains are installed once and their shims lead the
    // child PATH, so ACP adapters see the same languages as wrapper adapters.
    if !assignment.toolchains.is_empty() {
        match toolchain::ensure_all(&assignment.toolchains, &cfg).await {
            Ok(dirs) if !dirs.is_empty() => {
                let base = container_env
                    .iter()
                    .find(|(k, _)| k == "PATH")
                    .map(|(_, v)| v.clone())
                    .unwrap_or_else(|| std::env::var("PATH").unwrap_or_default());
                container_env.retain(|(k, _)| k != "PATH");
                container_env.push(("PATH".into(), format!("{}:{}", dirs.join(":"), base)));
            }
            Ok(_) => {}
            Err(e) => {
                tracing::error!("project toolchain setup failed: {e}");
                return Ok(AcpResult {
                    success: false,
                    error_code: Some("toolchain_setup_failed".into()),
                    session_id: None,
                    rate_limited: false,
                });
            }
        }
    }
    // Hardening P1 item 27: profile-declared secrets live in the daemon env
    // but the child no longer inherits it — forward the ones the profile
    // requires.
    if let Some(p) = &cp_profile {
        for req in &p.secret_requirements {
            if let Some(v) = std::env::var_os(&req.env) {
                container_env.push((req.env.clone(), v.to_string_lossy().to_string()));
            }
        }
    }
    // Plan 1.12 (#7): shared-context group id — the agent gets AG_GROUP_ID
    // so it can `ag ctx set/get` against its group's shared notes.
    if let Some(gid) = &assignment.group_id {
        container_env.push(("AG_GROUP_ID".to_string(), gid.clone()));
    }
    // Egress proxy: docker receives `--env KEY` (no value) for these, so the
    // value has to ride the client process instead of argv (review finding 5).
    if cfg.sandbox == sandbox::SandboxKind::Docker
        && assignment.network_mode.as_deref() == Some("restricted")
    {
        container_env.extend(sandbox::egress_proxy_env());
    }
    // ADR 0029 option F: `NAME@gateway=<route>` entries are replaced here by a
    // per-attempt capability. Refused, never downgraded: if this cannot be
    // honoured the attempt fails, because the alternative is handing the agent
    // nothing and letting it fail later with a 401 that explains nothing.
    //
    // Its own client, not the daemon's: that one carries the node credential as
    // a default `Authorization` header and is routed through the egress proxy
    // pool. The gateway is a local peer, and neither of those belongs on a mint.
    // Building it is fallible because a configured CA that is not a readable PEM
    // has to fail here rather than at the first mint.
    let gateway = async {
        let http = cred_gateway::client()?;
        let tokens = cred_gateway::apply(
            cfg,
            &http,
            &assignment.attempt_id,
            assignment.network_mode.as_deref(),
            &mut container_env,
        )
        .await?;
        Ok::<_, anyhow::Error>((http, tokens))
    }
    .await;
    let (gw_http, capabilities) = match gateway {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(
                attempt_id = %assignment.attempt_id,
                error = %e,
                "gateway-delivered credential refused"
            );
            return Ok(AcpResult {
                success: false,
                error_code: Some("infrastructure_failed".into()),
                session_id: None,
                rate_limited: false,
            });
        }
    };
    let _revoke = cred_gateway::RevokeOnDrop::new(gw_http, capabilities);

    let (program, args) = sandbox::sandbox_command(
        cfg.sandbox,
        &program,
        &args,
        ws_path,
        assignment.network_mode.as_deref(),
        assignment.read_only,
        Some(&sandbox::container_name(&assignment.attempt_id)),
        &container_env,
        // Stage 12 / ADR 0003: per-attempt profile ceilings reach the ACP
        // path too (the wrapper path rides them via SpawnRequest.limits).
        Some(&crate::profiles::profile_limits(cp_profile.as_ref())),
    );
    let mut cmd = tokio::process::Command::new(&program);
    cmd.args(&args);
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        // Audit ND-10: inherit() sent the agent's stderr straight to the
        // daemon log, bypassing the secret redaction every wrapper-path
        // stream goes through. Pipe it and drain through the same masked
        // read_stream below.
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    // Own process group so terminate_group's killpg reaches the whole
    // agent tree on cancel/timeout (matches validation.rs). POSIX only —
    // Windows dev hosts degrade to killing the direct child.
    #[cfg(unix)]
    cmd.process_group(0);
    // Hardening P0/P1 item 5: never let an unsandboxed agent run unsafe-unattended
    // unless the operator opted in — strip the bypass env the adapter otherwise
    // inherits from the daemon's parent process.
    for k in sandbox::unsafe_env_guard(cfg.sandbox) {
        cmd.env_remove(k);
    }
    // Hardening P1 item 27: do not inherit the daemon's full environment
    // (node credentials / secrets); start from PATH + HOME + the explicit
    // allowlist so the ACP child never sees daemon secrets.
    cmd.env_clear();
    if let Ok(path) = std::env::var("PATH") {
        cmd.env("PATH", path);
    }
    if let Ok(home) = std::env::var("HOME") {
        cmd.env("HOME", home);
    }
    // Audit X-N4: sandbox_command ignores env for the bare (None) sandbox,
    // so mirror the assembled container env onto the outer command — bare
    // agents see exactly what they saw before this change.
    for (k, v) in &container_env {
        cmd.env(k, v);
    }
    // Stage 13 secret-ref sync: required secrets must be set in the node env
    // before the agent starts. A missing required secret is fail-closed —
    // refuse to run (infrastructure_failed) rather than launch an agent that
    // will silently fail its first tool call. Optional secrets only warn.
    if let Some(code) = check_profile_secrets(cp_profile.as_ref()) {
        return Ok(AcpResult {
            success: false,
            error_code: Some(code),
            session_id: None,
            rate_limited: false,
        });
    }
    // AG_GROUP_ID already flows via container_env (outer command for bare
    // agents, --env for sandboxed ones) — no separate cmd.env needed.
    // Stage 13 capability check: the profile's declared adapter_version must
    // be compatible with the installed adapter (cached probe from startup).
    if let Some(code) = check_adapter_compatibility(
        cp_profile.as_ref(),
        cfg.adapter_versions
            .get(&assignment.adapter)
            .and_then(|v| v.as_deref()),
    ) {
        return Ok(AcpResult {
            success: false,
            error_code: Some(code),
            session_id: None,
            rate_limited: false,
        });
    }
    // Audit follow-up: a spawn failure used to propagate via `?` and skip
    // the caller's completion/outbox-drain/cleanup entirely — the attempt
    // sat `running` until the CP reaper, the worktree leaked, and ND-4
    // redelivery later re-ran the whole task. A spawn failure is an
    // infrastructure failure result like the missing-binary arm above.
    // Plan 6.3 (#534): sample the children high-water mark before spawn.
    let rss_before = crate::completion::child_peak_rss_kb();
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            tracing::error!(
                attempt_id = %assignment.attempt_id,
                adapter = %assignment.adapter,
                "ACP agent spawn failed: {e}"
            );
            return Ok(AcpResult {
                success: false,
                error_code: Some("infrastructure_failed".into()),
                session_id: None,
                rate_limited: false,
            });
        }
    };
    let stdout = child.stdout.take().expect("piped stdout");
    let stdin = child.stdin.take().expect("piped stdin");
    // Audit ND-10: drain the piped stderr through the same redacting
    // read_stream the wrapper path uses, so agent stderr lands in the event
    // stream masked instead of raw in the daemon log. The task ends when the
    // child exits (or is killed via kill_on_drop) and its pipe closes.
    if let Some(stderr) = child.stderr.take() {
        let sink2 = sink.clone();
        let guard = Arc::new(crate::command_guard::CommandGuard::new(
            cfg.guard_deny.clone(),
            cfg.guard_allow.clone(),
        ));
        tokio::spawn(event_sink::read_stream(
            stderr,
            sink2,
            "stderr",
            cfg.secrets.clone(),
            None,
            guard,
        ));
    }
    let (acp, mut notif) = agentgrid_acp::new(stdout, stdin);
    let acp = std::sync::Arc::new(acp);

    let model = std::env::var("AGENTGRID_AGENT_VERSION").unwrap_or_else(|_| "default".into());
    if let Err(e) = acp
        .initialize(InitializeParams {
            protocol_version: "0.1".into(),
            agent: assignment.adapter.clone(),
            model,
            session_id: None,
            cwd: ws_path.to_string_lossy().into_owned(),
            capabilities: Value::Null,
            client: Value::Null,
        })
        .await
    {
        tracing::error!("ACP initialize failed: {e}");
        let _ = child.start_kill();
        return Ok(AcpResult {
            success: false,
            error_code: Some("infrastructure_failed".into()),
            session_id: None,
            rate_limited: false,
        });
    }
    // Stage 20: the role's MCP subset overrides the adapter profile's subset.
    // An empty subset means "all enabled servers" (the historical behaviour),
    // so a role that wants none must list a server id that does not exist —
    // use the role's tool guard to narrow capabilities instead.
    let mcp_subset = assignment
        .role
        .as_ref()
        .map(|r| r.mcp_server_ids.clone())
        .or_else(|| cp_profile.as_ref().map(|p| p.mcp_server_ids.clone()))
        .unwrap_or_default();
    let mcp_payload = mcp_servers_payload(client, &cfg.base(), &mcp_subset).await;
    let session_id = match acp
        .session_new(SessionNewParams {
            agent: assignment.adapter.clone(),
            model: None,
            cwd: ws_path.to_string_lossy().into_owned(),
            prompt: None,
            mcp: mcp_payload,
            parent_session_id: assignment.parent_acp_session_id.clone(),
        })
        .await
    {
        Ok(r) => r.session_id,
        Err(e) => {
            tracing::error!("ACP session/new failed: {e}");
            let _ = child.start_kill();
            return Ok(AcpResult {
                success: false,
                error_code: Some("infrastructure_failed".into()),
                session_id: None,
                rate_limited: false,
            });
        }
    };

    let flusher = tokio::spawn(sink.clone().run_flusher());

    let sid = session_id.clone();
    let task_id = assignment.task_id.clone();
    let attempt_id = assignment.attempt_id.clone();
    let sink2 = sink.clone();
    let acp2 = acp.clone();
    let client2 = client.clone();
    let server2 = cfg.base();
    let autonomy = effective_autonomy(cfg.autonomy, cp_profile.as_ref());
    // Plan 1.8 (#15): set by the stream task when an error event carries a
    // rate-limit marker; read at outcome time to decide account rotation.
    let rate_limited = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let rate_limited2 = rate_limited.clone();
    // The agent's session_prompt response travels the same stdout as its
    // session/update notifications and is parsed AFTER them, so when the
    // `prompt` future below resolves, this task may not have consumed the
    // already-queued trailing updates yet. An unconditional abort here (the
    // old teardown) silently dropped those events on every successful
    // session — visible as a lost final update under scheduling pressure
    // (the nightly stress job's exit 101). Cooperative shutdown: signal,
    // drain everything already queued, exit; the abort below stays as the
    // belt.
    let stream_stop = std::sync::Arc::new(tokio::sync::Notify::new());
    let stream_stop2 = stream_stop.clone();
    let stream_task = tokio::spawn(async move {
        loop {
            let msg = tokio::select! {
                biased;
                m = notif.recv() => match m {
                    Some(m) => m,
                    None => break,
                },
                _ = stream_stop2.notified() => {
                    while let Ok(m) = notif.try_recv() {
                        handle_agent_message(
                            m, &sink2, &client2, &server2, &task_id, &attempt_id, &sid,
                            autonomy, &acp2, &rate_limited2,
                        )
                        .await;
                    }
                    break;
                }
            };
            handle_agent_message(
                msg,
                &sink2,
                &client2,
                &server2,
                &task_id,
                &attempt_id,
                &sid,
                autonomy,
                &acp2,
                &rate_limited2,
            )
            .await;
        }
    });

    let acp3 = acp.clone();
    let mut prompt_text = assignment.prompt.clone();
    // Stage 20: a short role brief makes the specialization unambiguous even
    // to adapters that ignore AGENTGRID_SYSTEM_PROMPT.
    if let Some(role) = &assignment.role {
        prompt_text.push_str(&format!(
            "\n\n## Active role: {}\n{}\n",
            role.name,
            if role.read_only {
                "Read-only role: verify and report; do not edit source files."
            } else {
                "Implementation role: you may edit source files."
            }
        ));
    }
    // Stage 11 (CTX): append a repo context pack. An external indexer
    // (`AGENTGRID_CTX_BIN`) serves warm cache packs without re-indexing;
    // unset/missing/failing → Noop (empty body, agent proceeds pack-less).
    // The cache lives next to the artifact spool (node data dir).
    let ctx_cache = ctx::CtxCache::open(
        ctx::default_cache_dir(&cfg.artifact_spool_root),
        ctx::cache_quota_bytes(),
    );
    let ctx_noop = NoopContextProvider;
    let ctx_cached;
    let ctx_provider: &dyn agentgrid_common::ContextProvider =
        match ctx::ExternalContextProvider::from_env() {
            Some(ext) => {
                let version = ext.probe().unwrap_or_else(|| "unknown".to_string());
                let config_hash = ext.config_hash();
                tracing::info!(version = %version, "ctx indexer active");
                ctx_cached = ctx::CachedProvider::new(ext, ctx_cache, version, config_hash);
                &ctx_cached
            }
            None => &ctx_noop,
        };
    prompt_text.push_str(
        &compose_context_block(ctx_provider, assignment, &sink, ctx::ctx_budget_bytes()).await,
    );
    // Competitor-gap feature (project brain): append the repo's persistent
    // project memory (AGENTS-BRAIN.md) when present in the worktree.
    prompt_text.push_str(&compose_brain_block(ws_path).await);
    // Stage 9.2: append the operator-trusted skills discovered in this worktree
    // (fail-closed: untrusted skills are omitted, any lookup error = no block).
    // Enforcement goes beyond the prompt: an untrusted project SKILL.md is
    // invisible to the agent for the whole session, then restored by the
    // guard's Drop before the caller finalizes the worktree.
    let trusted_skills = skills::fetch_trusted_skill_names(client, &cfg.base()).await;
    let _skill_guard = skills::enforce_project_skill_trust(ws_path, &trusted_skills);
    prompt_text.push_str(&compose_skills_block(ws_path, &trusted_skills));
    let sid_prompt = session_id.clone();
    let mut prompt = tokio::spawn(async move {
        acp3.session_prompt(SessionPromptParams {
            session_id: sid_prompt,
            prompt: prompt_text,
        })
        .await
    });
    let cancel_client = client.clone();
    let cancel_url = format!(
        "{}/v1/node/attempts/{}/cancel",
        cfg.base(),
        assignment.attempt_id
    );
    let pid = child.id().unwrap_or(0);
    let timeout = Duration::from_secs(assignment.timeout_secs.max(1));
    // Per-task cost ceilings: poll the sink's accumulated adapter usage
    // alongside cancel/timeout. Without a configured budget this pends
    // forever (zero overhead); on breach the session dies like a cancel
    // but reports `budget_exceeded` (failed, not cancelled).
    let budget_hit = async {
        if !sink.has_budget() {
            std::future::pending::<()>().await;
        }
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if sink.budget_breach().is_some() {
                return;
            }
        }
    };
    tokio::pin!(budget_hit);
    let outcome = tokio::select! {
        res = &mut prompt => {
            // `prompt` is a JoinHandle<Result<Value, AcpError>>: a joined task
            // can still carry an RPC failure (transport closed mid-frame,
            // agent error, bad response). Reporting `Ok(join_result)` as
            // success made a crashed peer look like a completed attempt.
            let (success, error_code) = match res {
                Ok(Ok(_)) => (true, None),
                Ok(Err(e)) => {
                    let code = acp_error_code(&e);
                    tracing::error!(
                        attempt_id = %assignment.attempt_id,
                        error = code,
                        "ACP prompt failed"
                    );
                    (false, Some(format!("agent_error: {code}")))
                }
                Err(_) => (false, Some("agent_error: task_panicked".to_string())),
            };
            let rl = rate_limited.load(std::sync::atomic::Ordering::Relaxed);
            AcpResult {
                success,
                error_code,
                session_id: Some(session_id.clone()),
                rate_limited: rl,
            }
        }
        _ = wait_for_cancel(&assignment.attempt_id, cancel_client, cancel_url) => {
            // Ponytail: bound the session_cancel RPC so a process already
            // tearing down (or one that ignores session/cancel) can't park
            // drive_acp_session forever. The reap below still enforces
            // termination via signals.
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                acp.session_cancel(SessionCancelParams { session_id: session_id.clone() }),
            )
            .await;
            // Bound the reap for the same reason as the timeout branch.
            terminate_group(pid);
            // Audit ND-6: the kill above stops the `docker run` client, not
            // necessarily the container — remove it by name.
            sandbox::remove_sandbox_container(&assignment.attempt_id).await;
            let _ = tokio::time::timeout(
                Duration::from_secs(12),
                child.wait(),
            )
            .await;
            AcpResult { success: false, error_code: Some("cancelled".into()), session_id: Some(session_id.clone()), rate_limited: false }
        }
        reason = sink.run_limit((!assignment.monitor_managed).then_some(timeout), assignment.timeout_on_idle) => {
            terminate_group(pid);
            sandbox::remove_sandbox_container(&assignment.attempt_id).await;
            // Bound the reap so a child that ignores SIGTERM (or a pidfd that
            // never fires) can't park the session forever. terminate_group
            // escalates to SIGKILL after 10s, so allow a little slack.
            let _ = tokio::time::timeout(
                Duration::from_secs(15),
                child.wait(),
            )
            .await;
            AcpResult { success: false, error_code: Some(reason.into()), session_id: Some(session_id.clone()), rate_limited: false }
        }
        _ = &mut budget_hit => {
            let field = sink.budget_breach().unwrap_or("max_tokens");
            sink.emit_budget_exceeded_error(field).await;
            tracing::warn!(
                attempt_id = %assignment.attempt_id,
                field,
                "per-task cost ceiling breached; killing ACP session"
            );
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                acp.session_cancel(SessionCancelParams { session_id: session_id.clone() }),
            )
            .await;
            terminate_group(pid);
            sandbox::remove_sandbox_container(&assignment.attempt_id).await;
            let _ = tokio::time::timeout(
                Duration::from_secs(12),
                child.wait(),
            )
            .await;
            AcpResult { success: false, error_code: Some("budget_exceeded".into()), session_id: Some(session_id.clone()), rate_limited: false }
        }
    };
    // Let the stream task drain its queued trailing updates (bounded — a
    // permission answer stuck in flight cannot hold the teardown hostage;
    // the abort is the belt, not the mechanism).
    stream_stop.notify_waiters();
    let _ = tokio::time::timeout(Duration::from_secs(2), stream_task).await;
    flusher.abort();
    // Plan 6.3 (#534): report the ACP agent subprocess peak RSS, mirroring
    // the wrapper path (daemon RSS is already in the heartbeat).
    if let Some(payload) = crate::completion::child_peak_event(rss_before) {
        tracing::info!(
            attempt_id = %assignment.attempt_id,
            child_peak_rss_kb = payload.get("child_peak_rss_kb").and_then(|v| v.as_u64()),
            "agent subprocess peak RSS"
        );
        sink.push(agentgrid_common::EventKind::Log.to_event_type(), payload)
            .await;
    }
    // Per-task cost ceilings: the in-run poll above only fires when the adapter
    // reports usage *during* the run. A short single-step session reports its
    // usage as it exits, so the poll can never see that breach — it becomes
    // visible only now that the stream has drained. The spend did exceed the
    // ceiling the task declared, so reporting `success` would tell the operator
    // the budget held when it did not.
    let outcome = match (outcome.success, sink.budget_breach()) {
        (true, Some(field)) => {
            sink.emit_budget_exceeded_error(field).await;
            tracing::warn!(
                attempt_id = %assignment.attempt_id,
                field,
                "per-task cost ceiling breached after the session ended; marking the attempt over budget"
            );
            AcpResult {
                success: false,
                error_code: Some("budget_exceeded".into()),
                ..outcome
            }
        }
        _ => outcome,
    };
    Ok(outcome)
}

/// One ACP agent stream message: session/updates are mapped into the event
/// sink (and counted as adapter-originated), permission requests are
/// answered in place. Split out of the stream loop so the cooperative
/// shutdown drain can process queued messages without duplicating this
/// body.
#[allow(clippy::too_many_arguments)]
async fn handle_agent_message<R, W>(
    msg: Message,
    sink: &Arc<EventSink>,
    client: &reqwest::Client,
    server: &str,
    task_id: &str,
    attempt_id: &str,
    sid: &str,
    autonomy: AutonomyLevel,
    acp: &agentgrid_acp::AcpClient<R, W>,
    rate_limited: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    match msg {
        Message::Notification { params, .. } => {
            let upd = params.get("update").unwrap_or(&params);
            let env = map_session_update(sid, upd);
            // Plan 1.8 (#15): sniff provider rate-limit errors in the event
            // stream (type=error payload with 429 / rate limit / too many
            // requests / overloaded) — the ACP session may survive
            // them, but the attempt must rotate.
            if env.kind == EventKind::Error {
                let text = env.payload.to_string();
                let l = text.to_ascii_lowercase();
                if l.contains("429")
                    || l.contains("rate limit")
                    || l.contains("rate_limit")
                    || l.contains("too many requests")
                    || l.contains("overloaded")
                {
                    rate_limited.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
            sink.push(env.kind.to_event_type(), env.payload).await;
            sink.note_adapter_event();
        }
        Message::Request { id, method, params } if method == "session/request_permission" => {
            let allow = request_permission(
                client, server, task_id, attempt_id, sid, &params, autonomy, sink,
            )
            .await;
            let _ = acp.respond(id, allow).await;
        }
        _ => {}
    }
}

/// Stage 5/9.1: answer `session/request_permission`. First the builtin
/// command-policy provider classifies the requested command; an `Allow`
/// short-circuits (no operator round-trip), `Deny` is rejected outright, and
/// only `Ask` falls through to the durable operator approval flow below.
/// Fail-closed: any error or timeout denies.
///
/// The provider handles only Bash-style shell commands (the common ACP case,
/// `permission = {tool:"Bash", input:"<cmd>"}`); other tools always reach the
/// approval flow — see `enforcement_boundary` doc: a wrapper adapter without
/// structured tool calls cannot be fully intercepted.
#[allow(clippy::too_many_arguments)]
async fn request_permission(
    client: &reqwest::Client,
    server: &str,
    task_id: &str,
    attempt_id: &str,
    session_id: &str,
    permission: &Value,
    autonomy: AutonomyLevel,
    sink: &Arc<EventSink>,
) -> bool {
    // Stage 9.1 local short-circuit for Bash commands.
    if let Some(decision) = policy_decision(permission, autonomy) {
        sink.push(
            EventType::Status,
            json!({
                "kind": "permission_decision",
                "decision": decision.0,
                "risk_class": decision.1,
                "reason": decision.2,
                "source": "local_policy",
                "autonomy": autonomy,
            }),
        )
        .await;
        return decision.0 == PolicyDecision::Allow;
    }
    // Fall through: ask the operator via the durable approval flow.
    let create = client
        .post(format!("{server}/v1/tasks/{task_id}/approvals"))
        .json(&json!({ "attempt_id": attempt_id, "session_id": session_id, "permission": permission }))
        .send()
        .await;
    let id = match create {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(v) => v
                .get("id")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            Err(_) => return false,
        },
        _ => return false,
    };
    if id.is_empty() {
        return false;
    }
    for _ in 0..150 {
        tokio::time::sleep(Duration::from_secs(2)).await;
        match client
            .get(format!("{server}/v1/approvals/{id}"))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => match resp.json::<ApprovalView>().await {
                Ok(av) => match av.status {
                    ApprovalStatus::Allowed => return true,
                    ApprovalStatus::Pending => continue,
                    _ => return false,
                },
                Err(_) => return false,
            },
            _ => return false,
        }
    }
    false
}

/// Stage 9.1: evaluate a `session/request_permission` against the builtin
/// command policy. Returns `Some((decision, risk_class, reason))` only for a
/// definitive local `Allow`/`Deny` of a Bash-style shell command
/// (`{tool:"Bash", input:"<cmd>"}`); `Ask` and non-Bash tools return `None`
/// (→ approval flow, fail-closed to the operator).
fn policy_decision(
    permission: &Value,
    autonomy: AutonomyLevel,
) -> Option<(PolicyDecision, String, String)> {
    let tool = permission.get("tool").and_then(|v| v.as_str())?;
    if !tool.eq_ignore_ascii_case("bash") {
        return None;
    }
    let cmd = permission.get("input").and_then(|v| v.as_str())?;
    // Stage 9.1: an external provider (CodeAlive bash-guard / DCG) takes
    // precedence when AGENTGRID_POLICY_BINARY is set; otherwise the builtin.
    // Both are fail-closed to `Ask` on error → falls through to approval flow.
    let verdict = match std::env::var("AGENTGRID_POLICY_BINARY") {
        Ok(bin) => {
            let version = std::env::var("AGENTGRID_POLICY_VERSION").unwrap_or_default();
            let p = agentgrid_common::policy::ExternalPolicyProvider::new(bin, version);
            p.evaluate(cmd, "").ok()?
        }
        Err(_) => BuiltinPolicyProvider::new()
            .evaluate_with(autonomy, cmd, "")
            .ok()?,
    };
    // `Ask` is not a local decision: fall through to the operator approval flow.
    if verdict.decision == PolicyDecision::Ask {
        return None;
    }
    Some((
        verdict.decision,
        format!("{:?}", verdict.risk_class),
        verdict.reason,
    ))
}

// Plan 6.4 process topology: the daemon is I/O-light (heartbeat, poll,
// event ingest) — a couple of worker threads suffice and keep the idle
// footprint small. Blocking work (git, fs scans, spool reads) goes
// through spawn_blocking on a bounded pool. Env overrides for operators:
// AGENTGRID_TOKIO_WORKERS, AGENTGRID_TOKIO_BLOCKING.
fn tokio_runtime() -> tokio::runtime::Runtime {
    let workers = std::env::var("AGENTGRID_TOKIO_WORKERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2);
    let blocking = std::env::var("AGENTGRID_TOKIO_BLOCKING")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8);
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .max_blocking_threads(blocking)
        .enable_all()
        .build()
        .expect("tokio runtime")
}

/// `agentgrid-node-daemon probe …`
fn probe_main(args: &[String]) -> Result<()> {
    let Some(parsed) = probe::parse_args(args)? else {
        print!("{}", probe::USAGE);
        return Ok(());
    };
    let env = probe::EnvSnapshot::from_env();
    let parsed = probe::with_env_defaults(parsed, &env);
    let outcomes = tokio_runtime().block_on(probe::run(&parsed))?;
    if parsed.json {
        println!("{}", probe::render_json(&outcomes, &env));
    } else {
        print!("{}", probe::render_text(&outcomes, &env));
    }
    // Non-zero when anything failed: a probe that reports a dead control plane
    // and exits 0 is a probe no script can use. The report is already printed,
    // so the message only has to carry the count.
    let failed = outcomes.iter().filter(|o| !o.ok).count();
    if failed > 0 {
        anyhow::bail!("{failed} of {} check(s) failed", outcomes.len());
    }
    Ok(())
}

/// What the command line asks for.
///
/// Split out of [`main`] so it can be tested: the alternative is a test that
/// spawns the binary, and the failure mode this prevents is precisely a
/// *startup*, which a test process should never cause.
#[derive(Debug, PartialEq, Eq)]
enum Invocation {
    /// No arguments: run the agent. This is what systemd does.
    Daemon,
    /// `probe …` — its own argv, its own usage.
    Probe,
    Version,
    Help,
    /// An argument the daemon does not take.
    Unknown(String),
}

/// Classify the daemon's arguments.
///
/// Every argument is handled **before** any startup side effect, because the
/// daemon otherwise takes none: an unrecognised flag used to be ignored and the
/// daemon booted for real — probing adapters, pruning workspaces, creating the
/// data directory, then failing to enroll against `127.0.0.1:7800`. Two ways to
/// meet that by accident: a typo (`--enroll-token` instead of the environment
/// variable) and `--help`, which every operator tries first on a fresh host and
/// which is the one command that must never start anything.
///
/// `probe` wins over the flags below when it comes first, because `probe --help`
/// is the probe's help, not the daemon's.
fn classify(argv: &[String]) -> Invocation {
    if argv.first().map(String::as_str) == Some("probe") {
        return Invocation::Probe;
    }
    let mut version = false;
    for a in argv {
        match a.as_str() {
            "--version" | "-V" => version = true,
            "--help" | "-h" => return Invocation::Help,
            other => return Invocation::Unknown(other.to_string()),
        }
    }
    if version {
        Invocation::Version
    } else {
        Invocation::Daemon
    }
}

/// The daemon's own help. Short on purpose: the configuration is the
/// environment, and the one subcommand is the one worth naming.
const USAGE: &str = "\
agentgrid-node-daemon — the AgentGrid node agent

usage:
  agentgrid-node-daemon               run the agent (normally under systemd)
  agentgrid-node-daemon probe [opts]  check what THIS host can reach
  agentgrid-node-daemon --version
  agentgrid-node-daemon --help

The agent takes no arguments: it is configured by the environment
(AGENTGRID_SERVER, AGENTGRID_DATA_DIR, AGENTGRID_ENROLL_TOKEN, AGENTGRID_RELAY_*).
`probe` is the exception — it needs no credential, no enrollment and no root,
so it works on a host that has not joined yet:

  agentgrid-node-daemon probe --server https://cp.example.com \\
      --relay http://node-a.internal:7900 --gateway http://gw:7920

`agentgrid-node-daemon probe --help` lists the rest. See docs/agent-ops.md,
\"What can this host reach?\".
";

fn main() -> Result<()> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match classify(&argv) {
        // Reachability probe, dispatched before anything else — including the
        // root check. It is a read-only network diagnostic, it needs no
        // credential, and the moment it is most useful is *before* this host is
        // a node (choosing a relay for `ag nodes add --via`), which is also the
        // moment there is no service user to run it as.
        Invocation::Probe => return probe_main(&argv[1..]),
        // Hardening P2 item 30: the release smoke test invokes `--version` on
        // every published binary.
        Invocation::Version => {
            println!("agentgrid-node-daemon {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Invocation::Help => {
            print!("{USAGE}");
            return Ok(());
        }
        Invocation::Unknown(arg) => {
            anyhow::bail!(
                "unknown argument {arg:?}: the agent takes no arguments and is \
                 configured by the environment. Try --help, or \
                 `agentgrid-node-daemon probe --help` for the reachability check."
            );
        }
        Invocation::Daemon => {}
    }

    // A typo in AGENTGRID_ENV used to silently turn off the production
    // hardening (no-sandbox refusal, Secure cookies, a closed /metrics and
    // the weak-JWT-secret gate). Fail at boot before any subsystem starts.
    // --version/--help/probe return above and stay usable without a valid env.
    agentgrid_common::deploy_env_from_process().map_err(anyhow::Error::msg)?;

    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    // Stage 5.1: refuse to run as root unless explicitly allowed. (POSIX
    // only — Windows has no uid; a dev host never runs the daemon as a
    // service there anyway.)
    #[cfg(unix)]
    if unsafe { libc::getuid() } == 0 && std::env::var_os("AGENTGRID_ALLOW_ROOT").is_none() {
        anyhow::bail!("refusing to run as root; set AGENTGRID_ALLOW_ROOT=1 to override");
    }

    // Fail-closed gate on unsafe unattended mode: it disables the sandbox and
    // bypasses permission interception, so it must be explicitly acknowledged
    // or the daemon refuses to start.
    if agentgrid_adapters::unsafe_unattended_from_env() {
        if !agentgrid_adapters::unsafe_ack_from_env() {
            anyhow::bail!(
                "AGENTGRID_UNSAFE_UNATTENDED is set but AGENTGRID_I_UNDERSTAND_UNSAFE=1 is missing; \
                 unsafe mode runs without a sandbox and bypasses permissions — refusing to start"
            );
        }
        tracing::warn!(
            sandbox = ?sandbox::SandboxKind::from_env(),
            "UNSAFE UNATTENDED MODE ACTIVE: tool permissions are auto-approved inside the configured sandbox; \
             this node is flagged in the control plane"
        );
    }

    // Finding 16: a typo in AGENTGRID_SANDBOX used to mean "no sandbox" —
    // i.e. attempts running directly on the host. Unknown values are refused,
    // and production refuses to run with no sandbox at all.
    sandbox::check_startup_config(agentgrid_adapters::unsafe_unattended_from_env())?;

    tokio_runtime().block_on(amain())
}

/// Await Ctrl-C / SIGTERM. The caller drops the transport first (stopping
/// new assignments), then drains in-flight attempts and durable completions.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                let _ = sig.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

async fn amain() -> Result<()> {
    let mut cfg = config_from_env()?;
    for a in &cfg.adapters {
        let probe = if a.id == "zeroshot" {
            probe_cluster_adapter(&zeroshot::zeroshot_bin(), "docker").await
        } else {
            let bin = format!("adapter-{}", a.id.replace('_', "-"));
            probe_adapter(&bin).await
        };
        if probe.found {
            cfg.adapter_versions
                .insert(a.id.clone(), probe.version.clone());
            tracing::info!(adapter = %a.id, version = ?probe.version, "adapter detected");
        } else {
            cfg.adapter_versions.insert(a.id.clone(), None);
            tracing::warn!(
                adapter = %a.id,
                "adapter for {} not ready (missing runtime/binary or version mismatch); node will report degraded",
                a.id
            );
        }
        // Plan §25: smoke-test the adapter inside the sandbox image too — the
        // host probe proves nothing about what the container ships. Report
        // degraded (not fatal) when the image lacks the adapter.
        if matches!(cfg.sandbox, sandbox::SandboxKind::Docker) && a.id != "zeroshot" {
            let bin = format!("adapter-{}", a.id.replace('_', "-"));
            match sandbox::probe_adapter_in_sandbox(&bin).await {
                Ok(true) => tracing::info!(adapter = %a.id, "adapter present in sandbox image"),
                Ok(false) => {
                    cfg.adapter_versions.insert(a.id.clone(), None);
                    tracing::warn!(
                        adapter = %a.id, bin = %bin,
                        "adapter missing in sandbox image; node will report degraded"
                    );
                }
                Err(e) => tracing::warn!(
                    adapter = %a.id, error = %e,
                    "sandbox smoke test failed (runtime/image issue)"
                ),
            }
        }
    }
    // Stage 11 (CTX): capability probe for the external context indexer.
    // Informational only — attempts always fall back to pack-less on any
    // failure, so this never blocks startup.
    match ctx::ExternalContextProvider::from_env() {
        Some(ext) => match ext.probe() {
            Some(v) => tracing::info!(version = %v, "ctx context indexer ready"),
            None => tracing::warn!(
                bin = %ctx::ctx_bin().unwrap_or_default(),
                "ctx indexer configured but unavailable (missing binary or --version failed); attempts run pack-less"
            ),
        },
        None => tracing::debug!(
            "no ctx indexer configured (AGENTGRID_CTX_BIN unset); attempts run pack-less"
        ),
    }
    tokio::fs::create_dir_all(&cfg.workspace_root).await?;
    // Plan §25: verify the container runtime (version + daemon reachable)
    // when the sandbox is configured. Fails loud at startup so a broken
    // Docker/Podman setup never silently degrades into unsandboxed runs.
    if matches!(cfg.sandbox, sandbox::SandboxKind::Docker) {
        // Fail-closed: an unenforceable/malformed egress allowlist must stop
        // the daemon, never silently run with full egress.
        let net = std::env::var("AGENTGRID_SANDBOX_NETWORK").unwrap_or_else(|_| "none".to_string());
        sandbox::validate_network_mode(&net)?;
        match sandbox::probe_runtime_version().await {
            Ok(Some(v)) => tracing::info!(runtime = %v, "container runtime ready"),
            Ok(None) => tracing::warn!(
                "container runtime configured but unreachable (binary missing or daemon down); sandboxed runs will fail at spawn"
            ),
            Err(e) => tracing::warn!(error = %e, "container runtime probe failed"),
        }
    }
    // ADR 0022: bubblewrap is the backend for hosts with no container runtime
    // and no root. It needs only unprivileged user namespaces, so the probe
    // actually creates one — a kernel with `unprivileged_userns_clone=0` or a
    // seccomp policy blocking `unshare` fails here instead of on every attempt.
    // Fail-closed: an operator who asked for a sandbox must never silently get
    // none.
    if matches!(cfg.sandbox, sandbox::SandboxKind::Bwrap) {
        let net = std::env::var("AGENTGRID_SANDBOX_NETWORK").unwrap_or_else(|_| "none".to_string());
        sandbox::validate_network_mode(&net)?;
        match sandbox::probe_bwrap().await {
            Ok(Some(v)) => tracing::info!(runtime = %v, "bubblewrap ready"),
            Ok(None) => anyhow::bail!(
                "AGENTGRID_SANDBOX=bwrap but bwrap is not installed (apt install bubblewrap) — \
                 refusing to start rather than running attempts unsandboxed"
            ),
            Err(e) => {
                return Err(anyhow::anyhow!(
                    "AGENTGRID_SANDBOX=bwrap: namespace probe failed: {e:#}"
                ))
            }
        }
        #[cfg(unix)]
        if unsafe { libc::getuid() } == 0 && sandbox::run_as_spec().is_none() {
            tracing::warn!(
                "AGENTGRID_SANDBOX=bwrap on a root daemon: the namespaces still confine the \
                 agent (mount/pid/net/ipc), but bwrap does not drop privileges by itself — set \
                 AGENTGRID_RUN_AS_USER=<uid>[:<gid>] for uid separation"
            );
        }
    }
    // Plan 6.11: separate Unix user for the attempt subprocess. The spec is
    // validated for every backend; the native/systemd paths additionally need
    // privilege (`runuser`), so a non-root daemon with the var set refuses to
    // start instead of silently running the agent as the daemon user. The
    // docker path needs no privilege (`--user` is enforced by the runtime) and
    // the bwrap path maps the uid inside its own user namespace (`--uid`).
    if let Some(spec) = sandbox::run_as_spec() {
        match cfg.sandbox {
            sandbox::SandboxKind::Bwrap => sandbox::validate_bwrap_run_as(&spec)?,
            _ => sandbox::validate_run_as_user(&spec)?,
        }
        // No `runuser` without privilege (and none on Windows at all).
        #[cfg(unix)]
        let need_privilege = matches!(
            cfg.sandbox,
            sandbox::SandboxKind::None | sandbox::SandboxKind::Systemd
        ) && unsafe { libc::getuid() } != 0;
        #[cfg(not(unix))]
        let need_privilege = matches!(
            cfg.sandbox,
            sandbox::SandboxKind::None | sandbox::SandboxKind::Systemd
        );
        if need_privilege {
            anyhow::bail!(
                "AGENTGRID_RUN_AS_USER={spec} needs AGENTGRID_SANDBOX=docker or a Unix root \
                 daemon (AGENTGRID_ALLOW_ROOT=1): an unprivileged daemon cannot switch uid for \
                 native/systemd runs — refusing to start rather than running the \
                 agent as the daemon user"
            );
        }
        tracing::info!(run_as = %spec, "attempt subprocesses run as a separate Unix user");
    }
    // Stage 2.3: reclaim workspace dirs + worktree gitlinks a prior (killed)
    // run left behind. Default 24h retention; tune with
    // AGENTGRID_WORKSPACE_RETENTION_HOURS (0 disables pruning).
    let retention_h: u64 = std::env::var("AGENTGRID_WORKSPACE_RETENTION_HOURS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(24);
    if retention_h > 0 {
        let stats = tokio::task::spawn_blocking({
            let ws = cfg.workspace_root.clone();
            let repos = cfg.repository_root.clone();
            move || {
                git::prune_stale_workspaces(
                    &ws,
                    &repos,
                    std::time::Duration::from_secs(retention_h * 3600),
                )
            }
        })
        .await
        .ok();
        // Hardening P1 item 33/35: cleanup observability — log the prune
        // verdict so operators can see how much was reclaimed/quarantined.
        if let Some(stats) = stats {
            tracing::info!(
                pruned = stats.pruned,
                quarantined = stats.quarantined,
                worktrees_pruned = stats.worktrees_pruned,
                "stale workspace prune complete"
            );
        }
    }
    let cred = load_or_enroll(&cfg).await?;
    crate::config::stash_credential(&cred);
    sandbox::set_node_id(&cred.node_id);
    opencode_proxy::start().await?;

    // Peer relay (opt-in, `AGENTGRID_RELAY_LISTEN`): this node carries other
    // nodes' control-plane traffic, for peers that cannot reach the control
    // plane but can reach this host. Started before the transport so a peer
    // can already use it while this node is still enrolling. Fatal on a bad
    // config or a busy port — the operator asked for a relay, and one that
    // silently never ran breaks peers hours later instead of now.
    if let Some(relay_cfg) = relay::RelayConfig::from_env()? {
        relay::start(&cfg, relay_cfg).await?;
    }

    // Feature "opencode profiles": initial application at startup, so a node
    // that came online during a CP outage converges to the profiled state.
    // Errors are logged, never fatal — the node still needs to run.
    {
        let cfg_init = cfg.clone();
        let cred_init = cred.clone();
        let client_init = io::daemon_http_client()?;
        tokio::spawn(async move {
            if let Err(e) = crate::opencode_config::pull_and_apply(
                &cfg_init,
                &client_init,
                &cred_init,
                "startup",
                None,
            )
            .await
            {
                tracing::warn!("startup opencode-config sync failed: {e}");
            }
        });
    }
    // Feature "opencode profiles": interval pull — OFF by default
    // (`AGENTGRID_CONFIG_PULL_INTERVAL_SECS=0` or unset). Only for paranoid
    // deploys that want the node to re-converge even when the WS push channel
    // is healthy but the operator distrusts its delivery (e.g. aggressive proxy
    // in front of the CP). Constant: when enabled, ticks every N seconds and
    // applies iff the on-disk hash drifted.
    if let Ok(ivstr) = std::env::var("AGENTGRID_CONFIG_PULL_INTERVAL_SECS") {
        if let Ok(secs) = ivstr.parse::<u64>() {
            if secs >= 30 {
                let cfg_i = cfg.clone();
                // The credential is refreshed per tick via process_credential —
                // enrol-side restores after a CP restart deliver a fresh bearer
                // without restarting the daemon.
                let client_i = io::daemon_http_client()?;
                tracing::info!(
                    interval_secs = secs,
                    "opencode-config interval pull enabled"
                );
                tokio::spawn(async move {
                    let mut tick = tokio::time::interval(tokio::time::Duration::from_secs(secs));
                    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    loop {
                        tick.tick().await;
                        if let Some(cred) = crate::config::process_credential() {
                            if let Err(e) = crate::opencode_config::pull_and_apply(
                                &cfg_i, &client_i, &cred, "interval", None,
                            )
                            .await
                            {
                                tracing::warn!("interval opencode-config pull failed: {e}");
                            }
                        }
                    }
                });
            } else if secs > 0 {
                tracing::warn!(
                    "AGENTGRID_CONFIG_PULL_INTERVAL_SECS pinned below 30 s — ignored (guard rail)"
                );
            }
        }
    }
    // Plan §25: a hard-crashed daemon can strand attached containers; clean
    // this daemon's orphans before polling so slots aren't leaked.
    if matches!(cfg.sandbox, sandbox::SandboxKind::Docker) {
        sandbox::cleanup_orphan_containers().await;
    }
    // Plan 6.11: same sweep for systemd transient scopes — a SIGKILLed
    // daemon leaves `agentgrid-scope-*` units registered in the user
    // manager; stop them so stale scopes don't hold TasksMax slots. The
    // probe doubles as fail-loud startup validation: a configured scope
    // backend on a host without a reachable user manager reports the
    // misconfiguration immediately (scope attempts would fail at spawn).
    if matches!(cfg.sandbox, sandbox::SandboxKind::Systemd) {
        match sandbox::probe_systemd_scope().await {
            Some(v) => tracing::info!(systemd = %v, "systemd scope backend ready"),
            None => tracing::warn!(
                "AGENTGRID_SANDBOX=systemd but the user manager is not reachable \
                 (no systemd-run / no user session / no cgroups v2); sandboxed \
                 runs will fail at spawn"
            ),
        }
        sandbox::cleanup_orphan_scopes().await;
    }
    tracing::info!(
        node_id = %cred.node_id,
        server = %cfg.base(),
        adapters = ?cfg.adapters,
        "node daemon starting"
    );
    // ADR 0029: "which entries are still plain `env`" has to be answerable
    // without reading the unit file, because that is the difference between a
    // key in the sandbox and a capability in the sandbox. Names and routes are
    // not secrets (a route is a name the gateway already knows), so they can be
    // logged; values never are, and are not read here.
    if cfg.gateway_env.is_empty() && cfg.exchange_env.is_empty() {
        if cfg.adapter_env.is_empty() {
            tracing::info!("no adapter env entries");
        } else {
            tracing::warn!(
                entries = cfg.adapter_env.len(),
                names = ?cfg.adapter_env.iter().map(|(k, _)| k).collect::<Vec<_>>(),
                "every AGENTGRID_ADAPTER_ENV entry is delivered as a plain value: the \
                 agent can read these (T13a). Write them `NAME@gateway=<route>` with \
                 AGENTGRID_CRED_GATEWAY_URL set to keep the keys out of the sandbox"
            );
        }
    } else {
        tracing::info!(
            gateway_delivered = ?cfg
                .gateway_env
                .iter()
                .map(|(k, route)| format!("{k}->{route}"))
                .collect::<Vec<_>>(),
            exchanged = ?cfg
                .exchange_env
                .iter()
                .map(|(k, route)| format!("{k}->{route}"))
                .collect::<Vec<_>>(),
            plain = ?cfg.adapter_env.iter().map(|(k, _)| k).collect::<Vec<_>>(),
            "adapter env delivery"
        );
    }
    let transport = coordinator::run_transport(cfg.clone(), cred.clone());
    tokio::pin!(transport);
    tokio::select! {
        result = &mut transport => result,
        _ = shutdown_signal() => {
            tracing::info!("shutdown requested; draining in-flight attempts");
            coordinator::graceful_drain(&cfg, &cred).await;
            Ok(())
        }
    }
}

/// Serializes every test that mutates process-global env used to locate or
/// configure spawned children (`PATH` for adapter binaries, `HOME`,
/// `AG_FAKE_*`). Per-module locks were not enough: the ACPE tests prepending
/// their fixture dir to `PATH` could drop the ws tests' `adapter-mock` off
/// `PATH` mid-spawn (nightly stress 40475001835 / 40075910072).
///
/// Every user of it is `#[cfg(unix)]` (the process-level adapter fixtures are
/// POSIX), so it is gated the same way — otherwise an off-unix `cargo clippy
/// --all-targets` reports it as dead code.
#[cfg(all(test, unix))]
pub(crate) static TEST_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(test)]
#[path = "main_tests.rs"]
mod main_tests;
