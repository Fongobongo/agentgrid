//! Workflow store tests.

use super::*;

#[tokio::test]
async fn restart_does_not_duplicate_in_flight_workflow_step_tasks() {
    // line 487: a workflow run idempotently survives a "CP restart" — no
    // duplicate steps and no duplicate tasks. Steps: tick activates the only
    // ready step (a), printing its task id; a "restart" is modelled by
    // re-asking `running_workflow_run_ids` + ticking again before the task
    // finishes (must not re-spawn); then we complete a's task and confirm
    // the second tick advances to run Succeeded with exactly one step task id.
    let s = temp_store().await;
    let tpl = s
        .create_workflow_template("one-r", &[step("a", &[], WorkflowRole::Worker)], &None)
        .await
        .unwrap();
    let run = s
        .create_workflow_run(&tpl.id, None, Some("demo"), None)
        .await
        .unwrap();

    let created = s.tick_workflow_run(&run.id).await.unwrap();
    assert_eq!(created.len(), 1, "tick spawns a single task");
    let first_task = s
        .step_task_id(&s.get_workflow_run_steps(&run.id).await.unwrap()[0].id)
        .await
        .unwrap();
    assert!(first_task.is_some(), "task bound to the step");

    // "CP restart": ticker re-lists in-flight runs and ticks; step is
    // already Running, so no duplicate task id is recorded.
    assert!(s
        .running_workflow_run_ids()
        .await
        .unwrap()
        .contains(&run.id));
    let again = s.tick_workflow_run(&run.id).await.unwrap();
    assert!(again.is_empty(), "restart tick does not re-spawn tasks");
    let still_first = s
        .step_task_id(&s.get_workflow_run_steps(&run.id).await.unwrap()[0].id)
        .await
        .unwrap();
    assert_eq!(still_first, first_task, "step still bound to the same task");

    // Node finishes the step task; tick advances the run to Succeeded with no new spawn.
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
    let node_id = s.enroll_node(&node).await.unwrap().expect("enroll").node_id;
    let a = s.try_assign(&node_id).await.unwrap().expect("assign");
    s.ack_attempt(&a.attempt_id).await.unwrap();
    s.complete_attempt(
        &a.attempt_id,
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
    let post = s.tick_workflow_run(&run.id).await.unwrap();
    assert!(post.is_empty(), "completion tick spawns no new tasks");
    let run_got = s.get_workflow_run(&run.id).await.unwrap().unwrap();
    assert_eq!(
        run_got.status,
        WorkflowRunStatus::Succeeded,
        "run succeeds when step done",
    );
}
#[tokio::test]
async fn step_requested_node_id_pins_task() {
    let s = temp_store().await;
    let steps = vec![agentgrid_common::WorkflowStep {
        id: "a".into(),
        prompt: "do a".into(),
        depends_on: vec![],
        role: WorkflowRole::Worker,
        adapter: None,
        requested_node_id: Some("node-pinned".into()),
        base_commit: None,
        retryable: None,
        max_attempts: None,
        expandable: None,
    }];
    let tpl = s
        .create_workflow_template("pin", &steps, &None)
        .await
        .unwrap();
    let run = s
        .create_workflow_run(&tpl.id, None, Some("demo"), None)
        .await
        .unwrap();
    let created = s.tick_workflow_run(&run.id).await.unwrap();
    assert_eq!(created.len(), 1);
    let task = s.show_task(&created[0]).await.unwrap().unwrap();
    assert_eq!(task.requested_node_id.as_deref(), Some("node-pinned"));
    let steps_run = s.get_workflow_run_steps(&run.id).await.unwrap();
    assert_eq!(
        steps_run[0].requested_node_id.as_deref(),
        Some("node-pinned")
    );
}
#[tokio::test]
async fn workflow_run_carries_base_commit() {
    let s = temp_store().await;
    let steps = vec![step("a", &[], WorkflowRole::Worker)];
    let tpl = s
        .create_workflow_template("t", &steps, &None)
        .await
        .unwrap();
    let run = s
        .create_workflow_run(&tpl.id, None, Some("demo"), Some("deadbeef"))
        .await
        .unwrap();
    assert_eq!(run.base_commit.as_deref(), Some("deadbeef"));
    let created = s.tick_workflow_run(&run.id).await.unwrap();
    assert_eq!(created.len(), 1);
    let task = s.show_task(&created[0]).await.unwrap().unwrap();
    assert_eq!(task.base_commit.as_deref(), Some("deadbeef"));
    let run_got = s.get_workflow_run(&run.id).await.unwrap().unwrap();
    assert_eq!(run_got.base_commit.as_deref(), Some("deadbeef"));
}
/// Hardening P1 item 21: count_orphan_rows is 0 on a healthy DB and >0
/// once a parent row is removed out-of-band (simulating corruption).
#[tokio::test]
async fn orphan_row_detection_works() {
    use sqlx::Connection;
    let s = temp_store().await;
    // Healthy: no orphans.
    assert_eq!(s.count_orphan_rows().await.unwrap(), 0);
    // Simulate pre-FK corruption on a DEDICATED connection with foreign
    // keys off: the app connection now enforces FKs (migration 0040), so
    // orphan rows can no longer be created through it — they can only
    // pre-exist from an old database. Plant the orphan exactly the way an
    // old DB would look: task + attempt + event, then remove the task.
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ag-wf-orphan-{n}.db"));
    let _ = std::fs::remove_file(&p);
    let opts = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&p)
        .create_if_missing(true)
        .foreign_keys(false);
    let mut conn = sqlx::SqliteConnection::connect_with(&opts.clone())
        .await
        .unwrap();
    crate::store::event_codec::register(&mut conn).await.unwrap();
    // Fresh file has no schema — run the migrations on it first.
    sqlx::migrate!("./migrations").run(&mut conn).await.unwrap();
    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&mut conn)
        .await
        .unwrap();
    sqlx::query("INSERT INTO tasks (id, repository, prompt, adapter, status, created_at) VALUES ('t-orphan','r','p','mock','queued','2024-01-01T00:00:00Z')")
        .execute(&mut conn).await.unwrap();
    sqlx::query("INSERT INTO attempts (id, task_id, node_id, number, status, started_at) VALUES ('a-orphan','t-orphan','n-x',1,'running','2024-01-01T00:00:00Z')")
        .execute(&mut conn).await.unwrap();
    sqlx::query("INSERT INTO task_events (id, attempt_id, sequence, type, payload, created_at) VALUES ('e-orphan','a-orphan',1,'log','{}','2024-01-01T00:00:00Z')")
        .execute(&mut conn).await.unwrap();
    drop(conn);
    // Re-open through the app Store (FK on) and check the detector.
    let s2 = Store::open(p.to_str().unwrap()).await.unwrap();
    assert_eq!(
        s2.count_orphan_rows().await.unwrap(),
        0,
        "no orphans while parents exist"
    );
    // Remove the parent task out-of-band (again with FKs off).
    let mut conn = sqlx::SqliteConnection::connect_with(&opts).await.unwrap();
    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&mut conn)
        .await
        .unwrap();
    sqlx::query("DELETE FROM tasks WHERE id = 't-orphan'")
        .execute(&mut conn)
        .await
        .unwrap();
    drop(conn);
    let orphans = s2.count_orphan_rows().await.unwrap();
    assert!(orphans >= 1, "detected orphaned attempt: {orphans}");
}
#[tokio::test]
async fn audit_records_rejected_terminal_completion() {
    // Hardening P1 item 13: a late/stale completion for an attempt we
    // already finalized is rejected but audited (with the source state),
    // so a stale node redelivery is traceable.
    let s = temp_store().await;
    let (token, _) = s.create_enrollment_token().await.unwrap();
    let node_id = s
        .enroll_node(&EnrollRequest {
            token,
            name: "n".into(),
            adapters: vec!["mock".into()],
            repositories: vec![String::new()],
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
    let _task = s
        .create_task(&CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            prompt: "p".into(),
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
    let a = s.try_assign(&node_id).await.unwrap().unwrap();
    s.ack_attempt(&a.attempt_id).await.unwrap();
    // First completion succeeds (running -> succeeded).
    assert!(s
        .complete_attempt(&a.attempt_id, &CompleteAttemptRequest::default())
        .await
        .unwrap());
    // Second (late) completion is an idempotent Ok(true) but audited.
    assert!(s
        .complete_attempt(&a.attempt_id, &CompleteAttemptRequest::default())
        .await
        .unwrap());
    let audits = s.list_audit(None, None, 100).await.unwrap();
    let rejs: Vec<_> = audits
        .iter()
        .filter(|e| e.action == "complete.rejected_terminal")
        .collect();
    assert_eq!(rejs.len(), 1, "exactly one rejected-terminal audit");
    assert_eq!(rejs[0].actor_type, "attempt");
    assert_eq!(rejs[0].actor_id.as_deref(), Some(a.attempt_id.as_str()));
    assert_eq!(rejs[0].subject.as_deref(), Some("succeeded"));
}
#[tokio::test]
async fn audit_records_rejected_nonterminal_retry() {
    // Hardening P1 item 13: a retry against a non-terminal task (queued)
    // is rejected and audited with the source state.
    let s = temp_store().await;
    let task = s
        .create_task(&CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            prompt: "p".into(),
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
    // The task is queued (never failed); retry must be rejected.
    assert!(!s.retry_task(&task.id).await.unwrap());
    let audits = s.list_audit(None, None, 100).await.unwrap();
    let rejs: Vec<_> = audits
        .iter()
        .filter(|e| e.action == "retry.rejected_nonterminal")
        .collect();
    assert_eq!(rejs.len(), 1, "exactly one rejected-retry audit");
    assert_eq!(rejs[0].actor_type, "task");
    assert_eq!(rejs[0].actor_id.as_deref(), Some(task.id.as_str()));
    assert_eq!(rejs[0].subject.as_deref(), Some("queued"));
}
