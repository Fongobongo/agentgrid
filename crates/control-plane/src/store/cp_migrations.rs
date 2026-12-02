//! Durable control-plane migration jobs. The SSH work happens outside this
//! module; here we only persist the audit trail and state transitions.

use super::now_iso;
use crate::Store;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use sqlx::Row;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MigrationState {
    Running,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
pub struct MigrationHost {
    pub host: String,
    pub name: String,
    pub node_id: Option<String>,
    pub node_status: Option<String>,
    /// `node_install` (enrolled/provisioned node) or `env` (AG_REMOTE_*).
    pub source: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CpMigration {
    pub id: String,
    pub host: String,
    pub name: String,
    pub mode: String,
    pub server_url: String,
    pub state: MigrationState,
    pub steps: Vec<String>,
    pub error: Option<String>,
    pub started_at: String,
    pub finished_at: Option<String>,
}

fn from_row(r: &sqlx::sqlite::SqliteRow) -> CpMigration {
    let state: String = r.try_get("state").unwrap_or_default();
    CpMigration {
        id: r.try_get("id").unwrap_or_default(),
        host: r.try_get("host").unwrap_or_default(),
        name: r.try_get("name").unwrap_or_default(),
        mode: r.try_get("mode").unwrap_or_default(),
        server_url: r.try_get("server_url").unwrap_or_default(),
        state: match state.as_str() {
            "succeeded" => MigrationState::Succeeded,
            "failed" => MigrationState::Failed,
            _ => MigrationState::Running,
        },
        steps: serde_json::from_str(
            &r.try_get::<String, _>("steps")
                .unwrap_or_else(|_| "[]".into()),
        )
        .unwrap_or_default(),
        error: r.try_get("error").ok().flatten(),
        started_at: r.try_get("started_at").unwrap_or_default(),
        finished_at: r.try_get("finished_at").ok().flatten(),
    }
}

impl Store {
    /// Hosts the panel may offer: every host we successfully provisioned a
    /// node on, plus the node it enrolled as (if any). We never accept an
    /// arbitrary host from the browser — that would turn the migration button
    /// into a remote shell on any address.
    pub async fn list_migration_hosts(&self) -> Result<Vec<MigrationHost>> {
        let rows = sqlx::query(
            "SELECT DISTINCT i.host AS host, i.name AS name, n.id AS node_id, n.status AS node_status \
             FROM node_installs i \
             LEFT JOIN nodes n ON n.name = i.name \
             ORDER BY i.host, i.name",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|r| MigrationHost {
                host: r.try_get("host").unwrap_or_default(),
                name: r.try_get("name").unwrap_or_default(),
                node_id: r.try_get("node_id").ok().flatten(),
                node_status: r.try_get("node_status").ok().flatten(),
                source: "node_install".into(),
            })
            .collect())
    }

    pub async fn create_cp_migration(
        &self,
        id: &str,
        host: &str,
        name: &str,
        mode: &str,
        server_url: &str,
    ) -> Result<CpMigration> {
        let now = now_iso();
        self.write_one(
            sqlx::query(
                "INSERT INTO cp_migrations (id, host, name, mode, server_url, state, steps, started_at) \
                 VALUES (?, ?, ?, ?, ?, 'running', '[]', ?)",
            )
            .bind(id)
            .bind(host)
            .bind(name)
            .bind(mode)
            .bind(server_url)
            .bind(&now),
        )
        .await?;
        Ok(CpMigration {
            id: id.to_string(),
            host: host.to_string(),
            name: name.to_string(),
            mode: mode.to_string(),
            server_url: server_url.to_string(),
            state: MigrationState::Running,
            steps: vec![],
            error: None,
            started_at: now,
            finished_at: None,
        })
    }

    /// Append one completed step. Returns false if another job finished this
    /// migration concurrently (a stopped job must not resurrect itself).
    pub async fn append_cp_migration_step(&self, id: &str, step: &str) -> Result<bool> {
        let row = sqlx::query("SELECT steps FROM cp_migrations WHERE id = ? AND state = 'running'")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        let Some(row) = row else { return Ok(false) };
        let mut steps: Vec<String> = serde_json::from_str(
            &row.try_get::<String, _>("steps")
                .unwrap_or_else(|_| "[]".into()),
        )
        .unwrap_or_default();
        steps.push(step.to_string());
        self.write_one(
            sqlx::query("UPDATE cp_migrations SET steps = ? WHERE id = ? AND state = 'running'")
                .bind(serde_json::to_string(&steps)?)
                .bind(id),
        )
        .await?;
        Ok(true)
    }

    pub async fn finish_cp_migration(&self, id: &str, ok: bool, error: Option<&str>) -> Result<()> {
        let state = if ok { "succeeded" } else { "failed" };
        self.write_one(
            sqlx::query(
                "UPDATE cp_migrations SET state = ?, error = ?, finished_at = ? WHERE id = ?",
            )
            .bind(state)
            .bind(error)
            .bind(now_iso())
            .bind(id),
        )
        .await?;
        Ok(())
    }

    pub async fn show_cp_migration(&self, id: &str) -> Result<Option<CpMigration>> {
        let row = sqlx::query("SELECT * FROM cp_migrations WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.as_ref().map(from_row))
    }

    pub async fn list_cp_migrations(&self) -> Result<Vec<CpMigration>> {
        let rows = sqlx::query("SELECT * FROM cp_migrations ORDER BY started_at DESC LIMIT 20")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.iter().map(from_row).collect())
    }

    /// One migration at a time: two CPs sharing one database is the exact
    /// failure this feature exists to avoid.
    pub async fn cp_migration_in_flight(&self) -> Result<bool> {
        Ok(sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM cp_migrations WHERE state = 'running'",
        )
        .fetch_one(&self.pool)
        .await?
            > 0)
    }
}
