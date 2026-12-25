//! Workflow store tests.

use super::*;

#[tokio::test]
async fn scheduler_records_latency_metric() {
    let s = temp_store().await;
    let (token, _) = s.create_enrollment_token().await.unwrap();
    let node = EnrollRequest {
        token,
        name: "n1".into(),
        adapters: vec!["mock".into()],
        repositories: vec!["*".into()],
        max_concurrency: 2,
        agent_version: "test".into(),
        protocol_version: None,
        permission_interception: "wrapper".into(),
        public_key: None,
    };
    let resp = s.enroll_node(&node).await.unwrap().expect("node enroll");
    let node_id = resp.node_id;
    let task = CreateTaskRequest {
        fallback_role: None,
        role_id: None,
        prompt: "do".into(),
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
    };
    let _ = s.create_task(&task).await.unwrap();
    let before = s
        .scheduler_assignments
        .load(std::sync::atomic::Ordering::Relaxed);
    let assigned = s.try_assign(&node_id).await.unwrap();
    assert!(assigned.is_some(), "task should be assigned to the node");
    let after = s
        .scheduler_assignments
        .load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        after,
        before + 1,
        "an assignment must increment the scheduler metric"
    );
}
// Plan 0.3 item 1.2: a batch of 100 assignments lands in ONE write
// transaction (was: one BEGIN IMMEDIATE per assignment).
#[tokio::test]
async fn assign_batch_hundred_tasks_one_write_txn() {
    // Plan 2.14 (#27) pressure-gate would refuse 100 concurrent attempts
    // (100 × 256 MiB forecast > 1 GiB default ceiling); the test rigs the
    // scenario by disabling the gate locally.
    std::env::set_var("AGENTGRID_CAPACITY_PRESSURE", "0");
    let s = temp_store().await;
    let (token, _) = s.create_enrollment_token().await.unwrap();
    let node = EnrollRequest {
        token,
        name: "batch-node".into(),
        adapters: vec!["mock".into()],
        repositories: vec!["*".into()],
        max_concurrency: 100,
        agent_version: "test".into(),
        protocol_version: None,
        permission_interception: "wrapper".into(),
        public_key: None,
    };
    let node_id = s.enroll_node(&node).await.unwrap().expect("enroll").node_id;
    for i in 0..100 {
        s.create_task(&CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            prompt: format!("task {i}"),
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
    }
    let txns_before = s.write_txn_count();
    let batch = s.try_assign_batch(&node_id, 100).await.unwrap();
    let txns_after = s.write_txn_count();
    assert_eq!(batch.len(), 100, "all 100 tasks assigned in one batch");
    assert_eq!(
        txns_after - txns_before,
        1,
        "the batch must be a single write transaction"
    );
    assert_eq!(write_txn_stats().1, 0, "no write-lock failures");
}
/// Double-assign must be impossible even when many nodes race the same
/// pending task concurrently: exactly one `try_assign` may win, and the
/// loser polls must observe no assignable work.
#[tokio::test]
async fn concurrent_nodes_never_double_assign_one_task() {
    use std::sync::Arc;
    let s = Arc::new(temp_store().await);
    let mut node_ids = Vec::new();
    for i in 0..8 {
        let (token, _) = s.create_enrollment_token().await.unwrap();
        let node = EnrollRequest {
            token,
            name: format!("race-node-{i}"),
            adapters: vec!["mock".into()],
            repositories: vec!["*".into()],
            max_concurrency: 4,
            agent_version: "test".into(),
            protocol_version: None,
            permission_interception: "wrapper".into(),
            public_key: None,
        };
        node_ids.push(s.enroll_node(&node).await.unwrap().expect("enroll").node_id);
    }
    s.create_task(&CreateTaskRequest {
        fallback_role: None,
        role_id: None,
        prompt: "one task".into(),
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
    let mut handles = Vec::new();
    for node_id in node_ids {
        let s2 = Arc::clone(&s);
        handles.push(tokio::spawn(async move { s2.try_assign(&node_id).await }));
    }
    let mut winners = Vec::new();
    for h in handles {
        if let Some(a) = h.await.unwrap().unwrap() {
            winners.push(a.attempt_id);
        }
    }
    assert_eq!(winners.len(), 1, "exactly one node may win the task");
}
#[tokio::test]
async fn reconcile_on_startup_runs_maintenance_and_audits() {
    let s = temp_store().await;
    // No in-flight attempts: reconcile is a clean no-op that still audits.
    s.reconcile_on_startup().await.unwrap();
    let audits = s.list_audit(None, None, 100).await.unwrap();
    assert!(audits.iter().any(|a| a.action == "startup_reconcile"));
}

#[tokio::test]
async fn four_independent_workers_leave_room_for_reception() {
    let mut store = temp_store().await;
    std::sync::Arc::make_mut(&mut store.limits).reserve_front_slot = true;
    store.register_or_touch_node(&agentgrid_common::PollRequest {
        node_id: "parallel".into(),
        name: "parallel".into(),
        adapters: vec!["mock".into()],
        repositories: vec!["*".into()],
        max_concurrency: 5,
        protocol_version: None,
    }).await.unwrap();
    store.write_one(sqlx::query(
        "UPDATE nodes SET max_rss_mib = 2048 WHERE id = 'parallel'",
    )).await.unwrap();
    let mut steps: Vec<_> = (1..=5)
        .map(|n| step(&format!("w{n}"), &[], WorkflowRole::Worker))
        .collect();
    steps.push(step("dependent", &["w1"], WorkflowRole::Worker));
    let tpl = store.create_workflow_template("parallel", &steps, &None).await.unwrap();
    let run = store.create_workflow_run(&tpl.id, None, Some("demo"), None).await.unwrap();
    let ready = store.tick_workflow_run(&run.id).await.unwrap();
    assert_eq!(ready.len(), 5);
    let batch = store.try_assign_batch("parallel", 5).await.unwrap();
    assert_eq!(batch.len(), 4);
    for a in &batch {
        assert!(ready.contains(&a.task_id));
        assert_eq!(a.workflow_role.as_deref(), Some("worker"));
        store.ack_attempt(&a.attempt_id).await.unwrap();
    }
    assert!(store.try_assign("parallel").await.unwrap().is_none());
    let mut check = CreateTaskRequest::new("monitor", "demo", "mock");
    check.fallback_role = Some("front".into());
    let task = store.create_task(&check).await.unwrap();
    let fifth = store.try_assign("parallel").await.unwrap().unwrap();
    assert_eq!(fifth.task_id, task.id);
    assert!(fifth.read_only);
}
