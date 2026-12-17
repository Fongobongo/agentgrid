//! Stage 20: specialized agent-role store tests.

use super::*;

use agentgrid_common::{
    AgentRoleCreate, AgentRolePatch, CompleteAttemptRequest, CreateTaskRequest, EnrollRequest,
    WorkflowRole, WorkflowStep,
};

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

async fn temp_store() -> Store {
    std::env::set_var("AGENTGRID_DISK_CRITICAL_MB", "0");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("ag-roles-{nanos}.db"));
    let _ = std::fs::remove_file(&path);
    Store::open(path.to_str().unwrap()).await.unwrap()
}

async fn node(s: &Store, adapter: &str) -> String {
    let (token, _) = s.create_enrollment_token().await.unwrap();
    s.enroll_node(&EnrollRequest {
        token,
        name: format!("n-{adapter}"),
        adapters: vec![adapter.into()],
        repositories: vec!["*".into()],
        max_concurrency: 4,
        agent_version: "test".into(),
        protocol_version: None,
        permission_interception: "wrapper".into(),
        public_key: None,
    })
    .await
    .unwrap()
    .expect("enroll")
    .node_id
}

fn plain_task(adapter: &str, role_id: Option<i64>) -> CreateTaskRequest {
    CreateTaskRequest {
        fallback_role: None,
        prompt: "implement the change".into(),
        repository: "demo".into(),
        adapter: adapter.into(),
        role_id,
        ..CreateTaskRequest::new("implement the change", "demo", adapter)
    }
}

#[tokio::test]
async fn seeded_roles_cover_the_planner_vocabulary() {
    let s = temp_store().await;
    let roles = s.list_roles().await.unwrap();
    for name in [
        "architect",
        "programmer",
        "tester",
        "reviewer",
        "integrator",
        "collector",
    ] {
        assert!(
            roles.iter().any(|r| r.name == name && r.enabled),
            "missing seeded role {name}"
        );
    }
    let tester = s.get_role_by_name("tester").await.unwrap().unwrap();
    assert!(tester.read_only, "tester must be read-only");
    let programmer = s.get_role_by_name("programmer").await.unwrap().unwrap();
    assert!(!programmer.read_only, "programmer must be writable");
    // The seed is idempotent and never clobbers operator edits.
    s.update_role(
        programmer.id,
        &AgentRolePatch {
            system_prompt: Some("custom programmer prompt".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let reopened = Store::open(s.db_path.to_str().unwrap()).await.unwrap();
    let edited = reopened.get_role(programmer.id).await.unwrap().unwrap();
    assert_eq!(edited.system_prompt, "custom programmer prompt");
}

#[tokio::test]
async fn plan_step_can_request_a_specific_worker_role() {
    let s = temp_store().await;
    let designer = match s.get_role_by_name("designer").await.unwrap() {
        Some(role) => role,
        None => s
            .create_role(&AgentRoleCreate {
                name: "designer".into(),
                system_prompt: "design things".into(),
                adapter: "opencode".into(),
                model_id: None,
                pinned_skills: vec![],
                mcp_server_ids: vec![],
                guard_allow: String::new(),
                guard_deny: String::new(),
                network_mode: String::new(),
                read_only: false,
            })
            .await
            .unwrap(),
    };
    let (token, _) = s.create_enrollment_token().await.unwrap();
    let node_id = s
        .enroll_node(&EnrollRequest {
            token,
            name: "designer-node".into(),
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
    let mut s1 = step("design", &[], WorkflowRole::Worker);
    s1.adapter = Some("role:designer".into());
    let tpl = s.create_workflow_template("design-run", &[s1], &None).await.unwrap();
    let run = s.create_workflow_run(&tpl.id, None, Some("demo"), None).await.unwrap();
    let _ = s.tick_workflow_run(&run.id).await.unwrap();
    let assignment = s.try_assign(&node_id).await.unwrap().unwrap();
    let task = s.show_task(&assignment.task_id).await.unwrap().unwrap();
    assert_eq!(task.adapter, "opencode");
    assert_eq!(task.role_id, Some(designer.id));
}

#[tokio::test]
async fn workflow_worker_and_verifier_get_different_roles() {
    let s = temp_store().await;
    let node_id = node(&s, "mock").await;
    let steps = vec![
        step("w", &[], WorkflowRole::Worker),
        step("v", &["w"], WorkflowRole::Verifier),
    ];
    let tpl = s.create_workflow_template("split", &steps, &None).await.unwrap();
    let run = s
        .create_workflow_run(&tpl.id, None, Some("demo"), None)
        .await
        .unwrap();
    let _ = s.tick_workflow_run(&run.id).await.unwrap();

    let worker = s.try_assign(&node_id).await.unwrap().expect("worker assign");
    assert_eq!(worker.role.as_ref().map(|r| r.name.as_str()), Some("programmer"));
    assert!(!worker.read_only);
    s.ack_attempt(&worker.attempt_id).await.unwrap();
    s.complete_attempt(
        &worker.attempt_id,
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
    let _ = s.tick_workflow_run(&run.id).await.unwrap();

    let verifier = s.try_assign(&node_id).await.unwrap().expect("verifier assign");
    assert_eq!(verifier.role.as_ref().map(|r| r.name.as_str()), Some("tester"));
    assert!(verifier.read_only);
}

#[tokio::test]
async fn custom_role_config_is_applied_and_shipped_to_the_node() {
    let s = temp_store().await;
    let role = s
        .create_role(&AgentRoleCreate {
            name: "security-auditor".into(),
            system_prompt: "Audit the diff for vulnerabilities.".into(),
            adapter: "mock".into(),
            model_id: None,
            pinned_skills: vec!["review-security".into()],
            mcp_server_ids: vec!["semgrep".into()],
            guard_allow: "git diff".into(),
            guard_deny: "curl".into(),
            network_mode: String::new(),
            read_only: true,
        })
        .await
        .unwrap();

    let task = s
        .create_task(&plain_task("mock", Some(role.id)))
        .await
        .unwrap();
    assert_eq!(task.role_id, Some(role.id));

    // A role that pins the network mode is applied to the task at create time.
    let net_role = s
        .create_role(&AgentRoleCreate {
            name: "network-bound".into(),
            system_prompt: "network-bound worker".into(),
            network_mode: "restricted".into(),
            ..AgentRoleCreate::default()
        })
        .await
        .unwrap();
    let net_task = s
        .create_task(&plain_task("mock", Some(net_role.id)))
        .await
        .unwrap();
    assert_eq!(net_task.network_mode.as_deref(), Some("restricted"));

    let node_id = node(&s, "mock").await;
    let assignment = s.try_assign(&node_id).await.unwrap().expect("assign");
    let shipped = assignment.role.expect("role on assignment");
    assert_eq!(shipped.name, "security-auditor");
    assert_eq!(shipped.pinned_skills, vec!["review-security"]);
    assert_eq!(shipped.mcp_server_ids, vec!["semgrep"]);
    assert_eq!(shipped.guard_deny, "curl");
    assert!(shipped.read_only);
    assert!(shipped
        .effective_system_prompt()
        .contains("Audit the diff for vulnerabilities."));
}
