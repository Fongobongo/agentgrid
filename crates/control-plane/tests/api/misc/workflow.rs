use crate::helpers::*;

/// Audit follow-up: the schedule tick runs from both the maintenance loop and
/// startup reconcile, so two overlapping ticks can observe the same due
/// slot. The CAS claim on `last_run_at` must let exactly one of them fire.
#[tokio::test]
async fn overlapping_schedule_ticks_fire_exactly_one_run() {
    use agentgrid_common::{
        CreateWorkflowRequest, WorkflowRole, WorkflowScheduleCreate, WorkflowStep,
    };
    let state = AppState::open_temp().await.unwrap();
    let app = build_router(state.clone());
    let token = test_token(&app).await;
    let steps = vec![WorkflowStep {
        id: "a".into(),
        prompt: "p".into(),
        depends_on: vec![],
        role: WorkflowRole::Worker,
        adapter: None,
        requested_node_id: None,
        base_commit: None,
        retryable: None,
        max_attempts: None,
        expandable: None,
    }];
    let resp = app
        .clone()
        .oneshot(post_json(
            "/v1/workflows",
            serde_json::to_string(&CreateWorkflowRequest {
                name: "tick-race".into(),
                steps,
                context: None,
                budget: None,
            })
            .unwrap(),
            Some(&token),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let tpl: agentgrid_common::WorkflowTemplate =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    let create = serde_json::to_string(&WorkflowScheduleCreate {
        interval_seconds: 2,
        autonomy: "l2".into(),
        enabled: true,
    })
    .unwrap();
    let resp = app
        .clone()
        .oneshot(post_json(
            &format!("/v1/workflows/{}/schedules", tpl.id),
            create,
            Some(&token),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);

    // Two ticks at the SAME now (the maintenance-loop vs startup-reconcile
    // overlap): both pass the interval check; only one may create a run.
    let a = state
        .store
        .tick_workflow_schedules(1_000_000_000)
        .await
        .unwrap();
    let b = state
        .store
        .tick_workflow_schedules(1_000_000_000)
        .await
        .unwrap();
    assert_eq!(a.len() + b.len(), 1, "exactly one tick wins the slot");
    assert_eq!(
        state
            .store
            .list_workflow_runs(None, None)
            .await
            .unwrap()
            .len(),
        1
    );
}
#[tokio::test]
async fn l4_schedule_ratify_gate_refuses_without_budget_accepts_with() {
    // Stage 13 L4 ratify: a fully-autonomous (l4) schedule is fail-closed
    // unless the template declares a budget; l2 scheduling is unaffected by
    // the gate.
    use agentgrid_common::{
        CreateWorkflowRequest, WorkflowRole, WorkflowScheduleCreate, WorkflowStep, WorkflowTemplate,
    };
    let state = AppState::open_temp().await.unwrap();
    let app = build_router(state.clone());

    // Template with NO budget.
    let steps = vec![WorkflowStep {
        id: "a".into(),
        prompt: "p".into(),
        depends_on: vec![],
        role: WorkflowRole::Worker,
        adapter: None,
        requested_node_id: None,
        base_commit: None,
        retryable: None,
        max_attempts: None,
        expandable: None,
    }];
    let body = serde_json::to_string(&CreateWorkflowRequest {
        name: "t".into(),
        steps,
        context: None,
        budget: None,
    })
    .unwrap();
    let resp = app
        .clone()
        .oneshot(post_json(
            "/v1/workflows",
            body,
            Some(&test_token(&app).await),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let tpl: WorkflowTemplate =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();

    // l4 schedule on the budgetless template is refused at create time.
    let bad = serde_json::to_string(&WorkflowScheduleCreate {
        interval_seconds: 60,
        autonomy: "l4".into(),
        enabled: true,
    })
    .unwrap();
    let resp = app
        .clone()
        .oneshot(post_json(
            &format!("/v1/workflows/{}/schedules", tpl.id),
            bad,
            Some(&test_token(&app).await),
        ))
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::BAD_REQUEST,
        "l4 on a budgetless template must be fail-closed"
    );

    // l2 schedule is accepted (lower autonomy, no ratify gate).
    let ok_l2 = serde_json::to_string(&WorkflowScheduleCreate {
        interval_seconds: 60,
        autonomy: "l2".into(),
        enabled: true,
    })
    .unwrap();
    let resp = app
        .clone()
        .oneshot(post_json(
            &format!("/v1/workflows/{}/schedules", tpl.id),
            ok_l2,
            Some(&test_token(&app).await),
        ))
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::CREATED,
        "l2 passes the ratify gate"
    );
}
#[tokio::test]
async fn architect_expandable_plan_pauses_planready_then_approve_expands_steps() {
    // Stage 13 plan expansion: an `expandable` architect step that emits a
    // plan (via CompleteAttemptRequest.plan) pauses the run in `PlanReady`.
    // Approving the plan (`POST /v1/workflow-runs/{id}/approve-plan`) parses
    // the plan into new worker steps and resumes the run (Running).
    use agentgrid_common::{
        CompleteAttemptRequest, CreateWorkflowRequest, WorkflowRole, WorkflowStep, WorkflowTemplate,
    };
    let state = AppState::open_temp().await.unwrap();
    let app = build_router(state.clone());
    let (node_id, _cred) = enroll(&app, "plan-node", vec!["mock".into()], vec!["*".into()]).await;

    // Template: a single expandable architect step.
    let steps = vec![WorkflowStep {
        id: "arch".into(),
        prompt: "design".into(),
        depends_on: vec![],
        role: WorkflowRole::Architect,
        adapter: None,
        requested_node_id: None,
        base_commit: None,
        retryable: None,
        max_attempts: None,
        expandable: Some(true),
    }];
    let body = serde_json::to_string(&CreateWorkflowRequest {
        name: "plan".into(),
        steps,
        context: None,
        budget: None,
    })
    .unwrap();
    let resp = app
        .clone()
        .oneshot(post_json(
            "/v1/workflows",
            body,
            Some(&test_token(&app).await),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let tpl: WorkflowTemplate =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    let run = state
        .store
        .create_workflow_run(&tpl.id, None, Some("demo"), None)
        .await
        .unwrap();

    // Tick: architect step activates a task.
    state.store.tick_workflow_run(&run.id).await.unwrap();
    let assign = state.store.try_assign(&node_id).await.unwrap().unwrap();
    state.store.ack_attempt(&assign.attempt_id).await.unwrap();
    // Architect succeeds WITH a plan (2 worker steps, one depending on the other).
    let plan = r#"- id: w1
  prompt: build
  role: worker
- id: w2
  prompt: test
  depends_on: [w1]
  role: verifier
"#;
    state
        .store
        .complete_attempt(
            &assign.attempt_id,
            &CompleteAttemptRequest {
                exit_code: 0,
                commit_sha: None,
                error_code: None,
                resolved_base_sha: None,
                remote_head_at_start: None,
                remote_head_at_finish: None,
                acp_session_id: None,
                plan: Some(plan.into()),
                provenance: None,
                pending_artifacts: vec![],
                validation_rounds: 0,
            },
        )
        .await
        .unwrap();
    // Tick: architect step succeeds + run pauses PlanReady.
    state.store.tick_workflow_run(&run.id).await.unwrap();
    let paused = state
        .store
        .get_workflow_run(&run.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        paused.status,
        agentgrid_common::WorkflowRunStatus::PlanReady,
        "expandable architect pauses the run in PlanReady"
    );
    // The pending plan is exposed on the run row.
    let pending_plan = state.store.get_workflow_run_plan(&run.id).await.unwrap();
    assert!(pending_plan.is_some(), "plan stamped on the run");

    // Approve: parse + insert steps + resume Running.
    state.store.approve_workflow_plan(&run.id).await.unwrap();
    let after = state
        .store
        .get_workflow_run(&run.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        after.status,
        agentgrid_common::WorkflowRunStatus::Running,
        "approval resumes the run"
    );
    // Expanded steps exist: arch succeeded, w1 pending, w2 pending.
    let steps_after = state.store.get_workflow_run_steps(&run.id).await.unwrap();
    let ids: Vec<&str> = steps_after.iter().map(|s| s.step_id.as_str()).collect();
    assert!(ids.contains(&"arch"), "original architect step kept");
    assert!(
        ids.contains(&"w1") && ids.contains(&"w2"),
        "plan steps expanded"
    );

    // Sanity: approving twice fails closed (run already resumed).
    assert!(state.store.approve_workflow_plan(&run.id).await.is_err());
}
#[tokio::test]
async fn create_workflow_accepts_yaml() {
    let state = AppState::open_temp().await.unwrap();
    let app = build_router(state);
    let yaml = "name: demo\nsteps:\n  - id: plan\n    prompt: plan\n    role: architect\n  - id: work\n    prompt: do\n    depends_on: [plan]\n    role: worker\n";
    let req = Request::builder()
        .method("POST")
        .uri("/v1/workflows")
        .header("content-type", "application/yaml")
        .header(
            "authorization",
            format!("Bearer {}", test_token(&app).await),
        )
        .body(Body::from(yaml))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let t: WorkflowTemplate = serde_json::from_slice(&body).unwrap();
    assert_eq!(t.name, "demo");
    assert_eq!(t.steps.len(), 2);
}
#[tokio::test]
async fn cancel_workflow_run_handler_cancels() {
    let state = AppState::open_temp().await.unwrap();
    let app = build_router(state);
    let tmpl = CreateWorkflowRequest {
        name: "t".into(),
        steps: vec![WorkflowStep {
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
        }],
        context: None,
        budget: None,
    };
    let r = app
        .clone()
        .oneshot(post_auth(
            "/v1/workflows",
            serde_json::to_string(&tmpl).unwrap(),
            &test_token(&app).await,
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let t: WorkflowTemplate =
        serde_json::from_slice(&to_bytes(r.into_body(), usize::MAX).await.unwrap()).unwrap();
    let run_req = CreateWorkflowRunRequest {
        context: None,
        repository: None,
        base_commit: None,
        auto_approve_plan: false,
        github_push: false,
        github_repo: None,
        github_issue: None,
        github_create: false,
    };
    let rr = app
        .clone()
        .oneshot(post_auth(
            &format!("/v1/workflows/{}/runs", t.id),
            serde_json::to_string(&run_req).unwrap(),
            &test_token(&app).await,
        ))
        .await
        .unwrap();
    assert_eq!(rr.status(), StatusCode::CREATED);
    let run: WorkflowRun =
        serde_json::from_slice(&to_bytes(rr.into_body(), usize::MAX).await.unwrap()).unwrap();
    let c = app
        .clone()
        .oneshot(post_auth(
            &format!("/v1/workflow-runs/{}/cancel", run.id),
            "{}".into(),
            &test_token(&app).await,
        ))
        .await
        .unwrap();
    assert_eq!(c.status(), StatusCode::OK);
    let show = app
        .clone()
        .oneshot(get_auth(
            &format!("/v1/workflow-runs/{}", run.id),
            &test_token(&app).await,
        ))
        .await
        .unwrap();
    assert_eq!(show.status(), StatusCode::OK);
    let shown: WorkflowRunWithSteps =
        serde_json::from_slice(&to_bytes(show.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(shown.run.status, WorkflowRunStatus::Cancelled);
    assert!(shown
        .steps
        .iter()
        .all(|s| s.status == WorkflowStepStatus::Cancelled));
}
/// Competitor-gap feature (verification note): a successful completion
/// cross-checks the agent's claimed finish (result event) against the actual
/// commit, and appends an audit-only `verification_note` event on mismatch.
#[tokio::test]
async fn verification_note_flags_silent_success_and_claim_without_commit() {
    let state = AppState::open_temp().await.unwrap();
    state
        .store
        .create_repository(&agentgrid_common::CreateRepositoryRequest {
            name: "demo".into(),
            git_url: "https://example.com/demo.git".into(),
            default_branch: "main".into(),
            validation_command: None,
            requirements: None,
        })
        .await
        .unwrap();
    let app = build_router(state.clone());
    let _token = test_token(&app).await;
    let (node_id, _cred) = enroll(&app, "n-verify", vec!["mock".into()], vec!["demo".into()]).await;
    let task = state
        .store
        .create_task(&agentgrid_common::CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            prompt: "verification fixture".into(),
            repository: "demo".into(),
            adapter: "mock".into(),
            ..Default::default()
        })
        .await
        .unwrap();

    // Case 1: commit WITHOUT a result event -> silent-success note.
    let a = state.store.try_assign(&node_id).await.unwrap().unwrap();
    state.store.ack_attempt(&a.attempt_id).await.unwrap();
    let mut req = complete_req();
    req.commit_sha = Some("deadbeef".into());
    state
        .store
        .complete_attempt(&a.attempt_id, &req)
        .await
        .unwrap();
    let events = state
        .store
        .get_events(&task.id, None, 0, Some(100), None)
        .await
        .unwrap();
    let note = events
        .iter()
        .find(|e| e.payload.to_string().contains("verification_note"))
        .expect("silent success must emit a verification note");
    assert!(
        note.payload.to_string().contains("no adapter result event"),
        "note must explain the silent success: {}",
        note.payload
    );

    // Case 2 (fresh task): result event WITHOUT a commit (plain-dir task) —
    // NOT a mismatch, must produce no note.
    let task2 = state
        .store
        .create_task(&agentgrid_common::CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            prompt: "verification fixture 2".into(),
            repository: "demo".into(),
            adapter: "mock".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let b = state.store.try_assign(&node_id).await.unwrap().unwrap();
    state.store.ack_attempt(&b.attempt_id).await.unwrap();
    state
        .store
        .ingest_events(
            &b.attempt_id,
            &agentgrid_common::IngestEventsRequest {
                events: vec![agentgrid_common::IncomingEvent {
                    sequence: 1,
                    r#type: agentgrid_common::EventType::Result,
                    payload: serde_json::json!({ "text": "done" }),
                }],
            },
        )
        .await
        .unwrap();
    state
        .store
        .complete_attempt(&b.attempt_id, &complete_req())
        .await
        .unwrap();
    let events2 = state
        .store
        .get_events(&task2.id, None, 0, Some(100), None)
        .await
        .unwrap();
    assert!(
        !events2
            .iter()
            .any(|e| e.payload.to_string().contains("verification_note")),
        "a plain-dir success (no commit by design) must not get a verification note"
    );

    // Case 3: both present -> no note at all.
    let task3 = state
        .store
        .create_task(&agentgrid_common::CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            prompt: "verification fixture 3".into(),
            repository: "demo".into(),
            adapter: "mock".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let c = state.store.try_assign(&node_id).await.unwrap().unwrap();
    state.store.ack_attempt(&c.attempt_id).await.unwrap();
    state
        .store
        .ingest_events(
            &c.attempt_id,
            &agentgrid_common::IngestEventsRequest {
                events: vec![agentgrid_common::IncomingEvent {
                    sequence: 1,
                    r#type: agentgrid_common::EventType::Result,
                    payload: serde_json::json!({ "text": "done" }),
                }],
            },
        )
        .await
        .unwrap();
    let mut req3 = complete_req();
    req3.commit_sha = Some("beef".into());
    state
        .store
        .complete_attempt(&c.attempt_id, &req3)
        .await
        .unwrap();
    let events3 = state
        .store
        .get_events(&task3.id, None, 0, Some(100), None)
        .await
        .unwrap();
    assert!(
        !events3
            .iter()
            .any(|e| e.payload.to_string().contains("verification_note")),
        "a consistent success (commit + result) must not get a verification note"
    );

    // Case 4: a no-op turn reports the worktree HEAD as `commit_sha`, but it
    // equals the base HEAD — no diff was produced, so no note. This is the
    // false positive that leaked into Telegram chat as an "agent reply".
    let task4 = state
        .store
        .create_task(&agentgrid_common::CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            prompt: "verification fixture 4".into(),
            repository: "demo".into(),
            adapter: "mock".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let d = state.store.try_assign(&node_id).await.unwrap().unwrap();
    state.store.ack_attempt(&d.attempt_id).await.unwrap();
    let mut req4 = complete_req();
    req4.commit_sha = Some("base-head".into());
    req4.remote_head_at_start = Some("base-head".into());
    state
        .store
        .complete_attempt(&d.attempt_id, &req4)
        .await
        .unwrap();
    let events4 = state
        .store
        .get_events(&task4.id, None, 0, Some(100), None)
        .await
        .unwrap();
    assert!(
        !events4
            .iter()
            .any(|e| e.payload.to_string().contains("verification_note")),
        "an unchanged HEAD is not a produced commit — no verification note"
    );
}
/// Hardening P1 item 22: the denormalized `active_attempts` counter can drift
/// from the authoritative attempt rows after a crash/partial write.
/// `reconcile_active_attempts` re-derives it and runs on every startup.
#[tokio::test]
async fn reconcile_active_attempts_repairs_drift() {
    let state = AppState::open_temp().await.unwrap();
    let app = build_router(state.clone());
    let (node_id, cred) = enroll(&app, "n-rec", vec!["mock".into()], vec!["*".into()]).await;
    let assign = create_and_assign(&app, &node_id, &cred, "write:hello.txt:hi").await;
    assert!(
        ack_attempt(&app, &assign.attempt_id, &cred, &assign.fencing_token)
            .await
            .is_success()
    );
    // Force a drift: bump the counter without a matching running attempt.
    sqlx::query("UPDATE nodes SET active_attempts = 9 WHERE id = ?")
        .bind(&node_id)
        .execute(state.store.pool())
        .await
        .unwrap();
    let fixed = state.store.reconcile_active_attempts().await.unwrap();
    assert_eq!(fixed, 1, "the drifted node was reconciled");
    let aa: i64 = sqlx::query_scalar("SELECT active_attempts FROM nodes WHERE id = ?")
        .bind(&node_id)
        .fetch_one(state.store.pool())
        .await
        .unwrap();
    // The one running attempt is the only live row.
    assert_eq!(aa, 1, "active_attempts recomputed from attempt rows");
    // Idempotent: a second reconcile touches no rows.
    let again = state.store.reconcile_active_attempts().await.unwrap();
    assert_eq!(again, 0, "reconcile is idempotent when already consistent");
}
