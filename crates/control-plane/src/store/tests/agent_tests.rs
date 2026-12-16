//! agent_tests store tests.

use super::*;

use super::*;
use agentgrid_common::{AgentCreate, CreateTaskRequest};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

async fn temp_store() -> Store {
    // Disable critical disk watermark for tests (temp fs often has < 512 MB free).
    std::env::set_var("AGENTGRID_DISK_CRITICAL_MB", "0");
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("ag-agent-test-{n}-{nanos}.db"));
    let _ = std::fs::remove_file(&dir);
    Store::open(dir.to_str().unwrap()).await.unwrap()
}

#[tokio::test]
async fn agent_budget_hard_stop_rejects_exhausted() {
    // Plan 2.1 (#18): max_tasks=1 — first attributed task passes, the
    // second is rejected with a budget_exceeded trail row.
    let s = temp_store().await;
    let agent = s
        .create_agent(&AgentCreate {
            name: "nightly-build".into(),
            role: "maintainer".into(),
            prompt: "run nightly checks".into(),
            skills: vec![],
            budget_usd: 10.0,
            max_tasks: Some(1),
            heartbeat_interval_secs: None,
        })
        .await
        .unwrap();

    let base = CreateTaskRequest {
        fallback_role: None,
        role_id: None,
        prompt: "x".into(),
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
    };
    s.create_agent_task(&agent.id, &base).await.unwrap();
    let err = s.create_agent_task(&agent.id, &base).await.unwrap_err();
    assert!(err.to_string().contains("budget exhausted"));

    // Spend is counted; the trail recorded both creations + the rejection.
    let fresh = s.get_agent(&agent.id).await.unwrap().unwrap();
    assert_eq!(fresh.tasks_spent, 1);
    let actions = s.agent_actions(&agent.id).await.unwrap();
    let kinds: Vec<_> = actions.iter().map(|a| a.action.as_str()).collect();
    assert!(kinds.contains(&"task_created"));
    assert!(kinds.contains(&"budget_exceeded"));

    // Unknown agent attribution is rejected too.
    assert!(s.create_agent_task("nope", &base).await.is_err());
}

#[tokio::test]
async fn agent_budget_hard_stop_is_atomic_under_concurrency() {
    // Audit follow-up: the budget check and the attributed insert must be
    // one transaction. 8 concurrent creations against max_tasks = 3 must
    // land exactly 3 tasks — the old check-then-act let racing callers
    // both observe spend = max-1 and both insert.
    use std::sync::Arc;
    let s = Arc::new(temp_store().await);
    let agent = s
        .create_agent(&AgentCreate {
            name: "racer".into(),
            role: "worker".into(),
            prompt: "p".into(),
            skills: vec![],
            budget_usd: 0.0,
            max_tasks: Some(3),
            heartbeat_interval_secs: None,
        })
        .await
        .unwrap();
    let base = CreateTaskRequest {
        fallback_role: None,
        role_id: None,
        prompt: "x".into(),
        repository: "*".into(),
        adapter: "mock".into(),
        ..Default::default()
    };
    let mut handles = Vec::new();
    for _ in 0..8 {
        let s2 = Arc::clone(&s);
        let agent_id = agent.id.clone();
        let req = base.clone();
        handles.push(tokio::spawn(async move {
            s2.create_agent_task(&agent_id, &req).await.is_ok()
        }));
    }
    let mut created = 0;
    for h in handles {
        if h.await.unwrap() {
            created += 1;
        }
    }
    assert_eq!(created, 3, "exactly max_tasks creations may win");
    let fresh = s.get_agent(&agent.id).await.unwrap().unwrap();
    assert_eq!(fresh.tasks_spent, 3);
}

/// Review follow-up (v0.3.9): property-style version of the concurrent
/// budget race above — for a grid of (workers, max_tasks) pairs,
/// concurrent attributed creations must let exactly min(workers,
/// max_tasks) through and spend exactly that many. This is the
/// check-then-act race class the v0.3.6 audit found (budget check and
/// insert must share one write txn). proptest's macro is sync-only, so
/// the property runs as a deterministic factorial grid.
#[tokio::test]
async fn proptest_agent_budget_race_never_overspends() {
    for workers in [2usize, 3, 5, 8] {
        for max_tasks in [1i64, 2, 3, 5] {
            let s = Arc::new(temp_store().await);
            let agent = s
                .create_agent(&AgentCreate {
                    name: "racer".into(),
                    role: "worker".into(),
                    prompt: "p".into(),
                    skills: vec![],
                    budget_usd: 0.0,
                    max_tasks: Some(max_tasks),
                    heartbeat_interval_secs: None,
                })
                .await
                .unwrap();
            let req = CreateTaskRequest {
                fallback_role: None,
                role_id: None,
                prompt: "x".into(),
                repository: "*".into(),
                adapter: "mock".into(),
                ..Default::default()
            };
            let mut handles = Vec::new();
            for _ in 0..workers {
                let s2 = Arc::clone(&s);
                let agent_id = agent.id.clone();
                let rq = req.clone();
                handles.push(tokio::spawn(async move {
                    s2.create_agent_task(&agent_id, &rq).await.is_ok()
                }));
            }
            let mut created = 0;
            for h in handles {
                if h.await.unwrap() {
                    created += 1;
                }
            }
            let expected = workers.min(max_tasks.max(0) as usize);
            assert_eq!(
                created, expected,
                "workers={workers} max_tasks={max_tasks}: exactly min() may win"
            );
            let fresh = s.get_agent(&agent.id).await.unwrap().unwrap();
            assert_eq!(
                fresh.tasks_spent, expected as i64,
                "workers={workers} max_tasks={max_tasks}: spend must match winners"
            );
        }
    }
}

#[tokio::test]
async fn agent_heartbeat_due_and_fire_creates_task() {
    // Plan 2.1 (#18): an agent with a heartbeat interval is due when
    // last_heartbeat_at is NULL; firing records the heartbeat and the
    // spawned task is attributed to the agent.
    let s = temp_store().await;
    let agent = s
        .create_agent(&AgentCreate {
            name: "scout".into(),
            role: "worker".into(),
            prompt: "check the queue".into(),
            skills: vec![],
            budget_usd: 0.0,
            max_tasks: None,
            heartbeat_interval_secs: Some(60),
        })
        .await
        .unwrap();

    let due = s
        .due_agents(chrono::Utc::now().timestamp() + 1)
        .await
        .unwrap();
    assert_eq!(due.len(), 1, "fresh agent with interval is due");

    let req = CreateTaskRequest {
        fallback_role: None,
        role_id: None,
        prompt: agent.prompt.clone(),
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
    };
    let task = s.create_agent_task(&agent.id, &req).await.unwrap();
    assert_eq!(task.agent_id.as_deref(), Some(agent.id.as_str()));
    s.record_agent_heartbeat(&agent.id).await.unwrap();

    // Not due again until the interval passes.
    let due2 = s
        .due_agents(chrono::Utc::now().timestamp() + 1)
        .await
        .unwrap();
    assert_eq!(due2.len(), 0);

    // A non-heartbeat agent is never due.
    s.create_agent(&AgentCreate {
        name: "plain".into(),
        role: "worker".into(),
        prompt: "".into(),
        skills: vec![],
        budget_usd: 0.0,
        max_tasks: None,
        heartbeat_interval_secs: None,
    })
    .await
    .unwrap();
    assert!(s
        .due_agents(chrono::Utc::now().timestamp() + 1)
        .await
        .unwrap()
        .is_empty());
}
