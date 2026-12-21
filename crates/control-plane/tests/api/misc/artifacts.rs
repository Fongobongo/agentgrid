use crate::helpers::*;

#[tokio::test]
async fn backup_endpoint_writes_file() {
    let state = AppState::open_temp().await.unwrap();
    let app = build_router(state.clone());
    // Hardened contract: only a plain file name is accepted; the backup lands
    // in the data directory (parent of the artifact root, /var/tmp for temp DBs).
    let name = format!("ag-admin-backup-{}.db", std::process::id());
    let path = std::env::temp_dir().join(&name);
    if path.exists() {
        let _ = std::fs::remove_file(&path);
    }
    let token = test_token(&app).await;
    let resp = app
        .clone()
        .oneshot(post_json(
            "/v1/admin/backup",
            serde_json::to_string(&json!({ "path": &name })).unwrap(),
            Some(&token),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(path.exists(), "backup file must be created in the data dir");
    let _ = std::fs::remove_file(&path);
    // Absolute paths / traversal must be rejected with a client error.
    let resp = app
        .clone()
        .oneshot(post_json(
            "/v1/admin/backup",
            serde_json::to_string(&json!({
                "path": std::env::temp_dir().join("evil.db").to_str().unwrap()
            }))
            .unwrap(),
            Some(&token),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let resp = app
        .oneshot(post_json(
            "/v1/admin/backup",
            serde_json::to_string(&json!({ "path": "../evil.db" })).unwrap(),
            Some(&token),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}
// Hardening P0: positive case for upstream artifact authorization. A consumer
// node (assigned the downstream step's attempt) may fetch the producer step's
// `changes.patch` through the node-scoped artifact route; unrelated nodes may
// not (covered by cross_node_cannot_read_unrelated_artifact).
#[tokio::test]
async fn consumer_node_can_read_upstream_producer_artifact() {
    use agentgrid_common::{CreateWorkflowRequest, WorkflowRole, WorkflowStep, WorkflowTemplate};
    let state = AppState::open_temp().await.unwrap();
    let app = build_router(state.clone());
    let (node_id, cred) = enroll(&app, "wf-node", vec!["mock".into()], vec!["*".into()]).await;

    // Template: producer `a` -> consumer `b` (b depends on a).
    let steps = vec![
        WorkflowStep {
            id: "a".into(),
            prompt: "produce".into(),
            depends_on: vec![],
            role: WorkflowRole::Worker,
            adapter: None,
            requested_node_id: None,
            base_commit: None,
            retryable: None,
            max_attempts: None,
            expandable: None,
        },
        WorkflowStep {
            id: "b".into(),
            prompt: "consume".into(),
            depends_on: vec!["a".into()],
            role: WorkflowRole::Worker,
            adapter: None,
            requested_node_id: None,
            base_commit: None,
            retryable: None,
            max_attempts: None,
            expandable: None,
        },
    ];
    let body = serde_json::to_string(&CreateWorkflowRequest {
        name: "upstream-art".into(),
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

    // Tick: step a activates and is assigned to the node.
    state.store.tick_workflow_run(&run.id).await.unwrap();
    let a = state.store.try_assign(&node_id).await.unwrap().unwrap();

    // Producer uploads its `changes.patch` artifact on its own attempt.
    let art = UploadArtifactRequest {
        name: "changes.patch".into(),
        content: "diff --git a/x b/x".into(),
        ..Default::default()
    };
    let r = app
        .clone()
        .oneshot(post_node(
            &format!("/v1/node/attempts/{}/artifacts", a.attempt_id),
            serde_json::to_string(&art).unwrap(),
            &cred,
            &a.fencing_token,
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // Complete a, tick until b is assigned to the same node.
    state.store.ack_attempt(&a.attempt_id).await.unwrap();
    state
        .store
        .complete_attempt(&a.attempt_id, &complete_req())
        .await
        .unwrap();
    state.store.tick_workflow_run(&run.id).await.unwrap();
    state.store.tick_workflow_run(&run.id).await.unwrap();
    let b = state.store.try_assign(&node_id).await.unwrap().unwrap();

    // Consumer node fetches the producer task's changes.patch via the
    // node-scoped route: authorized because b depends on a.
    let r = app
        .clone()
        .oneshot(get_auth(
            &format!("/v1/node/tasks/{}/artifacts/changes.patch", a.task_id),
            &cred,
        ))
        .await
        .unwrap();
    assert_eq!(
        r.status(),
        StatusCode::OK,
        "consumer node may read its upstream producer artifact"
    );
    let body = to_bytes(r.into_body(), usize::MAX).await.unwrap();
    assert_eq!(body.as_ref(), b"diff --git a/x b/x".as_slice());

    // Sanity: the consumer's own task is distinct from the producer's.
    assert_ne!(b.task_id, a.task_id);
}
/// Hardening P1 item 15: `storage_reconcile` finds orphan files (no metadata)
/// and dangling metadata (no file); dry-run reports without deleting, the real
/// run removes both.
#[tokio::test]
async fn storage_gc_removes_orphans_and_dangling_metadata() {
    use agentgrid_control_plane::AppState;
    // Use a DEDICATED temp dir so the artifact root is isolated from the
    // shared `ag-test-*.db` artifact root that other tests reuse.
    let dir = std::env::temp_dir().join(format!("ag-gc-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("test.db");
    let state = AppState::open(db.to_str().unwrap()).await.unwrap();
    if state.store.user_count().await.unwrap() == 0 {
        state
            .store
            .create_user("test", "test", agentgrid_common::ROLE_ADMIN)
            .await
            .unwrap();
    }
    let app = build_router(state.clone());
    let (node_id, cred) = enroll(&app, "n-gc", vec!["mock".into()], vec!["*".into()]).await;
    let assign = create_and_assign(&app, &node_id, &cred, "write:hello.txt:hi").await;
    let artifact_dir = state.store.artifact_root().join(&assign.attempt_id);
    std::fs::create_dir_all(&artifact_dir).unwrap();

    // 1. Live artifact: row + file via the store's save path.
    state
        .store
        .save_artifact_bytes(&assign.attempt_id, "live.txt", b"live-bytes", None, None)
        .await
        .unwrap();

    // 2. Orphan file (no metadata row).
    let orphan_path = artifact_dir.join("orphan.bin");
    std::fs::write(&orphan_path, b"garbage").unwrap();
    // 3. Dangling metadata (row but no file).
    state
        .store
        .save_artifact_bytes(&assign.attempt_id, "dangling.txt", b"d", None, None)
        .await
        .unwrap();
    std::fs::remove_file(artifact_dir.join("dangling.txt")).unwrap();

    // Dry-run: reports both, deletes nothing.
    let (o, ob, m) = state.store.storage_reconcile(true).await.unwrap();
    assert_eq!(o, 1, "dry-run sees the orphan file");
    assert!(ob >= 7, "dry-run reports orphan bytes");
    assert_eq!(m, 1, "dry-run sees dangling metadata");
    assert!(orphan_path.exists(), "dry-run must not delete");

    // Real run: removes both, keeps the live artifact.
    let (o, ob, m) = state.store.storage_reconcile(false).await.unwrap();
    assert_eq!(o, 1);
    assert!(ob >= 7);
    assert_eq!(m, 1);
    assert!(!orphan_path.exists(), "orphan file removed");
    assert!(artifact_dir.join("live.txt").exists(), "live artifact kept");
    let live_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM artifacts WHERE name = 'live.txt'")
            .fetch_one(state.store.pool())
            .await
            .unwrap();
    assert_eq!(live_rows, 1, "live metadata untouched");
}
/// Plan 1.12 (#7): two tasks in the same group share `shared_context` notes
/// over the HTTP API — one writes, the other (later) reads. A different group
/// stays isolated.
#[tokio::test]
async fn shared_context_api_two_tasks_same_group_share_notes() {
    use agentgrid_common::CreateTaskRequest;
    let state = AppState::open_temp().await.unwrap();
    let app = build_router(state);
    let token = test_token(&app).await;

    // Task A (group grp-api) writes a note for its group.
    let resp = app
        .clone()
        .oneshot(post_auth(
            "/v1/tasks",
            serde_json::to_string(&CreateTaskRequest {
                fallback_role: None,
                role_id: None,
                prompt: "attempt one".into(),
                repository: "*".into(),
                adapter: "mock".into(),
                requested_node_id: None,
                timeout_secs: None,
                validation_command: None,
                base_commit: None,
                parent_acp_session_id: None,
                security_profile: None,
                network_mode: None,
                group_id: Some("grp-api".into()),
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
            .unwrap(),
            &token,
        ))
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::CREATED,
        "create task: {:?}",
        resp.status()
    );
    let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let t1: TaskView = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        t1.group_id.as_deref(),
        Some("grp-api"),
        "body: {}",
        String::from_utf8_lossy(&body)
    );

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/v1/task-groups/grp-api/context/module")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(
                    serde_json::json!({ "value": "auth.rs" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::NO_CONTENT,
        "put context: {:?}",
        resp.status()
    );

    // Task B (same group) reads the note back.
    let resp = app
        .clone()
        .oneshot(get_auth("/v1/task-groups/grp-api/context/module", &token))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let value: String =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(value, "auth.rs");

    // Listing shows the note with its key.
    let resp = app
        .clone()
        .oneshot(get_auth("/v1/task-groups/grp-api/context", &token))
        .await
        .unwrap();
    let entries: Vec<agentgrid_common::SharedContextEntry> =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].key, "module");
    assert_eq!(entries[0].value, "auth.rs");

    // A different group is isolated: key absent.
    let resp = app
        .clone()
        .oneshot(get_auth("/v1/task-groups/grp-other/context/module", &token))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    // Delete removes it.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/v1/task-groups/grp-api/context/module")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(""))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let resp = app
        .clone()
        .oneshot(get_auth("/v1/task-groups/grp-api/context", &token))
        .await
        .unwrap();
    let entries: Vec<agentgrid_common::SharedContextEntry> =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert!(entries.is_empty());
}
/// Plan 2.8 (#19): add → list → approve → scheduler injects learning;
/// reject unapproved injection.
#[tokio::test]
async fn repo_learnings_top_approved_reaches_prompt() {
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

    // Two learnings, one approved, one not.
    let pending_id = state
        .store
        .add_learning("demo", "agents prefer yaml examples over json", 0.6, None)
        .await
        .unwrap();
    let _approved_id = state
        .store
        .add_learning("demo", "always run cargo fmt before commit", 0.9, None)
        .await
        .unwrap();
    let approved_view: Vec<_> = state.store.list_learnings("demo", true, 5).await.unwrap();
    assert_eq!(
        approved_view.len(),
        0,
        "approvals gate: pending rows stay out"
    );

    state
        .store
        .approve_learning(&_approved_id, true)
        .await
        .unwrap();

    // Scheduler must inject only the approved statement.
    let app = build_router(state.clone());
    let (node_id, _cred) = enroll(&app, "n-learn", vec!["mock".into()], vec!["demo".into()]).await;
    let task_id = state
        .store
        .create_task(&agentgrid_common::CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            prompt: "Say OK".into(),
            repository: "demo".into(),
            adapter: "mock".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let assignment = state
        .store
        .try_assign(&node_id)
        .await
        .unwrap()
        .expect("assign");
    assert!(
        assignment
            .prompt
            .contains("always run cargo fmt before commit"),
        "approved learning must reach prompt, got: {}",
        assignment.prompt
    );
    assert!(
        !assignment
            .prompt
            .contains("agents prefer yaml examples over json"),
        "unapproved learning must NOT reach prompt"
    );
    drop(pending_id);
    drop(task_id);
}
/// Plan 2.10 (#21): context ejector — events-FTS + BM25 against the original
/// prompt. Keep a diagnostic artifact and inline the worker context.
#[tokio::test]
async fn resume_digest_bm25_after_failure() {
    check_resume_digest(None).await;
}

#[tokio::test]
async fn resume_digest_front_preserves_research_without_internal_logs() {
    check_resume_digest(Some("front".into())).await;
}

async fn check_resume_digest(role: Option<String>) {
    let front = role.is_some();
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
    let (node_id, _cred) = enroll(&app, "n-ctx", vec!["mock".into()], vec!["demo".into()]).await;

    let task_view = state
        .store
        .create_task(&agentgrid_common::CreateTaskRequest {
            fallback_role: role,
            role_id: None,
            prompt: "fix network race in server\ncode research: docs/PLAN.md".into(),
            repository: "demo".into(),
            adapter: "mock".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let a1 = state.store.try_assign(&node_id).await.unwrap().unwrap();
    state.store.ack_attempt(&a1.attempt_id).await.unwrap();

    // Ingest three events; one matches the prompt keywords ("network race"),
    // the others should rank below.
    let events: Vec<agentgrid_common::IncomingEvent> = vec![
        agentgrid_common::IncomingEvent {
            sequence: 1,
            r#type: agentgrid_common::EventType::Stdout,
            payload: serde_json::json!({"text": "INFO pulling deps"}),
        },
        agentgrid_common::IncomingEvent {
            sequence: 2,
            r#type: agentgrid_common::EventType::Error,
            payload: serde_json::json!({"text": "ERROR network race between node-A and node-B"}),
        },
        agentgrid_common::IncomingEvent {
            sequence: 3,
            r#type: agentgrid_common::EventType::Stdout,
            payload: serde_json::json!({"text": "INFO checkpoint saved"}),
        },
    ];
    state
        .store
        .ingest_events(
            &a1.attempt_id,
            &agentgrid_common::IngestEventsRequest { events },
        )
        .await
        .unwrap();
    let _ = state
        .store
        .complete_attempt(
            &a1.attempt_id,
            &agentgrid_common::CompleteAttemptRequest {
                exit_code: 1,
                commit_sha: None,
                resolved_base_sha: None,
                remote_head_at_start: None,
                remote_head_at_finish: None,
                error_code: Some("validation_failed".into()),
                acp_session_id: None,
                plan: None,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(state.store.retry_task(&task_view.id).await.unwrap());

    // The resume-context artifact must exist on attempt 1, BM25-tagged.
    let name = format!("resume-context-{}.md", task_view.id);
    let artifact = state
        .store
        .read_artifact_for_attempt(&a1.attempt_id, &name)
        .await
        .unwrap()
        .expect("resume digest artifact must land after retry_task");
    assert!(
        artifact.contains("network race"),
        "BM25 surface: ranked fragment must be in the digest, got: {artifact}"
    );
    let avoided: Option<i64> =
        sqlx::query_scalar("SELECT tokens_avoided_bytes FROM attempts WHERE id = ?")
            .bind(&a1.attempt_id)
            .fetch_one(state.store.pool())
            .await
            .unwrap();
    assert!(avoided.is_some(), "tokens_avoided_bytes must be recorded");

    let a2 = state.store.try_assign(&node_id).await.unwrap().unwrap();
    if front {
        assert_eq!(
            a2.prompt,
            "fix network race in server\ncode research: docs/PLAN.md"
        );
    } else {
        assert!(a2
            .prompt
            .contains("> ERROR network race between node-A and node-B"));
    }
    assert!(!a2.prompt.contains(&name));
    assert!(!a2.prompt.contains("artifacts endpoint"));
    let replay = state.store.unacked_assignments(&node_id).await.unwrap();
    assert_eq!(replay[0].prompt, a2.prompt);
}
/// Regression: the digest fragment cap cut at byte offset 1024, which panics
/// on a char boundary when a BM25 fragment carries non-ASCII text (Cyrillic /
/// CJK log lines) — the retry path died with a 500 for such tasks. The cap
/// must land on a char boundary and keep the retry working.
#[tokio::test]
async fn resume_digest_multibyte_fragment_does_not_panic() {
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
    let task_view = state
        .store
        .create_task(&agentgrid_common::CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            // Cyrillic prompt so the BM25 query itself is multibyte.
            prompt: "починить гонку в сети сервера".into(),
            repository: "demo".into(),
            adapter: "mock".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let (node_id, _cred) = enroll(
        &build_router(state.clone()),
        "n-ctx-ru",
        vec!["mock".into()],
        vec!["demo".into()],
    )
    .await;
    let a1 = state.store.try_assign(&node_id).await.unwrap().unwrap();
    state.store.ack_attempt(&a1.attempt_id).await.unwrap();

    // One long Cyrillic log line (> 1 KiB of payload text) — the old byte
    // slice at 1024 landed mid-codepoint and panicked.
    let line = "Ошибка сети в модуле обработки запросов ".repeat(40);
    let events: Vec<agentgrid_common::IncomingEvent> = vec![agentgrid_common::IncomingEvent {
        sequence: 1,
        r#type: agentgrid_common::EventType::Error,
        payload: serde_json::json!({ "text": line }),
    }];
    state
        .store
        .ingest_events(
            &a1.attempt_id,
            &agentgrid_common::IngestEventsRequest { events },
        )
        .await
        .unwrap();
    let _ = state
        .store
        .complete_attempt(
            &a1.attempt_id,
            &agentgrid_common::CompleteAttemptRequest {
                exit_code: 1,
                error_code: Some("validation_failed".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // The retry must succeed end-to-end (no panic → no 500) and the digest
    // artifact must exist with the fragment capped on a char boundary.
    assert!(state.store.retry_task(&task_view.id).await.unwrap());
    let name = format!("resume-context-{}.md", task_view.id);
    let artifact = state
        .store
        .read_artifact_for_attempt(&a1.attempt_id, &name)
        .await
        .unwrap()
        .expect("resume digest artifact must land after retry_task");
    for frag in artifact.split("---\n").skip(1) {
        assert!(
            frag.get(..1024.min(frag.len())).is_some(),
            "fragment cut mid-char-boundary would panic here"
        );
    }
}
