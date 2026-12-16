use crate::helpers::*;

#[tokio::test]
async fn list_tasks_filters_by_status_repository_node() {
    let state = AppState::open_temp().await.unwrap();
    let app = build_router(state.clone());
    let (id1, cred) = enroll(&app, "nf-node", vec!["mock".into()], vec!["*".into()]).await;
    let cred_user = test_token(&app).await;
    // registered node 1 ("nf-node") will receive assignment; we also add
    // node_id filter against assigned_attempt_id later.

    // Create two tasks with different repositories directly via the store
    // (reuse TaskView creation through the API).
    let mk = |repo: &str| {
        serde_json::to_string(&CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            prompt: "p".into(),
            repository: repo.into(),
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
        })
        .unwrap()
    };
    // Task A: repoA (queued). Task B: repoB (queued).
    let a = app
        .clone()
        .oneshot(post_auth("/v1/tasks", mk("repoA"), &cred_user))
        .await
        .unwrap();
    assert_eq!(a.status(), StatusCode::CREATED);
    let _b = app
        .clone()
        .oneshot(post_auth("/v1/tasks", mk("repoB"), &cred_user))
        .await
        .unwrap();

    async fn list_repos(app: &Router, cred: &str, qs: &str) -> Vec<String> {
        let resp = app
            .clone()
            .oneshot(get_auth(&format!("/v1/tasks{qs}"), cred))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let tasks: ListResponse<TaskView> =
            serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
        tasks.items.into_iter().map(|t| t.repository).collect()
    }

    // No filter -> both repos present.
    let all = list_repos(&app, &cred_user, "").await;
    assert!(all.contains(&"repoA".to_string()) && all.contains(&"repoB".to_string()));

    // Repository filter narrows.
    let only_a = list_repos(&app, &cred_user, "?repository=repoA").await;
    assert_eq!(only_a, vec!["repoA".to_string()]);

    // Status filter narrows to queued (both still queued here).
    let queued = list_repos(&app, &cred_user, "?status=queued").await;
    assert_eq!(queued.len(), 2);

    // Unknown status -> no rows (but 200, not error).
    assert!(list_repos(&app, &cred_user, "?status=nonexistent")
        .await
        .is_empty());

    // Assign node so node_id has a target.
    let assign = create_and_assign(&app, &id1, &cred, "p").await;
    assert!(
        ack_attempt(&app, &assign.attempt_id, &cred, &assign.fencing_token)
            .await
            .is_success()
    );
    let by_node = list_repos(&app, &cred_user, &format!("?node_id={id1}")).await;
    assert_eq!(by_node.len(), 1, "node filter narrows to assigned task");
    // No match -> empty.
    assert!(list_repos(&app, &cred_user, "?node_id=does-not-exist")
        .await
        .is_empty());
}
/// Hardening P2 item 20: keyset cursor pagination for `GET /v1/tasks` —
/// `after_created_at` + `after_id` returns only rows after `(created_at, id)`
/// in the stable `(created_at, id)` order, with a server-side `limit`.
#[tokio::test]
async fn list_tasks_keyset_pagination() {
    let state = AppState::open_temp().await.unwrap();
    let app = build_router(state.clone());
    let cred_user = test_token(&app).await;

    // Create 5 tasks (created_at is assigned server-side, in order).
    let mk = |prompt: &str| {
        serde_json::to_string(&CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            prompt: prompt.into(),
            repository: "repo".into(),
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
        })
        .unwrap()
    };
    let mut created = Vec::new();
    for i in 1..=5 {
        let resp = app
            .clone()
            .oneshot(post_auth("/v1/tasks", mk(&format!("p{i}")), &cred_user))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let t: TaskView =
            serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
        created.push(t);
    }
    // created_at may collide (same ms) — the keyset also breaks ties by id.
    created.sort_by(|a, b| (&a.created_at, &a.id).cmp(&(&b.created_at, &b.id)));

    // Page 1: limit 2.
    let resp = app
        .clone()
        .oneshot(get_auth("/v1/tasks?limit=2", &cred_user))
        .await
        .unwrap();
    let page1: ListResponse<TaskView> =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(page1.items.len(), 2);
    assert_eq!(page1.items[0].id, created[0].id);
    assert_eq!(page1.items[1].id, created[1].id);
    assert!(page1.next_cursor.is_some());

    // Page 2: after (created_at, id) of the last page-1 row. ISO-8601
    // timestamps contain `:` and `+` which axum's query decoder treats
    // specially — percent-encode them manually.
    let enc = |s: &str| s.replace('+', "%2B").replace(':', "%3A");
    let last = &page1.items[1];
    let resp = app
        .clone()
        .oneshot(get_auth(
            &format!(
                "/v1/tasks?limit=2&after_created_at={}&after_id={}",
                enc(&last.created_at),
                last.id
            ),
            &cred_user,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let page2: ListResponse<TaskView> =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(page2.items.len(), 2);
    assert_eq!(page2.items[0].id, created[2].id);
    assert_eq!(page2.items[1].id, created[3].id);
    assert!(page2.next_cursor.is_some());

    // Page 3: after page-2's last row → remaining 1 task.
    let last = &page2.items[1];
    let resp = app
        .clone()
        .oneshot(get_auth(
            &format!(
                "/v1/tasks?limit=2&after_created_at={}&after_id={}",
                enc(&last.created_at),
                last.id
            ),
            &cred_user,
        ))
        .await
        .unwrap();
    let page3: ListResponse<TaskView> =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(page3.items.len(), 1);
    assert_eq!(page3.items[0].id, created[4].id);
    assert!(page3.next_cursor.is_none());

    // No overlap across pages.
    let ids: std::collections::HashSet<String> = page1
        .items
        .iter()
        .chain(page2.items.iter())
        .chain(page3.items.iter())
        .map(|t| t.id.clone())
        .collect();
    assert_eq!(ids.len(), 5, "keyset pages must not overlap or skip");
}
/// The create response and the next read must describe the same row. Both
/// SDKs hand the caller the `POST /v1/tasks` body, so a field the handler
/// echoes wrongly is a field the client sees wrongly — `consensus_group_id` /
/// `consensus_member` were written by the INSERT and echoed as `None`, and
/// `security_profile` only appeared on a read once an attempt had recorded
/// provenance.
#[tokio::test]
async fn create_task_response_matches_the_stored_row() {
    let state = AppState::open_temp().await.unwrap();
    let app = build_router(state);
    let token = test_token(&app).await;
    let req = CreateTaskRequest {
        fallback_role: None,
        role_id: None,
        prompt: "echo every field".into(),
        repository: "demo".into(),
        adapter: "mock".into(),
        requested_node_id: Some("node-echo".into()),
        timeout_secs: Some(4242),
        validation_command: Some("true".into()),
        base_commit: Some("0".repeat(40)),
        parent_acp_session_id: Some("sess-echo".into()),
        security_profile: Some("default-strict".into()),
        network_mode: Some("none".into()),
        group_id: Some("g-echo".into()),
        agent_id: Some("agent-echo".into()),
        consensus_group_id: Some("grp-echo".into()),
        consensus_member: Some("mock".into()),
        opencode_override: Some(agentgrid_common::OpencodeOverride {
            model: Some("x/y".into()),
            small_model: Some("x/z".into()),
            config: Some(json!({ "theme": "dark" })),
        }),
        adapter_env_overrides: Default::default(),
        github_push: false,
        github_repo: Some("owner/name".into()),
        github_issue: Some(7),
        github_base_ref: Some("main".into()),
        github_create: false,
        max_attempts: 3,
        retry_on_node_loss: Some(false),
        consensus_mode: Some("review".into()),
        review_of: Some("task-echo".into()),
        max_tokens: Some(1234),
        max_cost_cents: Some(56),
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
    let created: TaskView =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(created.consensus_group_id.as_deref(), Some("grp-echo"));
    assert_eq!(created.consensus_member.as_deref(), Some("mock"));
    assert_eq!(created.security_profile.as_deref(), Some("default-strict"));

    let stored = show_task_view(&app, &created.id).await;
    assert_eq!(
        created, stored,
        "POST /v1/tasks and GET /v1/tasks/{{id}} must describe the same row"
    );

    // A plain task (no consensus mode requested) must not gain one: the read
    // path filters the `solve` column default out, and the create response has
    // to agree with it.
    let minimal = create_task(&app, "mock", None).await;
    assert_eq!(show_task_view(&app, &minimal).await.consensus_mode, None);
}
/// Hardening P2 item 20: keyset cursor pagination for `GET /v1/approvals`
/// (`after_created_at` + `after_id`, stable `(created_at, id)` order).
#[tokio::test]
async fn approvals_keyset_pagination() {
    let state = AppState::open_temp().await.unwrap();
    let app = build_router(state.clone());
    let token = test_token(&app).await;

    // Create a real task, then 5 approvals through the API.
    let task_req = CreateTaskRequest {
        fallback_role: None,
        role_id: None,
        prompt: "page approvals".into(),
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
    let created = app
        .clone()
        .oneshot(post_auth(
            "/v1/tasks",
            serde_json::to_string(&task_req).unwrap(),
            &token,
        ))
        .await
        .unwrap();
    let task_id: String = serde_json::from_slice::<TaskView>(
        &to_bytes(created.into_body(), usize::MAX).await.unwrap(),
    )
    .unwrap()
    .id;

    let mut approvals = Vec::new();
    for i in 0..5 {
        let resp = app
            .clone()
            .oneshot(post_json(
                &format!("/v1/tasks/{task_id}/approvals"),
                serde_json::to_string(&serde_json::json!({
                    "attempt_id": "att-x",
                    "permission": { "tool": "Bash", "input": format!("cmd-{i}") }
                }))
                .unwrap(),
                Some(&token),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let id: String = serde_json::from_slice::<serde_json::Value>(
            &to_bytes(resp.into_body(), usize::MAX).await.unwrap(),
        )
        .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        // Fetch the full view so we have created_at for the keyset cursor.
        let view_resp = app
            .clone()
            .oneshot(get_auth(&format!("/v1/approvals/{id}"), &token))
            .await
            .unwrap();
        let v: ApprovalView =
            serde_json::from_slice(&to_bytes(view_resp.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        approvals.push(v);
    }
    approvals.sort_by(|a, b| (&a.created_at, &a.id).cmp(&(&b.created_at, &b.id)));

    let enc = |s: &str| s.replace('+', "%2B").replace(':', "%3A");
    async fn page(app: &Router, token: &str, qs: &str) -> ListResponse<ApprovalView> {
        let resp = app
            .clone()
            .oneshot(get_auth(&format!("/v1/approvals{qs}"), token))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap()
    }

    let p1 = page(&app, &token, "?limit=2").await;
    assert_eq!(p1.items.len(), 2);
    assert!(p1.next_cursor.is_some());
    let p2 = page(
        &app,
        &token,
        &format!(
            "?limit=2&after_created_at={}&after_id={}",
            enc(&p1.items[1].created_at),
            p1.items[1].id
        ),
    )
    .await;
    assert_eq!(p2.items.len(), 2);
    assert!(p2.next_cursor.is_some());
    let p3 = page(
        &app,
        &token,
        &format!(
            "?limit=2&after_created_at={}&after_id={}",
            enc(&p2.items[1].created_at),
            p2.items[1].id
        ),
    )
    .await;
    assert_eq!(p3.items.len(), 1);
    assert!(p3.next_cursor.is_none());
    let ids: std::collections::HashSet<String> = p1
        .items
        .iter()
        .chain(p2.items.iter())
        .chain(p3.items.iter())
        .map(|a| a.id.clone())
        .collect();
    assert_eq!(ids.len(), 5, "approval pages must not overlap or skip");
}
/// Plan 1.3 (#13): attempt detail + tag CRUD via the API.
#[tokio::test]
async fn attempt_detail_and_tag_crud() {
    let state = AppState::open_temp().await.unwrap();
    let app = build_router(state.clone());
    let token = test_token(&app).await;

    // Create + assign a task so an attempt exists.
    let req = CreateTaskRequest {
        fallback_role: None,
        role_id: None,
        prompt: "tag me please".into(),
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

    let (node_id, _cred) = enroll(&app, "tag-node", vec!["mock".into()], vec!["*".into()]).await;
    let assign = state
        .store
        .try_assign(&node_id)
        .await
        .unwrap()
        .expect("assign");
    assert_eq!(assign.task_id, task.id);
    state.store.ack_attempt(&assign.attempt_id).await.unwrap();

    // Attempt detail includes the task prompt.
    let resp = app
        .clone()
        .oneshot(get_auth(
            &format!("/v1/attempts/{}", assign.attempt_id),
            &token,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let att: agentgrid_common::AttemptView =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(att.task_id, task.id);
    assert_eq!(att.prompt, "tag me please");

    // Tag CRUD.
    let resp = app
        .clone()
        .oneshot(post_auth(
            &format!("/v1/tasks/{}/tags/urgent", task.id),
            "{}".into(),
            &token,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let resp = app
        .clone()
        .oneshot(get_auth(&format!("/v1/tasks/{}/tags", task.id), &token))
        .await
        .unwrap();
    let tags: Vec<String> =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(tags, vec!["urgent"]);

    // Remove.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/v1/tasks/{}/tags/urgent", task.id))
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let resp = app
        .clone()
        .oneshot(get_auth(&format!("/v1/tasks/{}/tags", task.id), &token))
        .await
        .unwrap();
    let tags: Vec<String> =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert!(tags.is_empty());
}
#[tokio::test]
async fn spa_fallback_serves_embedded_ui() {
    // No web root configured → the UI comes from the assets embedded into
    // the binary (release builds) / placeholder dist (bare cargo builds).
    let state = AppState::open_temp().await.unwrap();
    let app = build_router(state);
    let resp = app
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["content-type"], "text/html; charset=utf-8");
    assert!(!to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap()
        .is_empty());
    // /v1/ paths must never hit the SPA fallback.
    let app = build_router(AppState::open_temp().await.unwrap());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/v1/nope")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn create_task_rejects_credential_env_override() {
    let state = AppState::open_temp().await.unwrap();
    let app = build_router(state);
    let token = test_token(&app).await;
    let mut overrides = std::collections::BTreeMap::new();
    overrides.insert("OPENAI_API_KEY".into(), "sk-should-never-land".into());
    let body = serde_json::to_string(&CreateTaskRequest {
        fallback_role: None,
        role_id: None,
        prompt: "p".into(),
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
        adapter_env_overrides: overrides,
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
    .unwrap();
    let resp = app
        .clone()
        .oneshot(post_auth("/v1/tasks", body, &token))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

/// Regression: `POST /v1/tasks` echoed `role_id` from the create response but
/// the next `GET /v1/tasks/{id}` and `GET /v1/tasks` read it back as `null`
/// because their explicit SELECT lists omitted the column. The dashboard and
/// Telegram could not see which specialized agent ran a task.
#[tokio::test]
async fn task_role_id_round_trips_through_get_and_list() {
    let state = AppState::open_temp().await.unwrap();
    let app = build_router(state);
    let token = test_token(&app).await;
    let body = serde_json::json!({
        "prompt": "implement",
        "repository": "demo",
        "adapter": "mock",
        "role_id": 2,
    });
    let created = app
        .clone()
        .oneshot(post_auth("/v1/tasks", body.to_string(), &token))
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);
    let body = to_bytes(created.into_body(), usize::MAX).await.unwrap();
    let tv: TaskView = serde_json::from_slice(&body).unwrap();
    assert_eq!(tv.role_id, Some(2));

    let shown = app
        .clone()
        .oneshot(get_auth(&format!("/v1/tasks/{}", tv.id), &token))
        .await
        .unwrap();
    let body = to_bytes(shown.into_body(), usize::MAX).await.unwrap();
    let shown: TaskView = serde_json::from_slice(&body).unwrap();
    assert_eq!(shown.role_id, Some(2), "GET must echo the persisted role");

    let listed = app
        .clone()
        .oneshot(get_auth("/v1/tasks", &token))
        .await
        .unwrap();
    let body = to_bytes(listed.into_body(), usize::MAX).await.unwrap();
    let list: ListResponse<TaskView> = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        list.items.iter().find(|t| t.id == tv.id).unwrap().role_id,
        Some(2),
        "list must echo the persisted role"
    );
}
