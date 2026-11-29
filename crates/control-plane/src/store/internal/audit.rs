//! Audit trail storage. Every domain writes audit rows through this module;
//! it is lower than any one domain so that e.g. opencode-profile expiry can
//! record an audit event without depending on the node module.

use super::{now_iso, AuditEvent, Store};
use anyhow::Result;
use sqlx::Row;
use uuid::Uuid;

fn audit_from_row(r: &sqlx::sqlite::SqliteRow) -> AuditEvent {
    AuditEvent {
        id: r.try_get("id").unwrap_or_default(),
        actor_type: r.try_get("actor_type").unwrap_or_default(),
        actor_id: r.try_get("actor_id").ok(),
        action: r.try_get("action").unwrap_or_default(),
        subject: r.try_get("subject").ok(),
        payload: r.try_get("payload").ok(),
        created_at: r.try_get("created_at").unwrap_or_default(),
    }
}

impl Store {
    pub async fn audit(
        &self,
        actor_type: &str,
        actor_id: Option<&str>,
        action: &str,
        subject: Option<&str>,
        payload: Option<&str>,
    ) -> Result<()> {
        let mut tx = self.write_txn().await?;
        self.audit_tx(&mut tx, actor_type, actor_id, action, subject, payload)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn audit_tx(
        &self,
        tx: &mut sqlx::SqliteConnection,
        actor_type: &str,
        actor_id: Option<&str>,
        action: &str,
        subject: Option<&str>,
        payload: Option<&str>,
    ) -> Result<()> {
        let id = Uuid::new_v4().to_string();
        let now = now_iso();
        sqlx::query(
            "INSERT INTO audit_events (id, actor_type, actor_id, action, subject, payload, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(actor_type)
        .bind(actor_id)
        .bind(action)
        .bind(subject)
        .bind(payload)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        Ok(())
    }

    /// Most-recent audit events (newest first), optionally filtered by action.
    /// Keyset cursor `(before_created_at, before_id)` pages further back in
    /// time: rows strictly older than the pair, mirroring the tasks/nodes
    /// pagination (which pages forward with `after_*`).
    pub async fn list_audit(
        &self,
        action: Option<&str>,
        before: Option<(String, String)>,
        limit: i64,
    ) -> Result<Vec<AuditEvent>> {
        // sqlx 0.9 requires static SQL literals (no runtime-built strings);
        // the four combinations are spelled out explicitly below. All data
        // still travels through bound parameters.
        let rows = match (action, before) {
            (Some(a), Some((c, i))) => {
                sqlx::query(
                    "SELECT id, actor_type, actor_id, action, subject, payload, created_at \
                     FROM audit_events WHERE action = ? \
                     AND (created_at < ? OR (created_at = ? AND id < ?)) \
                     ORDER BY created_at DESC, id DESC LIMIT ?",
                )
                .bind(a)
                .bind(&c)
                .bind(&c)
                .bind(&i)
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
            }
            (Some(a), None) => {
                sqlx::query(
                    "SELECT id, actor_type, actor_id, action, subject, payload, created_at \
                     FROM audit_events WHERE action = ? ORDER BY created_at DESC, id DESC LIMIT ?",
                )
                .bind(a)
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
            }
            (None, Some((c, i))) => {
                sqlx::query(
                    "SELECT id, actor_type, actor_id, action, subject, payload, created_at \
                     FROM audit_events WHERE created_at < ? OR (created_at = ? AND id < ?) \
                     ORDER BY created_at DESC, id DESC LIMIT ?",
                )
                .bind(&c)
                .bind(&c)
                .bind(&i)
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
            }
            (None, None) => {
                sqlx::query(
                    "SELECT id, actor_type, actor_id, action, subject, payload, created_at \
                     FROM audit_events ORDER BY created_at DESC, id DESC LIMIT ?",
                )
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
            }
        };
        Ok(rows.iter().map(audit_from_row).collect())
    }
}
