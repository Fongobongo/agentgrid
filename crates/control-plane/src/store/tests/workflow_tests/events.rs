//! Workflow store tests.

use super::*;

#[tokio::test]
async fn ingest_events_reports_contiguous_prefix_and_dedup() {
    // Hardening P1 item 14: the ACK returns the contiguous sequence prefix
    // (1..=N) and dedups repeated sequence ids via the unique index.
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

    let mk = |seq, text: &str| IncomingEvent {
        sequence: seq,
        r#type: EventType::Stdout,
        payload: serde_json::json!({"text": text}),
    };
    // Land 1,2 then 3,4 → contiguous prefix 4.
    let ack = s
        .ingest_events(
            &a.attempt_id,
            &IngestEventsRequest {
                events: vec![mk(1, "a"), mk(2, "b")],
            },
        )
        .await
        .unwrap();
    assert_eq!(ack.accepted, 2);
    assert_eq!(ack.highest_contiguous_sequence, Some(2));

    let ack = s
        .ingest_events(
            &a.attempt_id,
            &IngestEventsRequest {
                events: vec![mk(3, "c"), mk(4, "d")],
            },
        )
        .await
        .unwrap();
    assert_eq!(ack.accepted, 2);
    assert_eq!(ack.highest_contiguous_sequence, Some(4));

    // Re-send 4 (duplicate) → accepted 0, prefix still 4 (idempotent replay).
    let ack = s
        .ingest_events(
            &a.attempt_id,
            &IngestEventsRequest {
                events: vec![mk(4, "d")],
            },
        )
        .await
        .unwrap();
    assert_eq!(ack.accepted, 0);
    assert_eq!(ack.highest_contiguous_sequence, Some(4));

    // Send 6 (gap at 5) → contiguous prefix stays at 4 until 5 arrives.
    let ack = s
        .ingest_events(
            &a.attempt_id,
            &IngestEventsRequest {
                events: vec![mk(6, "f")],
            },
        )
        .await
        .unwrap();
    assert_eq!(ack.accepted, 1);
    assert_eq!(ack.highest_contiguous_sequence, Some(4));

    // Backfill 5 → prefix advances to 6 (the prior gap closes).
    let ack = s
        .ingest_events(
            &a.attempt_id,
            &IngestEventsRequest {
                events: vec![mk(5, "e")],
            },
        )
        .await
        .unwrap();
    assert_eq!(ack.accepted, 1);
    assert_eq!(ack.highest_contiguous_sequence, Some(6));
}
/// Plan 6.7 (#579): tail mode serves the LAST N events ascending without
/// a cursor walk; a forward cursor wins over tail; oversized tails clamp
/// to MAX_TAIL_EVENTS.
#[tokio::test]
async fn get_events_tail_serves_last_n_ascending() {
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
    let a = s.try_assign(&node_id).await.unwrap().unwrap();
    let evs: Vec<IncomingEvent> = (1..=10u64)
        .map(|seq| IncomingEvent {
            sequence: seq,
            r#type: EventType::Stdout,
            payload: serde_json::json!({"text": format!("line {seq}")}),
        })
        .collect();
    s.ingest_events(&a.attempt_id, &IngestEventsRequest { events: evs })
        .await
        .unwrap();
    // Tail 3 → lines 8,9,10 ascending.
    let tail = s
        .get_events(&task.id, None, 0, None, Some(3))
        .await
        .unwrap();
    assert_eq!(tail.len(), 3);
    assert_eq!(tail[0].sequence, 8);
    assert_eq!(tail[2].sequence, 10);
    assert!(
        tail.windows(2).all(|w| w[0].ingest_id <= w[1].ingest_id),
        "tail must arrive in ascending ingest order"
    );
    // Tail larger than history → whole history.
    let all = s
        .get_events(&task.id, None, 0, None, Some(500))
        .await
        .unwrap();
    assert_eq!(all.len(), 10);
    // A forward cursor wins over tail.
    let fwd = s
        .get_events(&task.id, Some(0), 0, None, Some(3))
        .await
        .unwrap();
    assert_eq!(fwd.len(), 10, "after_ingest=Some(0) is forward paging");
    let fwd = s
        .get_events(&task.id, None, 5, None, Some(3))
        .await
        .unwrap();
    assert!(
        fwd.iter().all(|e| e.sequence > 5),
        "legacy after_sequence wins over tail"
    );
    // tail=0 / None → legacy forward paging (first page).
    let page = s
        .get_events(&task.id, None, 0, None, Some(0))
        .await
        .unwrap();
    assert_eq!(page.len(), 10);
    assert_eq!(page[0].sequence, 1);
}
// Plan 0.3 item 1.4: duplicates INSIDE one batch land once, and a large
// batch ingests in a single write transaction.
#[tokio::test]
async fn ingest_events_batch_intra_dedup_and_single_txn() {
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

    let mk = |seq, text: &str| IncomingEvent {
        sequence: seq,
        r#type: EventType::Stdout,
        payload: serde_json::json!({"text": text}),
    };
    // Intra-batch duplicates: 1,2,2,3,3,3 → only 3 distinct sequences land.
    let ack = s
        .ingest_events(
            &a.attempt_id,
            &IngestEventsRequest {
                events: vec![
                    mk(1, "a"),
                    mk(2, "b"),
                    mk(2, "b2"),
                    mk(3, "c"),
                    mk(3, "c2"),
                    mk(3, "c3"),
                ],
            },
        )
        .await
        .unwrap();
    assert_eq!(ack.accepted, 3);
    assert_eq!(ack.highest_contiguous_sequence, Some(3));

    // 1000-event batch: one write transaction, contiguous prefix 1003.
    let txns_before = s.write_txn_count();
    let big: Vec<IncomingEvent> = (4..=1003u64).map(|i| mk(i, "x")).collect();
    let ack = s
        .ingest_events(&a.attempt_id, &IngestEventsRequest { events: big })
        .await
        .unwrap();
    let txns_after = s.write_txn_count();
    assert_eq!(ack.accepted, 1000);
    assert_eq!(ack.highest_contiguous_sequence, Some(1003));
    assert_eq!(
        txns_after - txns_before,
        1,
        "a 1000-event batch must be one write transaction"
    );
    assert_eq!(write_txn_stats().1, 0);
}
