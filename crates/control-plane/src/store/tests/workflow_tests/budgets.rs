//! Workflow store tests.

use super::*;

#[tokio::test]
async fn task_group_id_persists_through_create_and_assignment() {
    // Plan 1.12 (#7): group_id set at task creation survives the create
    // view and the fresh-read path.
    let s = temp_store().await;
    let task = s
        .create_task(&agentgrid_common::CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            prompt: "do x".into(),
            repository: "*".into(),
            adapter: "mock".into(),
            requested_node_id: None,
            timeout_secs: None,
            validation_command: None,
            base_commit: None,
            parent_acp_session_id: None,
            security_profile: None,
            network_mode: None,
            group_id: Some("grp-x".into()),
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
    assert_eq!(task.group_id.as_deref(), Some("grp-x"));

    let view = s.show_task(&task.id).await.unwrap().unwrap();
    assert_eq!(view.group_id.as_deref(), Some("grp-x"));
}
#[tokio::test]
async fn budget_max_tokens_breach_cancels_running_step_task() {
    // 1.4: adapters report tokens via `progress` (stored `metric`) events;
    // a `max_tokens` breach must park the run Blocked AND cancel the
    // in-flight step task, not merely stop scheduling new steps.
    let s = temp_store().await;
    let steps = vec![step("a", &[], WorkflowRole::Worker)];
    let budget = WorkflowBudget {
        max_tokens: Some(10),
        ..Default::default()
    };
    let tpl = s
        .create_workflow_template("tokened", &steps, &Some(budget))
        .await
        .unwrap();
    let run = s
        .create_workflow_run(&tpl.id, None, None, None)
        .await
        .unwrap();
    // First tick starts the step; tokens are 0 so no breach yet.
    let created = s.tick_workflow_run(&run.id).await.unwrap();
    assert_eq!(created.len(), 1, "step task created on first tick");
    let task_id = created[0].clone();

    // Enroll a node and attach a running attempt to the step task, then
    // ingest a metric event that blows past max_tokens.
    let (token, _) = s.create_enrollment_token().await.unwrap();
    let node_id = s
        .enroll_node(&EnrollRequest {
            token,
            name: "n".into(),
            adapters: vec!["mock".into()],
            repositories: vec!["*".into()],
            max_concurrency: 2,
            agent_version: "test".into(),
            protocol_version: None,
            permission_interception: "wrapper".into(),
            public_key: None,
        })
        .await
        .unwrap()
        .unwrap()
        .node_id;
    sqlx::query(
        "INSERT INTO attempts (id, task_id, number, node_id, status, lease_expires_at, ack_deadline, started_at) \
         VALUES ('att-tok', ?, 1, ?, 'running', ?, ?, ?)",
    )
    .bind(&task_id)
    .bind(&node_id)
    .bind(now_iso())
    .bind(now_iso())
    .bind(now_iso())
    .execute(&s.pool)
    .await
    .unwrap();
    s.ingest_events(
        "att-tok",
        &IngestEventsRequest {
            events: vec![IncomingEvent {
                sequence: 1,
                r#type: EventType::Metric,
                payload: serde_json::json!({"tokens": 100, "cost_cents": 5}),
            }],
        },
    )
    .await
    .unwrap();

    // Next tick sees tokens 100 > 10: breach → Blocked + task cancelled.
    s.tick_workflow_run(&run.id).await.unwrap();
    let r = s.get_workflow_run(&run.id).await.unwrap().unwrap();
    assert_eq!(r.status, WorkflowRunStatus::Blocked, "breach parks Blocked");
    let status = s.get_task_status(&task_id).await.unwrap().unwrap();
    assert_eq!(
        status,
        TaskStatus::Cancelled,
        "over-budget step task is cancelled, not left running"
    );
    // Snapshot reflects the adapter-reported usage + the fired ceiling.
    let snap = s
        .get_workflow_run_projection(&run.id)
        .await
        .unwrap()
        .unwrap()
        .budget
        .expect("budget snapshot present");
    assert_eq!(snap.usage.tokens, 100);
    assert_eq!(snap.usage.cost_cents, 5);
    assert_eq!(snap.breach.unwrap().field, "max_tokens");
}
#[tokio::test]
async fn budget_max_cost_cents_breach_cancels_running_step_task() {
    // 1.4 mirror of the tokens case: `max_cost_cents` is a separate ceiling
    // and must fire on its own. A run that stays under `max_tokens` but
    // burns money has to be parked just the same — an expensive agent is
    // exactly the failure mode the cost ceiling exists for.
    let s = temp_store().await;
    let steps = vec![step("a", &[], WorkflowRole::Worker)];
    let budget = WorkflowBudget {
        max_cost_cents: Some(3),
        ..Default::default()
    };
    let tpl = s
        .create_workflow_template("costed", &steps, &Some(budget))
        .await
        .unwrap();
    let run = s
        .create_workflow_run(&tpl.id, None, None, None)
        .await
        .unwrap();
    let created = s.tick_workflow_run(&run.id).await.unwrap();
    assert_eq!(created.len(), 1, "step task created on first tick");
    let task_id = created[0].clone();

    let (token, _) = s.create_enrollment_token().await.unwrap();
    let node_id = s
        .enroll_node(&EnrollRequest {
            token,
            name: "n".into(),
            adapters: vec!["mock".into()],
            repositories: vec!["*".into()],
            max_concurrency: 2,
            agent_version: "test".into(),
            protocol_version: None,
            permission_interception: "wrapper".into(),
            public_key: None,
        })
        .await
        .unwrap()
        .unwrap()
        .node_id;
    sqlx::query(
        "INSERT INTO attempts (id, task_id, number, node_id, status, lease_expires_at, ack_deadline, started_at) \
         VALUES ('att-cost-budget', ?, 1, ?, 'running', ?, ?, ?)",
    )
    .bind(&task_id)
    .bind(&node_id)
    .bind(now_iso())
    .bind(now_iso())
    .bind(now_iso())
    .execute(&s.pool)
    .await
    .unwrap();
    // Tokens stay far below any token ceiling (none is set); only cost
    // exceeds its limit: 5 > 3.
    s.ingest_events(
        "att-cost-budget",
        &IngestEventsRequest {
            events: vec![IncomingEvent {
                sequence: 1,
                r#type: EventType::Metric,
                payload: serde_json::json!({"tokens": 100, "cost_cents": 5}),
            }],
        },
    )
    .await
    .unwrap();

    s.tick_workflow_run(&run.id).await.unwrap();
    let r = s.get_workflow_run(&run.id).await.unwrap().unwrap();
    assert_eq!(r.status, WorkflowRunStatus::Blocked, "breach parks Blocked");
    let status = s.get_task_status(&task_id).await.unwrap().unwrap();
    assert_eq!(
        status,
        TaskStatus::Cancelled,
        "over-cost step task is cancelled, not left running"
    );
    let snap = s
        .get_workflow_run_projection(&run.id)
        .await
        .unwrap()
        .unwrap()
        .budget
        .expect("budget snapshot present");
    assert_eq!(snap.usage.cost_cents, 5);
    assert_eq!(snap.breach.unwrap().field, "max_cost_cents");
}
#[tokio::test]
async fn total_tokens_cost_sums_metric_events_fleet_wide() {
    // Cost tracking (/metrics): fleet totals sum every metric event,
    // not just workflow runs; events without the fields count as 0.
    let s = temp_store().await;
    assert_eq!(s.total_tokens_cost().await.unwrap(), (0, 0));
    let task = s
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
    let (token, _) = s.create_enrollment_token().await.unwrap();
    let node_id = s
        .enroll_node(&EnrollRequest {
            token,
            name: "n-cost".into(),
            adapters: vec!["mock".into()],
            repositories: vec!["*".into()],
            max_concurrency: 2,
            agent_version: "test".into(),
            protocol_version: None,
            permission_interception: "wrapper".into(),
            public_key: None,
        })
        .await
        .unwrap()
        .unwrap()
        .node_id;
    sqlx::query(
        "INSERT INTO attempts (id, task_id, number, node_id, status, lease_expires_at, ack_deadline, started_at) \
         VALUES ('att-cost', ?, 1, ?, 'running', ?, ?, ?)",
    )
    .bind(&task.id)
    .bind(&node_id)
    .bind(now_iso())
    .bind(now_iso())
    .bind(now_iso())
    .execute(&s.pool)
    .await
    .unwrap();
    s.ingest_events(
        "att-cost",
        &IngestEventsRequest {
            events: vec![
                IncomingEvent {
                    sequence: 1,
                    r#type: EventType::Metric,
                    payload: serde_json::json!({"tokens": 100, "cost_cents": 5}),
                },
                IncomingEvent {
                    sequence: 2,
                    r#type: EventType::Metric,
                    payload: serde_json::json!({"text": "no usage fields"}),
                },
                IncomingEvent {
                    sequence: 3,
                    r#type: EventType::Stdout,
                    payload: serde_json::json!({"text": "not a metric"}),
                },
            ],
        },
    )
    .await
    .unwrap();
    assert_eq!(s.total_tokens_cost().await.unwrap(), (100, 5));
}
#[tokio::test]
async fn budget_bytes_enforced_from_message_payload_size() {
    // Stage 13: `max_bytes` counts orchestrator-emitted payload bytes, so a
    // handoff streak that pounds long payloads parks the run `Blocked`, and
    // read-back reports the bytes + breach.
    let s = temp_store().await;
    let steps = vec![
        step("a", &[], WorkflowRole::Worker),
        step("b", &[], WorkflowRole::Worker),
    ];
    let budget = WorkflowBudget {
        max_bytes: Some(5),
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
    // Each emit appends a payload -- 6 bytes over the 5-byte ceiling.
    s.emit_workflow_message(
        &run.id,
        "a",
        "b",
        agentgrid_common::AgentMessageKind::Output,
        "hello!",
    )
    .await
    .unwrap();
    assert_eq!(
        s.workflow_message_bytes(&run.id).await.unwrap(),
        6,
        "byte count reflects payload length"
    );
    // tick sees bytes > max_bytes -> breach -> Blocked.
    s.tick_workflow_run(&run.id).await.unwrap();
    let after = s.get_workflow_run(&run.id).await.unwrap().unwrap();
    assert_eq!(
        after.status,
        WorkflowRunStatus::Blocked,
        "byte budget breach parks Blocked"
    );
}
