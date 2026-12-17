//! Project environments are injected into tasks; chat sessions can be bound,
//! resumed and deleted.

use super::*;

use agentgrid_common::{CreateRepositoryRequest, CreateTaskRequest};
use std::collections::BTreeMap;

#[tokio::test]
async fn project_env_is_injected_without_overriding_task_values() {
    std::env::set_var("AGENTGRID_DISK_CRITICAL_MB", "0");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("ag-proj-env-{nanos}.db"));
    let _ = std::fs::remove_file(&path);
    let s = Store::open(path.to_str().unwrap()).await.unwrap();

    s.create_repository(&CreateRepositoryRequest {
        name: "demo".into(),
        git_url: "https://example.com/demo.git".into(),
        default_branch: "main".into(),
        validation_command: None,
        requirements: None,
    })
    .await
    .unwrap();

    let env = BTreeMap::from([
        ("CI".to_string(), "1".to_string()),
        ("FOO".to_string(), "from-project".to_string()),
    ]);
    s.set_project_environment("demo", &env).await.unwrap();
    assert_eq!(s.project_environment("demo").await.unwrap(), env);

    let mut req = CreateTaskRequest::new("work", "demo", "mock");
    req.adapter_env_overrides
        .insert("FOO".into(), "explicit".into());
    let task = s.create_task(&req).await.unwrap();
    let row = sqlx::query("SELECT adapter_env_overrides FROM tasks WHERE id = ?")
        .bind(&task.id)
        .fetch_one(&s.pool)
        .await
        .unwrap();
    let stored: BTreeMap<String, String> = serde_json::from_str(
        &row.try_get::<String, _>("adapter_env_overrides").unwrap(),
    )
    .unwrap();
    assert_eq!(stored.get("CI").map(String::as_str), Some("1"));
    assert_eq!(
        stored.get("FOO").map(String::as_str),
        Some("explicit"),
        "explicit task values must win"
    );

    s.clear_project_environment("demo").await.unwrap();
    assert!(s.project_environment("demo").await.unwrap().is_empty());
}

#[tokio::test]
async fn project_toolchains_are_whitelisted_and_reach_the_assignment() {
    std::env::set_var("AGENTGRID_DISK_CRITICAL_MB", "0");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("ag-proj-tools-{nanos}.db"));
    let _ = std::fs::remove_file(&path);
    let s = Store::open(path.to_str().unwrap()).await.unwrap();
    s.create_repository(&CreateRepositoryRequest {
        name: "demo".into(),
        git_url: "https://example.com/demo.git".into(),
        default_branch: "main".into(),
        validation_command: None,
        requirements: None,
    })
    .await
    .unwrap();

    let langs = vec!["go".to_string(), "rust".to_string(), "go".to_string()];
    s.set_project_toolchains("demo", &langs).await.unwrap();
    assert_eq!(
        s.project_toolchains("demo").await.unwrap(),
        vec!["go".to_string(), "rust".to_string()]
    );
    assert!(s
        .set_project_toolchains("demo", &["brainfuck".to_string()])
        .await
        .is_err());

    let (token, _) = s.create_enrollment_token().await.unwrap();
    let node_id = s
        .enroll_node(&agentgrid_common::EnrollRequest {
            token,
            name: "tools-node".into(),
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
    let task = s
        .create_task(&CreateTaskRequest::new("work", "demo", "mock"))
        .await
        .unwrap();
    let assignment = s.try_assign(&node_id).await.unwrap().unwrap();
    assert_eq!(assignment.task_id, task.id);
    assert_eq!(assignment.toolchains, vec!["go", "rust"]);
}

#[tokio::test]
async fn project_models_fall_back_to_the_front_model() {
    std::env::set_var("AGENTGRID_DISK_CRITICAL_MB", "0");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("ag-proj-models-{nanos}.db"));
    let _ = std::fs::remove_file(&path);
    let s = Store::open(path.to_str().unwrap()).await.unwrap();

    let front = s
        .upsert_model_catalog(
            None,
            crate::store::model_catalog::CatalogEntryPatch {
                tier: Some("free".into()),
                provider: Some("test".into()),
                model: Some("front:free".into()),
                label: Some("front".into()),
                enabled: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let brain = s
        .upsert_model_catalog(
            None,
            crate::store::model_catalog::CatalogEntryPatch {
                tier: Some("free".into()),
                provider: Some("test".into()),
                model: Some("brain:free".into()),
                label: Some("brain".into()),
                enabled: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    s.set_model_catalog_selection(&crate::store::model_catalog::CatalogSelection {
        front_id: Some(front),
        brain_id: None,
        worker_id: None,
    })
    .await
    .unwrap();

    // No brain model anywhere: the front (input) model is used.
    assert_eq!(s.effective_model_id("demo", "brain").await.unwrap(), Some(front));
    // Explicit project binding wins.
    s.set_project_model("demo", "brain", Some(brain)).await.unwrap();
    assert_eq!(s.effective_model_id("demo", "brain").await.unwrap(), Some(brain));
    assert_eq!(s.all_project_models("demo").await.unwrap().get("brain"), Some(&brain));
    // Clearing returns to the front fallback.
    s.set_project_model("demo", "brain", None).await.unwrap();
    assert_eq!(s.effective_model_id("demo", "brain").await.unwrap(), Some(front));
}

#[tokio::test]
async fn project_prompt_reaches_the_assignment_and_can_be_cleared() {
    std::env::set_var("AGENTGRID_DISK_CRITICAL_MB", "0");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("ag-proj-prompt-{nanos}.db"));
    let _ = std::fs::remove_file(&path);
    let s = Store::open(path.to_str().unwrap()).await.unwrap();
    s.create_repository(&CreateRepositoryRequest {
        name: "demo".into(),
        git_url: "https://example.com/demo.git".into(),
        default_branch: "main".into(),
        validation_command: None,
        requirements: None,
    })
    .await
    .unwrap();
    s.set_project_prompt("demo", "Always run cargo test before claiming done.")
        .await
        .unwrap();
    assert_eq!(
        s.project_prompt("demo").await.unwrap(),
        "Always run cargo test before claiming done."
    );

    let (token, _) = s.create_enrollment_token().await.unwrap();
    let node_id = s
        .enroll_node(&agentgrid_common::EnrollRequest {
            token,
            name: "prompt-node".into(),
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
    let task = s
        .create_task(&CreateTaskRequest::new("work", "demo", "mock"))
        .await
        .unwrap();
    let assignment = s.try_assign(&node_id).await.unwrap().unwrap();
    assert!(task.id == assignment.task_id);
    assert_eq!(
        assignment.project_prompt.as_deref(),
        Some("Always run cargo test before claiming done."),
        "the node must receive the project's rules"
    );

    s.set_project_prompt("demo", "").await.unwrap();
    assert!(s.project_prompt("demo").await.unwrap().is_empty());
}

#[tokio::test]
async fn chat_session_binding_and_delete() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("ag-chat-session-{nanos}.db"));
    let _ = std::fs::remove_file(&path);
    let s = Store::open(path.to_str().unwrap()).await.unwrap();

    let conv = s.create_conversation("dsh", "demo").await.unwrap();
    s.append_conversation_message(&conv.id, "user", "hi", None)
        .await
        .unwrap();
    assert_eq!(s.chat_conversation(389318851).await.unwrap(), None);
    s.set_chat_conversation(389318851, &conv.id).await.unwrap();
    assert_eq!(
        s.chat_conversation(389318851).await.unwrap(),
        Some(conv.id.clone())
    );

    assert!(s.delete_conversation(&conv.id).await.unwrap());
    assert!(s.get_conversation(&conv.id).await.unwrap().is_none());
    assert_eq!(s.chat_conversation(389318851).await.unwrap(), None);
    let messages: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM conversation_messages WHERE conversation_id = ?")
            .bind(&conv.id)
            .fetch_one(&s.pool)
            .await
            .unwrap();
    assert_eq!(messages, 0);
}
