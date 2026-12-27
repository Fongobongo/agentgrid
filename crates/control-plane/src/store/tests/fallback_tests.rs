//! Regression: per-role fallback chains must actually move a failed task to
//! the next model before the auto-retry re-queues it.

use super::*;

use agentgrid_common::{CompleteAttemptRequest, CreateTaskRequest};

pub(crate) async fn catalog(s: &Store, model: &str) -> i64 {
    let id = s
        .upsert_model_catalog(
            None,
            crate::store::model_catalog::CatalogEntryPatch {
                tier: Some("free".into()),
                provider: Some("test".into()),
                base_url: None,
                token: None,
                model: Some(model.into()),
                label: Some(model.into()),
                enabled: Some(true),
            },
        )
        .await
        .unwrap();
    sqlx::query("UPDATE model_catalog SET probe_status = 'ok' WHERE id = ?")
        .bind(id)
        .execute(&s.pool)
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn failed_task_rotates_to_next_model_in_its_role_chain() {
    std::env::set_var("AGENTGRID_DISK_CRITICAL_MB", "0");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("ag-fallback-{nanos}.db"));
    let _ = std::fs::remove_file(&path);
    let s = Store::open(path.to_str().unwrap()).await.unwrap();

    let primary = catalog(&s, "model-a:free").await;
    let secondary = catalog(&s, "model-b:free").await;
    s.set_role_fallbacks("worker", &[secondary]).await.unwrap();
    assert_eq!(s.role_fallbacks("worker").await.unwrap(), vec![secondary]);

    let (token, _) = s.create_enrollment_token().await.unwrap();
    let node_id = s
        .enroll_node(&agentgrid_common::EnrollRequest {
            token,
            name: "fallback-node".into(),
            adapters: vec!["opencode".into()],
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

    let mut req = CreateTaskRequest::new("do work", "demo", "opencode");
    req.fallback_role = Some("worker".into());
    req.opencode_override = Some(agentgrid_common::OpencodeOverride {
        model: Some("model-a:free".into()),
        ..Default::default()
    });
    let task = s.create_task(&req).await.unwrap();
    assert_eq!(task.max_attempts, 2, "a configured chain buys one retry");

    let attempt = s.try_assign(&node_id).await.unwrap().unwrap();
    s.ack_attempt(&attempt.attempt_id).await.unwrap();
    s.ingest_events(
        &attempt.attempt_id,
        &agentgrid_common::IngestEventsRequest {
            events: vec![agentgrid_common::IncomingEvent {
                sequence: 1,
                r#type: agentgrid_common::EventType::Error,
                payload: serde_json::json!({"text":"cannot do work: provider quota exceeded"}),
            }],
        },
    )
    .await
    .unwrap();
    s.complete_attempt(
        &attempt.attempt_id,
        &CompleteAttemptRequest {
            exit_code: 1,
            error_code: Some("agent_failed".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let row = sqlx::query(
        "SELECT status, opencode_override, adapter_env_overrides FROM tasks WHERE id = ?",
    )
    .bind(&task.id)
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_eq!(row.try_get::<String, _>("status").unwrap(), "queued");
    let override_json: String = row.try_get("opencode_override").unwrap();
    assert!(
        override_json.contains("model-b:free"),
        "retry must use the next model: {override_json}"
    );
    let notes: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM task_events WHERE attempt_id = ? \
         AND json_extract(payload, '$.kind') = 'model_fallback'",
    )
    .bind(attempt.attempt_id)
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_eq!(notes, 1, "the model switch must be visible in the audit trail");

    let retry = s.try_assign(&node_id).await.unwrap().unwrap();
    assert_eq!(retry.prompt, "do work");
    let _ = primary;
}

#[tokio::test]
async fn runtime_provider_failure_skips_the_model_and_three_retire_it() {
    let state = crate::AppState::open_temp_fresh().await.unwrap();
    let s = &state.store;

    let primary = catalog(s, "deepseek-v4.1-flash").await;
    let secondary = catalog(s, "model-b:free").await;
    s.set_role_fallbacks("front", &[primary, secondary])
        .await
        .unwrap();
    s.set_model_catalog_selection(&crate::store::model_catalog::CatalogSelection {
        front_id: Some(primary),
        brain_id: None,
        worker_id: None,
    })
    .await
    .unwrap();
    assert_eq!(s.selected_model("front").await.unwrap().unwrap().id, primary);

    let (token, _) = s.create_enrollment_token().await.unwrap();
    let node_id = s
        .enroll_node(&agentgrid_common::EnrollRequest {
            token,
            name: "runtime-failure-node".into(),
            adapters: vec!["dsh".into()],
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

    for attempt_no in 1..=3 {
        let mut req = CreateTaskRequest::new("plan?", "demo", "dsh");
        // No fallback_role: these tasks stay single-attempt so the loop does
        // not leave earlier retries queued for later try_assign calls.
        req.adapter_env_overrides.insert(
            agentgrid_common::model_env_key("dsh").into(),
            "test/deepseek-v4.1-flash".into(),
        );
        let task = s.create_task(&req).await.unwrap();
        assert_eq!(task.max_attempts, 1);
        let attempt = s.try_assign(&node_id).await.unwrap().unwrap();
        s.ack_attempt(&attempt.attempt_id).await.unwrap();
        s.ingest_events(
            &attempt.attempt_id,
            &agentgrid_common::IngestEventsRequest {
                events: vec![agentgrid_common::IncomingEvent {
                    sequence: 1,
                    r#type: agentgrid_common::EventType::Error,
                    payload: serde_json::json!({"text":"dsh: AUTH: 401: unauthorized client detected"}),
                }],
            },
        )
        .await
        .unwrap();
        s.complete_attempt(
            &attempt.attempt_id,
            &CompleteAttemptRequest {
                exit_code: 1,
                error_code: Some("agent_failed".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let entry = s.model_catalog_entry(primary).await.unwrap().unwrap();
        assert_eq!(entry.probe_status, "error", "attempt {attempt_no}");
        assert_eq!(entry.probe_failures, attempt_no, "attempt {attempt_no}");
        assert!(
            s.selected_model("front").await.unwrap().is_none(),
            "a runtime provider failure must remove the model from role selection"
        );
        assert_eq!(
            s.next_fallback("front", Some("test/deepseek-v4.1-flash"), "dsh")
                .await
                .unwrap()
                .unwrap()
                .id,
            secondary
        );
    }
    assert_eq!(
        s.model_catalog_entry(primary).await.unwrap().unwrap().status,
        "retired",
        "three consecutive runtime failures retire the catalog entry"
    );
}

#[tokio::test]
async fn front_fallback_advances_past_provider_qualified_dsh_routes() {
    let state = crate::AppState::open_temp_fresh().await.unwrap();
    let s = &state.store;
    let first = catalog(s, "deepseek-v4.1-flash-free").await;
    let second = catalog(s, "deepseek-v4.1-flash").await;
    let third = catalog(s, "deepseek-v4.1-flash:free").await;
    let fourth = catalog(s, "deepseek-v4-flash:free").await;
    s.set_role_fallbacks("front", &[first, second, third, fourth])
        .await
        .unwrap();
    let mut req = CreateTaskRequest::new("plan?", "demo", "dsh");
    req.fallback_role = Some("front".into());
    let key = agentgrid_common::model_env_key("dsh");
    req.adapter_env_overrides
        .insert(key.into(), "ag-primary/deepseek-v4.1-flash".into());
    let task = s.create_task(&req).await.unwrap();
    assert_eq!(task.max_attempts, 5);

    for expected in [
        "test/deepseek-v4.1-flash-free",
        "test/deepseek-v4.1-flash",
        "test/deepseek-v4.1-flash:free",
        "test/deepseek-v4-flash:free",
    ] {
        let mut tx = s.pool.begin().await.unwrap();
        s.rotate_task_model(&task.id, &mut tx)
            .await
            .unwrap()
            .unwrap();
        tx.commit().await.unwrap();
        let task = s.show_task(&task.id).await.unwrap().unwrap();
        assert_eq!(task.adapter_env_overrides[key], expected);
    }
    assert_eq!(
        s.next_fallback("front", Some("ag-test/deepseek-v4.1-flash-free"), "dsh")
            .await
            .unwrap()
            .unwrap()
            .id,
        second
    );
}

#[tokio::test]
async fn planning_never_borrows_the_worker_model() {
    use crate::store::model_catalog::CatalogSelection;
    let path = std::env::temp_dir().join(format!("ag-model-default-{}.db", uuid::Uuid::new_v4()));
    let s = Store::open(path.to_str().unwrap()).await.unwrap();
    let worker = catalog(&s, "worker").await;
    let front = catalog(&s, "front").await;
    let brain = catalog(&s, "brain").await;
    let mut selection = CatalogSelection {
        front_id: None,
        brain_id: None,
        worker_id: Some(worker),
    };
    s.set_model_catalog_selection(&selection).await.unwrap();
    let check = |role: &'static str, expected: Option<&'static str>| {
        let store = &s;
        async move {
            let mut req = CreateTaskRequest::new("plan", "demo", "dsh");
            req.fallback_role = Some(role.into());
            let task = store.create_task(&req).await.unwrap();
            let model = task.adapter_env_overrides.get("AGENTGRID_DSH_MODEL");
            assert_eq!(model.map(String::as_str), expected);
        }
    };
    check("worker", Some("test/worker")).await;
    check("front", None).await;
    check("brain", None).await;
    s.set_role_fallbacks("front", &[front]).await.unwrap();
    check("front", Some("test/front")).await;
    check("verify-front", Some("test/front")).await;
    let mut verifier = CreateTaskRequest::new("verify", "demo", "dsh");
    verifier.fallback_role = Some("verify-front".into());
    let verifier = s.create_task(&verifier).await.unwrap();
    assert_eq!(verifier.max_attempts, 2);
    selection.front_id = Some(front);
    s.set_model_catalog_selection(&selection).await.unwrap();
    check("brain", Some("test/front")).await;
    selection.brain_id = Some(brain);
    s.set_model_catalog_selection(&selection).await.unwrap();
    check("brain", Some("test/brain")).await;
    check("front", Some("test/front")).await;
    check("worker", Some("test/worker")).await;
    s.pool().close().await;
    std::fs::remove_file(path).unwrap();
}
