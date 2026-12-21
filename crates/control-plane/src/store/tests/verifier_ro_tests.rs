//! verifier_ro_tests store tests.

use super::*;

use super::*;
use agentgrid_common::{CreateTaskRequest, EnrollRequest, WorkflowRole, WorkflowStep};

fn step(id: &str, deps: &[&str], role: WorkflowRole) -> WorkflowStep {
    WorkflowStep {
        id: id.into(),
        prompt: format!("do {id}"),
        depends_on: deps.iter().map(|s| s.to_string()).collect(),
        role,
        adapter: None,
        requested_node_id: None,
        base_commit: None,
        retryable: None,
        max_attempts: None,
        expandable: None,
    }
}

#[tokio::test]
async fn verifier_assignment_is_read_only() {
    // Plan 2.4 (#22a): a workflow step with `role: verifier` assigns the
    // task to the node with `read_only = true`, so the node bind-mounts
    // the worktree `:ro`.
    std::env::set_var("AGENTGRID_DISK_CRITICAL_MB", "0");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("ag-vro-{nanos}.db"));
    let _ = std::fs::remove_file(&path);
    let s = Store::open(path.to_str().unwrap()).await.unwrap();

    let (token, _) = s.create_enrollment_token().await.unwrap();
    let node = EnrollRequest {
        token,
        name: "n1".into(),
        adapters: vec!["mock".into()],
        repositories: vec!["*".into()],
        max_concurrency: 4,
        agent_version: "test".into(),
        protocol_version: None,
        permission_interception: "wrapper".into(),
        public_key: None,
    };
    let node_id = s.enroll_node(&node).await.unwrap().expect("enroll").node_id;

    let steps = vec![
        step("w", &[], WorkflowRole::Worker),
        step("v", &["w"], WorkflowRole::Verifier),
    ];
    let tpl = s
        .create_workflow_template("x", &steps, &None)
        .await
        .unwrap();
    let run = s
        .create_workflow_run(&tpl.id, None, Some("demo"), None)
        .await
        .unwrap();
    let _ = s.tick_workflow_run(&run.id).await.unwrap();

    // Worker assigns first; NOT read-only.
    let worker = s
        .try_assign(&node_id)
        .await
        .unwrap()
        .expect("worker assign");
    assert!(!worker.read_only, "worker assignment is NOT read-only");
    s.ack_attempt(&worker.attempt_id).await.unwrap();
    s.complete_attempt(
        &worker.attempt_id,
        &agentgrid_common::CompleteAttemptRequest {
            exit_code: 0,
            commit_sha: None,
            error_code: None,
            resolved_base_sha: None,
            remote_head_at_start: None,
            remote_head_at_finish: None,
            acp_session_id: None,
            plan: None,
            provenance: None,
            pending_artifacts: vec![],
            validation_rounds: 0,
        },
    )
    .await
    .unwrap();
    let _ = s.tick_workflow_run(&run.id).await.unwrap();

    // The verifier step task now assigns read-only.
    let verifier = s
        .try_assign(&node_id)
        .await
        .unwrap()
        .expect("verifier assign");
    assert!(verifier.read_only, "verifier assignment must be read-only");
}

#[tokio::test]
async fn workflow_role_travels_in_assignment() {
    // Stage 10: the owning workflow role rides the assignment so cluster
    // executors can select the executor/verifier side; direct tasks carry
    // None.
    std::env::set_var("AGENTGRID_DISK_CRITICAL_MB", "0");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("ag-wrole-{nanos}.db"));
    let _ = std::fs::remove_file(&path);
    let s = Store::open(path.to_str().unwrap()).await.unwrap();

    let (token, _) = s.create_enrollment_token().await.unwrap();
    let node = EnrollRequest {
        token,
        name: "n1".into(),
        adapters: vec!["mock".into()],
        repositories: vec!["*".into()],
        max_concurrency: 4,
        agent_version: "test".into(),
        protocol_version: None,
        permission_interception: "wrapper".into(),
        public_key: None,
    };
    let node_id = s.enroll_node(&node).await.unwrap().expect("enroll").node_id;

    let steps = vec![
        step("w", &[], WorkflowRole::Worker),
        step("v", &["w"], WorkflowRole::Verifier),
    ];
    let tpl = s
        .create_workflow_template("x", &steps, &None)
        .await
        .unwrap();
    let run = s
        .create_workflow_run(&tpl.id, None, Some("demo"), None)
        .await
        .unwrap();
    let _ = s.tick_workflow_run(&run.id).await.unwrap();

    let worker = s
        .try_assign(&node_id)
        .await
        .unwrap()
        .expect("worker assign");
    assert_eq!(worker.workflow_role.as_deref(), Some("worker"));
    s.ack_attempt(&worker.attempt_id).await.unwrap();
    s.complete_attempt(
        &worker.attempt_id,
        &agentgrid_common::CompleteAttemptRequest {
            exit_code: 0,
            commit_sha: None,
            error_code: None,
            resolved_base_sha: None,
            remote_head_at_start: None,
            remote_head_at_finish: None,
            acp_session_id: None,
            plan: None,
            provenance: None,
            pending_artifacts: vec![],
            validation_rounds: 0,
        },
    )
    .await
    .unwrap();
    let _ = s.tick_workflow_run(&run.id).await.unwrap();

    let verifier = s
        .try_assign(&node_id)
        .await
        .unwrap()
        .expect("verifier assign");
    assert_eq!(verifier.workflow_role.as_deref(), Some("verifier"));

    // A direct (non-workflow) task carries no role (only queued task
    // left — the verifier attempt is still live but already assigned).
    let direct = s
        .create_task(&CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            prompt: "direct".into(),
            repository: "*".into(),
            adapter: "mock".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let d = s
        .try_assign(&node_id)
        .await
        .unwrap()
        .expect("direct assign");
    assert_eq!(d.task_id, direct.id);
    assert_eq!(d.workflow_role, None);
}

#[tokio::test]
async fn auto_approve_plan_expands_without_human() {
    // Project assembly: a run created with auto_approve_plan skips the
    // PlanReady human pause — the next tick expands a parseable plan.
    // A run without the flag stays PlanReady (manual approval path).
    use agentgrid_common::{CompleteAttemptRequest, CreateWorkflowRunRequest, WorkflowRunStatus};
    std::env::set_var("AGENTGRID_DISK_CRITICAL_MB", "0");
    async fn harness(auto: bool) -> (Store, String, String) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("ag-auto-{nanos}-{auto}.db"));
        let _ = std::fs::remove_file(&path);
        let s = Store::open(path.to_str().unwrap()).await.unwrap();
        let (token, _) = s.create_enrollment_token().await.unwrap();
        let node = EnrollRequest {
            token,
            name: "n1".into(),
            adapters: vec!["mock".into()],
            repositories: vec!["*".into()],
            max_concurrency: 4,
            agent_version: "test".into(),
            protocol_version: None,
            permission_interception: "wrapper".into(),
            public_key: None,
        };
        let node_id = s.enroll_node(&node).await.unwrap().expect("enroll").node_id;
        let arch = WorkflowStep {
            id: "arch".into(),
            prompt: "plan it".into(),
            depends_on: vec![],
            role: WorkflowRole::Architect,
            adapter: None,
            requested_node_id: None,
            base_commit: None,
            retryable: None,
            max_attempts: None,
            expandable: Some(true),
        };
        let tpl = s
            .create_workflow_template("auto-tpl", &[arch], &None)
            .await
            .unwrap();
        let run = s
            .create_workflow_run_full(
                &tpl.id,
                &CreateWorkflowRunRequest {
                    auto_approve_plan: auto,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        // Drive the architect step to success with a machine plan.
        let _ = s.tick_workflow_run(&run.id).await.unwrap();
        let a = s.try_assign(&node_id).await.unwrap().expect("arch assign");
        s.ack_attempt(&a.attempt_id).await.unwrap();
        s.complete_attempt(
            &a.attempt_id,
            &CompleteAttemptRequest {
                exit_code: 0,
                commit_sha: None,
                error_code: None,
                resolved_base_sha: None,
                remote_head_at_start: None,
                remote_head_at_finish: None,
                acp_session_id: None,
                plan: Some(
                    "- id: w1\n  prompt: do one\n- id: w2\n  prompt: do two\n  depends_on: [w1]\n"
                        .into(),
                ),
                provenance: None,
                pending_artifacts: vec![],
                validation_rounds: 0,
            },
        )
        .await
        .unwrap();
        (s, run.id, node_id)
    }

    // Without the flag: PlanReady and stuck there across ticks.
    let (s, run_id, _) = harness(false).await;
    let _ = s.tick_workflow_run(&run_id).await.unwrap();
    let run = s.get_workflow_run(&run_id).await.unwrap().unwrap();
    assert_eq!(run.status, WorkflowRunStatus::PlanReady);
    let _ = s.tick_workflow_run(&run_id).await.unwrap();
    let run = s.get_workflow_run(&run_id).await.unwrap().unwrap();
    assert_eq!(
        run.status,
        WorkflowRunStatus::PlanReady,
        "manual path waits"
    );

    // Auto-approval expands immediately so a gateway poll cannot report
    // PlanReady as a request for manual approval. Activation follows next tick.
    let (s, run_id, node_id) = harness(true).await;
    let _ = s.tick_workflow_run(&run_id).await.unwrap();
    let expanded = s.get_workflow_run(&run_id).await.unwrap().unwrap();
    assert_eq!(expanded.status, WorkflowRunStatus::Running);
    assert_eq!(s.get_workflow_run_steps(&run_id).await.unwrap().len(), 3);
    let _ = s.tick_workflow_run(&run_id).await.unwrap();
    let run = s.get_workflow_run(&run_id).await.unwrap().unwrap();
    assert_eq!(
        run.status,
        WorkflowRunStatus::Running,
        "auto-approve must resume, not pause"
    );
    let steps = s.get_workflow_run_steps(&run_id).await.unwrap();
    assert!(
        steps.iter().any(|x| x.step_id == "w1") && steps.iter().any(|x| x.step_id == "w2"),
        "plan steps must be expanded"
    );
    // And the expanded worker actually assigns (its prompt carries the
    // expanded plan content).
    let w = s.try_assign(&node_id).await.unwrap().expect("w1 assign");
    assert!(
        w.prompt.contains("do one"),
        "expanded step prompt: {}",
        w.prompt
    );
}

#[tokio::test]
async fn assembly_run_carries_flag_adapter_and_architect() {
    // `POST /v1/assembly` store half: ephemeral template (one expandable
    // architect step with the composed goal prompt) + marked run.
    use agentgrid_common::AssemblyRequest;
    std::env::set_var("AGENTGRID_DISK_CRITICAL_MB", "0");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("ag-asm-{nanos}.db"));
    let _ = std::fs::remove_file(&path);
    let s = Store::open(path.to_str().unwrap()).await.unwrap();
    let run = s
        .create_assembly_run(
            &AssemblyRequest {
                worker_model: None,
                goal: "build a blog".into(),
                repository: Some("demo".into()),
                adapter: Some("claude".into()),
                front_adapter: Some("opencode".into()),
                front_model: Some("anthropic/claude-haiku".into()),
                brain_adapter: Some("claude".into()),
                brain_model: Some("claude-sonnet-4-5".into()),
                watchdog_after: 3,
                post_merge_review: true,
                auto_approve_plan: true,
                github_push: true,
                github_repo: Some("acme/blog".into()),
                github_create: true,
                ..Default::default()
            },
            65536,
        )
        .await
        .unwrap();
    assert!(run.assembly, "run must be marked assembly");
    assert_eq!(run.adapter.as_deref(), Some("claude"));
    assert!(run.auto_approve_plan);
    assert_eq!(run.github_repo.as_deref(), Some("acme/blog"));
    let tpl = s
        .get_workflow_template(&run.template_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(tpl.steps.len(), 2, "front intake + expanding architect");
    assert_eq!(tpl.steps[0].id, "front");
    assert_eq!(tpl.steps[0].role, WorkflowRole::Architect);
    assert_eq!(tpl.steps[0].expandable, Some(false));
    assert_eq!(tpl.steps[0].adapter.as_deref(), Some("opencode"));
    assert!(tpl.steps[0].prompt.contains("build a blog"));
    assert_eq!(tpl.steps[1].id, "arch");
    assert_eq!(tpl.steps[1].depends_on, vec!["front".to_string()]);
    assert_eq!(tpl.steps[1].expandable, Some(true));
    assert_eq!(tpl.steps[1].adapter.as_deref(), Some("claude"));
    assert_eq!(run.front_model.as_deref(), Some("anthropic/claude-haiku"));
    assert_eq!(run.brain_model.as_deref(), Some("claude-sonnet-4-5"));
    assert_eq!(run.watchdog_after, 3);
    assert!(run.post_merge_review);
    let stored = s.get_workflow_run(&run.id).await.unwrap().unwrap();
    assert_eq!(stored.watchdog_after, 3, "role config must round-trip");
    assert_eq!(stored.brain_adapter.as_deref(), Some("claude"));
    // Empty goal and oversized goal fail closed.
    assert!(s
        .create_assembly_run(
            &AssemblyRequest {
                worker_model: None,
                goal: "  ".into(),
                ..Default::default()
            },
            65536,
        )
        .await
        .is_err());
    assert!(s
        .create_assembly_run(
            &AssemblyRequest {
                worker_model: None,
                goal: "x".repeat(65537),
                ..Default::default()
            },
            65536,
        )
        .await
        .is_err());
    // Bad github target fails closed too.
    assert!(s
        .create_assembly_run(
            &AssemblyRequest {
                worker_model: None,
                goal: "x".into(),
                github_push: true,
                github_repo: Some("nope".into()),
                ..Default::default()
            },
            65536,
        )
        .await
        .is_err());
}

#[tokio::test]
async fn approve_appends_collector_for_assembly_runs() {
    // Plan approval on an assembly run appends a collector step depending
    // on every expanded step and fills blank adapters from the run
    // default; an explicit plan collector is respected (no duplicate).
    use agentgrid_common::{AssemblyRequest, CompleteAttemptRequest, WorkflowRole as WR};
    std::env::set_var("AGENTGRID_DISK_CRITICAL_MB", "0");
    async fn drive_to_planready(plan: &str) -> (Store, String) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("ag-asmcol-{nanos}.db"));
        let _ = std::fs::remove_file(&path);
        let s = Store::open(path.to_str().unwrap()).await.unwrap();
        let (token, _) = s.create_enrollment_token().await.unwrap();
        let node = EnrollRequest {
            token,
            name: "n1".into(),
            adapters: vec!["mock".into()],
            repositories: vec!["*".into()],
            max_concurrency: 4,
            agent_version: "test".into(),
            protocol_version: None,
            permission_interception: "wrapper".into(),
            public_key: None,
        };
        let node_id = s.enroll_node(&node).await.unwrap().expect("enroll").node_id;
        let run = s
            .create_assembly_run(
                &AssemblyRequest {
                    worker_model: None,
                    goal: "assemble it".into(),
                    repository: Some("demo".into()),
                    ..Default::default()
                },
                65536,
            )
            .await
            .unwrap();
        assert!(run.assembly);
        let _ = s.tick_workflow_run(&run.id).await.unwrap();
        for plan_payload in [None, Some(plan)] {
            let a = s.try_assign(&node_id).await.unwrap().expect("step assign");
            s.ack_attempt(&a.attempt_id).await.unwrap();
            s.complete_attempt(
                &a.attempt_id,
                &CompleteAttemptRequest {
                    exit_code: 0,
                    commit_sha: None,
                    error_code: None,
                    resolved_base_sha: None,
                    remote_head_at_start: None,
                    remote_head_at_finish: None,
                    acp_session_id: None,
                    plan: plan_payload.map(str::to_string),
                    provenance: None,
                    pending_artifacts: vec![],
                    validation_rounds: 0,
                },
            )
            .await
            .unwrap();
            let _ = s.tick_workflow_run(&run.id).await.unwrap();
        }
        (s, run.id)
    }
    // Plan without collector → system appends one depending on all.
    let (s, run_id) = drive_to_planready(
        "- id: w1\n  prompt: do one\n- id: w2\n  prompt: do two\n  depends_on: [w1]\n",
    )
    .await;
    s.approve_workflow_plan(&run_id).await.unwrap();
    let steps = s.get_workflow_run_steps(&run_id).await.unwrap();
    let ids: Vec<&str> = steps.iter().map(|x| x.step_id.as_str()).collect();
    assert!(ids.contains(&"w1") && ids.contains(&"w2") && ids.contains(&"collect"));
    let collect = steps.iter().find(|x| x.step_id == "collect").unwrap();
    assert_eq!(collect.role, WR::Collector);
    assert_eq!(
        collect.adapter.as_deref(),
        Some("mock"),
        "run default fills"
    );
    let mut deps = collect.depends_on.clone();
    deps.sort();
    assert_eq!(deps, vec!["w1".to_string(), "w2".to_string()]);
    // Expanded workers inherit the run default adapter too.
    let w1 = steps.iter().find(|x| x.step_id == "w1").unwrap();
    assert_eq!(w1.adapter.as_deref(), Some("mock"));

    // Plan WITH an explicit collector → respected, no duplicate.
    let (s, run_id) = drive_to_planready(
        "- id: w1\n  prompt: do one\n- id: mine\n  prompt: merge\n  role: collector\n  depends_on: [w1]\n",
    )
    .await;
    s.approve_workflow_plan(&run_id).await.unwrap();
    let steps = s.get_workflow_run_steps(&run_id).await.unwrap();
    let collectors: Vec<_> = steps.iter().filter(|x| x.role == WR::Collector).collect();
    assert_eq!(
        collectors.len(),
        1,
        "explicit collector wins, no system one"
    );
    assert_eq!(collectors[0].step_id, "mine");
}
