use crate::helpers::*;

#[tokio::test]
async fn legacy_metric_event_acts_as_ack() {
    // Stage 1.3: an N-1 node that sends the synthetic "attempt started" metric
    // must still flip the attempt to running (backward compatibility).
    let state = AppState::open_temp().await.unwrap();
    let app = build_router(state.clone());
    let (node_id, cred) = enroll(&app, "node-ack4", vec!["mock".into()], vec!["*".into()]).await;
    let assign = create_and_assign(&app, &node_id, &cred, "write:hello.txt:hi").await;
    let ev = IngestEventsRequest {
        events: vec![IncomingEvent {
            sequence: 1,
            r#type: EventType::Metric,
            payload: json!({ "text": "attempt started" }),
        }],
    };
    let resp = app
        .clone()
        .oneshot(post_node(
            &format!("/v1/node/attempts/{}/events", assign.attempt_id),
            serde_json::to_string(&ev).unwrap(),
            &cred,
            &assign.fencing_token,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        show_status(&app, &assign.task_id).await,
        TaskStatus::Running
    );
}
#[tokio::test]
async fn change_stream_sends_hello_fingerprint() {
    // Plan 3.2 backend: connecting to /v1/stream yields a `hello` event whose
    // data carries the status fingerprint the UI diffs against.
    use futures_util::StreamExt;
    let state = AppState::open_temp().await.unwrap();
    let app = build_router(state);
    let token = test_token(&app).await;
    let resp = app
        .clone()
        .oneshot(get_auth("/v1/stream", &token))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut body = resp.into_body().into_data_stream();
    let mut buf = Vec::new();
    while buf.len() < 512 {
        let chunk = tokio::time::timeout(std::time::Duration::from_secs(3), body.next()).await;
        match chunk {
            Ok(Some(Ok(c))) => buf.extend_from_slice(&c),
            _ => break,
        }
        if buf.windows(12).any(|w| w == b"event: hello") && buf.windows(2).any(|w| w == b"\n\n") {
            break;
        }
    }
    let s = String::from_utf8_lossy(&buf);
    assert!(s.contains("event: hello"), "got: {s}");
    assert!(
        s.contains("tasks"),
        "fingerprint must carry task counts: {s}"
    );
}
/// Plan 1.3 (#6): FTS5 search finds a task by a word in its prompt.
#[tokio::test]
async fn search_finds_task_by_prompt_word() {
    let state = AppState::open_temp().await.unwrap();
    let app = build_router(state.clone());
    let token = test_token(&app).await;

    // Create a task with a distinctive prompt.
    let req = CreateTaskRequest {
        fallback_role: None,
        role_id: None,
        prompt: "fix the login bug on the dashboard".into(),
        repository: "demo".into(),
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
    let resp = app
        .clone()
        .oneshot(post_auth(
            "/v1/tasks",
            serde_json::to_string(&req).unwrap(),
            &token,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let task: TaskView =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();

    // Search for a distinctive word.
    let resp = app
        .clone()
        .oneshot(get_auth("/v1/search?q=login%20bug", &token))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let hits: Vec<TaskView> =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert!(
        hits.iter().any(|t| t.id == task.id),
        "search must find the task by prompt word"
    );

    // A word that does not appear must yield no hits for this task.
    let resp = app
        .clone()
        .oneshot(get_auth("/v1/search?q=zebra", &token))
        .await
        .unwrap();
    let hits: Vec<TaskView> =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert!(!hits.iter().any(|t| t.id == task.id));
}
/// Competitor-gap feature: `GET /v1/search/events` finds past agent events
/// by payload word via the events_fts mirror.
#[tokio::test]
async fn search_events_finds_event_by_payload_word() {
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
    let token = test_token(&app).await;
    let (node_id, _cred) =
        enroll(&app, "n-evsearch", vec!["mock".into()], vec!["demo".into()]).await;

    let task = state
        .store
        .create_task(&agentgrid_common::CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            prompt: "event search fixture".into(),
            repository: "demo".into(),
            adapter: "mock".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let a = state.store.try_assign(&node_id).await.unwrap().unwrap();
    state.store.ack_attempt(&a.attempt_id).await.unwrap();

    state
        .store
        .ingest_events(
            &a.attempt_id,
            &agentgrid_common::IngestEventsRequest {
                events: vec![
                    agentgrid_common::IncomingEvent {
                        sequence: 1,
                        r#type: agentgrid_common::EventType::Stdout,
                        payload: serde_json::json!({"text": "INFO pulling deps"}),
                    },
                    agentgrid_common::IncomingEvent {
                        sequence: 2,
                        r#type: agentgrid_common::EventType::Error,
                        payload: serde_json::json!({"text": "quagga protocol handshake failed"}),
                    },
                ],
            },
        )
        .await
        .unwrap();

    // Distinctive word finds the error event and carries the owning task id.
    let resp = app
        .clone()
        .oneshot(get_auth("/v1/search/events?q=quagga", &token))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let hits: Vec<agentgrid_common::EventSearchHit> =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].task_id, task.id);
    assert_eq!(hits[0].attempt_id, a.attempt_id);
    assert_eq!(hits[0].sequence, 2);
    assert_eq!(hits[0].event_type, "error");
    assert!(hits[0].payload.contains("quagga"));

    // A word that does not appear yields no hits.
    let resp = app
        .clone()
        .oneshot(get_auth("/v1/search/events?q=zebra", &token))
        .await
        .unwrap();
    let hits: Vec<agentgrid_common::EventSearchHit> =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert!(hits.is_empty());

    // Empty query is a clean empty result, not an error.
    let resp = app
        .clone()
        .oneshot(get_auth("/v1/search/events?q=", &token))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}
