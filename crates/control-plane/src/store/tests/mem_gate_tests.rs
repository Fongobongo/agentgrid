//! mem_gate_tests store tests.

use super::*;

use super::*;
use agentgrid_common::{CreateTaskRequest, EnrollRequest, HeartbeatRequest};

async fn fresh() -> (Store, String) {
    let p = std::env::temp_dir().join(format!("ag-mem-{}.db", uuid::Uuid::new_v4()));
    let _ = std::fs::remove_file(&p);
    let s = Store::open(p.to_str().unwrap()).await.unwrap();
    let (token, _) = s.create_enrollment_token().await.unwrap();
    let node_id = s
        .enroll_node(&EnrollRequest {
            token,
            name: "n".into(),
            adapters: vec!["mock".into()],
            repositories: vec!["*".into()],
            max_concurrency: 4,
            agent_version: "t".into(),
            protocol_version: None,
            permission_interception: "none".into(),
            public_key: None,
        })
        .await
        .unwrap()
        .expect("enroll")
        .node_id;
    (s, node_id)
}

fn hb(mem_mb: u64) -> HeartbeatRequest {
    HeartbeatRequest {
        relay_url: None,
        relay_listen: None,
        adapter_env_delivery: None,
        status: None,
        name: "n".into(),
        adapters: vec!["mock".into()],
        repositories: vec!["*".into()],
        max_concurrency: 4,
        agent_version: "t".into(),
        load_avg: 0.0,
        cpu_count: 0,
        free_memory_mb: 0,
        free_disk_mb: 100_000,
        mem_available_mb: mem_mb,
        active_attempts: 0,
        protocol_version: None,
        capabilities: vec![],
        discovered_skills: vec![],
        account_usage: vec![],
        unsafe_active: false,
        permission_interception: "none".into(),
        outbox_bytes: 0,
        artifact_spool_bytes: 0,
        outbox_rows: 0,
        outbox_oldest_pending_age_ms: 0,
        outbox_corruption_count: 0,
        outbox_completion_rows: 0,
        repo_lock_wait_ms: 0,
        git_lfs_installed: false,
        git_submodules_supported: true,
        repo_cache_bytes: 0,
        workspace_bytes: 0,
        active_rss_mib: 0,
        max_rss_mib: 0,
        applied_opencode_hash: None,
        network_mode: "none".into(),
        sandbox_backend: "none".into(),
        enforced_limits: false,
        systemd_scope_supported: false,
        repo_states: vec![],
        capabilities_schema_version: None,
        supported_event_versions: None,
        public_key: None,
        egress_proxy: None,
        relay_hops: None,
    }
}

#[tokio::test]
async fn low_host_memory_blocks_assignment() {
    let (s, node_id) = fresh().await;
    s.create_task(&CreateTaskRequest {
        fallback_role: None,
        role_id: None,
        repository: "r".into(),
        prompt: "p".into(),
        adapter: "mock".into(),
        requested_node_id: Some(node_id.clone()),
        timeout_secs: None,
        validation_command: None,
        base_commit: None,
        ..Default::default()
    })
    .await
    .unwrap();

    // Known-low memory -> no assignment.
    s.heartbeat(&node_id, &hb(200)).await.unwrap();
    assert!(
        s.try_assign(&node_id).await.unwrap().is_none(),
        "must not schedule on a host with 200 MiB free"
    );
    // Ample memory -> assignment goes through.
    s.heartbeat(&node_id, &hb(4096)).await.unwrap();
    assert!(s.try_assign(&node_id).await.unwrap().is_some());
}

#[tokio::test]
async fn low_host_disk_blocks_assignment() {
    let (s, node_id) = fresh().await;
    s.create_task(&CreateTaskRequest {
        fallback_role: None,
        role_id: None,
        repository: "r".into(),
        prompt: "p".into(),
        adapter: "mock".into(),
        requested_node_id: Some(node_id.clone()),
        timeout_secs: None,
        validation_command: None,
        base_commit: None,
        ..Default::default()
    })
    .await
    .unwrap();
    // 100 MiB free on the workspace root -> no assignment.
    let mut req = hb(4096);
    req.free_disk_mb = 100;
    s.heartbeat(&node_id, &req).await.unwrap();
    assert!(s.try_assign(&node_id).await.unwrap().is_none());
    // Plenty of disk -> assign.
    let mut req = hb(4096);
    req.free_disk_mb = 100_000;
    s.heartbeat(&node_id, &req).await.unwrap();
    assert!(s.try_assign(&node_id).await.unwrap().is_some());
}

#[tokio::test]
async fn unknown_host_memory_still_admits() {
    let (s, node_id) = fresh().await;
    s.create_task(&CreateTaskRequest {
        fallback_role: None,
        role_id: None,
        repository: "r".into(),
        prompt: "p".into(),
        adapter: "mock".into(),
        requested_node_id: Some(node_id.clone()),
        timeout_secs: None,
        validation_command: None,
        base_commit: None,
        ..Default::default()
    })
    .await
    .unwrap();
    // mem_available_mb = 0 -> old node / unreadable /proc: admit.
    s.heartbeat(&node_id, &hb(0)).await.unwrap();
    assert!(s.try_assign(&node_id).await.unwrap().is_some());
}

/// Plan 6.10: `free_memory_mb` (reserved-slice-adjusted) wins over raw
/// `mem_available_mb` when reported. 4096 raw but 512 after the
/// reservation -> no assignment; the raw fallback path (0) still admits
/// via mem_available_mb.
#[tokio::test]
async fn reserved_free_memory_gates_assignment() {
    let (s, node_id) = fresh().await;
    s.create_task(&CreateTaskRequest {
        fallback_role: None,
        role_id: None,
        repository: "r".into(),
        prompt: "p".into(),
        adapter: "mock".into(),
        requested_node_id: Some(node_id.clone()),
        timeout_secs: None,
        validation_command: None,
        base_commit: None,
        ..Default::default()
    })
    .await
    .unwrap();
    // Reserved slice eats most of the host: 512 MiB free < 1024 default.
    let mut req = hb(4096);
    req.free_memory_mb = 512;
    s.heartbeat(&node_id, &req).await.unwrap();
    assert!(
        s.try_assign(&node_id).await.unwrap().is_none(),
        "free_memory_mb below the floor must block assignment"
    );
    // Legacy node: free_memory_mb = 0 -> fall back to raw
    // mem_available_mb (4096) and admit.
    let mut req = hb(4096);
    req.free_memory_mb = 0;
    s.heartbeat(&node_id, &req).await.unwrap();
    assert!(
        s.try_assign(&node_id).await.unwrap().is_some(),
        "raw mem_available_mb fallback must admit"
    );
}

/// Plan 6.9: a repository `memory_mb` floor gates assignment — a host
/// below the floor is ineligible with a visible reason; a host above
/// it assigns. Unregistered/plain-dir repos skip the gate.
#[tokio::test]
async fn repo_memory_floor_gates_assignment() {
    use agentgrid_common::{CreateRepositoryRequest, RepoRequirements};
    let (s, node_id) = fresh().await;
    s.create_repository(&CreateRepositoryRequest {
        name: "big".into(),
        git_url: "https://example.com/big.git".into(),
        default_branch: "main".into(),
        validation_command: None,
        requirements: Some(RepoRequirements {
            os: Some("linux".into()),
            arch: None,
            tools: vec![],
            memory_mb: Some(8192),
            disk_mb: None,
        }),
    })
    .await
    .unwrap();
    let task_id = s
        .create_task(&CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            repository: "big".into(),
            prompt: "p".into(),
            adapter: "mock".into(),
            requested_node_id: Some(node_id.clone()),
            timeout_secs: None,
            validation_command: None,
            base_commit: None,
            ..Default::default()
        })
        .await
        .unwrap()
        .id;
    // 4096 MiB host < 8192 floor → no assignment + visible reason.
    let mut req = hb(4096);
    req.free_memory_mb = 4096;
    s.heartbeat(&node_id, &req).await.unwrap();
    assert!(
        s.try_assign(&node_id).await.unwrap().is_none(),
        "host below the repo memory floor must not assign"
    );
    let elig = s.task_eligibility(&task_id).await.unwrap().unwrap();
    let reasons: Vec<String> = elig.nodes.iter().flat_map(|n| n.reasons.clone()).collect();
    assert!(
        reasons.iter().any(|r| r.contains("requires 8192 MiB")),
        "expected a repo memory-floor reason, got {reasons:?}"
    );
    // 16384 MiB host ≥ floor → assigns.
    let mut req = hb(16384);
    req.free_memory_mb = 16384;
    s.heartbeat(&node_id, &req).await.unwrap();
    assert!(
        s.try_assign(&node_id).await.unwrap().is_some(),
        "host above the floor must assign"
    );
}

/// Plan 6.9 load gate: load per CPU above AGENTGRID_MAX_LOAD_PER_CPU
/// (default 2.0) refuses new work; normal load admits.
#[tokio::test]
async fn high_load_per_cpu_blocks_assignment() {
    let (s, node_id) = fresh().await;
    s.create_task(&CreateTaskRequest {
        fallback_role: None,
        role_id: None,
        repository: "r".into(),
        prompt: "p".into(),
        adapter: "mock".into(),
        requested_node_id: Some(node_id.clone()),
        timeout_secs: None,
        validation_command: None,
        base_commit: None,
        ..Default::default()
    })
    .await
    .unwrap();
    // 8.0 load on 4 cpus = 2.0/cpu — exactly at the default ceiling,
    // not above it; admits.
    let mut req = hb(4096);
    req.load_avg = 8.0;
    req.cpu_count = 4;
    s.heartbeat(&node_id, &req).await.unwrap();
    assert!(s.try_assign(&node_id).await.unwrap().is_some());
    // 9.0 on 4 cpus = 2.25/cpu > 2.0 -> rejected.
    let mut req = hb(4096);
    req.load_avg = 9.0;
    req.cpu_count = 4;
    s.heartbeat(&node_id, &req).await.unwrap();
    assert!(
        s.try_assign(&node_id).await.unwrap().is_none(),
        "load above the per-cpu ceiling must block assignment"
    );
    // Legacy node: cpu_count = 0 -> assume 1 cpu; load 2.5 > 2.0 -> rejected.
    let mut req = hb(4096);
    req.load_avg = 2.5;
    req.cpu_count = 0;
    s.heartbeat(&node_id, &req).await.unwrap();
    assert!(
        s.try_assign(&node_id).await.unwrap().is_none(),
        "legacy cpu_count=0 must assume 1 cpu and still gate"
    );
}

/// Plan 6.10: the eligibility mirror surfaces the same resource
/// pressure reasons the scheduler gates on.
#[tokio::test]
async fn eligibility_reports_resource_pressure_reasons() {
    let (s, node_id) = fresh().await;
    let task_id = s
        .create_task(&CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            repository: "r".into(),
            prompt: "p".into(),
            adapter: "mock".into(),
            requested_node_id: Some(node_id.clone()),
            timeout_secs: None,
            validation_command: None,
            base_commit: None,
            ..Default::default()
        })
        .await
        .unwrap()
        .id;
    let mut req = hb(4096);
    req.free_memory_mb = 512; // < 1024 floor
    req.load_avg = 9.0; // 9/4 > 2.0/cpu
    req.cpu_count = 4;
    s.heartbeat(&node_id, &req).await.unwrap();
    let elig = s.task_eligibility(&task_id).await.unwrap().unwrap();
    let reasons: Vec<String> = elig.nodes.iter().flat_map(|n| n.reasons.clone()).collect();
    assert!(
        reasons.iter().any(|r| r.contains("low host memory")),
        "expected a low host memory reason, got {reasons:?}"
    );
    assert!(
        reasons.iter().any(|r| r.contains("high load")),
        "expected a high load reason, got {reasons:?}"
    );
}

/// Plan 2.5 (#204): the heartbeat persists per-repository attach state
/// and `get_node` surfaces it; the next heartbeat replaces the picture
/// (a healed repo goes `invalid` → `ready`, a dropped repo disappears).
#[tokio::test]
async fn heartbeat_persists_repo_attach_states() {
    use agentgrid_common::RepoAttachView;
    let (s, node_id) = fresh().await;
    let mut req = hb(4096);
    req.repo_states = vec![
        RepoAttachView {
            name: "web".into(),
            state: "ready".into(),
            error: "".into(),
        },
        RepoAttachView {
            name: "broken".into(),
            state: "invalid".into(),
            error: "clone failed: auth".into(),
        },
    ];
    s.heartbeat(&node_id, &req).await.unwrap();
    let n = s.get_node(&node_id).await.unwrap().expect("node");
    assert_eq!(n.repo_states.len(), 2);
    let broken = n.repo_states.iter().find(|r| r.name == "broken").unwrap();
    assert_eq!(broken.state, "invalid");
    assert_eq!(broken.error, "clone failed: auth");
    // Next heartbeat replaces the whole picture.
    let mut req = hb(4096);
    req.repo_states = vec![RepoAttachView {
        name: "broken".into(),
        state: "ready".into(),
        error: "".into(),
    }];
    s.heartbeat(&node_id, &req).await.unwrap();
    let n = s.get_node(&node_id).await.unwrap().expect("node");
    assert_eq!(n.repo_states.len(), 1);
    assert_eq!(n.repo_states[0].state, "ready");
    // And list_nodes carries the states too.
    let all = s.list_nodes(None, None).await.unwrap();
    let n = all.iter().find(|x| x.id == node_id).unwrap();
    assert_eq!(n.repo_states.len(), 1);
}

/// ADR 0029: the node reports how many of its local adapter-env entries are
/// plain values versus gateway-delivered capabilities, and the panel reads
/// it off the node. The distinction that matters is `None` vs `Some(0/0)`:
/// a node that never reported must not look like a migrated one.
#[tokio::test]
async fn heartbeat_persists_adapter_env_delivery() {
    use agentgrid_common::AdapterEnvDelivery;
    let (s, node_id) = fresh().await;

    // A fresh node has never reported it.
    let n = s.get_node(&node_id).await.unwrap().expect("node");
    assert_eq!(n.adapter_env_delivery, None, "unreported, not clean");

    let mut req = hb(4096);
    req.adapter_env_delivery = Some(AdapterEnvDelivery {
        plain: 2,
        gateway: 1,
        exchange: 0,
    });
    s.heartbeat(&node_id, &req).await.unwrap();
    let n = s.get_node(&node_id).await.unwrap().expect("node");
    assert_eq!(
        n.adapter_env_delivery,
        Some(AdapterEnvDelivery {
            plain: 2,
            gateway: 1,
            exchange: 0
        })
    );
    // list_nodes carries it too — the panel reads that route.
    let all = s.list_nodes(None, None).await.unwrap();
    let n = all.iter().find(|x| x.id == node_id).unwrap();
    assert_eq!(n.adapter_env_delivery.map(|d| d.plain), Some(2));
    // `exchange` is a third category, not a synonym for `gateway`: the panel
    // reports the two apart because a capability and a real token are
    // different promises. If the store dropped it, every exchanged entry
    // would read as an injected one.
    assert_eq!(n.adapter_env_delivery.map(|d| d.exchange), Some(0));

    // Migrated: plain 0 with gateway > 0 is the "nothing to do" state and
    // must stay distinguishable from never-reported.
    let mut req = hb(4096);
    req.adapter_env_delivery = Some(AdapterEnvDelivery {
        plain: 0,
        gateway: 3,
        exchange: 1,
    });
    s.heartbeat(&node_id, &req).await.unwrap();
    let n = s.get_node(&node_id).await.unwrap().expect("node");
    assert_eq!(
        n.adapter_env_delivery,
        Some(AdapterEnvDelivery {
            plain: 0,
            gateway: 3,
            exchange: 1
        })
    );
    let n = s.get_node(&node_id).await.unwrap().expect("node");
    assert_eq!(
        n.adapter_env_delivery.map(|d| d.exchange),
        Some(1),
        "the exchange count must survive the heartbeat round trip"
    );

    // A node downgraded to a binary that does not send the field goes back
    // to "not reported": the information is gone, and stale counts would
    // read as a clean node.
    let mut req = hb(4096);
    req.adapter_env_delivery = None;
    s.heartbeat(&node_id, &req).await.unwrap();
    let n = s.get_node(&node_id).await.unwrap().expect("node");
    assert_eq!(n.adapter_env_delivery, None);
}

/// Reachability (ADR 0026 observed + ADR 0012 claimed). Both columns are
/// NULL-able for the same reason `adapter_env_delivery` is: "nobody has
/// told us" must stay distinguishable from a real negative report.
#[tokio::test]
async fn heartbeat_persists_reachability() {
    let (s, node_id) = fresh().await;

    // No heartbeat yet: neither fact is known, and 0 hops would be a
    // claim this row cannot make.
    let n = s.get_node(&node_id).await.unwrap().expect("node");
    assert_eq!(n.relay_hops, None);
    assert_eq!(n.egress_proxy, None);

    // A direct, proxy-less beat: the observation is 0 hops, the claim is
    // "no proxy". Both are real answers, not absences.
    let mut req = hb(4096);
    req.relay_hops = Some(0);
    req.egress_proxy = Some(false);
    s.heartbeat(&node_id, &req).await.unwrap();
    let n = s.get_node(&node_id).await.unwrap().expect("node");
    assert_eq!(n.relay_hops, Some(0), "0 hops is an observation");
    assert_eq!(n.egress_proxy, Some(false));

    // Relayed through two hops, dialling through the egress pool.
    let mut req = hb(4096);
    req.relay_hops = Some(2);
    req.egress_proxy = Some(true);
    s.heartbeat(&node_id, &req).await.unwrap();
    // list_nodes carries both — the panel reads that route, and a column
    // added only to `row_to_node_view` would read as None here.
    let all = s.list_nodes(None, None).await.unwrap();
    let n = all.iter().find(|x| x.id == node_id).expect("listed");
    assert_eq!(n.relay_hops, Some(2));
    assert_eq!(n.egress_proxy, Some(true));

    // A node downgraded to a binary that does not send `egress_proxy`
    // returns to "never said" — stale "via proxy" would be a lie about the
    // current path. `relay_hops` cannot go back to NULL: it is the control
    // plane's own observation and every beat carries one.
    let mut req = hb(4096);
    req.relay_hops = Some(0);
    req.egress_proxy = None;
    s.heartbeat(&node_id, &req).await.unwrap();
    let n = s.get_node(&node_id).await.unwrap().expect("node");
    assert_eq!(n.relay_hops, Some(0));
    assert_eq!(n.egress_proxy, None);
}

/// A corrupt blob must degrade to "not reported", never fail a listing:
/// the column is written by a node that could be a different version.
#[tokio::test]
async fn a_corrupt_delivery_blob_does_not_break_the_node_list() {
    let (s, node_id) = fresh().await;
    s.write_one(
        sqlx::query("UPDATE nodes SET adapter_env_delivery = ? WHERE id = ?")
            .bind("not json")
            .bind(&node_id),
    )
    .await
    .unwrap();
    let all = s.list_nodes(None, None).await.unwrap();
    let n = all.iter().find(|x| x.id == node_id).expect("node listed");
    assert_eq!(n.adapter_env_delivery, None);
}

#[tokio::test]
async fn update_pause_covers_new_nodes_and_preserves_manual_drains() {
    let (s, first) = fresh().await;
    s.heartbeat(&first, &hb(4096)).await.unwrap();
    let task = CreateTaskRequest {
        repository: "r".into(),
        prompt: "p".into(),
        adapter: "mock".into(),
        ..Default::default()
    };
    s.create_task(&task).await.unwrap();
    let running = s.try_assign(&first).await.unwrap().unwrap();
    assert!(s.update_pause("a", true).await.unwrap());
    assert!(s.update_pause("a", true).await.unwrap());
    assert!(!s.update_pause("b", true).await.unwrap());
    assert!(!s.update_pause("b", false).await.unwrap());
    assert!(s.update_pending().await.unwrap());
    assert_eq!(
        s.unacked_assignments(&first).await.unwrap()[0].attempt_id,
        running.attempt_id
    );
    let (token, _) = s.create_enrollment_token().await.unwrap();
    let second = s
        .enroll_node(&EnrollRequest {
            token,
            name: "second".into(),
            adapters: vec!["mock".into()],
            repositories: vec!["*".into()],
            max_concurrency: 4,
            agent_version: "t".into(),
            protocol_version: None,
            permission_interception: "none".into(),
            public_key: None,
        })
        .await
        .unwrap()
        .unwrap()
        .node_id;
    let mut beat = hb(4096);
    beat.name = "second".into();
    s.heartbeat(&second, &beat).await.unwrap();
    s.create_task(&task).await.unwrap();
    assert!(s.try_assign(&first).await.unwrap().is_none());
    assert!(s.try_assign(&second).await.unwrap().is_none());
    s.set_node_drained(&first, true).await.unwrap();
    assert!(s.update_pause("a", false).await.unwrap());
    assert!(s.try_assign(&first).await.unwrap().is_none());
    assert!(s.try_assign(&second).await.unwrap().is_some());
    assert!(s.update_pause("a", true).await.unwrap());
    sqlx::query("UPDATE update_pause SET expires_at=0")
        .execute(&s.pool)
        .await
        .unwrap();
    assert!(!s.update_pending().await.unwrap());
    assert!(s.update_pause("b", true).await.unwrap());
    assert!(!s.update_pause("a", false).await.unwrap());
}
