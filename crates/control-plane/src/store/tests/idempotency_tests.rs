//! idempotency_tests store tests.

use super::*;

use super::*;
use agentgrid_common::CreateTaskRequest;

#[tokio::test]
async fn recreating_a_username_gets_a_new_incarnation() {
    let dir = std::env::temp_dir().join(format!("ag-user-inc-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(dir.join("cp.db").to_str().unwrap())
        .await
        .unwrap();
    let role = agentgrid_common::ROLE_ADMIN;
    assert!(store.create_user("alice", "pw", role).await.unwrap());
    let first = store
        .user_auth_state("alice")
        .await
        .unwrap()
        .expect("user exists")
        .2;
    assert!(store.delete_user("alice").await.unwrap());
    assert!(store.create_user("alice", "pw", role).await.unwrap());
    let second = store
        .user_auth_state("alice")
        .await
        .unwrap()
        .expect("user exists")
        .2;
    assert_ne!(first, second, "a recycled username must be a new identity");
    store.pool.close().await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn a_retried_key_returns_the_original_task() {
    let dir = std::env::temp_dir().join(format!("ag-idem-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(dir.join("cp.db").to_str().unwrap())
        .await
        .unwrap();
    let req = CreateTaskRequest {
        fallback_role: None,
        role_id: None,
        prompt: "do the work".into(),
        repository: "demo".into(),
        adapter: "mock".into(),
        ..Default::default()
    };
    let (first, created) = store
        .create_task_idempotent(&req, "digest-one", None, "hash-a")
        .await
        .unwrap();
    let first = first.expect("new key creates a task");
    assert!(created);
    let (retry, created) = store
        .create_task_idempotent(&req, "digest-one", None, "hash-a")
        .await
        .unwrap();
    let retry = retry.expect("identical replay returns the task");
    assert!(!created);
    assert_eq!(retry.id, first.id);

    let mut different = req.clone();
    different.prompt = "another request".into();
    let (conflict, _) = store
        .create_task_idempotent(&different, "digest-one", None, "hash-b")
        .await
        .unwrap();
    assert!(conflict.is_none(), "a key with a new body must conflict");

    let (other, created) = store
        .create_task_idempotent(&req, "digest-two", None, "hash-a")
        .await
        .unwrap();
    let other = other.expect("a different key creates a task");
    assert!(created);
    assert_ne!(other.id, first.id);
    assert_eq!(store.list_tasks().await.unwrap().len(), 2);

    // A key minted before the scope moved to the immutable user id must
    // replay once and be rewritten to the new digest.
    let (old, created) = store
        .create_task_idempotent(&req, "legacy-scope-key", None, "hash-a")
        .await
        .unwrap();
    let old = old.expect("legacy key creates a task");
    assert!(created);
    let (replayed, created) = store
        .create_task_idempotent(&req, "new-scope-key", Some("legacy-scope-key"), "hash-a")
        .await
        .unwrap();
    assert!(!created);
    assert_eq!(replayed.expect("legacy key replays").id, old.id);
    let replay_again = store
        .create_task_idempotent(&req, "new-scope-key", None, "hash-a")
        .await
        .unwrap();
    assert_eq!(replay_again.0.expect("rewritten key replays").id, old.id);
    assert_eq!(store.list_tasks().await.unwrap().len(), 3);
    store.pool.close().await;
    std::fs::remove_dir_all(dir).ok();
}
