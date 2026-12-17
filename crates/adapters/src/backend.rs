//! Execution backend contract (Stage 3.2).
//!
//! An `ExecutionBackend` knows how to spawn one attempt's agent process. The
//! first and only implementation is [`ProcessBackend`] — the existing native
//! subprocess-in-a-worktree model. The trait exists so a conformance suite can
//! drive adapters through one normalized `spawn` call and so future backends
//! (container, ACP) can be dropped in without touching the node daemon.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::{Child, ChildStderr, ChildStdout, Command};

/// Toolchain bin directories installed under a user's home or system paths.
/// The daemon may be started from a minimal shell, so these are not in its
/// PATH even though the languages are installed on the node.
fn toolchain_dirs(home: &str) -> Vec<String> {
    let mut out = Vec::new();
    if !home.is_empty() {
        for dir in [
            format!("{home}/.cargo/bin"),
            format!("{home}/.local/bin"),
            format!("{home}/.pyenv/shims"),
            format!("{home}/.rbenv/shims"),
            format!("{home}/go/bin"),
            format!("{home}/.volta/bin"),
            format!("{home}/.local/share/mise/shims"),
        ] {
            if Path::new(&dir).is_dir() {
                out.push(dir);
            }
        }
        let mut nvm: Vec<String> = std::fs::read_dir(Path::new(home).join(".nvm/versions/node"))
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.path().join("bin"))
                    .filter(|p| p.is_dir())
                    .map(|p| p.to_string_lossy().to_string())
                    .collect()
            })
            .unwrap_or_default();
        nvm.sort();
        out.extend(nvm);
    }
    for dir in ["/usr/local/cargo/bin", "/usr/local/go/bin"] {
        if Path::new(dir).is_dir() {
            out.push(dir.to_string());
        }
    }
    out
}

/// Agent subprocesses get a cleared env (no daemon secrets). Keep the daemon
/// PATH and add the language toolchains installed on the node, so a tester can
/// run `cargo`, `node`, `python`, `go`, etc. in any project.
fn child_path(daemon_path: &str, home: &str) -> String {
    let mut dirs: Vec<String> = daemon_path
        .split(':')
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect();
    for dir in toolchain_dirs(home) {
        if !dirs.iter().any(|d| d == &dir) {
            dirs.push(dir);
        }
    }
    dirs.join(":")
}

/// Inputs needed to spawn one attempt's agent process.
pub struct SpawnRequest {
    pub bin: String,
    /// Optional args to insert before the adapter's `--prompt <prompt>` args.
    /// Stage 11.2 / line 358: used to route the legacy wrapper-binary path
    /// through `sandbox_command` (e.g. Docker: `docker run --rm -i -v …`).
    /// Empty → no sandbox passthrough, matching prior behaviour.
    pub sandbox_prefix_args: Vec<String>,
    pub prompt: String,
    /// Extra args after `--prompt <prompt>` (hardening P1 item 27: used by
    /// tests to run `sh -c …`; production passes empty).
    pub extra_args: Vec<String>,
    /// Skip the automatic `--prompt <prompt>` argument (hardening P1 item 27:
    /// lets the backend launch a raw command line, e.g. `sh -c …`, for
    /// non-adapter subprocesses and tests). Production adapter runs keep
    /// `false` (the adapter contract expects `--prompt`).
    pub raw_args: bool,
    pub workdir: PathBuf,
    pub attempt_id: String,
    pub timeout: Duration,
    pub env: Vec<(String, String)>,
    /// Env-var names to remove from the child even if the spawning process
    /// inherits them (hardening P0/P1 item 5: strip `AGENTGRID_UNSAFE_UNATTENDED`
    /// when the agent is unsandboxed). `cmd.env_remove(name)` per entry keeps
    /// the inherited parent env honest.
    pub env_remove: Vec<String>,
    /// Stage 12: optional resource limits the backend should apply if it can.
    /// A backend that cannot enforce a limit (e.g. `ProcessBackend` without a
    /// cgroup scope) reports [`BackendProcess::enforced_limits`] = `false` so
    /// profiles honestly reflect the isolation level.
    pub limits: ResourceLimits,
}

/// Resource ceiling an attempt's agent must not exceed (Stage 12). Maps to
/// cgroups v2 / systemd transient scope knobs on Linux; other backends apply
/// what they can and claim only that.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResourceLimits {
    /// Max RSS in bytes (systemd `MemoryMax=` / cgroup `memory.max`).
    pub memory_max: Option<u64>,
    /// CPU quota as a percentage of one core (systemd `CPUQuota=`; 200 = 2 cores).
    pub cpu_quota_percent: Option<u32>,
    /// Max tasks (PIDs) in the cgroup (systemd `TasksMax=`).
    pub tasks_max: Option<u32>,
}

/// Why an attempt's agent terminated, as classified by the backend (Stage 12).
/// Lets the node map an exit to an `error_code` (`resource_limit` for a hit
/// ceiling) without each backend re-implementing the heuristic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendOutcome {
    /// Exited normally (success is the caller's job).
    Exited { code: Option<i32> },
    /// Killed by `signal` (e.g. SIGTERM/SIGKILL from cancel or timeout).
    Killed { signal: i32 },
    /// A resource ceiling was hit (OOM, task limit). Node → `resource_limit`.
    ResourceLimit { reason: String },
}

/// A running agent process: its stdout/stderr streams (for event streaming)
/// plus enough to cancel (pid) and collect (child handle). The node daemon
/// owns the rest of the lifecycle (stream/collect/cancel) against this handle.
pub struct BackendProcess {
    pub child: Child,
    pub stdout: ChildStdout,
    pub stderr: ChildStderr,
    pub pid: u32,
    pub timeout: Duration,
    /// Whether the backend actually enforced [`SpawnRequest::limits`]. A native
    /// `ProcessBackend` reports `false` (no cgroup); a cgroup/container backend
    /// reports `true`. Profiles use this to refuse a strict run on a backend
    /// that can't enforce.
    pub enforced_limits: bool,
}

/// Classify a child's raw exit status into a [`BackendOutcome`]. Used by every
/// backend; Linux backends additionally set `ResourceLimit` when the cgroup
/// reports an OOM kill, but the signal path is shared.
pub fn classify_exit(status: std::process::ExitStatus) -> BackendOutcome {
    if let Some(code) = status.code() {
        return BackendOutcome::Exited { code: Some(code) };
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            // SIGKILL is the common OOM-killer signal; a cgroup-aware backend
            // upgrades this to ResourceLimit when it can prove the limit fired.
            return BackendOutcome::Killed { signal: sig };
        }
    }
    BackendOutcome::Exited { code: None }
}

impl BackendOutcome {
    /// Map an outcome to the control-plane `error_code` string. `None` = no
    /// error (success path); a backend that proved a resource ceiling hit yields
    /// `resource_limit` (Stage 12).
    pub fn error_code(&self) -> Option<String> {
        match self {
            BackendOutcome::Exited { code: Some(0) } => None,
            BackendOutcome::Exited { code: Some(c) } => Some(format!("agent_failed:exit {c}")),
            BackendOutcome::Exited { code: None } => Some("agent_failed".into()),
            BackendOutcome::Killed { signal } => Some(format!("agent_failed:killed by {signal}")),
            BackendOutcome::ResourceLimit { reason } => Some(format!("resource_limit:{reason}")),
        }
    }
}

/// Contract for spawning an attempt's agent process (Stage 3.2).
pub trait ExecutionBackend {
    /// Spawn the adapter binary. Returns the running process, or an `io::Error`
    /// if the binary cannot be started.
    fn spawn(&self, req: SpawnRequest) -> std::io::Result<BackendProcess>;
}

/// Native subprocess backend: launches `bin --prompt <prompt>` in `workdir` as
/// its own process group, forwarding `AGENTGRID_ATTEMPT_ID` and any env.
pub struct ProcessBackend;

impl ExecutionBackend for ProcessBackend {
    fn spawn(&self, req: SpawnRequest) -> std::io::Result<BackendProcess> {
        let mut cmd = Command::new(&req.bin);
        // Stage 11.2 / line 358: route the legacy wrapper-binary path through
        // the sandbox (e.g. Docker) when the node supplied prefix args; empty
        // → passthrough as before.
        cmd.args(&req.sandbox_prefix_args);
        if !req.raw_args {
            cmd.arg("--prompt").arg(&req.prompt);
        }
        cmd.args(&req.extra_args);
        cmd.current_dir(&req.workdir);
        // Hardening P1 item 27: do NOT inherit the daemon's full environment —
        // it can carry node credentials / API keys / AGENTGRID_SECRETS that the
        // adapter must never see. Start from a clean env: PATH + HOME (so
        // exec/lookup works), the explicit allowlist, and the attempt id.
        cmd.env_clear();
        let home = std::env::var("HOME").unwrap_or_default();
        if let Ok(path) = std::env::var("PATH") {
            cmd.env("PATH", child_path(&path, &home));
        }
        if !home.is_empty() {
            cmd.env("HOME", &home);
        }
        cmd.env("AGENTGRID_ATTEMPT_ID", &req.attempt_id);
        for (k, v) in &req.env {
            cmd.env(k, v);
        }
        for k in &req.env_remove {
            cmd.env_remove(k);
        }
        // Separate process group so a cancel can SIGTERM the whole tree.
        // Unix-only: `process_group` is a POSIX API; on Windows there is no
        // process-group kill (the daemon cancel path degrades to killing
        // just the direct child, which is the pre-existing behaviour on
        // every non-unix node anyway).
        #[cfg(unix)]
        cmd.process_group(0);
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());
        let mut child = cmd.spawn()?;
        let pid = child.id().unwrap_or(0);
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        Ok(BackendProcess {
            child,
            stdout,
            stderr,
            pid,
            timeout: req.timeout,
            enforced_limits: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn child_path_keeps_daemon_path_and_adds_cargo_bin() {
        let home = std::env::temp_dir().join(format!(
            "ag-child-path-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cargo_bin = home.join(".cargo/bin");
        let local_bin = home.join(".local/bin");
        let nvm_bin = home.join(".nvm/versions/node/v22.0.0/bin");
        for dir in [&cargo_bin, &local_bin, &nvm_bin] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let home_s = home.to_string_lossy().to_string();
        let cargo_s = cargo_bin.to_string_lossy().to_string();
        let local_s = local_bin.to_string_lossy().to_string();
        let nvm_s = nvm_bin.to_string_lossy().to_string();

        let base = "/usr/bin:/bin";
        let got = child_path(base, &home_s);
        assert!(got.starts_with(base), "daemon PATH must be preserved");
        assert!(got.contains(&cargo_s), "cargo bin must be visible to agents");
        assert!(got.contains(&local_s), "python/user scripts must be visible");
        assert!(got.contains(&nvm_s), "node toolchain must be visible");
        // No duplicate when the daemon already has it.
        let with = format!("{base}:{cargo_s}");
        assert_eq!(child_path(&with, &home_s).matches(&cargo_s).count(), 1);
        std::fs::remove_dir_all(&home).ok();
    }

    /// Platform truth command: `cmd /C rem` on Windows, `true` on unix.
    fn truth() -> &'static str {
        if cfg!(windows) {
            "cmd"
        } else {
            "true"
        }
    }

    fn truth_args() -> Vec<String> {
        if cfg!(windows) {
            vec!["/C".into(), "rem".into()]
        } else {
            vec![]
        }
    }

    /// Platform falsy command: exits non-zero on every host.
    fn falsy() -> &'static str {
        if cfg!(windows) {
            "cmd"
        } else {
            "false"
        }
    }

    fn falsy_args() -> Vec<String> {
        if cfg!(windows) {
            vec!["/C".into(), "exit".into(), "1".into()]
        } else {
            vec![]
        }
    }

    fn req(bin: &str) -> SpawnRequest {
        SpawnRequest {
            bin: bin.into(),
            sandbox_prefix_args: vec![],
            prompt: "ignored".into(),
            extra_args: vec![],
            raw_args: false,
            workdir: std::env::temp_dir(),
            attempt_id: "t".into(),
            timeout: Duration::from_secs(5),
            env: vec![],
            env_remove: vec![],
            limits: ResourceLimits::default(),
        }
    }

    #[tokio::test]
    async fn spawn_runs_process_and_collects_exit() {
        let mut r = req(truth());
        r.extra_args = truth_args();
        let mut bp = ProcessBackend.spawn(r).unwrap();
        assert!(bp.child.wait().await.unwrap().success());
    }

    #[tokio::test]
    async fn spawn_failure_is_reported() {
        let mut r = req(falsy());
        r.extra_args = falsy_args();
        let mut bp = ProcessBackend.spawn(r).unwrap();
        assert!(!bp.child.wait().await.unwrap().success());
    }

    #[tokio::test]
    async fn spawn_missing_binary_errors() {
        assert!(ProcessBackend
            .spawn(req("/no/such/adapter-binary"))
            .is_err());
    }

    #[tokio::test]
    async fn process_backend_does_not_enforce_limits() {
        // ProcessBackend has no cgroup; it must admit enforced_limits=false so
        // profiles honestly refuse a strict run (Stage 12 capability-honesty).
        let mut r = req(truth());
        r.extra_args = truth_args();
        let mut bp = ProcessBackend.spawn(r).unwrap();
        assert!(!bp.enforced_limits);
        let _ = bp.child.wait().await;
    }

    /// Hardening P1 item 27: the child must NOT inherit the daemon's full
    /// environment. A secret set in the parent env stays invisible to the
    /// adapter unless explicitly allowlisted.
    /// (Unix-only: asserts via `sh -c printf` in the child.)
    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_does_not_inherit_daemon_env() {
        std::env::set_var("AGENTGRID_TEST_DAEMON_SECRET", "shh");
        let mut r = req("sh");
        r.raw_args = true;
        r.extra_args = vec![
            "-c".into(),
            "printf '%s' \"$AGENTGRID_TEST_DAEMON_SECRET\"".into(),
        ];
        let mut bp = ProcessBackend.spawn(r).unwrap();
        use tokio::io::AsyncReadExt;
        let mut out = String::new();
        bp.stdout.read_to_string(&mut out).await.unwrap();
        bp.child.wait().await.unwrap();
        std::env::remove_var("AGENTGRID_TEST_DAEMON_SECRET");
        assert!(out.is_empty(), "daemon env leaked to child: {out:?}");

        // An explicitly allowlisted var IS forwarded.
        std::env::set_var("AGENTGRID_TEST_DAEMON_SECRET", "shh");
        let mut r2 = req("sh");
        r2.raw_args = true;
        r2.extra_args = vec![
            "-c".into(),
            "printf '%s' \"$AGENTGRID_TEST_DAEMON_SECRET\"".into(),
        ];
        r2.env = vec![("AGENTGRID_TEST_DAEMON_SECRET".into(), "ok".into())];
        let mut bp2 = ProcessBackend.spawn(r2).unwrap();
        let mut out2 = String::new();
        bp2.stdout.read_to_string(&mut out2).await.unwrap();
        bp2.child.wait().await.unwrap();
        std::env::remove_var("AGENTGRID_TEST_DAEMON_SECRET");
        assert_eq!(out2, "ok", "allowlisted env forwarded");
    }

    #[test]
    fn classify_exit_maps_cleanup() {
        // Normal exit → Exited with the code.
        let mut t = std::process::Command::new(truth());
        t.args(truth_args());
        let s = t.status().unwrap();
        assert!(matches!(
            classify_exit(s),
            BackendOutcome::Exited { code: Some(0) }
        ));
        // Non-zero exit is still Exited (not Killed).
        let mut f = std::process::Command::new(falsy());
        f.args(falsy_args());
        let s = f.status().unwrap();
        assert!(matches!(classify_exit(s), BackendOutcome::Exited { code: Some(c) } if c != 0));
    }

    #[test]
    fn outcome_error_code_distinguishes_resource_limit() {
        // Success → no error code.
        assert_eq!(BackendOutcome::Exited { code: Some(0) }.error_code(), None);
        // Resource limit → error_code starts with resource_limit (:reason).
        let out = BackendOutcome::ResourceLimit {
            reason: "oom".into(),
        }
        .error_code();
        assert!(out.as_deref().unwrap().starts_with("resource_limit"));
        // A plain crash stays agent_failed, not resource_limit.
        assert!(BackendOutcome::Exited { code: Some(127) }
            .error_code()
            .as_deref()
            .unwrap()
            .contains("agent_failed"));
    }
}
