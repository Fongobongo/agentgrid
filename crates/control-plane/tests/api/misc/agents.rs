use crate::helpers::*;

#[tokio::test]
async fn agent_api_budget_stop_and_trail() {
    use agentgrid_common::CreateTaskRequest;
    let state = AppState::open_temp().await.unwrap();
    let app = build_router(state);
    let token = test_token(&app).await;

    // Create an agent with a 1-task hard stop.
    let resp = app
        .clone()
        .oneshot(post_auth(
            "/v1/agents",
            serde_json::json!({
                "name": "api-budget",
                "role": "maintainer",
                "prompt": "maintain",
                "skills": [],
                "budget_usd": 5.0,
                "max_tasks": 1,
                "heartbeat_interval_secs": null
            })
            .to_string(),
            &token,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED, "{:?}", resp.status());
    let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let agent: agentgrid_common::Agent = serde_json::from_slice(&body).unwrap();
    assert_eq!(agent.name, "api-budget");
    assert_eq!(agent.max_tasks, Some(1));

    // Attributed task passes.
    let task_req = serde_json::to_string(&CreateTaskRequest {
        fallback_role: None,
        role_id: None,
        prompt: "do work".into(),
        repository: "*".into(),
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
    .unwrap();
    let resp = app
        .clone()
        .oneshot(post_auth(
            &format!("/v1/agents/{}/tasks", agent.id),
            task_req.clone(),
            &token,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED, "{:?}", resp.status());

    // Second attributed task hits the hard stop -> 409.
    let resp = app
        .clone()
        .oneshot(post_auth(
            &format!("/v1/agents/{}/tasks", agent.id),
            task_req,
            &token,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CONFLICT, "{:?}", resp.status());

    // List shows spend; actions trail records creation + rejection.
    let resp = app
        .clone()
        .oneshot(get_auth("/v1/agents", &token))
        .await
        .unwrap();
    let agents: Vec<agentgrid_common::Agent> =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    let found = agents.iter().find(|a| a.id == agent.id).unwrap();
    assert_eq!(found.tasks_spent, 1);

    let resp = app
        .clone()
        .oneshot(get_auth(
            &format!("/v1/agents/{}/actions", agent.id),
            &token,
        ))
        .await
        .unwrap();
    let actions: Vec<agentgrid_common::AgentAction> =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    let kinds: Vec<_> = actions.iter().map(|a| a.action.as_str()).collect();
    assert!(kinds.contains(&"created"));
    assert!(kinds.contains(&"task_created"));
    assert!(kinds.contains(&"budget_exceeded"));
}
#[tokio::test]
async fn self_healing_eval_case_stamped_and_shipped_on_retry() {
    // Plan 2.5 (#22b): passing an attempt with a `validation_command` stamps
    // an `eval-case-<attempt>-0.yaml` artifact; retrying the task ships the
    // accumulated suite on the next Assignment via `Assignment.eval_cases`.
    let state = AppState::open_temp().await.unwrap();
    let app = build_router(state.clone());
    let (node_id, _cred) = enroll(&app, "evals-node", vec!["mock".into()], vec!["*".into()]).await;

    let body = json!({
        "prompt":"fix bug","repository":"demo","adapter":"mock",
        "validation_command":"grep OK validation.txt"
    })
    .to_string();
    let resp = app
        .clone()
        .oneshot(post_auth("/v1/tasks", body, &test_token(&app).await))
        .await
        .unwrap();
    let t: serde_json::Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    let task_id = t.get("id").unwrap().as_str().unwrap().to_string();

    // Attempt 1 passes; the CP stamps an eval-case artifact.
    let a1 = state
        .store
        .try_assign(&node_id)
        .await
        .unwrap()
        .expect("assign 1");
    state.store.ack_attempt(&a1.attempt_id).await.unwrap();
    state
        .store
        .complete_attempt(
            &a1.attempt_id,
            &CompleteAttemptRequest {
                exit_code: 0,
                commit_sha: None,
                error_code: None,
                resolved_base_sha: None,
                remote_head_at_start: None,
                remote_head_at_finish: None,
                acp_session_id: None,
                plan: None,
                provenance: None,
                pending_artifacts: vec![],
                validation_rounds: 0,
            },
        )
        .await
        .unwrap();
    let eval_name = format!("eval-case-{}-0.yaml", a1.attempt_id);
    let stamped = state
        .store
        .read_artifact_for_attempt(&a1.attempt_id, &eval_name)
        .await
        .unwrap()
        .expect("eval case stamped on passed attempt");
    assert!(
        stamped.contains("command: |"),
        "case carries the probe command"
    );
    assert!(stamped.contains("grep OK validation.txt"));

    // Force a task-level retry and re-assign; the eval suite ships with it.
    sqlx::query("UPDATE tasks SET status = 'failed' WHERE id = ?")
        .bind(&task_id)
        .execute(state.store.pool())
        .await
        .unwrap();
    assert!(state.store.retry_task(&task_id).await.unwrap());
    let a2 = state
        .store
        .try_assign(&node_id)
        .await
        .unwrap()
        .expect("assign 2");
    assert!(
        a2.eval_cases.contains(&eval_name),
        "retry assignment ships the accumulated eval cases: {:?}",
        a2.eval_cases
    );
}
/// Plan 2.9 (#20): two consensus adapters produce different patches → one
/// human-review approval row is created on the group task.
#[tokio::test]
async fn consensus_disagreement_creates_human_review_approval() {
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
    let (node_id, _cred) = enroll(
        &app,
        "n-cons",
        vec!["mock".into(), "claude".into(), "codex".into()],
        vec!["demo".into()],
    )
    .await;

    let group = uuid::Uuid::new_v4().to_string();
    let mut task_ids: Vec<String> = Vec::new();
    for member in ["claude", "codex"] {
        let id = state
            .store
            .create_task(&agentgrid_common::CreateTaskRequest {
                fallback_role: None,
                role_id: None,
                prompt: "fix the bug".into(),
                repository: "demo".into(),
                adapter: member.into(),
                consensus_group_id: Some(group.clone()),
                consensus_member: Some(member.into()),
                ..Default::default()
            })
            .await
            .unwrap();
        task_ids.push(id.id);
    }

    // Complete member 1 with a patch. Consensus collapse should NOT fire
    // because member 2 is still queued.
    let a1 = state.store.try_assign(&node_id).await.unwrap().unwrap();
    state.store.ack_attempt(&a1.attempt_id).await.unwrap();
    let _ = state
        .store
        .complete_attempt(
            &a1.attempt_id,
            &agentgrid_common::CompleteAttemptRequest {
                exit_code: 0,
                commit_sha: None,
                resolved_base_sha: None,
                remote_head_at_start: None,
                remote_head_at_finish: None,
                error_code: None,
                acp_session_id: None,
                plan: None,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    // Drop a deterministic artifact for the member-1 attempt so the sha
    // differs across members.
    state
        .store
        .save_artifact_bytes(
            &a1.attempt_id,
            "changes.patch",
            b"diff --git a/x b/x\n+claude\n",
            Some("text/x-diff"),
            None,
        )
        .await
        .unwrap();
    state
        .store
        .maybe_collapse_consensus(&a1.task_id)
        .await
        .unwrap();
    let approvals_mid: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM approvals WHERE scope = 'consensus_disagreement' AND permission LIKE ?"
    ).bind(format!("%{group}%")).fetch_one(state.store.pool()).await.unwrap();
    assert_eq!(
        approvals_mid, 0,
        "consensus must not collapse until every member is terminal"
    );

    // Complete member 2 with a DIFFERENT patch → collapse fires → approval row.
    let a2 = state.store.try_assign(&node_id).await.unwrap().unwrap();
    state.store.ack_attempt(&a2.attempt_id).await.unwrap();
    let _ = state
        .store
        .complete_attempt(
            &a2.attempt_id,
            &agentgrid_common::CompleteAttemptRequest {
                exit_code: 0,
                commit_sha: None,
                resolved_base_sha: None,
                remote_head_at_start: None,
                remote_head_at_finish: None,
                error_code: None,
                acp_session_id: None,
                plan: None,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    state
        .store
        .save_artifact_bytes(
            &a2.attempt_id,
            "changes.patch",
            b"diff --git a/x b/x\n+codex\n",
            Some("text/x-diff"),
            None,
        )
        .await
        .unwrap();
    state
        .store
        .maybe_collapse_consensus(&a2.task_id)
        .await
        .unwrap();

    let approvals_final: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM approvals WHERE scope = 'consensus_disagreement' AND permission LIKE ?"
    ).bind(format!("%{group}%")).fetch_one(state.store.pool()).await.unwrap();
    assert_eq!(
        approvals_final, 1,
        "2 members disagree → 1 human-review approval expected"
    );
}
/// Competitor-gap feature (convergence metrics, loop-engineering): the node
/// reports how many feedback-loop rounds an attempt needed; the CP persists
/// it on the attempt and surfaces it in `GET /v1/attempts/{id}`.
#[tokio::test]
async fn completion_persists_validation_rounds() {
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
    let tok = test_token(&app).await;
    let (node_id, _cred) = enroll(&app, "n-rounds", vec!["mock".into()], vec!["demo".into()]).await;
    state
        .store
        .create_task(&agentgrid_common::CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            prompt: "convergence fixture".into(),
            repository: "demo".into(),
            adapter: "mock".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let a = state.store.try_assign(&node_id).await.unwrap().unwrap();
    state.store.ack_attempt(&a.attempt_id).await.unwrap();
    let mut req = complete_req();
    req.validation_rounds = 3;
    state
        .store
        .complete_attempt(&a.attempt_id, &req)
        .await
        .unwrap();

    let resp = app
        .clone()
        .oneshot(get_auth(&format!("/v1/attempts/{}", a.attempt_id), &tok))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let av: agentgrid_common::AttemptView =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(
        av.validation_rounds, 3,
        "rounds must round-trip to the view"
    );

    // A completion without rounds stays 0 (single-shot / ACP path).
    state
        .store
        .create_task(&agentgrid_common::CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            prompt: "convergence fixture 2".into(),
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
        .complete_attempt(&b.attempt_id, &complete_req())
        .await
        .unwrap();
    let bv = state
        .store
        .show_attempt(&b.attempt_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(bv.validation_rounds, 0, "default must stay single-shot");
}
/// Competitor-gap feature (consensus patch review, nitpicker-inspired):
/// review-mode consensus group. Unanimous APPROVE verdicts auto-approve the
/// target task's pending patch review; a REJECT leaves it pending for a
/// human. Collapse is idempotent (one decision per group).
#[tokio::test]
async fn review_consensus_verdicts_gate_patch_review() {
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
    let (node_id, _cred) = enroll(&app, "n-rev", vec!["mock".into()], vec!["demo".into()]).await;

    // Target task succeeds -> pending patch review.
    let target = state
        .store
        .create_task(&agentgrid_common::CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            prompt: "target".into(),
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
        .complete_attempt(&a.attempt_id, &complete_req())
        .await
        .unwrap();
    let approval = state
        .store
        .find_pending_patch_review(&target.id)
        .await
        .unwrap()
        .expect("pending patch review");

    // Two reviewers in a review-mode consensus group.
    let group = uuid::Uuid::new_v4().to_string();
    let mut members = Vec::new();
    for m in ["rev-a", "rev-b"] {
        let t = state
            .store
            .create_task(&agentgrid_common::CreateTaskRequest {
                fallback_role: None,
                role_id: None,
                prompt: "review the diff".into(),
                repository: "demo".into(),
                adapter: "mock".into(),
                consensus_group_id: Some(group.clone()),
                consensus_member: Some(m.into()),
                consensus_mode: Some("review".into()),
                review_of: Some(target.id.clone()),
                max_tokens: None,
                max_cost_cents: None,
                ..Default::default()
            })
            .await
            .unwrap();
        members.push(t.id);
    }

    // Reviewer A approves; group not yet terminal -> no decision.
    let a1 = state.store.try_assign(&node_id).await.unwrap().unwrap();
    assert_eq!(a1.task_id, members[0]);
    state.store.ack_attempt(&a1.attempt_id).await.unwrap();
    state
        .store
        .ingest_events(
            &a1.attempt_id,
            &agentgrid_common::IngestEventsRequest {
                events: vec![agentgrid_common::IncomingEvent {
                    sequence: 1,
                    r#type: agentgrid_common::EventType::Result,
                    payload: serde_json::json!({ "text": "APPROVE: looks good" }),
                }],
            },
        )
        .await
        .unwrap();
    state
        .store
        .complete_attempt(&a1.attempt_id, &complete_req())
        .await
        .unwrap();
    state
        .store
        .maybe_collapse_consensus(&members[0])
        .await
        .unwrap();
    assert!(
        state
            .store
            .find_pending_patch_review(&target.id)
            .await
            .unwrap()
            .is_some(),
        "one reviewer in: patch review must stay pending"
    );

    // Reviewer B approves -> unanimous -> auto-approved.
    let b1 = state.store.try_assign(&node_id).await.unwrap().unwrap();
    assert_eq!(b1.task_id, members[1]);
    state.store.ack_attempt(&b1.attempt_id).await.unwrap();
    state
        .store
        .ingest_events(
            &b1.attempt_id,
            &agentgrid_common::IngestEventsRequest {
                events: vec![agentgrid_common::IncomingEvent {
                    sequence: 1,
                    r#type: agentgrid_common::EventType::Result,
                    payload: serde_json::json!({ "text": "APPROVE" }),
                }],
            },
        )
        .await
        .unwrap();
    state
        .store
        .complete_attempt(&b1.attempt_id, &complete_req())
        .await
        .unwrap();
    state
        .store
        .maybe_collapse_consensus(&members[1])
        .await
        .unwrap();
    assert!(
        state
            .store
            .find_pending_patch_review(&target.id)
            .await
            .unwrap()
            .is_none(),
        "unanimous APPROVE must auto-approve the patch review"
    );
    let decided = state
        .store
        .get_approval(&approval.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(decided.status, ApprovalStatus::Allowed);

    // Idempotent: re-running collapse changes nothing.
    state
        .store
        .maybe_collapse_consensus(&members[1])
        .await
        .unwrap();
    let again = state
        .store
        .get_approval(&approval.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(again.status, ApprovalStatus::Allowed);
}
/// Consensus patch review: a single REJECT keeps the patch review pending
/// for a human decision.
#[tokio::test]
async fn review_consensus_reject_keeps_human_gate() {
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
    let (node_id, _cred) = enroll(&app, "n-rev2", vec!["mock".into()], vec!["demo".into()]).await;

    let target = state
        .store
        .create_task(&agentgrid_common::CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            prompt: "target".into(),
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
        .complete_attempt(&a.attempt_id, &complete_req())
        .await
        .unwrap();
    assert!(state
        .store
        .find_pending_patch_review(&target.id)
        .await
        .unwrap()
        .is_some());

    let group = uuid::Uuid::new_v4().to_string();
    let mut members = Vec::new();
    for m in ["rev-a", "rev-b"] {
        let t = state
            .store
            .create_task(&agentgrid_common::CreateTaskRequest {
                fallback_role: None,
                role_id: None,
                prompt: "review the diff".into(),
                repository: "demo".into(),
                adapter: "mock".into(),
                consensus_group_id: Some(group.clone()),
                consensus_member: Some(m.into()),
                consensus_mode: Some("review".into()),
                review_of: Some(target.id.clone()),
                max_tokens: None,
                max_cost_cents: None,
                ..Default::default()
            })
            .await
            .unwrap();
        members.push(t.id);
    }
    for (i, verdict) in ["APPROVE: fine", "REJECT: null deref in handler"]
        .iter()
        .enumerate()
    {
        let asg = state.store.try_assign(&node_id).await.unwrap().unwrap();
        assert_eq!(asg.task_id, members[i]);
        state.store.ack_attempt(&asg.attempt_id).await.unwrap();
        state
            .store
            .ingest_events(
                &asg.attempt_id,
                &agentgrid_common::IngestEventsRequest {
                    events: vec![agentgrid_common::IncomingEvent {
                        sequence: 1,
                        r#type: agentgrid_common::EventType::Result,
                        payload: serde_json::json!({ "text": verdict }),
                    }],
                },
            )
            .await
            .unwrap();
        state
            .store
            .complete_attempt(&asg.attempt_id, &complete_req())
            .await
            .unwrap();
        state
            .store
            .maybe_collapse_consensus(&members[i])
            .await
            .unwrap();
    }
    assert!(
        state
            .store
            .find_pending_patch_review(&target.id)
            .await
            .unwrap()
            .is_some(),
        "a REJECT must keep the patch review pending for a human"
    );
}
/// Scope-creep guard (v0.3.9): an attempt that ran hash/checksum commands
/// the prompt never asked for must land an audit-only `scope_creep` event —
/// and a prompt that merely mentions hashing, or an attempt without such
/// commands, must stay silent (false-positive check). The scan lives in
/// TaskLifecycleService::complete_attempt (store-level complete does not
/// run it), so completions go through the service like the HTTP layer does.
#[tokio::test]
async fn scope_creep_guard_event_and_false_positives() {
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
    let (node_id, _cred) = enroll(&app, "n-creep", vec!["mock".into()], vec!["demo".into()]).await;
    let svc = agentgrid_control_plane::services::TaskLifecycleService::new(
        state.store.clone(),
        std::sync::Arc::new(tokio::sync::Notify::new()),
        None,
    );

    // Case 1: unrequested md5sum in a tool event -> exactly one scope_creep.
    let task = state
        .store
        .create_task(&agentgrid_common::CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            prompt: "tidy up the module".into(),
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
                        r#type: agentgrid_common::EventType::Tool,
                        payload: serde_json::json!({
                            "name": "Bash",
                            "input": { "command": "md5sum src/main.rs" }
                        }),
                    },
                    agentgrid_common::IncomingEvent {
                        sequence: 2,
                        r#type: agentgrid_common::EventType::Result,
                        payload: serde_json::json!({ "text": "done" }),
                    },
                ],
            },
        )
        .await
        .unwrap();
    svc.complete_attempt(&a.attempt_id, &complete_req())
        .await
        .unwrap();
    let events = state
        .store
        .get_events(&task.id, None, 0, Some(100), None)
        .await
        .unwrap();
    let creep: Vec<_> = events
        .iter()
        .filter(|e| e.payload.to_string().contains("\"kind\":\"scope_creep\""))
        .collect();
    assert_eq!(creep.len(), 1, "expected exactly one scope_creep event");
    assert!(
        creep[0].payload.to_string().contains("unrequested_hash"),
        "payload should carry the unrequested_hash kind, got {}",
        creep[0].payload
    );

    // Case 2 (false-positive): prompt asks for a checksum -> silent.
    let task2 = state
        .store
        .create_task(&agentgrid_common::CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            prompt: "verify the sha256 checksum of the artifact".into(),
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
                events: vec![
                    agentgrid_common::IncomingEvent {
                        sequence: 1,
                        r#type: agentgrid_common::EventType::Tool,
                        payload: serde_json::json!({
                            "name": "Bash",
                            "input": { "command": "sha256sum dist/app.tar.gz" }
                        }),
                    },
                    agentgrid_common::IncomingEvent {
                        sequence: 2,
                        r#type: agentgrid_common::EventType::Result,
                        payload: serde_json::json!({ "text": "done" }),
                    },
                ],
            },
        )
        .await
        .unwrap();
    svc.complete_attempt(&b.attempt_id, &complete_req())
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
            .any(|e| e.payload.to_string().contains("scope_creep")),
        "prompt mentioning hashing must silence the guard"
    );

    // Case 3 (false-positive): hash-free attempt with normal commands -> silent.
    let task3 = state
        .store
        .create_task(&agentgrid_common::CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            prompt: "run the tests".into(),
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
                events: vec![
                    agentgrid_common::IncomingEvent {
                        sequence: 1,
                        r#type: agentgrid_common::EventType::Tool,
                        payload: serde_json::json!({
                            "name": "Bash",
                            "input": { "command": "cargo test --workspace" }
                        }),
                    },
                    agentgrid_common::IncomingEvent {
                        sequence: 2,
                        r#type: agentgrid_common::EventType::Result,
                        payload: serde_json::json!({ "text": "done" }),
                    },
                ],
            },
        )
        .await
        .unwrap();
    svc.complete_attempt(&c.attempt_id, &complete_req())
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
            .any(|e| e.payload.to_string().contains("scope_creep")),
        "normal commands must not raise scope_creep"
    );
}
