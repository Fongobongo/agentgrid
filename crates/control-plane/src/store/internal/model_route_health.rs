//! Health of a concrete `(adapter, provider, model, base_url)` route as
//! observed in real agent runs, not just in the daily endpoint probe.
//! A failing route is blocked for a short cooldown so fallback chains skip it;
//! the block expires on its own and the next attempt acts as the recheck.

use super::{iso_plus_secs, now_iso, Store};
use anyhow::Result;
use serde::Serialize;
use sqlx::Row;

/// Default block after a provider auth/rate-limit failure.
pub const DEFAULT_COOLDOWN_SECS: i64 = 15 * 60;
const MAX_ERROR_CHARS: usize = 500;

#[derive(Debug, Clone, Serialize)]
pub struct RouteHealth {
    pub id: i64,
    pub adapter: String,
    pub provider: String,
    pub model: String,
    pub base_url: String,
    pub adapter_probe_status: String,
    pub last_error: Option<String>,
    pub failures: i64,
    pub last_ok_at: Option<String>,
    pub last_error_at: Option<String>,
    pub blocked_until: Option<String>,
    pub cooldown_secs: i64,
    pub probe_latency_ms: Option<i64>,
    pub probed_at: Option<String>,
    pub updated_at: String,
}

impl RouteHealth {
    /// A block whose deadline has passed is not a block: the route is eligible
    /// again and the next task rechecks it for real.
    pub fn is_blocked(&self) -> bool {
        let Some(until) = &self.blocked_until else {
            return false;
        };
        until.as_str() > now_iso().as_str()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RouteError {
    pub id: i64,
    pub route_id: i64,
    pub kind: String,
    pub error: String,
    pub occurred_at: String,
}

fn row_health(row: &sqlx::sqlite::SqliteRow) -> RouteHealth {
    RouteHealth {
        id: row.try_get("id").unwrap_or_default(),
        adapter: row.try_get("adapter").unwrap_or_default(),
        provider: row.try_get("provider").unwrap_or_default(),
        model: row.try_get("model").unwrap_or_default(),
        base_url: row.try_get("base_url").unwrap_or_default(),
        adapter_probe_status: row.try_get("adapter_probe_status").unwrap_or_default(),
        last_error: row.try_get("last_error").ok().flatten(),
        failures: row.try_get("failures").unwrap_or_default(),
        last_ok_at: row.try_get("last_ok_at").ok().flatten(),
        last_error_at: row.try_get("last_error_at").ok().flatten(),
        blocked_until: row.try_get("blocked_until").ok().flatten(),
        cooldown_secs: row
            .try_get("cooldown_secs")
            .unwrap_or(DEFAULT_COOLDOWN_SECS),
        probe_latency_ms: row.try_get("probe_latency_ms").ok().flatten(),
        probed_at: row.try_get("probed_at").ok().flatten(),
        updated_at: row.try_get("updated_at").unwrap_or_default(),
    }
}

impl Store {
    /// List route health, clearing expired blocks first so the UI and the
    /// fallback chain agree on which routes are currently excluded.
    pub async fn list_route_health(&self) -> Result<Vec<RouteHealth>> {
        self.expire_route_blocks().await?;
        let rows = sqlx::query(
            "SELECT * FROM model_route_health ORDER BY adapter, provider, model, base_url",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(row_health).collect())
    }

    pub async fn route_health_errors(&self, id: i64, limit: i64) -> Result<Vec<RouteError>> {
        let rows = sqlx::query(
            "SELECT * FROM model_route_errors WHERE route_id = ? \
             ORDER BY occurred_at DESC, id DESC LIMIT ?",
        )
        .bind(id)
        .bind(limit.clamp(1, 50))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|row| RouteError {
                id: row.try_get("id").unwrap_or_default(),
                route_id: row.try_get("route_id").unwrap_or_default(),
                kind: row.try_get("kind").unwrap_or_default(),
                error: row.try_get("error").unwrap_or_default(),
                occurred_at: row.try_get("occurred_at").unwrap_or_default(),
            })
            .collect())
    }

    /// Turn expired blocks back into `untested` rows. Called before listing
    /// and by the daily model-check pass.
    pub async fn expire_route_blocks(&self) -> Result<u64> {
        let now = now_iso();
        let result = self
            .write_one(
                sqlx::query(
                    "UPDATE model_route_health SET blocked_until = NULL, \
                     adapter_probe_status = 'untested', updated_at = ? \
                     WHERE blocked_until IS NOT NULL AND blocked_until <= ?",
                )
                .bind(&now)
                .bind(&now),
            )
            .await?;
        Ok(result.rows_affected())
    }

    pub async fn route_is_blocked(
        &self,
        adapter: &str,
        provider: &str,
        model: &str,
        base_url: &str,
    ) -> Result<bool> {
        let row = sqlx::query(
            "SELECT blocked_until, cooldown_secs FROM model_route_health \
             WHERE adapter = ? AND provider = ? AND model = ? AND base_url = ?",
        )
        .bind(adapter)
        .bind(provider)
        .bind(model)
        .bind(base_url)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(false);
        };
        let until: Option<String> = row.try_get("blocked_until").ok().flatten();
        let expired = until
            .as_deref()
            .is_some_and(|value| value <= now_iso().as_str());
        Ok(until.is_some() && !expired)
    }

    /// Record one real-task outcome. `kind` is `auth`, `rate_limit`,
    /// `transport` or `other`; a failure starts a cooldown and appends to the
    /// bounded history. A success clears both and re-enables the route.
    pub async fn record_route_outcome(
        &self,
        adapter: &str,
        provider: &str,
        model: &str,
        base_url: &str,
        ok: bool,
        kind: Option<&str>,
        error: Option<&str>,
        latency_ms: i64,
    ) -> Result<()> {
        let now = now_iso();
        let mut tx = self.write_txn().await?;
        sqlx::query(
            "INSERT INTO model_route_health \
             (adapter, provider, model, base_url, adapter_probe_status, last_error, failures, \
              last_ok_at, last_error_at, blocked_until, cooldown_secs, probe_latency_ms, probed_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT(adapter, provider, model, base_url) DO UPDATE SET \
               adapter_probe_status = excluded.adapter_probe_status, \
               last_error = excluded.last_error, \
               failures = CASE WHEN excluded.adapter_probe_status = 'ok' THEN 0 \
                               ELSE model_route_health.failures + 1 END, \
               last_ok_at = COALESCE(excluded.last_ok_at, model_route_health.last_ok_at), \
               last_error_at = COALESCE(excluded.last_error_at, model_route_health.last_error_at), \
               blocked_until = excluded.blocked_until, \
               cooldown_secs = model_route_health.cooldown_secs, \
               probe_latency_ms = excluded.probe_latency_ms, \
               probed_at = excluded.probed_at, \
               updated_at = excluded.updated_at",
        )
        .bind(adapter)
        .bind(provider)
        .bind(model)
        .bind(base_url)
        .bind(if ok { "ok" } else { "error" })
        .bind(if ok { None } else { error.map(|e| e.chars().take(MAX_ERROR_CHARS).collect::<String>()) })
        .bind(if ok { 0_i64 } else { 1 })
        .bind(if ok { Some(&now) } else { None })
        .bind(if ok { None } else { Some(&now) })
        .bind(if ok {
            None
        } else {
            Some(iso_plus_secs(DEFAULT_COOLDOWN_SECS))
        })
        .bind(DEFAULT_COOLDOWN_SECS)
        .bind(latency_ms)
        .bind(&now)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        if !ok {
            let id: i64 = sqlx::query_scalar(
                "SELECT id FROM model_route_health \
                 WHERE adapter = ? AND provider = ? AND model = ? AND base_url = ?",
            )
            .bind(adapter)
            .bind(provider)
            .bind(model)
            .bind(base_url)
            .fetch_one(&mut *tx)
            .await?;
            // Bounded history: keep at most 25 entries per route.
            sqlx::query(
                "DELETE FROM model_route_errors WHERE route_id = ? AND id NOT IN \
                 (SELECT id FROM model_route_errors WHERE route_id = ? \
                  ORDER BY occurred_at DESC, id DESC LIMIT 25)",
            )
            .bind(id)
            .bind(id)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO model_route_errors (route_id, kind, error, occurred_at) \
                 VALUES (?, ?, ?, ?)",
            )
            .bind(id)
            .bind(kind.unwrap_or("other"))
            .bind(
                error
                    .unwrap_or("unknown error")
                    .chars()
                    .take(MAX_ERROR_CHARS)
                    .collect::<String>(),
            )
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Operator-initiated recheck: drop the block so the next task tries the
    /// route again. Does not erase the failure history.
    pub async fn recheck_route(&self, id: i64) -> Result<bool> {
        let result = self
            .write_one(
                sqlx::query(
                    "UPDATE model_route_health SET blocked_until = NULL, \
                     adapter_probe_status = 'untested', updated_at = ? WHERE id = ?",
                )
                .bind(now_iso())
                .bind(id),
            )
            .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn set_route_cooldown(&self, id: i64, secs: i64) -> Result<bool> {
        let secs = secs.clamp(30, 86400);
        let result = self
            .write_one(
                sqlx::query(
                    "UPDATE model_route_health SET cooldown_secs = ?, updated_at = ? WHERE id = ?",
                )
                .bind(secs)
                .bind(now_iso())
                .bind(id),
            )
            .await?;
        Ok(result.rows_affected() > 0)
    }
}
