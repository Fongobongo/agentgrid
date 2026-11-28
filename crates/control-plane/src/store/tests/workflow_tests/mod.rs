//! workflow_tests store tests.

use super::*;

use super::*;
use agentgrid_common::{
    CompleteAttemptRequest, CreateTaskRequest, EnrollRequest, IncomingEvent, IngestEventsRequest,
    UploadArtifactRequest, WorkflowRole, WorkflowRunStatus, WorkflowStep, WorkflowStepStatus,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

static COUNTER: AtomicU64 = AtomicU64::new(0);

async fn temp_store() -> Store {
    // Disable critical disk watermark for tests (temp fs often has < 512 MB free).
    std::env::set_var("AGENTGRID_DISK_CRITICAL_MB", "0");
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    // std::env::temp_dir() returns /tmp which doesn't exist on this system.
    // Use /var/tmp which is the actual temp directory.
    let temp_dir = std::env::temp_dir();
    let p = temp_dir.join(format!("ag-wf-{nanos}-{n}.db"));
    let _ = std::fs::remove_file(&p);
    let path_str = p.to_str().unwrap();
    Store::open(path_str).await.unwrap()
}

/// Seed a real node + task + attempt so FK-backed tables (migration 0040)
/// accept the rows. Returns (node_id, task_id).
async fn seed_task_attempt(s: &Store, task_id: &str, att_id: &str) -> (String, String) {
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
        "INSERT INTO tasks (id, repository, prompt, adapter, status, created_at, timeout_secs) \
         VALUES (?, '', 'p', 'mock', 'queued', ?, 60)",
    )
    .bind(task_id)
    .bind(now_iso())
    .execute(&s.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO attempts (id, task_id, number, node_id, status, lease_expires_at, ack_deadline, started_at) \
         VALUES (?, ?, 1, ?, 'succeeded', ?, ?, ?)",
    )
    .bind(att_id)
    .bind(task_id)
    .bind(&node_id)
    .bind(now_iso())
    .bind(now_iso())
    .bind(now_iso())
    .execute(&s.pool)
    .await
    .unwrap();
    (node_id, task_id.to_string())
}

fn step(id: &str, deps: &[&str], role: WorkflowRole) -> WorkflowStep {
    WorkflowStep {
        id: id.into(),
        prompt: format!("do {id}"),
        depends_on: deps.iter().map(|s| s.to_string()).collect(),
        role,
        adapter: None,
        requested_node_id: None,
        base_commit: None,
        retryable: None,
        max_attempts: None,
        expandable: None,
    }
}

mod artifacts;
mod budgets;
mod events;
mod misc;
mod scheduler;
mod workflow;
