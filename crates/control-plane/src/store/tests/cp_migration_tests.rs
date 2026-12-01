//! Control-plane migration job persistence tests.

use crate::store::{MigrationState, Store};
use uuid::Uuid;

async fn temp_store() -> Store {
    std::env::set_var("AGENTGRID_DISK_CRITICAL_MB", "0");
    let p = std::env::temp_dir().join(format!("ag-cpmig-{}.db", Uuid::new_v4()));
    let _ = std::fs::remove_file(&p);
    Store::open(p.to_str().unwrap()).await.unwrap()
}

#[tokio::test]
async fn migration_job_roundtrips_steps_and_terminal_state() {
    let s = temp_store().await;
    let id = "cpm-test-1";
    let job = s
        .create_cp_migration(
            id,
            "user@node-a",
            "node-a",
            "systemd",
            "https://cp.example.com",
        )
        .await
        .unwrap();
    assert_eq!(job.state, MigrationState::Running);
    assert!(s.cp_migration_in_flight().await.unwrap());

    assert!(s
        .append_cp_migration_step(id, "ssh host key verified")
        .await
        .unwrap());
    assert!(s
        .append_cp_migration_step(id, "database snapshot created")
        .await
        .unwrap());
    s.finish_cp_migration(id, true, None).await.unwrap();

    let got = s.show_cp_migration(id).await.unwrap().unwrap();
    assert_eq!(got.state, MigrationState::Succeeded);
    assert_eq!(
        got.steps,
        vec!["ssh host key verified", "database snapshot created"]
    );
    assert_eq!(got.server_url, "https://cp.example.com");
    assert!(!s.cp_migration_in_flight().await.unwrap());
    assert!(
        !s.append_cp_migration_step(id, "late step").await.unwrap(),
        "terminal job is frozen"
    );
    assert_eq!(s.list_cp_migrations().await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_job_left_running_by_a_restart_is_failed_not_stuck() {
    let path = std::env::temp_dir().join(format!("ag-cpmig-restart-{}.db", Uuid::new_v4()));
    let _ = std::fs::remove_file(&path);
    let p = path.to_str().unwrap();
    {
        let s = Store::open(p).await.unwrap();
        s.create_cp_migration(
            "cpm-restart",
            "root@h",
            "n",
            "systemd",
            "https://cp.example.com",
        )
        .await
        .unwrap();
        assert!(s.cp_migration_in_flight().await.unwrap());
    }
    let s = Store::open(p).await.unwrap();
    let job = s.show_cp_migration("cpm-restart").await.unwrap().unwrap();
    assert_eq!(job.state, MigrationState::Failed);
    assert!(!s.cp_migration_in_flight().await.unwrap());
}

#[tokio::test]
async fn host_list_comes_only_from_provisioned_hosts() {
    let s = temp_store().await;
    assert!(s.list_migration_hosts().await.unwrap().is_empty());
    sqlx::query(
        "INSERT INTO node_installs (id, host, name, state, steps, started_at) \
         VALUES (?, ?, ?, 'succeeded', '[]', ?)",
    )
    .bind("inst-1")
    .bind("root@10.0.0.5")
    .bind("node-1")
    .bind("2026-01-01T00:00:00Z")
    .execute(&s.pool)
    .await
    .unwrap();
    let hosts = s.list_migration_hosts().await.unwrap();
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0].host, "root@10.0.0.5");
    assert_eq!(hosts[0].name, "node-1");
    assert_eq!(hosts[0].node_id, None, "not enrolled yet");
}
