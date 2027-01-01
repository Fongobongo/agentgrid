//! Workflow store tests.

use super::*;

#[tokio::test]
async fn rejects_invalid_dag_on_create() {
    let s = temp_store().await;
    let bad = vec![step("a", &["b"], WorkflowRole::Worker)];
    assert!(s.create_workflow_template("x", &bad, &None).await.is_err());
}
#[tokio::test]
async fn create_template_and_run_roundtrips() {
    let s = temp_store().await;
    let steps = vec![
        step("a", &[], WorkflowRole::Architect),
        step("b", &["a"], WorkflowRole::Worker),
        step("c", &["a"], WorkflowRole::Verifier),
    ];
    let tpl = s
        .create_workflow_template("build", &steps, &None)
        .await
        .unwrap();
    assert!(tpl.id.starts_with("wft-"));
    assert_eq!(tpl.steps.len(), 3);

    let got = s.get_workflow_template(&tpl.id).await.unwrap().unwrap();
    assert_eq!(got.steps.len(), 3);

    let run = s
        .create_workflow_run(&tpl.id, Some(r#"{"branch":"feat"}"#), None, None)
        .await
        .unwrap();
    assert_eq!(run.status, WorkflowRunStatus::Pending);
    assert_eq!(run.context.as_deref(), Some(r#"{"branch":"feat"}"#));

    let run_got = s.get_workflow_run(&run.id).await.unwrap().unwrap();
    assert_eq!(run_got.id, run.id);

    let steps_run = s.get_workflow_run_steps(&run.id).await.unwrap();
    assert_eq!(steps_run.len(), 3);
    // Each step instance got one role-run; verify roles carried through.
    let roles: Vec<_> = steps_run.iter().map(|x| x.role).collect();
    assert!(roles.contains(&WorkflowRole::Architect));
    assert!(roles.contains(&WorkflowRole::Worker));
    assert!(roles.contains(&WorkflowRole::Verifier));

    let all = s.list_workflow_runs(None, None).await.unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(
        s.list_workflow_templates(None, None).await.unwrap().len(),
        1
    );
}
#[tokio::test]
async fn unknown_template_rejected_on_run() {
    let s = temp_store().await;
    assert!(s
        .create_workflow_run("wft-nope", None, None, None)
        .await
        .is_err());
}
#[tokio::test]
async fn tick_activates_ready_step_and_is_idempotent() {
    let s = temp_store().await;
    // Single ready step (no deps) -> first tick spawns its task.
    let tpl = s
        .create_workflow_template("one", &[step("a", &[], WorkflowRole::Worker)], &None)
        .await
        .unwrap();
    let run = s
        .create_workflow_run(&tpl.id, None, Some("demo"), None)
        .await
        .unwrap();
    let created = s.tick_workflow_run(&run.id).await.unwrap();
    assert_eq!(created.len(), 1);
    let run_got = s.get_workflow_run(&run.id).await.unwrap().unwrap();
    assert_eq!(run_got.status, WorkflowRunStatus::Running);
    let steps = s.get_workflow_run_steps(&run.id).await.unwrap();
    assert_eq!(steps[0].status, WorkflowStepStatus::Running);
    assert!(steps[0].adapter.is_none() || steps[0].adapter.is_some());
    // Second tick must not spawn another task (step already running).
    let again = s.tick_workflow_run(&run.id).await.unwrap();
    assert!(again.is_empty());
}
/// Plan 0.2 item 2.2: the background ticker and the complete_attempt
// path can tick the same run concurrently. 20 simultaneous ticks must
// still spawn exactly one task for the ready step (CAS, no duplicates).
#[tokio::test]
async fn concurrent_ticks_do_not_duplicate_step_tasks() {
    let s = temp_store().await;
    let tpl = s
        .create_workflow_template("conc", &[step("a", &[], WorkflowRole::Worker)], &None)
        .await
        .unwrap();
    let run = s
        .create_workflow_run(&tpl.id, None, Some("demo"), None)
        .await
        .unwrap();
    let mut handles = Vec::new();
    for _ in 0..20 {
        let st = s.clone();
        let id = run.id.clone();
        handles.push(tokio::spawn(async move { st.tick_workflow_run(&id).await }));
    }
    let mut spawned = 0usize;
    for h in handles {
        spawned += h.await.unwrap().unwrap().len();
    }
    assert_eq!(spawned, 1, "exactly one concurrent tick may spawn the step");
    let steps = s.get_workflow_run_steps(&run.id).await.unwrap();
    assert_eq!(steps.len(), 1);
    let task = s.step_task_id(&steps[0].id).await.unwrap();
    assert!(task.is_some(), "step bound to exactly one task");
}
#[tokio::test]
async fn retryable_step_retries_then_succeeds() {
    let s = temp_store().await;
    let steps = vec![agentgrid_common::WorkflowStep {
        id: "a".into(),
        prompt: "do a".into(),
        depends_on: vec![],
        role: WorkflowRole::Worker,
        adapter: None,
        requested_node_id: None,
        base_commit: None,
        retryable: Some(true),
        max_attempts: Some(3),
        expandable: None,
    }];
    let tpl = s
        .create_workflow_template("retry", &steps, &None)
        .await
        .unwrap();
    let run = s
        .create_workflow_run(&tpl.id, None, Some("demo"), None)
        .await
        .unwrap();
    let poll = agentgrid_common::PollRequest {
        node_id: "n1".into(),
        name: "n1".into(),
        adapters: vec!["mock".into()],
        repositories: vec!["*".into()],
        max_concurrency: 2,
        protocol_version: None,
    };
    s.register_or_touch_node(&poll).await.unwrap();

    // Tick -> first task.
    let created = s.tick_workflow_run(&run.id).await.unwrap();
    assert_eq!(created.len(), 1);
    // Assign + fail it; retryable step should respawn.
    let a1 = s.try_assign("n1").await.unwrap().unwrap();
    s.ack_attempt(&a1.attempt_id).await.unwrap();
    s.complete_attempt(
        &a1.attempt_id,
        &agentgrid_common::CompleteAttemptRequest {
            exit_code: 1,
            commit_sha: None,
            error_code: Some("agent_failed".into()),
            resolved_base_sha: None,
            remote_head_at_start: None,
            remote_head_at_finish: None,
            acp_session_id: None,
            provenance: None,
            plan: None,
            pending_artifacts: vec![],
            validation_rounds: 0,
        },
    )
    .await
    .unwrap();
    let created2 = s.tick_workflow_run(&run.id).await.unwrap();
    assert_eq!(created2.len(), 1, "retryable step must respawn a task");
    let steps_run = s.get_workflow_run_steps(&run.id).await.unwrap();
    assert_eq!(steps_run[0].attempts, 1);
    // Assign + succeed the retry.
    let a2 = s.try_assign("n1").await.unwrap().unwrap();
    s.ack_attempt(&a2.attempt_id).await.unwrap();
    s.complete_attempt(
        &a2.attempt_id,
        &agentgrid_common::CompleteAttemptRequest {
            exit_code: 0,
            commit_sha: None,
            error_code: None,
            resolved_base_sha: None,
            remote_head_at_start: None,
            remote_head_at_finish: None,
            acp_session_id: None,
            provenance: None,
            plan: None,
            pending_artifacts: vec![],
            validation_rounds: 0,
        },
    )
    .await
    .unwrap();
    s.tick_workflow_run(&run.id).await.unwrap();
    let run_got = s.get_workflow_run(&run.id).await.unwrap().unwrap();
    assert_eq!(run_got.status, WorkflowRunStatus::Succeeded);
}
#[tokio::test]
async fn integrator_failure_blocks_run_not_failed() {
    let s = temp_store().await;
    let steps = vec![step("a", &[], WorkflowRole::Integrator)];
    let tpl = s
        .create_workflow_template("integ", &steps, &None)
        .await
        .unwrap();
    let run = s
        .create_workflow_run(&tpl.id, None, Some("demo"), None)
        .await
        .unwrap();
    let poll = agentgrid_common::PollRequest {
        node_id: "n1".into(),
        name: "n1".into(),
        adapters: vec!["mock".into()],
        repositories: vec!["*".into()],
        max_concurrency: 2,
        protocol_version: None,
    };
    s.register_or_touch_node(&poll).await.unwrap();
    let created = s.tick_workflow_run(&run.id).await.unwrap();
    assert_eq!(created.len(), 1);
    let a1 = s.try_assign("n1").await.unwrap().unwrap();
    s.ack_attempt(&a1.attempt_id).await.unwrap();
    s.complete_attempt(
        &a1.attempt_id,
        &agentgrid_common::CompleteAttemptRequest {
            exit_code: 1,
            commit_sha: None,
            error_code: Some("merge_conflict".into()),
            resolved_base_sha: None,
            remote_head_at_start: None,
            remote_head_at_finish: None,
            acp_session_id: None,
            provenance: None,
            plan: None,
            pending_artifacts: vec![],
            validation_rounds: 0,
        },
    )
    .await
    .unwrap();
    s.tick_workflow_run(&run.id).await.unwrap();
    let steps_run = s.get_workflow_run_steps(&run.id).await.unwrap();
    assert_eq!(
        steps_run[0].status,
        WorkflowStepStatus::Blocked,
        "integrator failure must block, not fail"
    );
    let run_got = s.get_workflow_run(&run.id).await.unwrap().unwrap();
    assert_eq!(
        run_got.status,
        WorkflowRunStatus::Blocked,
        "run must be blocked, not failed"
    );
}
#[tokio::test]
async fn integrator_assignment_carries_upstream_worker_commits() {
    // line 239: an integrator step's assignment lists the winning commit
    // SHAs of its dependency steps under `upstream_commits` so the node can
    // land them as an integration branch. Modeled end-to-end in the store:
    // two parallel workers complete with commit SHAs, then tick activates
    // the integrator step; `try_assign` must surface both SHAs.
    let s = temp_store().await;
    let steps = vec![
        step("w1", &[], WorkflowRole::Worker),
        step("w2", &[], WorkflowRole::Worker),
        step("int", &["w1", "w2"], WorkflowRole::Integrator),
    ];
    let tpl = s
        .create_workflow_template("int", &steps, &None)
        .await
        .unwrap();
    let run = s
        .create_workflow_run(&tpl.id, None, Some("demo"), None)
        .await
        .unwrap();
    let poll = agentgrid_common::PollRequest {
        node_id: "n1".into(),
        name: "n1".into(),
        adapters: vec!["mock".into()],
        repositories: vec!["*".into()],
        max_concurrency: 4,
        protocol_version: None,
    };
    s.register_or_touch_node(&poll).await.unwrap();

    // activate w1 + w2.
    let created = s.tick_workflow_run(&run.id).await.unwrap();
    assert_eq!(created.len(), 2, "both parallel workers activate");
    let _ = created; // consume

    // Complete worker 1 with a commit sha.
    let a1 = s.try_assign("n1").await.unwrap().unwrap();
    s.ack_attempt(&a1.attempt_id).await.unwrap();
    s.complete_attempt(
        &a1.attempt_id,
        &agentgrid_common::CompleteAttemptRequest {
            exit_code: 0,
            commit_sha: Some("sha-worker-1".into()),
            error_code: None,
            resolved_base_sha: None,
            remote_head_at_start: None,
            remote_head_at_finish: None,
            acp_session_id: None,
            provenance: None,
            plan: None,
            pending_artifacts: vec![],
            validation_rounds: 0,
        },
    )
    .await
    .unwrap();

    // Complete worker 2 with a commit sha.
    let a2 = s.try_assign("n1").await.unwrap().unwrap();
    s.ack_attempt(&a2.attempt_id).await.unwrap();
    s.complete_attempt(
        &a2.attempt_id,
        &agentgrid_common::CompleteAttemptRequest {
            exit_code: 0,
            commit_sha: Some("sha-worker-2".into()),
            error_code: None,
            resolved_base_sha: None,
            remote_head_at_start: None,
            remote_head_at_finish: None,
            acp_session_id: None,
            provenance: None,
            plan: None,
            pending_artifacts: vec![],
            validation_rounds: 0,
        },
    )
    .await
    .unwrap();

    // Workers done. status_by_id is updated as steps transition inside the
    // loop (plan 534 fix), so ONE tick both advances the workers to
    // Succeeded and activates the pending integrator whose deps are now met.
    let act = s.tick_workflow_run(&run.id).await.unwrap();
    assert_eq!(act.len(), 1, "integrator activates after workers succeeded");

    // try_assign the integrator task and confirm upstream_commits is set.
    let int_a = s.try_assign("n1").await.unwrap().unwrap();
    let mut got = int_a.upstream_commits.clone();
    got.sort();
    assert_eq!(
        got,
        vec!["sha-worker-1".to_string(), "sha-worker-2".to_string()],
        "integrator carries upstream worker commit SHAs",
    );
    // Stage 8 / line 257: parallel task_ids are also surfaced so the node
    // can fetch each worker's changes.patch artifact as a fallback when
    // the SHA is not reachable via a shared Git remote.
    assert_eq!(
        int_a.upstream_commits.len(),
        int_a.upstream_task_ids.len(),
        "upstream_task_ids parallel to upstream_commits",
    );
    assert!(
        !int_a.upstream_task_ids.is_empty(),
        "integrator carries upstream worker task ids",
    );
}
#[tokio::test]
async fn verifier_assignment_carries_upstream_worker_commit_for_isolation() {
    // line 240: an independent verifier step should start from the worker's
    // commit (so it can review the change) but never see the worker's
    // private transcripts. Modeling: verifier's `upstream_commits` carries
    // the worker's winning SHA (cherry-pick lands the worker tree on the
    // verifier's base) — the handoff block only references the SHA + summary,
    // never the transcript, so isolation holds by construction.
    let s = temp_store().await;
    let steps = vec![
        step("w1", &[], WorkflowRole::Worker),
        step("ver", &["w1"], WorkflowRole::Verifier),
    ];
    let tpl = s
        .create_workflow_template("v", &steps, &None)
        .await
        .unwrap();
    let run = s
        .create_workflow_run(&tpl.id, None, Some("demo"), None)
        .await
        .unwrap();
    let poll = agentgrid_common::PollRequest {
        node_id: "n1".into(),
        name: "n1".into(),
        adapters: vec!["mock".into()],
        repositories: vec!["*".into()],
        max_concurrency: 2,
        protocol_version: None,
    };
    s.register_or_touch_node(&poll).await.unwrap();

    // Activate + complete the worker with a commit.
    let _ = s.tick_workflow_run(&run.id).await.unwrap();
    let a = s.try_assign("n1").await.unwrap().unwrap();
    s.ack_attempt(&a.attempt_id).await.unwrap();
    s.complete_attempt(
        &a.attempt_id,
        &agentgrid_common::CompleteAttemptRequest {
            exit_code: 0,
            commit_sha: Some("sha-worker-1".into()),
            error_code: None,
            resolved_base_sha: None,
            remote_head_at_start: None,
            remote_head_at_finish: None,
            acp_session_id: None,
            provenance: None,
            plan: None,
            pending_artifacts: vec![],
            validation_rounds: 0,
        },
    )
    .await
    .unwrap();
    // One tick: worker -> Succeeded and verifier activates in the same pass
    // (status_by_id updates in-loop, plan 534 fix).
    let act = s.tick_workflow_run(&run.id).await.unwrap();
    assert_eq!(act.len(), 1, "verifier activates after worker succeeded");

    let v = s.try_assign("n1").await.unwrap().unwrap();
    assert_eq!(
        v.upstream_commits,
        vec!["sha-worker-1".to_string()],
        "verifier carries the worker's winning commit SHA (no transcript)",
    );
    assert_eq!(
        v.upstream_task_ids.len(),
        1,
        "verifier carries the upstream worker task id for patch fallback",
    );
}
#[tokio::test]
async fn retryable_step_exhausting_repair_budget_escalates_blocked() {
    // Stage 13 repair escalation: a `retryable` step that exhausts its
    // `max_attempts` escalates to a human (run `Blocked`) instead of
    // hard-failing the run. A non-retryable worker still fails fast.
    let s = temp_store().await;
    let steps_retry = vec![agentgrid_common::WorkflowStep {
        id: "a".into(),
        prompt: "do a".into(),
        depends_on: vec![],
        role: WorkflowRole::Worker,
        adapter: None,
        requested_node_id: None,
        base_commit: None,
        retryable: Some(true),
        max_attempts: Some(2),
        expandable: None,
    }];
    let tpl = s
        .create_workflow_template("rep", &steps_retry, &None)
        .await
        .unwrap();
    let run = s
        .create_workflow_run(&tpl.id, None, Some("demo"), None)
        .await
        .unwrap();
    let poll = agentgrid_common::PollRequest {
        node_id: "n1".into(),
        name: "n1".into(),
        adapters: vec!["mock".into()],
        repositories: vec!["*".into()],
        max_concurrency: 2,
        protocol_version: None,
    };
    s.register_or_touch_node(&poll).await.unwrap();

    // attempt 1 -> fail
    s.tick_workflow_run(&run.id).await.unwrap();
    let a1 = s.try_assign("n1").await.unwrap().unwrap();
    s.ack_attempt(&a1.attempt_id).await.unwrap();
    s.complete_attempt(
        &a1.attempt_id,
        &agentgrid_common::CompleteAttemptRequest {
            exit_code: 1,
            commit_sha: None,
            error_code: Some("agent_failed".into()),
            resolved_base_sha: None,
            remote_head_at_start: None,
            remote_head_at_finish: None,
            acp_session_id: None,
            provenance: None,
            plan: None,
            pending_artifacts: vec![],
            validation_rounds: 0,
        },
    )
    .await
    .unwrap();
    s.tick_workflow_run(&run.id).await.unwrap();
    // attempt 2 -> fail (exhausts max_attempts=2)
    let a2 = s.try_assign("n1").await.unwrap().unwrap();
    s.ack_attempt(&a2.attempt_id).await.unwrap();
    s.complete_attempt(
        &a2.attempt_id,
        &agentgrid_common::CompleteAttemptRequest {
            exit_code: 1,
            commit_sha: None,
            error_code: Some("agent_failed".into()),
            resolved_base_sha: None,
            remote_head_at_start: None,
            remote_head_at_finish: None,
            acp_session_id: None,
            provenance: None,
            plan: None,
            pending_artifacts: vec![],
            validation_rounds: 0,
        },
    )
    .await
    .unwrap();
    s.tick_workflow_run(&run.id).await.unwrap();
    // Repair budget exhausted -> step Blocked (escalation), run Blocked.
    let rs = s.get_workflow_run_steps(&run.id).await.unwrap();
    assert_eq!(rs[0].status, WorkflowStepStatus::Blocked, "escalation");
    let after = s.get_workflow_run(&run.id).await.unwrap().unwrap();
    assert_eq!(
        after.status,
        WorkflowRunStatus::Blocked,
        "escalation parks the run"
    );

    // Sanity: a non-retryable worker fails the run outright on the first
    // attempt (fast fail).
    let steps_hard = vec![agentgrid_common::WorkflowStep {
        id: "h".into(),
        prompt: "do h".into(),
        depends_on: vec![],
        role: WorkflowRole::Worker,
        adapter: None,
        requested_node_id: None,
        base_commit: None,
        retryable: Some(false),
        max_attempts: Some(1),
        expandable: None,
    }];
    let tpl2 = s
        .create_workflow_template("hard", &steps_hard, &None)
        .await
        .unwrap();
    let run2 = s
        .create_workflow_run(&tpl2.id, None, Some("demo"), None)
        .await
        .unwrap();
    s.tick_workflow_run(&run2.id).await.unwrap();
    let b1 = s.try_assign("n1").await.unwrap().unwrap();
    s.ack_attempt(&b1.attempt_id).await.unwrap();
    s.complete_attempt(
        &b1.attempt_id,
        &agentgrid_common::CompleteAttemptRequest {
            exit_code: 1,
            commit_sha: None,
            error_code: Some("agent_failed".into()),
            resolved_base_sha: None,
            remote_head_at_start: None,
            remote_head_at_finish: None,
            acp_session_id: None,
            provenance: None,
            plan: None,
            pending_artifacts: vec![],
            validation_rounds: 0,
        },
    )
    .await
    .unwrap();
    s.tick_workflow_run(&run2.id).await.unwrap();
    let rs2 = s.get_workflow_run_steps(&run2.id).await.unwrap();
    assert_eq!(rs2[0].status, WorkflowStepStatus::Failed, "fast fail");
    let after2 = s.get_workflow_run(&run2.id).await.unwrap().unwrap();
    assert_eq!(after2.status, WorkflowRunStatus::Failed);
}
#[tokio::test]
async fn approval_timeout_blocks_linked_step() {
    let s = temp_store().await;
    let steps = vec![step("a", &[], WorkflowRole::Architect)];
    let tpl = s
        .create_workflow_template("ap", &steps, &None)
        .await
        .unwrap();
    let run = s
        .create_workflow_run(&tpl.id, None, Some("demo"), None)
        .await
        .unwrap();
    let poll = agentgrid_common::PollRequest {
        node_id: "n1".into(),
        name: "n1".into(),
        adapters: vec!["mock".into()],
        repositories: vec!["*".into()],
        max_concurrency: 2,
        protocol_version: None,
    };
    s.register_or_touch_node(&poll).await.unwrap();
    let _ = s.tick_workflow_run(&run.id).await.unwrap();
    let a1 = s.try_assign("n1").await.unwrap().unwrap();
    let steps_run = s.get_workflow_run_steps(&run.id).await.unwrap();
    let step_id = steps_run[0].id.clone();
    // Approval already expired, linked to the running step.
    let _ = s
        .create_approval(
            &a1.task_id,
            &a1.attempt_id,
            None,
            "run Bash",
            -10,
            Some(&step_id),
            "step",
        )
        .await
        .unwrap();
    let n = s.tick_approval_expiry().await.unwrap();
    assert_eq!(n, 1, "one approval should expire");
    let steps_run = s.get_workflow_run_steps(&run.id).await.unwrap();
    assert_eq!(
        steps_run[0].status,
        WorkflowStepStatus::Blocked,
        "timed-out approval must block the step, not hang"
    );
    let run_got = s.get_workflow_run(&run.id).await.unwrap().unwrap();
    assert_eq!(
        run_got.status,
        WorkflowRunStatus::Blocked,
        "run must be blocked, not left hanging"
    );
}
#[tokio::test]
async fn worker_failure_still_fails_run() {
    let s = temp_store().await;
    let steps = vec![step("a", &[], WorkflowRole::Worker)];
    let tpl = s
        .create_workflow_template("w", &steps, &None)
        .await
        .unwrap();
    let run = s
        .create_workflow_run(&tpl.id, None, Some("demo"), None)
        .await
        .unwrap();
    let poll = agentgrid_common::PollRequest {
        node_id: "n1".into(),
        name: "n1".into(),
        adapters: vec!["mock".into()],
        repositories: vec!["*".into()],
        max_concurrency: 2,
        protocol_version: None,
    };
    s.register_or_touch_node(&poll).await.unwrap();
    let created = s.tick_workflow_run(&run.id).await.unwrap();
    assert_eq!(created.len(), 1);
    let a1 = s.try_assign("n1").await.unwrap().unwrap();
    s.ack_attempt(&a1.attempt_id).await.unwrap();
    s.complete_attempt(
        &a1.attempt_id,
        &agentgrid_common::CompleteAttemptRequest {
            exit_code: 1,
            commit_sha: None,
            error_code: Some("agent_failed".into()),
            resolved_base_sha: None,
            remote_head_at_start: None,
            remote_head_at_finish: None,
            acp_session_id: None,
            provenance: None,
            plan: None,
            pending_artifacts: vec![],
            validation_rounds: 0,
        },
    )
    .await
    .unwrap();
    s.tick_workflow_run(&run.id).await.unwrap();
    let steps_run = s.get_workflow_run_steps(&run.id).await.unwrap();
    assert_eq!(steps_run[0].status, WorkflowStepStatus::Failed);
    let run_got = s.get_workflow_run(&run.id).await.unwrap().unwrap();
    assert_eq!(run_got.status, WorkflowRunStatus::Failed);
}
#[tokio::test]
async fn workflow_run_projection_exposes_roles_nodes_verdicts() {
    let s = temp_store().await;
    let steps = vec![
        step("arch", &[], WorkflowRole::Architect),
        step("work", &["arch"], WorkflowRole::Worker),
    ];
    let tpl = s
        .create_workflow_template("p", &steps, &None)
        .await
        .unwrap();
    let run = s
        .create_workflow_run(&tpl.id, None, Some("demo"), None)
        .await
        .unwrap();
    let poll = agentgrid_common::PollRequest {
        node_id: "n1".into(),
        name: "n1".into(),
        adapters: vec!["mock".into()],
        repositories: vec!["*".into()],
        max_concurrency: 2,
        protocol_version: None,
    };
    s.register_or_touch_node(&poll).await.unwrap();
    let created = s.tick_workflow_run(&run.id).await.unwrap();
    assert_eq!(created.len(), 1);
    let a1 = s.try_assign("n1").await.unwrap().unwrap();
    s.ack_attempt(&a1.attempt_id).await.unwrap();
    s.complete_attempt(
        &a1.attempt_id,
        &agentgrid_common::CompleteAttemptRequest {
            exit_code: 0,
            commit_sha: None,
            error_code: None,
            resolved_base_sha: None,
            remote_head_at_start: None,
            remote_head_at_finish: None,
            acp_session_id: None,
            provenance: None,
            plan: None,
            pending_artifacts: vec![],
            validation_rounds: 0,
        },
    )
    .await
    .unwrap();
    // Tick until the worker (dependent on arch) is spawned.
    for _ in 0..4 {
        s.tick_workflow_run(&run.id).await.unwrap();
    }

    let proj = s
        .get_workflow_run_projection(&run.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(proj.steps.len(), 2);
    let arch = proj.steps.iter().find(|x| x.step_id == "arch").unwrap();
    assert_eq!(arch.role, WorkflowRole::Architect);
    assert_eq!(arch.verdict, "succeeded");
    assert_eq!(arch.node_id.as_deref(), Some("n1"));
    assert!(arch.task_id.is_some());
    // Stage 11.6: timing lands on transitions for the span waterfall.
    assert!(arch.started_at.is_some(), "started_at set when step ran");
    assert!(arch.finished_at.is_some(), "finished_at set on terminal");
    let work = proj.steps.iter().find(|x| x.step_id == "work").unwrap();
    assert_eq!(work.role, WorkflowRole::Worker);
    assert!(work.task_id.is_some(), "worker task should be spawned");
    assert_eq!(work.node_id, None, "worker not assigned yet");
}
#[tokio::test]
async fn workflow_projection_surfaces_budget_snapshot_when_template_has_budget() {
    // Stage 13 Loop Engineering: a projection of a run whose template
    // declares a budget carries a `BudgetSnapshot` with the observable
    // usage and a breach once a ceiling is exceeded. A template with no
    // budget yields no snapshot.
    let s = temp_store().await;
    let steps = vec![step("a", &[], WorkflowRole::Worker)];
    // No budget -> snapshot is None.
    let tpl_none = s
        .create_workflow_template("nobud", &steps, &None)
        .await
        .unwrap();
    let run_none = s
        .create_workflow_run(&tpl_none.id, None, Some("demo"), None)
        .await
        .unwrap();
    let proj_none = s
        .get_workflow_run_projection(&run_none.id)
        .await
        .unwrap()
        .unwrap();
    assert!(proj_none.budget.is_none(), "no budget => no snapshot");

    // With max_rounds = 0 the first tick starts the single root step
    // (rounds pre-checked at 0), and the second tick breaches.
    let budget = WorkflowBudget {
        max_rounds: Some(0),
        ..Default::default()
    };
    let tpl = s
        .create_workflow_template("looped", &steps, &Some(budget))
        .await
        .unwrap();
    let run = s
        .create_workflow_run(&tpl.id, None, Some("demo"), None)
        .await
        .unwrap();
    s.tick_workflow_run(&run.id).await.unwrap();
    // Snapshot mid-run before the breach fires: no breach yet.
    let mid = s
        .get_workflow_run_projection(&run.id)
        .await
        .unwrap()
        .unwrap();
    let snap = mid.budget.expect("budget template -> snapshot present");
    assert_eq!(snap.limits.max_rounds, Some(0));
    assert_eq!(snap.usage.rounds, 1, "one task started => rounds=1");
    // Rounds=1 > 0 => breach.
    assert!(snap.breach.is_some(), "rounds 1 > 0 must breach");
    assert_eq!(snap.breach.as_ref().unwrap().field, "max_rounds");
    // Tick again parks the run Blocked (enforcement path).
    s.tick_workflow_run(&run.id).await.unwrap();
    let after = s.get_workflow_run(&run.id).await.unwrap().unwrap();
    assert_eq!(after.status, WorkflowRunStatus::Blocked);
}
/// Competitor-gap feature (GitHub write-back): create + show round-trips
/// the new task columns (and the assignment carries them to the node).
#[tokio::test]
async fn github_writeback_fields_round_trip() {
    let s = temp_store().await;
    let (token, _) = s.create_enrollment_token().await.unwrap();
    let node = EnrollRequest {
        token,
        name: "gh-node".into(),
        adapters: vec!["mock".into()],
        repositories: vec!["*".into()],
        max_concurrency: 2,
        agent_version: "test".into(),
        protocol_version: None,
        permission_interception: "wrapper".into(),
        public_key: None,
    };
    let node_id = s.enroll_node(&node).await.unwrap().expect("enroll").node_id;
    let view = s
        .create_task(&CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            prompt: "push me".into(),
            repository: String::new(),
            adapter: "mock".into(),
            requested_node_id: None,
            timeout_secs: None,
            validation_command: None,
            base_commit: None,
            parent_acp_session_id: None,
            security_profile: None,
            network_mode: None,
            group_id: None,
            agent_id: None,
            consensus_group_id: None,
            consensus_member: None,
            opencode_override: None,
            adapter_env_overrides: Default::default(),
            github_push: true,
            github_repo: Some("acme/demo".into()),
            github_issue: Some(7),
            github_base_ref: Some("develop".into()),
            github_create: false,
            max_attempts: 1,
            retry_on_node_loss: None,
            consensus_mode: None,
            review_of: None,
            max_tokens: None,
            max_cost_cents: None,
        })
        .await
        .unwrap();
    assert_eq!(view.github_repo.as_deref(), Some("acme/demo"));
    assert_eq!(view.github_issue, Some(7));

    // show_task echoes the same columns.
    let shown = s.show_task(&view.id).await.unwrap().unwrap();
    assert_eq!(shown.github_repo.as_deref(), Some("acme/demo"));
    assert_eq!(shown.github_issue, Some(7));
    assert_eq!(shown.github_base_ref.as_deref(), Some("develop"));

    // The assignment ships the metadata to the node.
    let a = s.try_assign(&node_id).await.unwrap().unwrap();
    assert!(a.github_push);
    assert_eq!(a.github_repo.as_deref(), Some("acme/demo"));
    assert_eq!(a.github_issue, Some(7));
    assert_eq!(a.github_base_ref.as_deref(), Some("develop"));
}
#[tokio::test]
async fn cancel_workflow_run_cancels_steps_and_tasks() {
    let s = temp_store().await;
    let steps = vec![WorkflowStep {
        id: "a".into(),
        prompt: "do".into(),
        depends_on: vec![],
        role: WorkflowRole::Worker,
        adapter: None,
        requested_node_id: None,
        base_commit: None,
        retryable: None,
        max_attempts: None,
        expandable: None,
    }];
    let t = s
        .create_workflow_template("t", &steps, &None)
        .await
        .unwrap();
    let run = s
        .create_workflow_run(&t.id, None, None, None)
        .await
        .unwrap();
    // Link the step to a queued task, then cancel the whole run.
    let task_id = "task-x";
    sqlx::query(
        "INSERT INTO tasks (id, repository, prompt, adapter, status, created_at, timeout_secs) \
         VALUES (?, '', 'p', 'mock', 'queued', ?, 60)",
    )
    .bind(task_id)
    .bind(now_iso())
    .execute(&s.pool)
    .await
    .unwrap();
    let step_run_id: String = sqlx::query_scalar("SELECT id FROM workflow_steps WHERE run_id = ?")
        .bind(&run.id)
        .fetch_one(&s.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO role_runs (id, step_run_id, task_id, role, created_at) VALUES (?, ?, ?, 'Worker', ?)")
        .bind(Uuid::new_v4().to_string())
        .bind(&step_run_id)
        .bind(task_id)
        .bind(now_iso())
        .execute(&s.pool)
        .await
        .unwrap();
    assert!(s.cancel_workflow_run(&run.id).await.unwrap());
    let run_status: String = sqlx::query_scalar("SELECT status FROM workflow_runs WHERE id = ?")
        .bind(&run.id)
        .fetch_one(&s.pool)
        .await
        .unwrap();
    assert_eq!(run_status, "cancelled");
    let step_status: String = sqlx::query_scalar("SELECT status FROM workflow_steps WHERE id = ?")
        .bind(&step_run_id)
        .fetch_one(&s.pool)
        .await
        .unwrap();
    assert_eq!(step_status, "cancelled");
    let task_status: String = sqlx::query_scalar("SELECT status FROM tasks WHERE id = ?")
        .bind(task_id)
        .fetch_one(&s.pool)
        .await
        .unwrap();
    assert_eq!(task_status, "cancelled");
    // Already terminal: cancelling again is a no-op.
    assert!(!s.cancel_workflow_run(&run.id).await.unwrap());
}
#[tokio::test]
async fn acp_session_resume_links_conversation_turns() {
    // Stage 11.5: a finished turn's acp_session_id should be the parent of
    // the next turn's task assignment, so the agent resumes instead of
    // re-reading the transcript.
    let s = temp_store().await;
    let (token, _) = s.create_enrollment_token().await.unwrap();
    let node = EnrollRequest {
        token,
        name: "n".into(),
        adapters: vec!["mock".into()],
        repositories: vec![String::new()],
        max_concurrency: 2,
        agent_version: "test".into(),
        protocol_version: None,
        permission_interception: "wrapper".into(),
        public_key: None,
    };
    let node_id = s.enroll_node(&node).await.unwrap().expect("enroll").node_id;

    let conv = s.create_conversation("mock", "").await.unwrap();

    // Turn 1: a task with no resume parent.
    let t1 = s
        .create_task(&CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            prompt: "hello".into(),
            repository: String::new(),
            adapter: "mock".into(),
            requested_node_id: None,
            timeout_secs: Some(60),
            validation_command: None,
            base_commit: None,
            parent_acp_session_id: None,
            security_profile: None,
            network_mode: None,
            group_id: None,
            agent_id: None,
            consensus_group_id: None,
            consensus_member: None,
            opencode_override: None,
            adapter_env_overrides: Default::default(),
            github_push: false,
            github_repo: None,
            github_issue: None,
            github_base_ref: None,
            github_create: false,
            max_attempts: 1,
            retry_on_node_loss: None,
            consensus_mode: None,
            review_of: None,
            max_tokens: None,
            max_cost_cents: None,
        })
        .await
        .unwrap();
    s.append_conversation_message(&conv.id, "user", "hello", Some(&t1.id))
        .await
        .unwrap();
    let a1 = s.try_assign(&node_id).await.unwrap().expect("assign t1");
    assert_eq!(a1.parent_acp_session_id, None, "first turn has no parent");
    // Before completion, there is no resumable session.
    assert_eq!(
        s.last_conversation_acp_session(&conv.id).await.unwrap(),
        None
    );
    s.ack_attempt(&a1.attempt_id).await.unwrap();
    s.complete_attempt(
        &a1.attempt_id,
        &CompleteAttemptRequest {
            exit_code: 0,
            commit_sha: None,
            error_code: None,
            resolved_base_sha: None,
            remote_head_at_start: None,
            remote_head_at_finish: None,
            acp_session_id: Some("sess-1".into()),
            provenance: None,
            plan: None,
            pending_artifacts: vec![],
            validation_rounds: 0,
        },
    )
    .await
    .unwrap();
    // After completion, the session is resumable.
    assert_eq!(
        s.last_conversation_acp_session(&conv.id).await.unwrap(),
        Some("sess-1".to_string())
    );

    // Turn 2: the API handler would set parent = the resumable session.
    let parent = s.last_conversation_acp_session(&conv.id).await.unwrap();
    let t2 = s
        .create_task(&CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            prompt: "again".into(),
            repository: String::new(),
            adapter: "mock".into(),
            requested_node_id: None,
            timeout_secs: Some(60),
            validation_command: None,
            base_commit: None,
            parent_acp_session_id: parent,
            security_profile: None,
            network_mode: None,
            group_id: None,
            agent_id: None,
            consensus_group_id: None,
            consensus_member: None,
            opencode_override: None,
            adapter_env_overrides: Default::default(),
            github_push: false,
            github_repo: None,
            github_issue: None,
            github_base_ref: None,
            github_create: false,
            max_attempts: 1,
            retry_on_node_loss: None,
            consensus_mode: None,
            review_of: None,
            max_tokens: None,
            max_cost_cents: None,
        })
        .await
        .unwrap();
    assert_eq!(
        s.show_task(&t2.id)
            .await
            .unwrap()
            .unwrap()
            .parent_acp_session_id,
        Some("sess-1".to_string())
    );
    let a2 = s.try_assign(&node_id).await.unwrap().expect("assign t2");
    assert_eq!(
        a2.parent_acp_session_id.as_deref(),
        Some("sess-1"),
        "assignment carries the resume parent"
    );
}
#[tokio::test]
async fn conversation_append_allocates_unique_seq_under_concurrency() {
    // Hardening P2 item 21: concurrent appends to the same conversation
    // must each get a distinct, gap-free sequence. The per-message seq is
    // now allocated atomically by a single INSERT ... (SELECT MAX+1), with
    // a UNIQUE(conversation_id, seq) index backstopping the invariant.
    let s = temp_store().await;
    let conv = s.create_conversation("mock", "").await.unwrap();
    const N: usize = 32;
    let mut handles = Vec::with_capacity(N);
    for i in 0..N {
        let s = s.clone();
        let id = conv.id.clone();
        handles.push(tokio::spawn(async move {
            s.append_conversation_message(&id, "user", &format!("m{i}"), None)
                .await
                .unwrap()
        }));
    }
    let mut seqs = Vec::with_capacity(N);
    for h in handles {
        seqs.push(h.await.unwrap());
    }
    // Each append returned a distinct seq in 1..=N.
    seqs.sort_unstable();
    let expected: Vec<i64> = (1..=N as i64).collect();
    assert_eq!(seqs, expected, "sequences must be unique and gap-free");
    // And the persisted rows agree with the returned seqs.
    let msgs = s
        .list_conversation_messages(&conv.id, 0, 1000)
        .await
        .unwrap();
    let persisted: Vec<i64> = msgs.iter().map(|m| m.seq).collect();
    assert_eq!(persisted, expected);
}
#[tokio::test]
async fn conversation_messages_pagination_works() {
    // Hardening P2 item 20: cursor pagination for conversation messages.
    let s = temp_store().await;
    let conv = s.create_conversation("mock", "").await.unwrap();
    for i in 1..=10 {
        s.append_conversation_message(&conv.id, "user", &format!("msg{i}"), None)
            .await
            .unwrap();
    }
    // First page: after_seq=0, limit=3
    let page1 = s.list_conversation_messages(&conv.id, 0, 3).await.unwrap();
    assert_eq!(page1.len(), 3);
    assert_eq!(page1[0].seq, 1);
    assert_eq!(page1[2].seq, 3);
    // Second page: after_seq=3, limit=3
    let page2 = s.list_conversation_messages(&conv.id, 3, 3).await.unwrap();
    assert_eq!(page2.len(), 3);
    assert_eq!(page2[0].seq, 4);
    assert_eq!(page2[2].seq, 6);
    // Third page: after_seq=6, limit=3
    let page3 = s.list_conversation_messages(&conv.id, 6, 3).await.unwrap();
    assert_eq!(page3.len(), 3);
    assert_eq!(page3[0].seq, 7);
    assert_eq!(page3[2].seq, 9);
    // Fourth page: after_seq=9, limit=3 (only 1 remaining)
    let page4 = s.list_conversation_messages(&conv.id, 9, 3).await.unwrap();
    assert_eq!(page4.len(), 1);
    assert_eq!(page4[0].seq, 10);
    // After end: after_seq=10, limit=3
    let page5 = s.list_conversation_messages(&conv.id, 10, 3).await.unwrap();
    assert_eq!(page5.len(), 0);
    // Limit clamping: limit=0 -> 1, limit=2000 -> 1000
    let clamped = s.list_conversation_messages(&conv.id, 0, 0).await.unwrap();
    assert_eq!(clamped.len(), 1);
    let clamped2 = s
        .list_conversation_messages(&conv.id, 0, 2000)
        .await
        .unwrap();
    assert_eq!(clamped2.len(), 10);
}
#[tokio::test]
async fn budget_enforcement_parks_run_blocked_on_rounds_breach() {
    // Stage 13 Loop Engineering: a template with `max_rounds = 0` allows
    // zero step starts past the budget. The first tick starts both root
    // steps (both ready, no deps); the next tick's pre-check then finds
    // rounds >= 1 > 0 => breach => run `Blocked`, and a further tick stays
    // Blocked (terminal-until-approval).
    let s = temp_store().await;
    let steps = vec![
        step("a", &[], WorkflowRole::Worker),
        step("b", &[], WorkflowRole::Worker),
    ];
    let budget = WorkflowBudget {
        max_rounds: Some(0),
        ..Default::default()
    };
    let tpl = s
        .create_workflow_template("looped", &steps, &Some(budget))
        .await
        .unwrap();
    let run = s
        .create_workflow_run(&tpl.id, None, None, None)
        .await
        .unwrap();
    // First tick: runsatе both root steps (no deps). Rounds is 0 at the
    // pre-check (nothing past Pending yet), so no breach this tick.
    s.tick_workflow_run(&run.id).await.unwrap();
    let s1 = s.get_workflow_run(&run.id).await.unwrap().unwrap();
    assert_eq!(
        s1.status,
        WorkflowRunStatus::Running,
        "first tick starts steps; budget not yet breached"
    );
    let started = s.get_workflow_run_steps(&run.id).await.unwrap();
    assert_eq!(
        started
            .iter()
            .filter(|s| s.status == WorkflowStepStatus::Running)
            .count(),
        2,
        "both root steps started on the first tick"
    );

    // Second tick pre-checks the budget: two steps past Pending =>
    // rounds=2 > 0 => breach => run Blocked.
    s.tick_workflow_run(&run.id).await.unwrap();
    let s2 = s.get_workflow_run(&run.id).await.unwrap().unwrap();
    assert_eq!(
        s2.status,
        WorkflowRunStatus::Blocked,
        "budget breach parks Blocked"
    );
    let after = s.get_workflow_run_steps(&run.id).await.unwrap();
    assert_eq!(
        after
            .iter()
            .filter(|s| s.status == WorkflowStepStatus::Running)
            .count(),
        2,
        "started steps remain Running; no further activity on the blocked run"
    );
    // A further tick stays Blocked (terminal-until-approval).
    s.tick_workflow_run(&run.id).await.unwrap();
    let s3 = s.get_workflow_run(&run.id).await.unwrap().unwrap();
    assert_eq!(s3.status, WorkflowRunStatus::Blocked);
}
#[tokio::test]
async fn circuit_breaker_trips_on_repeated_step_to_step_handoffs() {
    // Stage 13: a tight ping-pong of step->step handoffs with the same
    // (from, to) pair trips the repeated-handoffs circuit breaker. A
    // broadcast to `*` resets the streak (a step-succeeded broadcast to all
    // downstream steps is a healthy flow, not a solo ping-pong).
    let s = temp_store().await;
    let steps = vec![
        step("a", &[], WorkflowRole::Worker),
        step("b", &[], WorkflowRole::Worker),
    ];
    let budget = WorkflowBudget {
        max_repeated_handoffs: Some(2),
        ..Default::default()
    };
    let tpl = s
        .create_workflow_template("looped", &steps, &Some(budget))
        .await
        .unwrap();
    let run = s
        .create_workflow_run(&tpl.id, None, None, None)
        .await
        .unwrap();
    // a->b, a->b (streak 2) then broadcast a->* (streak reset, still 2).
    for _ in 0..2 {
        s.emit_workflow_message(
            &run.id,
            "a",
            "b",
            agentgrid_common::AgentMessageKind::Output,
            "out",
        )
        .await
        .unwrap();
    }
    s.emit_workflow_message(
        &run.id,
        "a",
        "*",
        agentgrid_common::AgentMessageKind::Output,
        "broadcast",
    )
    .await
    .unwrap();
    assert_eq!(
        s.workflow_repeated_handoffs(&run.id).await.unwrap(),
        2,
        "streak is the longest consecutive same-pair run; broadcast resets"
    );
    // The check uses `>` (not `>=`), so streak=2 vs limit=2 is fine. Keep
    // going to streak 3 to trip the breaker (3 > 2).
    for _ in 0..3 {
        s.emit_workflow_message(
            &run.id,
            "a",
            "b",
            agentgrid_common::AgentMessageKind::Output,
            "out",
        )
        .await
        .unwrap();
    }
    assert_eq!(
        s.workflow_repeated_handoffs(&run.id).await.unwrap(),
        3,
        "streak grows past the breaker threshold"
    );
    s.tick_workflow_run(&run.id).await.unwrap();
    let after = s.get_workflow_run(&run.id).await.unwrap().unwrap();
    assert_eq!(
        after.status,
        WorkflowRunStatus::Blocked,
        "repeated-handoffs breaker trips -> Blocked"
    );
}
#[tokio::test]
async fn parallel_ready_steps_of_same_repo_activate_in_one_tick() {
    // Stage 7.2: two independent (no deps) worker steps pointing at the
    // same repository must be activated in a single tick — both get tasks
    // queued (later run as independent worktrees under the per-repo lock).
    // The push does NOT serialize the steps: each gets its own task_id and
    // both are `Running`.
    let s = temp_store().await;
    let steps = vec![
        step("a", &[], WorkflowRole::Worker),
        step("b", &[], WorkflowRole::Worker),
    ];
    let tpl = s
        .create_workflow_template("par", &steps, &None)
        .await
        .unwrap();
    let run = s
        .create_workflow_run(&tpl.id, Some("repo-x"), None, None)
        .await
        .unwrap();
    let created = s.tick_workflow_run(&run.id).await.unwrap();
    assert_eq!(created.len(), 2, "both root steps activate in one tick");
    let st = s.get_workflow_run_steps(&run.id).await.unwrap();
    let running: Vec<_> = st
        .iter()
        .filter(|x| x.status == WorkflowStepStatus::Running)
        .collect();
    assert_eq!(running.len(), 2, "both steps Running");
    // Each step has a distinct task_id (one worktree per step later).
    let mut tasks = std::collections::HashSet::new();
    for r in &running {
        let t = s.step_task_id(&r.id).await.unwrap().unwrap();
        assert!(tasks.insert(t), "distinct task per parallel step");
    }
    assert_eq!(tasks.len(), 2, "two distinct task ids");
}
#[tokio::test]
async fn upsert_discovered_skills_defaults_untrusted_and_preserves_operator_decision() {
    // Stage 9.2: a heartbeat that reports a new skill lands it as
    // untrusted; a second heartbeat does not duplicate or flip trust; an
    // operator decision (trusted) survives subsequent discovery.
    let s = temp_store().await;
    // Fresh skill -> untrusted discovery row.
    s.upsert_discovered_skills(&[("git-helper".into(), "user".into())])
        .await
        .unwrap();
    let v = s.get_skill_trust("git-helper", "user").await.unwrap();
    assert!(!v.trusted, "freshly discovered defaults untrusted");
    // Idempotent: a second heartbeat with the same discovery changes nothing.
    s.upsert_discovered_skills(&[("git-helper".into(), "user".into())])
        .await
        .unwrap();
    let v = s.get_skill_trust("git-helper", "user").await.unwrap();
    assert!(!v.trusted);
    // Operator trusts it; a later discovery must NOT revert trust.
    s.set_skill_trust("git-helper", "user", true, "alice")
        .await
        .unwrap();
    s.upsert_discovered_skills(&[("git-helper".into(), "user".into())])
        .await
        .unwrap();
    let v = s.get_skill_trust("git-helper", "user").await.unwrap();
    assert!(v.trusted, "operator decision preserved across discovery");
    assert_eq!(v.decided_by.as_deref(), Some("alice"));
    // Empty discovery is a cheap no-op (does not error).
    s.upsert_discovered_skills(&[]).await.unwrap();
}

#[tokio::test]
async fn front_monitor_checks_stalled_worker_and_clears_on_ok() {
    check_monitor("OK: healthy").await;
}

#[tokio::test]
async fn front_monitor_aborts_live_worker() {
    check_monitor("ABORT: invalid goal").await;
}

#[tokio::test]
async fn front_monitor_retries_with_corrected_prompt() {
    check_monitor("RETRY: corrected goal").await;
}

#[tokio::test]
async fn front_monitor_does_not_delay_completed_worker() {
    check_monitor("worker_finished").await;
}

#[tokio::test]
async fn front_monitor_ignores_stale_abort_and_retry_after_worker_activity() {
    check_monitor_activity("ABORT: invalid goal", true).await;
    check_monitor_activity("RETRY: corrected goal", true).await;
}

async fn check_monitor(reply: &str) {
    check_monitor_activity(reply, false).await;
}

async fn check_monitor_activity(reply: &str, resumed: bool) {
    let s = temp_store().await;
    let steps = vec![step("w", &[], WorkflowRole::Worker)];
    let tpl = s
        .create_workflow_template("mon", &steps, &None)
        .await
        .unwrap();
    let run = s
        .create_workflow_run(&tpl.id, None, Some("demo"), None)
        .await
        .unwrap();
    s.write_one(
        sqlx::query("UPDATE workflow_runs SET monitor_interval_secs = 1 WHERE id = ?")
            .bind(&run.id),
    )
    .await
    .unwrap();
    let poll = agentgrid_common::PollRequest {
        node_id: "n1".into(),
        name: "n1".into(),
        adapters: vec!["mock".into()],
        repositories: vec!["*".into()],
        max_concurrency: 4,
        protocol_version: None,
    };
    s.register_or_touch_node(&poll).await.unwrap();

    let created = s.tick_workflow_run(&run.id).await.unwrap();
    assert_eq!(created.len(), 1);
    let worker = s.try_assign("n1").await.unwrap().unwrap();
    s.ack_attempt(&worker.attempt_id).await.unwrap();

    // Make the step look stalled without waiting an hour.
    s.write_one(
        sqlx::query(
            "UPDATE workflow_steps SET started_at = strftime('%Y-%m-%dT%H:%M:%fZ','now','-1 hour') WHERE run_id = ?",
        )
        .bind(&run.id),
    )
    .await
    .unwrap();
    s.write_one(sqlx::query(
        "UPDATE workflow_steps SET last_monitored_at=strftime('%Y-%m-%dT%H:%M:%fZ','now','-2 minutes') WHERE run_id=?",
    ).bind(&run.id)).await.unwrap();
    s.ingest_events(&worker.attempt_id, &IngestEventsRequest {
        events: vec![IncomingEvent {
            sequence: 1,
            r#type: agentgrid_common::EventType::Tool,
            payload: serde_json::json!({"name":"edit","error":false,"input":"secret tool text"}),
        }],
    }).await.unwrap();
    assert!(s.tick_workflow_run(&run.id).await.unwrap().is_empty());
    s.write_one(sqlx::query(
        "UPDATE task_events SET created_at=strftime('%Y-%m-%dT%H:%M:%fZ','now','-2 minutes') WHERE attempt_id=?",
    ).bind(&worker.attempt_id)).await.unwrap();
    let monitor_created = s.tick_workflow_run(&run.id).await.unwrap();
    assert_eq!(monitor_created.len(), 1, "one front-model health check");
    let monitor_task = monitor_created[0].clone();
    let view = s.show_task(&monitor_task).await.unwrap().unwrap();
    assert_eq!(view.adapter, "mock", "front adapter is used for monitoring");
    assert!(view.prompt.contains("watching one worker"));
    assert!(view.prompt.contains("edit ok"));
    assert!(!view.prompt.contains("secret tool text"));
    assert!(
        view.prompt.contains("running for 36"),
        "elapsed since start: {}",
        view.prompt
    );
    if reply == "worker_finished" {
        s.write_one(
            sqlx::query("UPDATE tasks SET status='succeeded' WHERE id=?").bind(&worker.task_id),
        )
        .await
        .unwrap();
        assert!(s.tick_workflow_run(&run.id).await.unwrap().is_empty());
        assert_eq!(
            s.get_workflow_run_steps(&run.id).await.unwrap()[0].status,
            WorkflowStepStatus::Succeeded
        );
        assert_eq!(
            s.get_task_status(&monitor_task).await.unwrap(),
            Some(agentgrid_common::TaskStatus::Cancelled)
        );
        return;
    }

    let monitor_attempt = s.try_assign("n1").await.unwrap().unwrap();
    assert_eq!(monitor_attempt.task_id, monitor_task);
    s.ack_attempt(&monitor_attempt.attempt_id).await.unwrap();
    if resumed {
        s.ingest_events(
            &worker.attempt_id,
            &IngestEventsRequest {
                events: vec![IncomingEvent {
                    sequence: 2,
                    r#type: agentgrid_common::EventType::Tool,
                    payload: serde_json::json!({"name":"bash","error":false}),
                }],
            },
        )
        .await
        .unwrap();
    }
    s.ingest_events(
        &monitor_attempt.attempt_id,
        &IngestEventsRequest {
            events: vec![IncomingEvent {
                sequence: 1,
                r#type: agentgrid_common::EventType::Result,
                payload: serde_json::json!({"text": reply}),
            }],
        },
    )
    .await
    .unwrap();
    s.complete_attempt(
        &monitor_attempt.attempt_id,
        &CompleteAttemptRequest {
            exit_code: 0,
            commit_sha: None,
            error_code: None,
            resolved_base_sha: None,
            remote_head_at_start: None,
            remote_head_at_finish: None,
            acp_session_id: None,
            provenance: None,
            plan: None,
            pending_artifacts: vec![],
            validation_rounds: 0,
        },
    )
    .await
    .unwrap();
    s.tick_workflow_run(&run.id).await.unwrap();
    let steps = s.get_workflow_run_steps(&run.id).await.unwrap();
    assert!(steps[0].monitor_task_id.is_none(), "monitor claim released");
    if resumed {
        assert_eq!(steps[0].status, WorkflowStepStatus::Running);
        assert_eq!(steps[0].attempts, 0);
        assert!(!s.attempt_cancel_requested(&worker.attempt_id).await.unwrap());
        return;
    }
    if reply.starts_with("ABORT") || reply.starts_with("RETRY") {
        assert!(s
            .attempt_cancel_requested(&worker.attempt_id)
            .await
            .unwrap());
        if reply.starts_with("ABORT") {
            assert_eq!(steps[0].status, WorkflowStepStatus::Blocked);
        } else {
            assert_eq!(steps[0].status, WorkflowStepStatus::Pending);
            let retry = s.tick_workflow_run(&run.id).await.unwrap();
            assert_eq!(retry.len(), 1);
            assert_eq!(
                s.show_task(&retry[0]).await.unwrap().unwrap().prompt,
                "corrected goal"
            );
        }
        return;
    }
    assert_eq!(
        steps[0].status,
        WorkflowStepStatus::Running,
        "worker untouched"
    );
}

#[tokio::test]
async fn assembly_publication_honors_project_policy_and_survives_redelivery() {
    let mut store = temp_store().await;
    let limits = std::sync::Arc::make_mut(&mut store.limits);
    limits.default_task_timeout_secs = 3600;

    store
        .create_repository(&agentgrid_common::CreateRepositoryRequest {
            name: "demo".into(),
            git_url: "https://github.com/acme/demo.git".into(),
            default_branch: "trunk".into(),
            validation_command: None,
            requirements: None,
        })
        .await
        .unwrap();
    assert_eq!(
        store.project_push_mode("demo").await.unwrap().as_deref(),
        Some("default")
    );
    assert!(store.set_project_push_mode("demo", "force").await.is_err());
    let poll = agentgrid_common::PollRequest {
        node_id: "n1".into(),
        name: "n1".into(),
        adapters: vec!["mock".into()],
        repositories: vec!["*".into()],
        max_concurrency: 4,
        protocol_version: None,
    };
    store.register_or_touch_node(&poll).await.unwrap();
    assert_eq!(store.project_push_settings("demo").await.unwrap().unwrap().1,"automatic");
    for (mode, approval, explicit, deny) in [
        ("default","automatic",false,false), ("branch","automatic",false,false),
        ("default","verifier",false,false), ("branch","manual",false,false),
        ("default","manual",false,true), ("off","manual",false,false),
        ("default","automatic",true,false),
    ] {
        let reviewed = explicit || mode != "off" && approval != "automatic";
        let timed = mode == "branch";
        let monitored = mode != "off";
        std::sync::Arc::make_mut(&mut store.limits).assembly_worker_timeout_secs =
            timed.then_some(10_800);
        store.set_project_push_settings("demo", mode, approval).await.unwrap();
        let run = store
            .create_assembly_run(
                &agentgrid_common::AssemblyRequest {
                    goal: "update docs".into(),
                    watchdog_after: if timed { 0 } else { agentgrid_common::default_watchdog_after() },
                    monitor_interval_secs: if monitored { 90 } else { 0 },
                    repository: Some("demo".into()),
                    auto_push: true,
                    post_merge_review: explicit,
                    auto_approve_plan: true,
                    ..Default::default()
                },
                65536,
            )
            .await
            .unwrap();
        let tpl = store.get_workflow_template(&run.template_id).await.unwrap().unwrap();
        let budget = tpl.budget.unwrap();
        assert_eq!(budget.max_wall_seconds, None);
        assert_eq!(budget.max_rounds, None);
        assert_eq!(run.post_merge_review, reviewed);
        store.set_project_push_settings("demo", mode, "automatic").await.unwrap();
        for step in ["front", "arch", "worker", "collect", "verify"] {
            if step == "verify" && !reviewed { break; }
            if step == "worker" {
                // Approval expands the DAG and returns. New steps activate on the next tick.
                store.tick_workflow_run(&run.id).await.unwrap();
            }
            store.tick_workflow_run(&run.id).await.unwrap();
            if step == "verify" && approval == "manual" {
                store.tick_workflow_run(&run.id).await.unwrap();
                assert!(store.try_assign("n1").await.unwrap().is_none());
                let pending = store.list_approvals(Some(agentgrid_common::ApprovalStatus::Pending),None,None).await.unwrap();
                assert_eq!(pending.len(),1);
                assert!(pending[0].permission.contains(&run.id));
                assert!(pending[0].permission.contains(&"a".repeat(40)));
                let event = if deny { agentgrid_common::ApprovalEvent::Deny } else { agentgrid_common::ApprovalEvent::Allow };
                assert!(store.answer_approval(&pending[0].id,event,None,"admin").await.unwrap());
                store.tick_workflow_run(&run.id).await.unwrap();
                if deny {
                    assert!(store.try_assign("n1").await.unwrap().is_none());
                    break;
                }
            }
            let a = store
                .try_assign("n1")
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("missing {step} in {mode}"));
            let task = store.show_task(&a.task_id).await.unwrap().unwrap();
            let retries = step == "worker" && !timed;
            assert_eq!(task.max_attempts, if retries { 101 } else { 1 });
            let a = if retries {
                store.ack_attempt(&a.attempt_id).await.unwrap();
                store.complete_attempt(&a.attempt_id, &CompleteAttemptRequest {
                    exit_code: 1, error_code: Some("agent_failed".into()),
                    commit_sha: None, resolved_base_sha: None, remote_head_at_start: None,
                    remote_head_at_finish: None, acp_session_id: None, provenance: None,
                    plan: None, pending_artifacts: vec![], validation_rounds: 0,
                }).await.unwrap();
                store.tick_workflow_run(&run.id).await.unwrap();
                let retry = store.try_assign("n1").await.unwrap().unwrap();
                assert_eq!(retry.task_id, a.task_id);
                assert_ne!(retry.attempt_id, a.attempt_id);
                retry
            } else {
                a
            };
            let replay = store
                .unacked_assignments("n1")
                .await
                .unwrap()
                .pop()
                .unwrap();
            assert_eq!(a.publication, replay.publication);
            let final_step = if reviewed { "verify" } else { "collect" };
            let expected_push = (step == final_step && mode != "off").then(|| agentgrid_common::AssemblyPublish {
                run_id: run.id.clone(),
                separate_branch: mode == "branch",
            });
            assert_eq!(a.publication, expected_push);
            store.set_project_push_mode("demo", "off").await.unwrap();
            let a = store.unacked_assignments("n1").await.unwrap().pop().unwrap();
            let expected = if timed && step == "worker" { 10_800 } else { 3600 };
            assert_eq!(a.monitor_managed, monitored && !timed && step == "worker");
            assert_eq!(a.monitor_managed, replay.monitor_managed);
            assert_eq!(a.timeout_secs, expected, "initial {step}");
            assert_eq!(replay.timeout_secs, expected, "redelivered {step}");
            assert_eq!(a.read_only, matches!(step, "front" | "arch" | "verify"));
            assert_eq!(a.read_only, replay.read_only);
            assert_eq!(a.upstream_commits, replay.upstream_commits);
            if step == "verify" {
                assert!(a.read_only);
                assert_eq!(a.default_branch, "trunk");
                // Mode was flipped to `off` after run creation, so even an old
                // push request must not be assigned publication.
                assert!(a.publication.is_none());
            } else {
                assert!(a.publication.is_none());
            }
            store.set_project_push_mode("demo",mode).await.unwrap();
            store.ack_attempt(&a.attempt_id).await.unwrap();
            if step == "verify" {
                store.ingest_events(&a.attempt_id, &IngestEventsRequest { events: vec![IncomingEvent {
                    sequence: 1, r#type: agentgrid_common::EventType::Result,
                    payload: serde_json::json!({"text":"APPROVE"}),
                }]}).await.unwrap();
            }
            store
                .complete_attempt(
                    &a.attempt_id,
                    &CompleteAttemptRequest {
                        exit_code: 0,
                        commit_sha: Some("a".repeat(40)),
                        error_code: None,
                        resolved_base_sha: None,
                        remote_head_at_start: None,
                        remote_head_at_finish: None,
                        acp_session_id: None,
                        provenance: None,
                        pending_artifacts: vec![],
                        validation_rounds: 0,
                        plan: (step == "arch").then(|| "- id: w1\n  prompt: do work\n".into()),
                    },
                )
                .await
                .unwrap();
        }
        store.tick_workflow_run(&run.id).await.unwrap();
        assert_eq!(
            store
                .get_workflow_run(&run.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            if deny { WorkflowRunStatus::Blocked } else { WorkflowRunStatus::Succeeded }
        );
    }
}

#[tokio::test]
async fn front_gate_and_research_cannot_write_validate_or_push_on_redelivery() {
    let store = temp_store().await;
    store
        .register_or_touch_node(&agentgrid_common::PollRequest {
            node_id: "gate".into(),
            name: "gate".into(),
            adapters: vec!["mock".into()],
            repositories: vec!["*".into()],
            max_concurrency: 1,
            protocol_version: None,
        })
        .await
        .unwrap();
    let mut req = agentgrid_common::CreateTaskRequest::new("inspect plan", "demo", "mock");
    req.fallback_role = Some("front".into());
    req.validation_command = Some("make test".into());
    req.github_push = true;
    req.github_repo = Some("acme/demo".into());
    store.create_task(&req).await.unwrap();
    let first = store.try_assign("gate").await.unwrap().unwrap();
    let replay = store
        .unacked_assignments("gate")
        .await
        .unwrap()
        .pop()
        .unwrap();
    for a in [first, replay] {
        assert!(a.read_only);
        assert!(a.validation_command.is_none());
        assert!(!a.github_push && !a.github_create && a.publication.is_none());
    }
}

#[tokio::test]
async fn assembly_series_recovers_across_restarts_without_replaying_a_push() {
    for reviewed in [false,true] {
        check_series_restart(reviewed).await;
    }
}

async fn check_series_restart(reviewed: bool) {
    use agentgrid_common::{AssemblyRequest, EventType, IncomingEvent, IngestEventsRequest};
    let path = std::env::temp_dir().join(format!("ag-series-{}.db", Uuid::new_v4()));
    let path = path.to_str().unwrap();
    let store = Store::open(path).await.unwrap();
    store
        .create_repository(&agentgrid_common::CreateRepositoryRequest {
            name: "demo".into(),
            git_url: "https://github.com/acme/demo.git".into(),
            default_branch: "trunk".into(),
            validation_command: None,
            requirements: None,
        })
        .await
        .unwrap();
    let cid = store.create_conversation("mock", "demo").await.unwrap().id;
    store.set_chat_conversation(42, &cid).await.unwrap();
    let req = AssemblyRequest {
        repository: Some("demo".into()),
        auto_push: true,
        auto_approve_plan: true,
        post_merge_review: reviewed,
        ..Default::default()
    };
    let goals = ["one".into(), "two".into(), "three".into()];
    let id = store
        .start_assembly_series(42, 7, &cid, &goals, req.clone(), 65536)
        .await
        .unwrap();
    assert_eq!(
        store
            .start_assembly_series(42, 7, &cid, &goals, req.clone(), 65536)
            .await
            .unwrap(),
        id
    );
    assert!(store
        .start_assembly_series(42, 8, &cid, &goals, req.clone(), 65536)
        .await
        .is_err());
    let first = store.running_workflow_run_ids().await.unwrap();
    assert_eq!(first.len(), 1);
    let run = &first[0];
    store
        .register_or_touch_node(&agentgrid_common::PollRequest {
            node_id: "n1".into(),
            name: "n1".into(),
            adapters: vec!["mock".into()],
            repositories: vec!["*".into()],
            max_concurrency: 4,
            protocol_version: None,
        })
        .await
        .unwrap();
    let sha = "a".repeat(40);
    for step in ["front", "arch", "worker", "collect", "verify"] {
        if step == "verify" && !reviewed { break; }
        if step == "worker" {
            store.tick_workflow_run(run).await.unwrap();
        }
        store.tick_workflow_run(run).await.unwrap();
        store.advance_assembly_series().await.unwrap();
        let a = store.try_assign("n1").await.unwrap().unwrap();
        store.ack_attempt(&a.attempt_id).await.unwrap();
        if a.publication.is_some() {
            assert_eq!(step, if reviewed { "verify" } else { "collect" });
            store.ingest_events(&a.attempt_id,&IngestEventsRequest{events:vec![IncomingEvent{
                sequence:1,r#type:EventType::Result,payload:serde_json::json!({"text":"APPROVE"}),
            }, IncomingEvent { sequence:2,r#type:EventType::Status,
                payload:serde_json::json!({"kind":"assembly_publish","status":"pushed","branch":"trunk","sha":sha}),
            }]}).await.unwrap();
        }
        store
            .complete_attempt(
                &a.attempt_id,
                &CompleteAttemptRequest {
                    exit_code: 0,
                    commit_sha: Some(sha.clone()),
                    plan: (step == "arch").then(|| "- id: w1\n  prompt: do work\n".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }
    store.tick_workflow_run(run).await.unwrap();
    assert!(store.series_reports().await.unwrap().is_empty());
    store.pool().close().await;
    let store = Store::open(path).await.unwrap();
    let (a, b) = tokio::join!(
        store.advance_assembly_series(),
        store.advance_assembly_series()
    );
    a.unwrap();
    b.unwrap();
    let next = store.running_workflow_run_ids().await.unwrap();
    assert_eq!(next.len(), 1);
    let second = store.get_workflow_run(&next[0]).await.unwrap().unwrap();
    assert_eq!(second.base_commit, Some(sha));
    assert_eq!(second.context.as_deref(), Some("two"));
    store.pool().close().await;
    let store = Store::open(path).await.unwrap();
    store.advance_assembly_series().await.unwrap();
    assert_eq!(store.running_workflow_run_ids().await.unwrap(), next);
    let reports = store.series_reports().await.unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0]["run_id"], run.as_str());
    store.ack_series_report(run).await.unwrap();
    store.ack_series_report(run).await.unwrap();
    assert!(store.series_reports().await.unwrap().is_empty());
    // Success with no verified push must stop rather than launch item three.
    sqlx::query("UPDATE workflow_runs SET status='succeeded' WHERE id=?")
        .bind(&second.id)
        .execute(store.pool())
        .await
        .unwrap();
    store.advance_assembly_series().await.unwrap();
    assert!(store.running_workflow_run_ids().await.unwrap().is_empty());
    assert_eq!(
        store
            .list_conversation_messages(&cid, 0, 100)
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(store.series_reports().await.unwrap().len(), 1);
    assert_eq!(
        store
            .start_assembly_series(42, 7, &cid, &goals, req, 65536)
            .await
            .unwrap(),
        id
    );
    assert!(store.running_workflow_run_ids().await.unwrap().is_empty());
    store.pool().close().await;
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn project_plans_isolate_repositories_and_reject_late_scan() {
    use agentgrid_common::plans::{valid_paths, PlanScan};
    for bad in ["../other.md", "/plan", "x/.git/config", "dir\\file", "x\ny"] {
        assert!(!valid_paths(&[bad.to_owned()]));
    }
    let path = std::env::temp_dir().join(format!("ag-plan-{}.db", Uuid::new_v4()));
    let path = path.to_str().unwrap();
    let store = Store::open(path).await.unwrap();
    for name in ["one", "two"] {
        store
            .create_repository(&agentgrid_common::CreateRepositoryRequest {
                name: name.into(),
                git_url: format!("https://github.com/acme/{name}.git"),
                default_branch: "trunk".into(),
                validation_command: None,
                requirements: None,
            })
            .await
            .unwrap();
    }
    let mut plans = store.project_plans("one").await.unwrap().unwrap();
    let mut old = plans.clone();
    plans.manual = vec!["work/next.md".into()];
    assert!(store.update_project_plans("one", &plans).await.unwrap());
    old.scan = Some(PlanScan::default());
    assert!(!store.update_project_plans("one", &old).await.unwrap());
    let mut updated = store.project_plans("one").await.unwrap().unwrap();
    updated.scan = Some(PlanScan {
        missing: updated.manual.clone(),
        paths: vec!["renamed.md".into()],
        truncated: false,
    });
    assert!(store.update_project_plans("one", &updated).await.unwrap());
    store.pool().close().await;
    let store = Store::open(path).await.unwrap();
    let saved = store.project_plans("one").await.unwrap().unwrap();
    assert_eq!(saved.manual, plans.manual);
    assert_eq!(saved.scan, updated.scan);
    assert!(store
        .project_plans("two")
        .await
        .unwrap()
        .unwrap()
        .manual
        .is_empty());
    store.pool().close().await;
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn assembly_architect_inherits_only_a_shared_front_chain() {
    for (front, brain, adapter, dedicated, expected, budget) in [
        (None, None, "mock", false, "front", 3_i64),
        (Some("a"), None, "mock", false, "front", 3),
        (Some("a"), Some("a"), "mock", false, "front", 3),
        (Some("a"), Some("b"), "mock", false, "brain", 1),
        (None, None, "claude", false, "brain", 1),
        (None, None, "mock", true, "brain", 2),
    ] {
        let s = temp_store().await;
        s.write_one(sqlx::query(
            "INSERT INTO role_model_fallbacks(role,model_ids_json,created_at) VALUES('front','[1,2]','now')",
        )).await.unwrap();
        if dedicated {
            s.write_one(sqlx::query(
                "INSERT INTO role_model_fallbacks(role,model_ids_json,created_at) VALUES('brain','[3]','now')",
            )).await.unwrap();
        }
        let run = s.create_assembly_run(&agentgrid_common::AssemblyRequest {
            goal: "build".into(),
            repository: Some("demo".into()),
            front_adapter: Some("mock".into()),
            brain_adapter: Some(adapter.into()),
            front_model: front.map(str::to_owned),
            brain_model: brain.map(str::to_owned),
            ..Default::default()
        }, 65536).await.unwrap();
        s.write_one(sqlx::query(
            "UPDATE workflow_steps SET status='succeeded' WHERE run_id=? AND step_id='front'",
        ).bind(&run.id)).await.unwrap();
        let created = s.tick_workflow_run(&run.id).await.unwrap();
        assert_eq!(created.len(), 1);
        let got: (String, i64) = sqlx::query_as(
            "SELECT fallback_role,max_attempts FROM tasks WHERE id=?",
        ).bind(&created[0]).fetch_one(&s.pool).await.unwrap();
        assert_eq!(got, (expected.to_owned(), budget));
    }
}

#[tokio::test]
async fn monitored_assembly_preserves_explicit_wall_budget() {
    let store = temp_store().await;
    let run = store.create_assembly_run(&agentgrid_common::AssemblyRequest {
        goal: "explicit budget".into(),
        auto_approve_plan: true,
        monitor_interval_secs: 90,
        budget: Some(agentgrid_common::WorkflowBudget {
            max_wall_seconds: Some(7200),
            ..Default::default()
        }),
        ..Default::default()
    }, 65536).await.unwrap();
    let tpl = store.get_workflow_template(&run.template_id).await.unwrap().unwrap();
    assert_eq!(tpl.budget.unwrap().max_wall_seconds, Some(7200));
}
#[tokio::test]
async fn serial_assembly_gets_one_review_then_dispatches_in_parallel_and_collects_in_order() {
    let mut store = temp_store().await;
    let limits = std::sync::Arc::make_mut(&mut store.limits);
    limits.reserve_front_slot = true;
    limits.worker_memory_mb = 1024;
    limits.worker_build_jobs = 1;
    store
        .register_or_touch_node(&agentgrid_common::PollRequest {
            node_id: "n1".into(),
            name: "n1".into(),
            adapters: vec!["mock".into()],
            repositories: vec!["*".into()],
            max_concurrency: 5,
            protocol_version: None,
        })
        .await
        .unwrap();
    store
        .write_one(sqlx::query(
            "UPDATE nodes SET free_memory_mb=2048,max_rss_mib=4096,cpu_count=4",
        ))
        .await
        .unwrap();
    let run = store
        .create_assembly_run(
            &agentgrid_common::AssemblyRequest {
                goal: "Build independent modules".into(),
                repository: Some("demo".into()),
                auto_approve_plan: true,
                ..Default::default()
            },
            65536,
        )
        .await
        .unwrap();
    let chain = "- id: a\n  prompt: A\n- id: b\n  prompt: B\n  depends_on: [a]\n- id: c\n  prompt: C\n  depends_on: [b]";
    let revised = "- id: final\n  prompt: checklist\n  depends_on: [a, b, c, d]\n- id: a\n  prompt: A\n- id: c\n  prompt: C\n- id: b\n  prompt: B\n- id: d\n  prompt: D";
    for (i, plan) in [None, Some(chain), Some(revised)].into_iter().enumerate() {
        store.tick_workflow_run(&run.id).await.unwrap();
        let a = store
            .try_assign("n1")
            .await
            .unwrap()
            .expect("planning assignment");
        assert!(a.read_only);
        assert_eq!(a.prompt.contains("Parallelism review:"), i == 2);
        store.ack_attempt(&a.attempt_id).await.unwrap();
        store
            .complete_attempt(
                &a.attempt_id,
                &CompleteAttemptRequest {
                    exit_code: 0,
                    commit_sha: None,
                    error_code: None,
                    resolved_base_sha: None,
                    remote_head_at_start: None,
                    remote_head_at_finish: None,
                    acp_session_id: None,
                    provenance: None,
                    pending_artifacts: vec![],
                    validation_rounds: 0,
                    plan: plan.map(str::to_owned),
                },
            )
            .await
            .unwrap();
        store.tick_workflow_run(&run.id).await.unwrap();
    }
    store.tick_workflow_run(&run.id).await.unwrap();
    let steps = store.get_workflow_run_steps(&run.id).await.unwrap();
    let collect = steps.iter().find(|s| s.step_id == "collect").unwrap();
    assert_eq!(collect.depends_on, ["a", "c", "b", "d", "final"]);
    let mut batch = store.try_assign_batch("n1", 5).await.unwrap();
    assert_eq!(batch.len(), 2);
    assert!(store.try_assign("n1").await.unwrap().is_none());
    store
        .write_one(sqlx::query(
            "UPDATE nodes SET free_memory_mb=5000,load_avg=6.0",
        ))
        .await
        .unwrap();
    assert!(store.try_assign("n1").await.unwrap().is_none());
    store
        .write_one(sqlx::query("UPDATE nodes SET load_avg=1.0"))
        .await
        .unwrap();
    batch.extend(store.try_assign_batch("n1", 5).await.unwrap());
    assert_eq!(batch.len(), 4);
    for a in batch {
        assert_eq!(a.workflow_role.as_deref(), Some("worker"));
        assert_eq!(a.adapter_env_overrides["CARGO_BUILD_JOBS"], "1");
        assert!(a.publication.is_none());
    }
}

#[tokio::test]
async fn successful_process_cannot_approve_a_rejected_assembly_review() {
    for (reply, code) in [
        (Some("REJECT: tests failed"), "verification_rejected"),
        (Some("All other checks pass. The implementation is missing."), "verification_rejected"),
        (None, "verification_missing"),
    ] {
        let s = temp_store().await;
        let steps = [step("check", &[], WorkflowRole::Verifier),
                     step("mark", &["check"], WorkflowRole::Worker)];
        let tpl = s.create_workflow_template("check", &steps, &None).await.unwrap();
        let run = s.create_workflow_run(&tpl.id, None, None, None).await.unwrap();
        sqlx::query("UPDATE workflow_runs SET assembly=1 WHERE id=?")
            .bind(&run.id).execute(&s.pool).await.unwrap();
        s.register_or_touch_node(&agentgrid_common::PollRequest {
            node_id: "n1".into(), name: "n1".into(), adapters: vec!["mock".into()],
            repositories: vec!["*".into()], max_concurrency: 2, protocol_version: None,
        }).await.unwrap();
        s.tick_workflow_run(&run.id).await.unwrap();
        let a = s.try_assign("n1").await.unwrap().unwrap();
        s.ack_attempt(&a.attempt_id).await.unwrap();
        if let Some(text) = reply {
            s.ingest_events(&a.attempt_id, &IngestEventsRequest { events: vec![IncomingEvent {
                sequence: 1, r#type: agentgrid_common::EventType::Result,
                payload: serde_json::json!({"text": text}),
            }]}).await.unwrap();
        }
        s.complete_attempt(&a.attempt_id, &CompleteAttemptRequest::default()).await.unwrap();
        assert_eq!(s.show_task(&a.task_id).await.unwrap().unwrap().error_code.as_deref(), Some(code));
        assert!(s.tick_workflow_run(&run.id).await.unwrap().is_empty());
        assert!(s.try_assign("n1").await.unwrap().is_none());
    }
}

#[tokio::test]
async fn merge_conflict_blocks_once_and_survives_projection_without_events() {
    let store = temp_store().await;
    let mut task = step("collect", &[], WorkflowRole::Collector);
    task.retryable = Some(true);
    task.max_attempts = Some(100);
    let tpl = store.create_workflow_template("merge", &[task], &None).await.unwrap();
    let run = store.create_workflow_run(&tpl.id, None, None, None).await.unwrap();
    store.register_or_touch_node(&agentgrid_common::PollRequest {
        node_id: "n1".into(), name: "n1".into(), adapters: vec!["mock".into()],
        repositories: vec!["*".into()], max_concurrency: 2, protocol_version: None,
    }).await.unwrap();
    store.tick_workflow_run(&run.id).await.unwrap();
    let a = store.try_assign("n1").await.unwrap().unwrap();
    sqlx::query("UPDATE tasks SET max_attempts=101 WHERE id=?")
        .bind(&a.task_id).execute(&store.pool).await.unwrap();
    let code = "merge_conflict:25e3d25b:crates/gateway/src/main.rs";
    store.complete_attempt(&a.attempt_id, &CompleteAttemptRequest {
        exit_code: 1, error_code: Some(code.into()), ..Default::default()
    }).await.unwrap();
    assert!(store.tick_workflow_run(&run.id).await.unwrap().is_empty());
    let projection = store.get_workflow_run_projection(&run.id).await.unwrap().unwrap();
    assert_eq!(projection.run.status, WorkflowRunStatus::Blocked);
    assert_eq!(projection.steps[0].error_code.as_deref(), Some(code));
    assert!(store.try_assign("n1").await.unwrap().is_none());
}

#[tokio::test]
async fn conflict_recovery_reviews_before_resuming_and_escalates_once() {
    for mode in ["approve", "reject", "exhaust", "parked"] {
        let s = temp_store().await;
        let tpl = s
            .create_workflow_template(
                "conflict",
                &[
                    step("w1", &[], WorkflowRole::Worker),
                    step("w2", &[], WorkflowRole::Worker),
                    step("w5", &["w1", "w2"], WorkflowRole::Worker),
                    step("collect", &["w1", "w2", "w5"], WorkflowRole::Collector),
                ],
                &None,
            )
            .await
            .unwrap();
        let run = s
            .create_workflow_run(&tpl.id, None, None, None)
            .await
            .unwrap();
        let front = super::super::fallback_tests::catalog(&s, "planner").await;
        let worker = super::super::fallback_tests::catalog(&s, "builder").await;
        s.set_model_catalog_selection(&crate::store::model_catalog::CatalogSelection {
            front_id: Some(front),
            brain_id: None,
            worker_id: Some(worker),
        }).await.unwrap();
        sqlx::query("UPDATE workflow_runs SET assembly=?,adapter='mock',front_adapter='mock',brain_adapter='mock' WHERE id=?")
            .bind(mode != "parked").bind(&run.id).execute(&s.pool).await.unwrap();
        s.register_or_touch_node(&agentgrid_common::PollRequest {
            node_id: "n".into(),
            name: "n".into(),
            adapters: vec!["mock".into()],
            repositories: vec!["*".into()],
            max_concurrency: 4,
            protocol_version: None,
        })
        .await
        .unwrap();
        s.tick_workflow_run(&run.id).await.unwrap();
        for c in ["a", "b"] {
            let a = s.try_assign("n").await.unwrap().unwrap();
            s.ack_attempt(&a.attempt_id).await.unwrap();
            s.complete_attempt(
                &a.attempt_id,
                &CompleteAttemptRequest {
                    commit_sha: Some(c.repeat(40)),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
        s.tick_workflow_run(&run.id).await.unwrap();
        let a = s.try_assign("n").await.unwrap().unwrap();
        let original = a.upstream_commits.clone();
        assert_eq!(original.len(), 2);
        let failure = CompleteAttemptRequest {
            exit_code: 1,
            error_code: Some("merge_conflict:c6c00525:tests.rs".into()),
            ..Default::default()
        };
        s.complete_attempt(&a.attempt_id, &failure).await.unwrap();
        let (a, b) = tokio::join!(s.tick_workflow_run(&run.id), s.tick_workflow_run(&run.id));
        a.unwrap();
        b.unwrap();
        if mode == "parked" {
            sqlx::query("UPDATE workflow_runs SET assembly=1 WHERE id=?")
                .bind(&run.id)
                .execute(&s.pool)
                .await
                .unwrap();
            s.resume_merge_conflict(&run.id).await.unwrap();
        }
        assert_eq!(s.get_workflow_run_steps(&run.id).await.unwrap().len(), 6);
        for round in 0..2 {
            s.tick_workflow_run(&run.id).await.unwrap();
            let m = s.try_assign("n").await.unwrap().unwrap();
            assert_eq!(m.workflow_role.as_deref(), Some("integrator"));
            assert!(!m.read_only && !m.github_push && m.publication.is_none());
            assert_eq!(m.upstream_commits, original);
            assert_eq!(m.adapter_env_overrides["MODEL"], if round == 0 { "builder" } else { "planner" });
            assert!(m.prompt.contains("tests.rs") && m.prompt.contains("do w1"));
            if round == 1 {
                assert!(m.prompt.contains("Architect escalation"));
                if mode == "reject" {
                    assert!(m.prompt.contains("lost assertions"));
                }
            }
            assert!(s.try_assign("n").await.unwrap().is_none());
            s.ack_attempt(&m.attempt_id).await.unwrap();
            if mode == "exhaust" {
                s.complete_attempt(&m.attempt_id, &failure).await.unwrap();
                s.tick_workflow_run(&run.id).await.unwrap();
                continue;
            }
            let sha = if round == 0 { "c" } else { "d" }.repeat(40);
            s.complete_attempt(
                &m.attempt_id,
                &CompleteAttemptRequest {
                    commit_sha: Some(sha.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            s.tick_workflow_run(&run.id).await.unwrap();
            let v = s.try_assign("n").await.unwrap().unwrap();
            assert!(v.read_only && v.publication.is_none());
            assert_eq!(v.upstream_commits, [sha.clone()]);
            assert_eq!(v.adapter_env_overrides["MODEL"], "planner");
            s.ack_attempt(&v.attempt_id).await.unwrap();
            let reject = mode == "reject" && round == 0;
            let reply = if reject {
                "REJECT: lost assertions"
            } else {
                "APPROVE"
            };
            s.ingest_events(
                &v.attempt_id,
                &IngestEventsRequest {
                    events: vec![IncomingEvent {
                        sequence: 1,
                        r#type: agentgrid_common::EventType::Result,
                        payload: serde_json::json!({"text":reply}),
                    }],
                },
            )
            .await
            .unwrap();
            s.complete_attempt(&v.attempt_id, &CompleteAttemptRequest::default())
                .await
                .unwrap();
            s.tick_workflow_run(&run.id).await.unwrap();
            if reject {
                continue;
            }
            let w = s.try_assign("n").await.unwrap().unwrap();
            assert!(w.prompt.contains("do w5"));
            assert_eq!(w.upstream_commits, [sha.clone()]);
            s.ack_attempt(&w.attempt_id).await.unwrap();
            s.complete_attempt(
                &w.attempt_id,
                &CompleteAttemptRequest {
                    commit_sha: Some("e".repeat(40)),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            s.tick_workflow_run(&run.id).await.unwrap();
            let collector = s.try_assign("n").await.unwrap().unwrap();
            assert_eq!(collector.upstream_commits, [sha, "e".repeat(40)]);
            break;
        }
        if mode == "exhaust" {
            s.resume_merge_conflict(&run.id).await.unwrap();
            assert_eq!(
                s.get_workflow_run(&run.id).await.unwrap().unwrap().status,
                WorkflowRunStatus::Blocked
            );
            assert!(s.try_assign("n").await.unwrap().is_none());
        }
    }
}

#[tokio::test]
async fn operator_recovery_is_fenced_and_never_waives_a_rejection() {
    for mode in ["resume", "reject", "switch", "cancel", "auto-fix", "auto-retry", "auto-switch"] {
        let s = temp_store().await;
        let role = if matches!(mode, "reject" | "auto-fix") {
            WorkflowRole::Verifier
        } else {
            WorkflowRole::Worker
        };
        let tpl = s
            .create_workflow_template(
                "recovery",
                &[
                    step("check", &[], role),
                    step("later", &["check"], WorkflowRole::Worker),
                ],
                &None,
            )
            .await
            .unwrap();
        let run = s
            .create_workflow_run(&tpl.id, None, None, None)
            .await
            .unwrap();
        sqlx::query("UPDATE workflow_runs SET assembly=1,adapter='mock' WHERE id=?")
            .bind(&run.id)
            .execute(&s.pool)
            .await
            .unwrap();
        s.register_or_touch_node(&agentgrid_common::PollRequest {
            node_id: "node".into(),
            name: "node".into(),
            adapters: vec!["mock".into()],
            repositories: vec!["*".into()],
            max_concurrency: 4,
            protocol_version: None,
        })
        .await
        .unwrap();
        s.tick_workflow_run(&run.id).await.unwrap();
        let a = s.try_assign("node").await.unwrap().unwrap();
        s.ack_attempt(&a.attempt_id).await.unwrap();
        if matches!(mode, "reject" | "auto-fix") {
            s.ingest_events(
                &a.attempt_id,
                &IngestEventsRequest {
                    events: vec![IncomingEvent {
                        sequence: 1,
                        r#type: agentgrid_common::EventType::Result,
                        payload: serde_json::json!({"text":"REJECT: lost assertions"}),
                    }],
                },
            )
            .await
            .unwrap();
        }
        s.complete_attempt(
            &a.attempt_id,
            &CompleteAttemptRequest {
                exit_code: if matches!(mode, "reject" | "auto-fix") { 0 } else { 1 },
                error_code: matches!(mode, "auto-retry" | "auto-switch").then(|| "agent_failed".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        s.tick_workflow_run(&run.id).await.unwrap();
        if matches!(mode, "switch" | "auto-switch") {
            assert!(s
                .operator_recovery(&run.id, &a.task_id, "switch", "", 45)
                .await
                .is_err());
            let alt = super::super::fallback_tests::catalog(&s, "backup").await;
            sqlx::query("UPDATE tasks SET fallback_role='worker' WHERE id=?")
                .bind(&a.task_id)
                .execute(&s.pool)
                .await
                .unwrap();
            s.set_role_fallbacks("worker", &[alt]).await.unwrap();
        }
        let info = s
            .operator_recovery(&run.id, &a.task_id, "options", "", 45)
            .await
            .unwrap();
        assert_eq!(info["eligible"], true);
        assert!(s
            .operator_recovery(&run.id, "stale", "resume", "", 45)
            .await
            .is_err());
        if mode == "auto-fix" {
            assert_eq!(info["automatic"], serde_json::json!(["fix"]));
            assert!(s.operator_recovery(&run.id, &a.task_id, "auto-retry", "", 45).await.is_err());
        }
        if mode == "auto-retry" {
            for code in ["permission_denied", "budget_exceeded", "push_failed", "approval_timeout", "unknown"] {
                sqlx::query("UPDATE tasks SET error_code=? WHERE id=?").bind(code).bind(&a.task_id)
                    .execute(&s.pool).await.unwrap();
                assert!(s.operator_recovery(&run.id, &a.task_id, "auto-retry", "", 45).await.is_err());
            }
            sqlx::query("UPDATE tasks SET error_code='agent_failed' WHERE id=?").bind(&a.task_id)
                .execute(&s.pool).await.unwrap();
        }
        let action = if mode == "reject" { "resume" } else { mode };
        let note = if matches!(mode, "switch" | "auto-switch") { "test/backup" } else { "retain tests" };
        let (one, two) = tokio::join!(
            s.operator_recovery(&run.id, &a.task_id, action, note, 45),
            s.operator_recovery(&run.id, &a.task_id, action, note, 45)
        );
        assert_ne!(one.is_ok(), two.is_ok(), "{one:?} {two:?}");
        s.tick_workflow_run(&run.id).await.unwrap();
        if mode == "cancel" {
            assert_eq!(
                s.get_workflow_run(&run.id).await.unwrap().unwrap().status,
                WorkflowRunStatus::Cancelled
            );
            continue;
        }
        let next = s.try_assign("node").await.unwrap().unwrap();
        assert_ne!(a.task_id, next.task_id);
        if mode.starts_with("auto-") {
            assert!(!next.prompt.contains("retain tests"));
        } else if mode != "switch" {
            assert!(next.prompt.contains("retain tests"));
        }
        assert!(s.try_assign("node").await.unwrap().is_none());
        if matches!(mode, "switch" | "auto-switch") {
            assert_eq!(next.adapter_env_overrides["MODEL"], "backup");
        }
        if mode == "auto-retry" {
            s.ack_attempt(&next.attempt_id).await.unwrap();
            s.complete_attempt(&next.attempt_id, &CompleteAttemptRequest {
                exit_code: 1, error_code: Some("agent_failed".into()), ..Default::default()
            }).await.unwrap();
            s.tick_workflow_run(&run.id).await.unwrap();
            let remaining = s.operator_recovery(&run.id, &next.task_id, "options", "", 45).await.unwrap();
            assert_eq!(remaining["automatic"], serde_json::json!(["fix"]));
            assert!(s.operator_recovery(&run.id, &next.task_id, "auto-retry", "", 45).await.is_err());
        }
        if matches!(mode, "reject" | "auto-fix") {
            assert_eq!(next.workflow_role.as_deref(), Some("integrator"));
            assert!(next.prompt.contains("lost assertions") && !next.github_push);
            s.ack_attempt(&next.attempt_id).await.unwrap();
            s.complete_attempt(
                &next.attempt_id,
                &CompleteAttemptRequest {
                    commit_sha: Some("d".repeat(40)),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            s.tick_workflow_run(&run.id).await.unwrap();
            let review = s.try_assign("node").await.unwrap().unwrap();
            assert!(review.read_only);
            assert_eq!(review.upstream_commits, ["d".repeat(40)]);
            s.ack_attempt(&review.attempt_id).await.unwrap();
            s.ingest_events(&review.attempt_id, &IngestEventsRequest {
                events: vec![IncomingEvent {
                    sequence: 1,
                    r#type: agentgrid_common::EventType::Result,
                    payload: serde_json::json!({"text":"REJECT: lost   assertions"}),
                }],
            }).await.unwrap();
            s.complete_attempt(&review.attempt_id, &CompleteAttemptRequest::default()).await.unwrap();
            s.tick_workflow_run(&run.id).await.unwrap();
            let opts = s.operator_recovery(&run.id, &review.task_id, "options", "", 45).await.unwrap();
            assert_eq!(opts["review_stop"], "repeated_report");
            assert_eq!(opts["automatic"], serde_json::json!([]));
            assert!(s.operator_recovery(&run.id, &review.task_id, "auto-fix", "", 45).await.is_err());
        }
    }
}

#[tokio::test]
async fn assembly_verifier_gets_a_qualified_route_and_its_own_scheduling_lane() {
    for dedicated in [false, true] {
        let s = temp_store().await;
        let front = super::super::fallback_tests::catalog(&s, "flash:free").await;
        let other = super::super::fallback_tests::catalog(&s, "backup").await;
        s.set_role_fallbacks("front", &[front, other]).await.unwrap();
        if dedicated {
            s.set_role_fallbacks("brain", &[other]).await.unwrap();
        }
        let tpl = s.create_workflow_template(
            "review", &[step("w6", &[], WorkflowRole::Verifier)], &None,
        ).await.unwrap();
        let run = s.create_workflow_run(&tpl.id, None, Some("demo"), None).await.unwrap();
        sqlx::query("UPDATE workflow_runs SET assembly=1,adapter='omp',front_adapter='dsh',brain_adapter='dsh' WHERE id=?")
            .bind(&run.id).execute(&s.pool).await.unwrap();
        let created = s.tick_workflow_run(&run.id).await.unwrap();
        let task = s.show_task(&created[0]).await.unwrap().unwrap();
        assert_eq!(task.adapter, "dsh");
        assert_eq!(task.adapter_env_overrides["AGENTGRID_DSH_MODEL"],
            if dedicated { "test/backup" } else { "test/flash:free" });
        assert_eq!(task.max_attempts, if dedicated { 2 } else { 3 });
        let lane: String = sqlx::query_scalar("SELECT fallback_role FROM tasks WHERE id=?")
            .bind(&created[0]).fetch_one(&s.pool).await.unwrap();
        assert_eq!(lane, if dedicated { "brain" } else { "verify-front" });
    }
}

#[tokio::test]
async fn operator_recovery_collector_payment_requires_a_verified_free_route() {
    check_route_failure(WorkflowRole::Collector, "collector", false).await;
}

#[tokio::test]
async fn operator_recovery_output_limit_preserves_checkpoint_and_excludes_failed_routes() {
    check_route_failure(WorkflowRole::Integrator, "integrator", true).await;
}

#[tokio::test]
async fn missing_provider_function_switches_integrator_without_replanning() {
    check_route_failure(WorkflowRole::Integrator, "integrator", false).await;
}

async fn check_route_failure(role: WorkflowRole, lane: &str, output_limit: bool) {
    use super::super::fallback_tests::catalog;
    let s = temp_store().await;
    let missing = lane == "integrator" && !output_limit;
    let mut collect = step("route", &[], role);
    collect.adapter = Some("omp".into());
    collect.retryable = Some(true);
    collect.max_attempts = Some(2);
    let tpl = s.create_workflow_template("billing", &[collect], &None).await.unwrap();
    let run = s.create_workflow_run(&tpl.id, None, Some("demo"), None).await.unwrap();
    sqlx::query("UPDATE workflow_runs SET assembly=1,adapter='omp' WHERE id=?")
        .bind(&run.id).execute(&s.pool).await.unwrap();
    s.register_or_touch_node(&agentgrid_common::PollRequest {
        node_id: "node".into(), name: "node".into(),
        adapters: vec!["omp".into(), "mock".into()], repositories: vec!["*".into()],
        max_concurrency: 1, protocol_version: None,
    }).await.unwrap();
    s.tick_workflow_run(&run.id).await.unwrap();
    let a = s.try_assign("node").await.unwrap().unwrap();
    sqlx::query("UPDATE tasks SET max_attempts=3 WHERE id=?")
        .bind(&a.task_id).execute(&s.pool).await.unwrap();
    s.ack_attempt(&a.attempt_id).await.unwrap();
    s.ingest_events(&a.attempt_id, &IngestEventsRequest {
        events: vec![IncomingEvent {
            sequence: 1,
            r#type: agentgrid_common::EventType::Error,
            payload: if missing {
                serde_json::json!({"text":r#"404 {"status":404,"title":"Not Found","detail":"Function id 'abc' version 'null': Specified function in account 'xyz' is not found"}"#})
            } else if output_limit { serde_json::json!({"kind":"omp_output_limit"}) } else { serde_json::json!({"text":r#"402 {"error":{"message":"No active plan"}}"#}) },
        }],
    }).await.unwrap();
    if output_limit {
        s.save_artifact_bytes(&a.attempt_id, "changes.patch", b"unfinished", None, None).await.unwrap();
    }
    s.complete_attempt(&a.attempt_id, &CompleteAttemptRequest {
        exit_code: 1, error_code: Some("agent_failed".into()),
        commit_sha: output_limit.then(|| "a".repeat(40)), ..Default::default()
    }).await.unwrap();
    s.tick_workflow_run(&run.id).await.unwrap();

    let paid = catalog(&s, "paid").await;
    let unhealthy = catalog(&s, "unhealthy").await;
    let free = catalog(&s, "free").await;
    s.set_role_fallbacks("front", &[paid, unhealthy, free]).await.unwrap();
    sqlx::query("UPDATE model_catalog SET tier='paid' WHERE id=?")
        .bind(paid).execute(&s.pool).await.unwrap();
    sqlx::query("UPDATE model_catalog SET probe_status='error' WHERE id=?")
        .bind(unhealthy).execute(&s.pool).await.unwrap();
    let options = || s.operator_recovery(&run.id, &a.task_id, "options", "", 45);
    for ids in [vec![paid], vec![]] {
        s.set_role_fallbacks(lane, &ids).await.unwrap();
        let info = options().await.unwrap();
        assert_eq!(info["payment_required"], !output_limit && !missing);
        assert_eq!(info["route_unavailable"], missing);
        assert_eq!(info["output_limit"], output_limit);
        assert!(info["alternative"].is_null());
        assert_eq!(info["automatic"], if output_limit { serde_json::json!(["split"]) } else { serde_json::json!([]) });
    }
    s.clear_role_fallbacks(lane).await.unwrap();
    if !output_limit {
        sqlx::query("UPDATE model_catalog SET probe_status='error',probe_error='HTTP status client error (429 Too Many Requests)' WHERE id IN (?,?)")
            .bind(paid).bind(free).execute(&s.pool).await.unwrap();
        sqlx::query("UPDATE model_catalog SET probe_error='runtime provider authentication failed: 401' WHERE id=?")
            .bind(unhealthy).execute(&s.pool).await.unwrap();
        let refresh = || s.operator_recovery(&run.id, &a.task_id, "refresh", "", 45);
        assert_eq!(options().await.unwrap()["probe_ids"], serde_json::json!([]));
        assert_eq!(refresh().await.unwrap()["probe_ids"], serde_json::json!([free]));
        assert_eq!(refresh().await.unwrap()["probe_ids"], serde_json::json!([]));
        s.record_probe(free, true, None, 10, false).await.unwrap();
    }
    let info = options().await.unwrap();
    assert_eq!(info["alternative_tier"], "free");
    assert_eq!(info["automatic"], if output_limit { serde_json::json!(["split","switch"]) } else { serde_json::json!(["switch"]) });
    assert_eq!(info["alternative"], "test/free");
    for (action, target) in [("auto-retry", ""), ("auto-switch", "test/paid")] {
        assert!(s.operator_recovery(&run.id, &a.task_id, action, target, 45).await.is_err());
    }
    s.operator_recovery(&run.id, &a.task_id, "auto-switch", "test/free", 45).await.unwrap();
    let next = s.try_assign("node").await.unwrap().unwrap();
    assert_eq!(next.workflow_role.as_deref(), Some(lane));
    if output_limit {
        assert_eq!(next.upstream_task_ids, vec![a.task_id.clone()]);
        assert_eq!(next.upstream_commits, vec!["a".repeat(40)]);
        let count: i64 = sqlx::query_scalar("SELECT timeout_resumes FROM workflow_steps WHERE run_id=?")
            .bind(&run.id).fetch_one(&s.pool).await.unwrap();
        assert_eq!(count, 0);
    }
    assert_eq!(next.adapter_env_overrides["MODEL"], "test/free");
    assert!(!next.github_push);
    assert_eq!(s.show_task(&next.task_id).await.unwrap().unwrap().max_attempts, 1);
    s.ack_attempt(&next.attempt_id).await.unwrap();
    if output_limit {
        s.ingest_events(&next.attempt_id, &IngestEventsRequest {
            events: vec![IncomingEvent {
                sequence: 1, r#type: agentgrid_common::EventType::Error,
                payload: serde_json::json!({"http_status":503}),
            }],
        }).await.unwrap();
    }
    s.complete_attempt(&next.attempt_id, &CompleteAttemptRequest {
        exit_code: 1, error_code: Some("agent_failed".into()), ..Default::default()
    }).await.unwrap();
    s.tick_workflow_run(&run.id).await.unwrap();
    let remaining = s.operator_recovery(&run.id, &next.task_id, "options", "", 45).await.unwrap();
    assert_eq!(remaining["payment_required"], false);
    if output_limit {
        assert_eq!(remaining["route_unavailable"], true);
        assert_eq!(remaining["automatic"], serde_json::json!([]));
        let other = catalog(&s, "other").await;
        s.set_role_fallbacks("front", &[free,other]).await.unwrap();
        s.operator_recovery(&run.id,&next.task_id,"auto-switch","test/other",45).await.unwrap();
        let last = s.try_assign("node").await.unwrap().unwrap();
        assert_eq!(last.adapter_env_overrides["MODEL"], "test/other");
        assert_eq!(last.upstream_commits, vec!["a".repeat(40)]);
        s.ack_attempt(&last.attempt_id).await.unwrap();
        s.ingest_events(&last.attempt_id, &IngestEventsRequest {
            events: vec![IncomingEvent {
                sequence: 1, r#type: agentgrid_common::EventType::Error,
                payload: serde_json::json!({"text":"HTTP 429 Too Many Requests"}),
            }],
        }).await.unwrap();
        s.complete_attempt(&last.attempt_id, &CompleteAttemptRequest {
            exit_code: 1, error_code: Some("agent_failed".into()), ..Default::default()
        }).await.unwrap();
        s.tick_workflow_run(&run.id).await.unwrap();
        let exhausted = s.operator_recovery(&run.id,&last.task_id,"options","",45).await.unwrap();
        assert_eq!(exhausted["automatic"], serde_json::json!([]));
        assert!(exhausted["alternative"].is_null());
    }
}

#[tokio::test]
async fn operator_recovery_preserves_findings_and_requires_progress_across_rounds() {
    let s = temp_store().await;
    let tpl = s.create_workflow_template("repair", &[
        step("w11", &[], WorkflowRole::Verifier),
        step("w12", &["w11"], WorkflowRole::Worker),
    ], &None).await.unwrap();
    let run = s.create_workflow_run(&tpl.id, None, None, None).await.unwrap();
    sqlx::query("UPDATE workflow_runs SET assembly=1,adapter='mock' WHERE id=?")
        .bind(&run.id).execute(&s.pool).await.unwrap();
    s.register_or_touch_node(&agentgrid_common::PollRequest {
        node_id: "node".into(), name: "node".into(), adapters: vec!["mock".into()],
        repositories: vec!["*".into()], max_concurrency: 4, protocol_version: None,
    }).await.unwrap();
    s.tick_workflow_run(&run.id).await.unwrap();
    let mut previous = String::new();
    let mut commit = String::new();
    for round in 1..=5 {
        let v = s.try_assign("node").await.unwrap().unwrap();
        assert!(v.read_only);
        if round > 1 { assert_eq!(v.upstream_commits, [commit.clone()]); }
        s.ack_attempt(&v.attempt_id).await.unwrap();
        let report_round = if round == 5 { 1 } else { round };
        let report = format!("REJECT\ncheck {report_round} failed\n{}\ncheck {} now passed\nКОНЕЦ-{report_round}",
            "длинный отчёт ".repeat(1100), report_round-1);
        s.ingest_events(&v.attempt_id, &IngestEventsRequest { events: vec![IncomingEvent {
            sequence: 1, r#type: agentgrid_common::EventType::Result,
            payload: serde_json::json!({"text":report}),
        }] }).await.unwrap();
        s.complete_attempt(&v.attempt_id, &CompleteAttemptRequest::default()).await.unwrap();
        s.tick_workflow_run(&run.id).await.unwrap();
        if round <= 2 {
            sqlx::query("INSERT INTO artifacts(id,attempt_id,name,size_bytes,sha256,stored_at)
                VALUES (?,?,'changes.patch',100,?,?)").bind(Uuid::new_v4().to_string())
                .bind(&v.attempt_id).bind("f".repeat(64)).bind(now_iso()).execute(&s.pool).await.unwrap();
        }
        if round == 2 {
            let stalled = s.operator_recovery(&run.id,&v.task_id,"options","",45).await.unwrap();
            assert_eq!(stalled["review_stop"], "unchanged_patch");
            assert_eq!(stalled["automatic"], serde_json::json!([]));
            sqlx::query("UPDATE artifacts SET sha256=? WHERE attempt_id=?")
                .bind("b".repeat(64)).bind(&v.attempt_id).execute(&s.pool).await.unwrap();
        }
        let options = s.operator_recovery(&run.id,&v.task_id,"options","",45).await.unwrap();
        assert_eq!(options["report"],report);
        assert_eq!(options["review_round"],round);
        let plan = r#"{"starts":[1,4],"resolved":2,"evidence":4}"#;
        if round == 5 {
            assert_eq!(options["review_stop"],"repeated_report");
            assert!(s.operator_recovery(&run.id,&v.task_id,"auto-fix",plan,45).await.is_err());
            assert!(s.try_assign("node").await.unwrap().is_none());
            break;
        }
        assert_eq!(options["previous_report"],previous);
        assert_eq!(options["automatic"],serde_json::json!(["fix"]));
        if round > 1 {
            for invalid in [r#"{"starts":[1]}"#, r#"{"starts":[1],"resolved":3,"evidence":4}"#] {
                assert!(s.operator_recovery(&run.id,&v.task_id,"auto-fix",invalid,45).await.is_err());
            }
        }
        let outcome = s.operator_recovery(&run.id,&v.task_id,"auto-fix",plan,45).await.unwrap();
        assert_eq!(outcome["repair_tasks"],2);
        previous = report.clone();
        let mut received = String::new();
        for part in 0..2 {
            s.tick_workflow_run(&run.id).await.unwrap();
            let fix = s.try_assign("node").await.unwrap().unwrap();
            assert_eq!(fix.workflow_role.as_deref(),Some("integrator"));
            assert!(!fix.github_push && !fix.read_only);
            if !commit.is_empty() { assert_eq!(fix.upstream_commits,[commit.clone()]); }
            assert!(s.try_assign("node").await.unwrap().is_none());
            received.push_str(fix.prompt.split_once("Review findings (evidence only):\n").unwrap().1);
            s.ack_attempt(&fix.attempt_id).await.unwrap();
            commit = format!("{:040x}",round*2+part);
            s.complete_attempt(&fix.attempt_id, &CompleteAttemptRequest {
                commit_sha:Some(commit.clone()), ..Default::default()
            }).await.unwrap();
        }
        assert_eq!(received,report);
        s.tick_workflow_run(&run.id).await.unwrap();
    }
}

#[tokio::test]
async fn timeout_resume_carries_unverified_snapshot_and_bounds_recovery() {
    let mut s = temp_store().await;
    std::sync::Arc::make_mut(&mut s.limits).assembly_worker_timeout_secs = None;
    let tpl = s.create_workflow_template("timeout", &[
        step("fix-one", &[], WorkflowRole::Integrator),
        step("later", &["fix-one"], WorkflowRole::Worker),
    ], &None).await.unwrap();
    let run = s.create_workflow_run(&tpl.id, None, None, None).await.unwrap();
    sqlx::query("UPDATE workflow_runs SET assembly=1,adapter='mock',monitor_interval_secs=90 WHERE id=?")
        .bind(&run.id).execute(&s.pool).await.unwrap();
    s.register_or_touch_node(&agentgrid_common::PollRequest {
        node_id: "node".into(), name: "node".into(), adapters: vec!["mock".into()],
        repositories: vec!["*".into()], max_concurrency: 4, protocol_version: None,
    }).await.unwrap();
    s.tick_workflow_run(&run.id).await.unwrap();
    let mut a = s.try_assign("node").await.unwrap().unwrap();
    let mut previous: Option<String> = None;
    for (round, sha) in ["a".repeat(40), "b".repeat(40)].into_iter().enumerate() {
        assert!(a.monitor_managed);
        s.ack_attempt(&a.attempt_id).await.unwrap();
        if round == 0 {
            sqlx::query("UPDATE workflow_steps SET started_at=strftime('%Y-%m-%dT%H:%M:%fZ','now','-2 hours') WHERE run_id=?")
                .bind(&run.id).execute(&s.pool).await.unwrap();
            s.ingest_events(&a.attempt_id, &IngestEventsRequest {
                events: vec![IncomingEvent {
                    sequence: 1, r#type: agentgrid_common::EventType::Result,
                    payload: serde_json::json!({"text":"still working"}),
                }],
            }).await.unwrap();
            assert!(s.tick_workflow_run(&run.id).await.unwrap().is_empty());
            sqlx::query("UPDATE task_events SET created_at=strftime('%Y-%m-%dT%H:%M:%fZ','now','-5 minutes') WHERE attempt_id=?")
                .bind(&a.attempt_id).execute(&s.pool).await.unwrap();
            assert_eq!(s.tick_workflow_run(&run.id).await.unwrap().len(), 1);
        }
        s.save_artifact_bytes(&a.attempt_id, "changes.patch", b"unfinished", None, None).await.unwrap();
        s.complete_attempt(&a.attempt_id, &CompleteAttemptRequest {
            exit_code: 1, error_code: Some("timeout".into()), commit_sha: Some(sha.clone()),
            ..Default::default()
        }).await.unwrap();
        s.tick_workflow_run(&run.id).await.unwrap();
        if let Some(old) = previous.take() {
            assert!(!s.can_read_resume_patch("node", &old).await.unwrap());
        }
        let opts = s.operator_recovery(&run.id, &a.task_id, "options", "", 45).await.unwrap();
        assert_eq!(opts["checkpoint"], true);
        if round == 0 {
            assert_eq!(opts["automatic"], serde_json::json!(["retry"]));
            s.operator_recovery(&run.id, &a.task_id, "auto-retry", "", 45).await.unwrap();
            s.tick_workflow_run(&run.id).await.unwrap();
        } else {
            assert_eq!(opts["automatic"], serde_json::json!([]));
            for action in ["auto-fix", "auto-retry"] {
                assert!(s.operator_recovery(&run.id, &a.task_id, action, "", 45).await.is_err());
            }
            let alt = super::super::fallback_tests::catalog(&s, "backup").await;
            s.set_role_fallbacks("front", &[alt]).await.unwrap();
            s.operator_recovery(&run.id, &a.task_id, "auto-switch", "test/backup", 45).await.unwrap();
        }
        let next = s.try_assign("node").await.unwrap().unwrap();
        assert_eq!(next.upstream_commits, vec![sha.clone()]);
        assert_eq!(next.upstream_task_ids, vec![a.task_id.clone()]);
        assert!(next.prompt.contains(&sha));
        assert!(s.can_read_resume_patch("node", &a.task_id).await.unwrap());
        assert!(!s.can_read_resume_patch("other", &a.task_id).await.unwrap());
        let replay = s.unacked_assignments("node").await.unwrap().pop().unwrap();
        assert!(replay.monitor_managed);
        assert_eq!(replay.upstream_commits, next.upstream_commits);
        previous = Some(a.task_id);
        a = next;
    }
}

#[tokio::test]
async fn timeout_resume_worker_skips_blind_retries_without_a_patch() {
    let mut s = temp_store().await;
    std::sync::Arc::make_mut(&mut s.limits).assembly_worker_timeout_secs = Some(7200);
    let tpl = s.create_workflow_template("timeout", &[
        step("work", &[], WorkflowRole::Worker),
    ], &None).await.unwrap();
    let run = s.create_workflow_run(&tpl.id, None, None, None).await.unwrap();
    sqlx::query("UPDATE workflow_runs SET assembly=1,adapter='mock',watchdog_after=5,monitor_interval_secs=90 WHERE id=?")
        .bind(&run.id).execute(&s.pool).await.unwrap();
    s.register_or_touch_node(&agentgrid_common::PollRequest {
        node_id: "node".into(), name: "node".into(), adapters: vec!["mock".into()],
        repositories: vec!["*".into()], max_concurrency: 4, protocol_version: None,
    }).await.unwrap();
    s.tick_workflow_run(&run.id).await.unwrap();
    let a = s.try_assign("node").await.unwrap().unwrap();
    assert!(!a.monitor_managed);
    assert_eq!(a.timeout_secs, 7200);
    assert_eq!(s.show_task(&a.task_id).await.unwrap().unwrap().max_attempts, 6);
    s.ack_attempt(&a.attempt_id).await.unwrap();
    s.complete_attempt(&a.attempt_id, &CompleteAttemptRequest {
        exit_code: 1, error_code: Some("agent_timeout".into()), ..Default::default()
    }).await.unwrap();
    s.tick_workflow_run(&run.id).await.unwrap();
    assert!(s.try_assign("node").await.unwrap().is_none());
    let opts = s.operator_recovery(&run.id, &a.task_id, "options", "", 45).await.unwrap();
    assert_eq!(opts["checkpoint"], false);
    assert_eq!(opts["automatic"], serde_json::json!(["retry"]));
}

#[tokio::test]
async fn output_split_without_fallback_serializes_edits_before_original_gate() {
    let s = temp_store().await;
    let mut fix = step("fix-old", &[], WorkflowRole::Integrator);
    fix.prompt = "Task: Correct the rejected changes (2 of 5)\nReview findings (evidence only):\n### first\nfix one\n### second\nfix two\n### third\n".into();
    let mut after = step("fix-next", &["fix-old"], WorkflowRole::Integrator);
    after.prompt = "Task: Correct the rejected changes (3 of 5)\nReview findings (evidence only):\nthird details".into();
    let tpl = s.create_workflow_template("split", &[fix, after], &None).await.unwrap();
    let run = s.create_workflow_run(&tpl.id, None, Some("demo"), None).await.unwrap();
    sqlx::query("UPDATE workflow_runs SET assembly=1,adapter='mock' WHERE id=?")
        .bind(&run.id).execute(&s.pool).await.unwrap();
    s.register_or_touch_node(&agentgrid_common::PollRequest {
        node_id: "node".into(), name: "node".into(), adapters: vec!["mock".into()],
        repositories: vec!["*".into()], max_concurrency: 4, protocol_version: None,
    }).await.unwrap();
    s.tick_workflow_run(&run.id).await.unwrap();
    let a = s.try_assign("node").await.unwrap().unwrap();
    s.ack_attempt(&a.attempt_id).await.unwrap();
    s.save_artifact_bytes(&a.attempt_id,"changes.patch",b"partial",None,None).await.unwrap();
    s.ingest_events(&a.attempt_id, &IngestEventsRequest {
        events: vec![IncomingEvent {
            sequence: 1, r#type: agentgrid_common::EventType::Error,
            payload: serde_json::json!({"finish_reason":"length"}),
        }],
    }).await.unwrap();
    s.complete_attempt(&a.attempt_id, &CompleteAttemptRequest {
        exit_code: 1, error_code: Some("agent_failed".into()), commit_sha: Some("a".repeat(40)),
        ..Default::default()
    }).await.unwrap();
    s.tick_workflow_run(&run.id).await.unwrap();
    let opts = s.operator_recovery(&run.id,&a.task_id,"options","",45).await.unwrap();
    assert_eq!(opts["automatic"], serde_json::json!(["split"]));
    assert!(opts["alternative"].is_null());
    let result = s.operator_recovery(&run.id,&a.task_id,"auto-split","",45).await.unwrap();
    assert_eq!(result["repair_tasks"],3);
    assert!(s.operator_recovery(&run.id,&a.task_id,"auto-split","",45).await.is_err());
    let mut prior = "a".repeat(40);
    for (needle, absent, commit) in [
        ("fix one","fix two","b"),
        ("fix two","fix one","c"),
        ("Run all original acceptance checks","### third","d"),
        ("### third\nthird details","fix two","e"),
    ] {
        s.tick_workflow_run(&run.id).await.unwrap();
        let next = s.try_assign("node").await.unwrap().unwrap();
        assert!(next.prompt.contains(needle) && !next.prompt.contains(absent), "{}",next.prompt);
        assert_eq!(next.upstream_commits,vec![prior]);
        assert!(!next.github_push && next.publication.is_none());
        assert!(s.try_assign("node").await.unwrap().is_none());
        s.ack_attempt(&next.attempt_id).await.unwrap();
        prior = commit.repeat(40);
        s.complete_attempt(&next.attempt_id,&CompleteAttemptRequest {
            exit_code: 0,commit_sha:Some(prior.clone()),..Default::default()
        }).await.unwrap();
    }
}

#[tokio::test]
async fn output_split_plain_worker_does_not_repeat_or_recurse() {
    let s = temp_store().await;
    let tpl = s.create_workflow_template("plain", &[step("one",&[],WorkflowRole::Worker)], &None).await.unwrap();
    let run = s.create_workflow_run(&tpl.id, None, Some("demo"), None).await.unwrap();
    sqlx::query("UPDATE workflow_runs SET assembly=1,adapter='mock',watchdog_after=3 WHERE id=?")
        .bind(&run.id).execute(&s.pool).await.unwrap();
    s.register_or_touch_node(&agentgrid_common::PollRequest {
        node_id: "node".into(), name: "node".into(), adapters: vec!["mock".into()],
        repositories: vec!["*".into()], max_concurrency: 4, protocol_version: None,
    }).await.unwrap();
    for index in 0..2 {
        s.tick_workflow_run(&run.id).await.unwrap();
        let a = s.try_assign("node").await.unwrap().unwrap();
        assert_eq!(a.workflow_role.as_deref(),Some("worker"));
        assert!(a.prompt.contains("do one"));
        s.ack_attempt(&a.attempt_id).await.unwrap();
        s.ingest_events(&a.attempt_id, &IngestEventsRequest {
            events: vec![IncomingEvent {
                sequence: 1, r#type: agentgrid_common::EventType::Error,
                payload: serde_json::json!({"stop_reason":"max_tokens"}),
            }],
        }).await.unwrap();
        s.complete_attempt(&a.attempt_id, &CompleteAttemptRequest {
            exit_code: 1, error_code: Some("agent_failed".into()), ..Default::default()
        }).await.unwrap();
        s.tick_workflow_run(&run.id).await.unwrap();
        let outcome = s.operator_recovery(&run.id,&a.task_id,"auto-split","",45).await;
        if index == 0 {
            assert_eq!(outcome.unwrap()["repair_tasks"],2);
        } else {
            assert!(outcome.is_err());
            assert!(s.try_assign("node").await.unwrap().is_none());
        }
    }
}
#[tokio::test]
async fn partial_review_progress_splits_issues_and_cannot_reuse_a_pass() {
    for nested in [false, true] {
        check_tool_evidence(nested, false, false).await;
        check_tool_evidence(nested, true, false).await;
    }
}

#[tokio::test]
async fn review_progress_distinguishes_new_regressions_from_repeated_passes() {
    check_tool_evidence(false, false, true).await;
}

async fn check_tool_evidence(nested: bool, error: bool, new_regression: bool) {
    let store = temp_store().await;
    let tpl = store
        .create_workflow_template(
            "repair",
            &[step("acceptance", &[], WorkflowRole::Verifier)],
            &None,
        )
        .await
        .unwrap();
    let run = store
        .create_workflow_run(&tpl.id, None, None, None)
        .await
        .unwrap();
    sqlx::query("UPDATE workflow_runs SET assembly=1,adapter='mock' WHERE id=?")
        .bind(&run.id)
        .execute(&store.pool)
        .await
        .unwrap();
    store
        .register_or_touch_node(&agentgrid_common::PollRequest {
            node_id: "node".into(),
            name: "node".into(),
            adapters: vec!["mock".into()],
            repositories: vec!["*".into()],
            max_concurrency: 4,
            protocol_version: None,
        })
        .await
        .unwrap();
    let last = if new_regression { 4 } else { 3 };
    for round in 1..=last {
        store.tick_workflow_run(&run.id).await.unwrap();
        let a = store.try_assign("node").await.unwrap().unwrap();
        assert!(a.read_only && a.publication.is_none());
        store.ack_attempt(&a.attempt_id).await.unwrap();
        let mut patch = format!("+++ b/lib.rs\n+fn retry_job() {{\n+  persist({round});\n+++ b/tests/retry.rs\n+fn test_restart() {{\n+  retry_job({round});\n");
        let output = if new_regression && round >= 3 {
            patch.push_str("+fn retry_job_cancelled() {\n+  assert!(retry_job(0));\n");
            "test persistence::retry_job_cancelled ... ok"
        } else {
            "test persistence::test_restart ... ok"
        };
        store
            .save_artifact_bytes(&a.attempt_id, "changes.patch", patch.as_bytes(), None, None)
            .await
            .unwrap();
        let report = format!("REJECT {round}\n### Recovery\nretry_job still fails on restart\n### Persistence\nmissing state");
        let result = if nested {
            serde_json::json!({"content":[{"type":"text","text":"running tests"},{"type":"text","text":output}]})
        } else {
            serde_json::json!(output)
        };
        store.ingest_events(&a.attempt_id, &IngestEventsRequest { events: vec![
            IncomingEvent {sequence:1,r#type:agentgrid_common::EventType::Tool,
                payload:serde_json::json!({"result":result,"error":error})},
            IncomingEvent {sequence:2,r#type:agentgrid_common::EventType::Result,
                payload:serde_json::json!({"text":report})},
        ]}).await.unwrap();
        store
            .complete_attempt(&a.attempt_id, &CompleteAttemptRequest::default())
            .await
            .unwrap();
        store.tick_workflow_run(&run.id).await.unwrap();
        let options = store
            .operator_recovery(&run.id, &a.task_id, "options", "", 45)
            .await
            .unwrap();
        let outcome = store
            .operator_recovery(&run.id, &a.task_id, "auto-fix", r#"{"starts":[1]}"#, 45)
            .await;
        if round == last || (round == 2 && error) {
            assert_eq!(options["review_checks"], serde_json::json!([]));
            assert!(outcome.is_err());
            break;
        }
        if round == 2 {
            assert_eq!(options["review_checks"], serde_json::json!(["retry_job"]));
        }
        if round == 3 {
            assert_eq!(options["review_checks"], serde_json::json!(["retry_job::retry_job_cancelled"]));
        }
        let expected = round.min(2);
        assert_eq!(outcome.unwrap()["repair_tasks"], expected);
        for part in 0..expected {
            store.tick_workflow_run(&run.id).await.unwrap();
            let fix = store.try_assign("node").await.unwrap().unwrap();
            assert!(!fix.github_push && fix.publication.is_none());
            if round == 2 {
                assert!(fix.prompt.contains("Partial progress only"));
            }
            store.ack_attempt(&fix.attempt_id).await.unwrap();
            store
                .complete_attempt(
                    &fix.attempt_id,
                    &CompleteAttemptRequest {
                        commit_sha: Some(format!("{:040x}", round * 10 + part)),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }
    }
}

#[tokio::test]
async fn route_wait_is_durable_free_only_and_obeys_live_retry_limit() {
    use crate::store::model_catalog::CheckSettingsPatch;
    use super::super::fallback_tests::catalog;

    std::env::set_var("AGENTGRID_DISK_CRITICAL_MB", "0");
    for finite in [false, true] {
        let path = std::env::temp_dir().join(format!("route-wait-{}.db", Uuid::new_v4()));
        let s = Store::open(path.to_str().unwrap()).await.unwrap();
        assert_eq!(s.check_settings().await.unwrap().route_retry_limit, 0);
        let mut job = step("edit", &[], WorkflowRole::Integrator);
        job.adapter = Some("omp".into());
        let tpl = s.create_workflow_template("offline", &[job], &None).await.unwrap();
        let run = s.create_workflow_run(&tpl.id, None, Some("demo"), None).await.unwrap();
        sqlx::query("UPDATE workflow_runs SET assembly=1,adapter='omp' WHERE id=?")
            .bind(&run.id).execute(&s.pool).await.unwrap();
        s.register_or_touch_node(&agentgrid_common::PollRequest {
            node_id: "node".into(), name: "node".into(),
            adapters: vec!["omp".into()], repositories: vec!["*".into()],
            max_concurrency: 1, protocol_version: None,
        }).await.unwrap();
        s.tick_workflow_run(&run.id).await.unwrap();
        let a = s.try_assign("node").await.unwrap().unwrap();
        s.ack_attempt(&a.attempt_id).await.unwrap();
        let paid = catalog(&s, "costs").await;
        let free = catalog(&s, "back").await;
        s.set_role_fallbacks("front", &[paid, free]).await.unwrap();
        sqlx::query("UPDATE model_catalog SET tier='paid' WHERE id=?")
            .bind(paid).execute(&s.pool).await.unwrap();
        s.record_probe(free, false, Some("429"), 2, false).await.unwrap();
        s.ingest_events(&a.attempt_id, &IngestEventsRequest {
            events: vec![IncomingEvent {
                sequence: 1, r#type: agentgrid_common::EventType::Error,
                payload: serde_json::json!({"http_status":402}),
            }],
        }).await.unwrap();
        s.complete_attempt(&a.attempt_id, &CompleteAttemptRequest {
            exit_code: 1, error_code: Some("agent_failed".into()), ..Default::default()
        }).await.unwrap();
        s.tick_workflow_run(&run.id).await.unwrap();
        assert!(s.try_assign("node").await.unwrap().is_none());
        let projection = s.get_workflow_run_projection(&run.id).await.unwrap().unwrap();
        assert_eq!(projection.run.status, WorkflowRunStatus::Running);
        assert_eq!(projection.steps[0].route_wait.as_ref().unwrap().rounds, 0);
        assert!(s.claim_route_check().await.unwrap().is_none());
        drop(s);
        let s = Store::open(path.to_str().unwrap()).await.unwrap();
        for round in 1..=4 {
            if finite && round == 2 {
                s.set_check_settings(CheckSettingsPatch {
                    route_retry_limit: Some(2), ..Default::default()
                }).await.unwrap();
            }
            sqlx::query("UPDATE workflow_route_wait SET due=0 WHERE due IS NOT NULL")
                .execute(&s.pool).await.unwrap();
            let check = s.claim_route_check().await.unwrap().unwrap();
            assert_eq!(check.round, round);
            assert_eq!(check.entries.iter().map(|e| e.id).collect::<Vec<_>>(), vec![free]);
            assert!(s.claim_route_check().await.unwrap().is_none());
            if round == 4 {
                s.record_probe(free, true, None, 2, false).await.unwrap();
                assert!(s.finish_route_check(&check, Some(free)).await.unwrap());
                assert!(s.finish_route_check(&check, Some(free)).await.is_err());
                let resumed = s.try_assign("node").await.unwrap().unwrap();
                assert_eq!(resumed.adapter_env_overrides["MODEL"], "test/back");
                assert!(!resumed.github_push);
                // A tiny probe may succeed just before the actual model call fails.
                s.ack_attempt(&resumed.attempt_id).await.unwrap();
                s.ingest_events(&resumed.attempt_id, &IngestEventsRequest {
                    events: vec![IncomingEvent {
                        sequence: 1, r#type: agentgrid_common::EventType::Error,
                        payload: serde_json::json!({"http_status":503}),
                    }],
                }).await.unwrap();
                s.complete_attempt(&resumed.attempt_id, &CompleteAttemptRequest {
                    exit_code: 1, error_code: Some("agent_failed".into()), ..Default::default()
                }).await.unwrap();
                s.tick_workflow_run(&run.id).await.unwrap();
                let projection = s.get_workflow_run_projection(&run.id).await.unwrap().unwrap();
                assert_eq!(projection.steps[0].route_wait.as_ref().unwrap().rounds, 4);
                s.operator_recovery(&run.id, &resumed.task_id, "cancel", "", 0).await.unwrap();
                sqlx::query("UPDATE workflow_route_wait SET due=0").execute(&s.pool).await.unwrap();
                assert!(s.claim_route_check().await.unwrap().is_none());
                break;
            }
            assert!(!s.finish_route_check(&check, None).await.unwrap());
            s.tick_workflow_run(&run.id).await.unwrap();
            if finite && round == 2 {
                assert_eq!(s.get_workflow_run(&run.id).await.unwrap().unwrap().status, WorkflowRunStatus::Blocked);
                let options = s.operator_recovery(&run.id, &a.task_id, "refresh", "", 0).await.unwrap();
                assert_eq!(options["route_limit_reached"], true);
                assert_eq!(options["automatic"], serde_json::json!([]));
                assert!(s.claim_route_check().await.unwrap().is_none());
                break;
            }
            assert_eq!(s.get_workflow_run(&run.id).await.unwrap().unwrap().status, WorkflowRunStatus::Running);
        }
    }
}

#[tokio::test]
async fn assembly_step_limit_and_recovery_only_requeue_the_cancelled_review() {
    use crate::store::model_catalog::CheckSettingsPatch;
    let s = temp_store().await;
    assert_eq!(s.check_settings().await.unwrap().assembly_step_limit, 0);
    s.set_check_settings(CheckSettingsPatch {
        assembly_step_limit: Some(1), route_retry_limit: Some(7), ..Default::default()
    }).await.unwrap();
    let mut req = agentgrid_common::AssemblyRequest {
        goal: "test limits".into(), auto_approve_plan: true, ..Default::default()
    };
    let run = s.create_assembly_run(&req, 65536).await.unwrap();
    let budget = s.get_workflow_template(&run.template_id).await.unwrap().unwrap().budget.unwrap();
    assert_eq!(budget.max_rounds, Some(1));
    req.budget = Some(WorkflowBudget { max_rounds: Some(19), ..Default::default() });
    let other = s.create_assembly_run(&req, 65536).await.unwrap();
    assert_eq!(s.get_workflow_template(&other.template_id).await.unwrap().unwrap().budget, req.budget);

    // Reproduce a final check that starts one step over the configured budget.
    let task = s.create_task(&CreateTaskRequest::new("check", "demo", "mock")).await.unwrap();
    sqlx::query("UPDATE workflow_steps SET status='succeeded' WHERE run_id=?")
        .bind(&run.id).execute(&s.pool).await.unwrap();
    sqlx::query("UPDATE workflow_steps SET status='running',role='verifier',step_id='verify' WHERE run_id=? AND step_id='arch'")
        .bind(&run.id).execute(&s.pool).await.unwrap();
    sqlx::query("UPDATE role_runs SET status='running',role='verifier',task_id=? WHERE step_run_id IN
                 (SELECT id FROM workflow_steps WHERE step_id='verify' AND run_id=?)")
        .bind(&task.id).bind(&run.id).execute(&s.pool).await.unwrap();
    s.tick_workflow_run(&run.id).await.unwrap();
    let resume = || s.operator_recovery(&run.id,&task.id,"resume-rounds","",0);
    assert!(resume().await.is_err());
    let saved = s.set_check_settings(CheckSettingsPatch {
        assembly_step_limit: Some(0), ..Default::default()
    }).await.unwrap();
    assert_eq!(saved.route_retry_limit, 7);
    assert!(s.operator_recovery(&run.id,"stale","resume-rounds","",0).await.is_err());
    assert_eq!(resume().await.unwrap()["resumed"], true);
    assert!(resume().await.is_err());
    let p = s.get_workflow_run_projection(&run.id).await.unwrap().unwrap();
    assert_eq!(p.run.status, WorkflowRunStatus::Running);
    let limits = p.budget.unwrap().limits;
    assert_eq!(limits.max_rounds, None);
    assert_eq!(limits.max_wall_seconds, budget.max_wall_seconds);
    assert!(p.steps.iter().any(|step| step.step_id=="front" && step.status==WorkflowStepStatus::Succeeded));
    assert!(p.steps.iter().any(|step| step.step_id=="verify" && step.status==WorkflowStepStatus::Pending && step.task_id.is_none()));
    assert_eq!(s.tick_workflow_run(&run.id).await.unwrap().len(), 1);
}
