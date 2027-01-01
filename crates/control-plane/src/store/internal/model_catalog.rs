//! Operator-managed model catalog: paid and free entries with provider, base
//! URL, write-only token and model id, plus the global role selection.
//!
//! Tokens are stored encrypted (see `internal/telegram_secret.rs`) and the
//! public view never carries them — only a boolean and a four-character tail.
//! Selection ids are plain integers; deleting an entry clears the pointers.

use agentgrid_common::CreateTaskRequest;
use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::Store;

#[derive(Debug, Clone)]
pub struct CatalogEntry {
    pub id: i64,
    pub tier: String,
    pub provider: String,
    pub base_url: String,
    pub token: String,
    pub model: String,
    pub label: String,
    pub enabled: bool,
    pub status: String,
    pub retired_reason: Option<String>,
    pub retired_at: Option<String>,
    pub last_checked_at: Option<String>,
    pub last_check_error: Option<String>,
    /// Consecutive failed daily checks/probes; three retire the entry.
    pub probe_failures: i64,
    pub probe_status: String,
    pub probe_error: Option<String>,
    pub probe_latency_ms: Option<i64>,
    pub probed_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl CatalogEntry {
    /// OpenCode needs a registered provider, even for an OpenAI-compatible
    /// endpoint. Keep the upstream model ID intact (it may contain slashes).
    pub fn opencode_chat_override(&self) -> agentgrid_common::OpencodeOverride {
        let provider = format!("agentgrid-{}", self.id);
        let model = format!("{provider}/{}", self.model);
        let mut options = serde_json::json!({"baseURL": self.base_url.trim_end_matches('/')});
        if !self.token.is_empty() {
            options["apiKey"] = serde_json::json!("{env:AGENTGRID_CATALOG_API_KEY}");
        }
        agentgrid_common::OpencodeOverride {
            model: Some(model.clone()),
            small_model: Some(model),
            config: Some(serde_json::json!({
                "provider": {
                    (provider): {
                        "npm": "@ai-sdk/openai-compatible",
                        "name": self.provider,
                        "options": options,
                        "models": { (self.model.clone()): { "name": self.model } }
                    }
                }
            })),
        }
    }

    pub fn public_view(&self, token: Option<&str>) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "tier": self.tier,
            "provider": self.provider,
            "base_url": self.base_url,
            "token_set": !self.token.is_empty(),
            "token_tail": token.unwrap_or_default().chars().rev().take(4)
                .collect::<Vec<_>>().into_iter().rev().collect::<String>(),
            "model": self.model,
            "label": self.label,
            "enabled": self.enabled,
            "status": self.status,
            "retired_reason": self.retired_reason,
            "retired_at": self.retired_at,
            "last_checked_at": self.last_checked_at,
            "last_check_error": self.last_check_error,
            "probe_failures": self.probe_failures,
            "probe_status": self.probe_status,
            "probe_error": self.probe_error,
            "probe_latency_ms": self.probe_latency_ms,
            "probed_at": self.probed_at,
            "created_at": self.created_at,
            "updated_at": self.updated_at,
        })
    }

    /// Provider env keys. Known providers map to their conventional adapter
    /// keys; any other provider gets a unique, sanitised key pair so that
    /// several gateway entries can coexist without overwriting each other's
    /// sealed credential.
    pub fn env_keys(&self) -> (String, String, String) {
        let p = self.provider.trim().to_ascii_lowercase();
        let known = match p.as_str() {
            "anthropic" => Some(("ANTHROPIC_API_KEY", "ANTHROPIC_BASE_URL", "ANTHROPIC_MODEL")),
            "openai" | "openrouter" | "azure" => {
                Some(("OPENAI_API_KEY", "OPENAI_BASE_URL", "OPENAI_MODEL"))
            }
            "deepseek" => Some(("DEEPSEEK_API_KEY", "DEEPSEEK_BASE_URL", "DEEPSEEK_MODEL")),
            "google" | "gemini" => Some(("GEMINI_API_KEY", "GEMINI_BASE_URL", "GEMINI_MODEL")),
            "nvidia" => Some(("NVIDIA_API_KEY", "NVIDIA_BASE_URL", "NVIDIA_MODEL")),
            _ => None,
        };
        if let Some((k, b, m)) = known {
            return (k.into(), b.into(), m.into());
        }
        let stem: String = self
            .provider
            .trim()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect();
        let stem = stem.trim_matches('_');
        (
            format!("{stem}_API_KEY"),
            format!("{stem}_BASE_URL"),
            format!("{stem}_MODEL"),
        )
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CatalogSelection {
    pub front_id: Option<i64>,
    pub brain_id: Option<i64>,
    pub worker_id: Option<i64>,
}

impl CatalogSelection {
    pub fn get(&self, role: &str) -> Option<i64> {
        match role {
            "front" => self.front_id,
            "brain" => self.brain_id,
            "worker" => self.worker_id,
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckSettings {
    pub check_free: bool,
    pub check_paid: bool,
    pub probe_daily: bool,
    pub route_retry_limit: u32,
    pub assembly_step_limit: u32,
}

#[derive(Debug, Default, Deserialize)]
pub struct CheckSettingsPatch {
    pub check_free: Option<bool>,
    pub check_paid: Option<bool>,
    pub probe_daily: Option<bool>,
    pub route_retry_limit: Option<u32>,
    pub assembly_step_limit: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
pub struct CatalogEntryPatch {
    pub tier: Option<String>,
    pub provider: Option<String>,
    pub base_url: Option<String>,
    /// `Some("")` clears the token; `None` keeps the stored ciphertext.
    pub token: Option<String>,
    pub model: Option<String>,
    pub label: Option<String>,
    pub enabled: Option<bool>,
}

#[derive(sqlx::FromRow)]
struct CatalogRow {
    id: i64,
    tier: String,
    provider: String,
    base_url: String,
    token: String,
    model: String,
    label: String,
    enabled: i64,
    status: String,
    retired_reason: Option<String>,
    retired_at: Option<String>,
    last_checked_at: Option<String>,
    last_check_error: Option<String>,
    probe_failures: i64,
    probe_status: String,
    probe_error: Option<String>,
    probe_latency_ms: Option<i64>,
    probed_at: Option<String>,
    created_at: String,
    updated_at: String,
}

impl From<CatalogRow> for CatalogEntry {
    fn from(r: CatalogRow) -> Self {
        Self {
            id: r.id,
            tier: r.tier,
            provider: r.provider,
            base_url: r.base_url,
            token: r.token,
            model: r.model,
            label: r.label,
            enabled: r.enabled != 0,
            status: r.status,
            retired_reason: r.retired_reason,
            retired_at: r.retired_at,
            last_checked_at: r.last_checked_at,
            last_check_error: r.last_check_error,
            probe_failures: r.probe_failures,
            probe_status: r.probe_status,
            probe_error: r.probe_error,
            probe_latency_ms: r.probe_latency_ms,
            probed_at: r.probed_at,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

impl Store {
    pub async fn list_model_catalog(&self) -> Result<Vec<CatalogEntry>> {
        let rows: Vec<CatalogRow> = sqlx::query_as(
            "SELECT id, tier, provider, base_url, token, model, label, enabled, \
             status, retired_reason, retired_at, last_checked_at, last_check_error, \
             probe_failures, probe_status, probe_error, probe_latency_ms, probed_at, \
             created_at, updated_at FROM model_catalog ORDER BY tier, id",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    pub async fn model_catalog_entry(&self, id: i64) -> Result<Option<CatalogEntry>> {
        let row: Option<CatalogRow> = sqlx::query_as(
            "SELECT id, tier, provider, base_url, token, model, label, enabled, \
             status, retired_reason, retired_at, last_checked_at, last_check_error, \
             probe_failures, probe_status, probe_error, probe_latency_ms, probed_at, \
             created_at, updated_at FROM model_catalog WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Into::into))
    }

    pub async fn upsert_model_catalog(
        &self,
        id: Option<i64>,
        patch: CatalogEntryPatch,
    ) -> Result<i64> {
        let now = super::now_iso();
        let clean = |s: String| s.trim().to_string();
        match id {
            Some(id) => {
                let cur = self
                    .model_catalog_entry(id)
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("catalog entry {id} not found"))?;
                let next = CatalogEntry {
                    id,
                    tier: patch.tier.map(clean).unwrap_or(cur.tier),
                    provider: patch.provider.map(clean).unwrap_or(cur.provider),
                    base_url: patch.base_url.map(clean).unwrap_or(cur.base_url),
                    token: patch.token.map(clean).unwrap_or(cur.token),
                    model: patch.model.map(clean).unwrap_or(cur.model),
                    label: patch.label.map(clean).unwrap_or(cur.label),
                    enabled: patch.enabled.unwrap_or(cur.enabled),
                    // Any operator edit invalidates the previous probe result.
                    status: "active".into(),
                    retired_reason: None,
                    retired_at: None,
                    last_checked_at: None,
                    last_check_error: None,
                    probe_failures: 0,
                    probe_status: "untested".into(),
                    probe_error: None,
                    probe_latency_ms: None,
                    probed_at: None,
                    created_at: cur.created_at,
                    updated_at: now,
                };
                self.write_one(
                    sqlx::query(
                        "UPDATE model_catalog SET tier=?, provider=?, base_url=?, token=?, \
                         model=?, label=?, enabled=?, updated_at=? WHERE id=?",
                    )
                    .bind(&next.tier)
                    .bind(&next.provider)
                    .bind(&next.base_url)
                    .bind(&next.token)
                    .bind(&next.model)
                    .bind(&next.label)
                    .bind(next.enabled as i64)
                    .bind(&next.updated_at)
                    .bind(id),
                )
                .await?;
                Ok(id)
            }
            None => {
                let r = self
                    .write_one(
                        sqlx::query(
                            "INSERT INTO model_catalog \
                             (tier, provider, base_url, token, model, label, enabled, created_at, updated_at) \
                             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                        )
                        .bind(clean(patch.tier.unwrap_or_else(|| "free".into())))
                        .bind(clean(patch.provider.unwrap_or_default()))
                        .bind(clean(patch.base_url.unwrap_or_default()))
                        .bind(clean(patch.token.unwrap_or_default()))
                        .bind(clean(patch.model.unwrap_or_default()))
                        .bind(clean(patch.label.unwrap_or_default()))
                        .bind(patch.enabled.unwrap_or(true) as i64)
                        .bind(&now)
                        .bind(&now),
                    )
                    .await?;
                Ok(r.last_insert_rowid())
            }
        }
    }

    pub async fn delete_model_catalog(&self, id: i64) -> Result<bool> {
        let mut tx = self.write_txn().await?;
        let r = sqlx::query("DELETE FROM model_catalog WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        if r.rows_affected() > 0 {
            sqlx::query(
                "UPDATE model_catalog_selection SET \
                 front_id = CASE WHEN front_id = ? THEN NULL ELSE front_id END, \
                 brain_id = CASE WHEN brain_id = ? THEN NULL ELSE brain_id END, \
                 worker_id = CASE WHEN worker_id = ? THEN NULL ELSE worker_id END \
                 WHERE id = 1",
            )
            .bind(id)
            .bind(id)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(r.rows_affected() > 0)
    }

    pub async fn model_catalog_selection(&self) -> Result<CatalogSelection> {
        let row: Option<(Option<i64>, Option<i64>, Option<i64>)> = sqlx::query_as(
            "SELECT front_id, brain_id, worker_id FROM model_catalog_selection WHERE id = 1",
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row
            .map(|(front_id, brain_id, worker_id)| CatalogSelection {
                front_id,
                brain_id,
                worker_id,
            })
            .unwrap_or_default())
    }

    pub async fn set_model_catalog_selection(&self, sel: &CatalogSelection) -> Result<()> {
        self.write_one(
            sqlx::query(
                "INSERT INTO model_catalog_selection (id, front_id, brain_id, worker_id) \
                 VALUES (1, ?, ?, ?) \
                 ON CONFLICT(id) DO UPDATE SET \
                    front_id = excluded.front_id, \
                    brain_id = excluded.brain_id, \
                    worker_id = excluded.worker_id",
            )
            .bind(sel.front_id)
            .bind(sel.brain_id)
            .bind(sel.worker_id),
        )
        .await?;
        Ok(())
    }

    /// Fill a task's model/base URL from its role's catalog selection. Explicit
    /// per-task choices always win; this only supplies missing fields. The
    /// provider token is delivered separately through sealed adapter-env rows
    /// when the catalog entry is saved (`routes/internal/model_catalog.rs`).
    pub async fn apply_model_default(&self, req: &mut CreateTaskRequest) -> Result<()> {
        // Assembly intake and planning must never inherit the worker's
        // provider, even when their own primary selection is missing.
        let entry = match req.fallback_role.as_deref() {
            Some(role @ ("front" | "brain" | "merge-front" | "verify-front")) => {
                let role = if matches!(role, "merge-front" | "verify-front") { "front" } else { role };
                let selection = self.model_catalog_selection().await?;
                let primary = selection.get(role).or(selection.front_id);
                if let Some(id) = primary {
                    self.model_catalog_entry(id).await?.filter(|e| e.enabled && e.probe_status == "ok")
                } else {
                    self.next_fallback(role, None, &req.adapter).await?
                }
            }
            _ => self.selected_model("worker").await?,
        };
        let Some(entry) = entry else {
            return Ok(());
        };
        self.apply_catalog_entry(&entry, req).await
    }

    /// Apply one catalog entry's model/base URL as per-task overrides. The
    /// provider token is not copied here — it already travels in the sealed
    /// adapter-env channel when the catalog entry is saved.
    pub async fn apply_catalog_entry(
        &self,
        entry: &CatalogEntry,
        req: &mut CreateTaskRequest,
    ) -> Result<()> {
        let (_, base_key, _) = entry.env_keys();
        let model_key = agentgrid_common::model_env_key(&req.adapter);
        let explicit_model = req
            .adapter_env_overrides
            .keys()
            .any(|k| k.contains("MODEL"))
            || req
                .opencode_override
                .as_ref()
                .is_some_and(|o| o.model.is_some());
        if !explicit_model {
            if req.adapter.starts_with("opencode") {
                let o = req.opencode_override.get_or_insert_with(Default::default);
                if o.model.is_none() {
                    o.model = Some(entry.model.clone());
                }
            } else {
                req.adapter_env_overrides.insert(
                    model_key.to_string(),
                    Self::catalog_model_for_adapter(entry, &req.adapter),
                );
            }
        }
        if !entry.base_url.is_empty() && !req.adapter_env_overrides.contains_key(&base_key) {
            req.adapter_env_overrides
                .insert(base_key.clone(), entry.base_url.clone());
        }
        Ok(())
    }

    fn catalog_model_for_adapter(entry: &CatalogEntry, adapter: &str) -> String {
        if matches!(adapter, "omp" | "pi" | "dsh" | "codex" | "aider") {
            format!("{}/{}", entry.provider, entry.model)
        } else {
            entry.model.clone()
        }
    }

    /// Resolve a role to its selected catalog entry. Only enabled entries
    /// whose functional probe succeeded are usable as role defaults.
    pub async fn selected_model(&self, role: &str) -> Result<Option<CatalogEntry>> {
        let sel = self.model_catalog_selection().await?;
        let Some(id) = sel.get(role) else {
            return Ok(None);
        };
        let entry = self.model_catalog_entry(id).await?;
        Ok(entry.filter(|e| e.enabled && e.probe_status == "ok"))
    }

    /// Mark a probe result. A transport failure is recorded as `error` but
    /// never retires the entry — only a successful provider answer that does
    /// not list the model does that.
    pub async fn record_model_check(&self, id: i64, error: Option<&str>) -> Result<()> {
        self.write_one(
            sqlx::query(
                "UPDATE model_catalog SET last_checked_at = ?, last_check_error = ? WHERE id = ?",
            )
            .bind(super::now_iso())
            .bind(error)
            .bind(id),
        )
        .await?;
        Ok(())
    }

    pub async fn retire_model(&self, id: i64, reason: &str) -> Result<()> {
        let now = super::now_iso();
        self.write_one(
            sqlx::query(
                "UPDATE model_catalog SET status = 'retired', retired_reason = ?, \
                 retired_at = ?, last_checked_at = ?, last_check_error = NULL WHERE id = ?",
            )
            .bind(reason)
            .bind(&now)
            .bind(&now)
            .bind(id),
        )
        .await?;
        self.clear_selection_for(id).await?;
        Ok(())
    }

    /// A role must never keep pointing at a model that failed a probe.
    pub async fn clear_selection_for(&self, id: i64) -> Result<()> {
        self.write_one(
            sqlx::query(
                "UPDATE model_catalog_selection SET \
                 front_id = CASE WHEN front_id = ? THEN NULL ELSE front_id END, \
                 brain_id = CASE WHEN brain_id = ? THEN NULL ELSE brain_id END, \
                 worker_id = CASE WHEN worker_id = ? THEN NULL ELSE worker_id END \
                 WHERE id = 1",
            )
            .bind(id)
            .bind(id)
            .bind(id),
        )
        .await?;
        Ok(())
    }

    pub async fn reactivate_model(&self, id: i64) -> Result<()> {
        self.write_one(
            sqlx::query(
                "UPDATE model_catalog SET status = 'active', retired_reason = NULL, \
                 retired_at = NULL, last_check_error = NULL, probe_failures = 0, \
                 last_checked_at = ? WHERE id = ?",
            )
            .bind(super::now_iso())
            .bind(id),
        )
        .await?;
        Ok(())
    }

    pub async fn check_settings(&self) -> Result<CheckSettings> {
        let row: Option<(i64, i64, i64, u32, u32)> = sqlx::query_as(
            "SELECT check_free, check_paid, probe_daily, route_retry_limit, assembly_step_limit \
             FROM model_catalog_check_settings WHERE id = 1",
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(match row {
            Some((f, p, d, route_retry_limit, assembly_step_limit)) => CheckSettings {
                assembly_step_limit,
                route_retry_limit,
                check_free: f != 0,
                check_paid: p != 0,
                probe_daily: d != 0,
            },
            None => CheckSettings {
                route_retry_limit: 0,
                assembly_step_limit: 0,
                check_free: true,
                check_paid: false,
                probe_daily: true,
            },
        })
    }

    pub async fn set_check_settings(&self, patch: CheckSettingsPatch) -> Result<CheckSettings> {
        let cur = self.check_settings().await?;
        let next = CheckSettings {
            assembly_step_limit: patch.assembly_step_limit.unwrap_or(cur.assembly_step_limit),
            route_retry_limit: patch.route_retry_limit.unwrap_or(cur.route_retry_limit),
            check_free: patch.check_free.unwrap_or(cur.check_free),
            check_paid: patch.check_paid.unwrap_or(cur.check_paid),
            probe_daily: patch.probe_daily.unwrap_or(cur.probe_daily),
        };
        self.write_one(
            sqlx::query(
                "INSERT INTO model_catalog_check_settings (id, check_free, check_paid, probe_daily, route_retry_limit, assembly_step_limit) \
                 VALUES (1, ?, ?, ?, ?, ?) \
                 ON CONFLICT(id) DO UPDATE SET \
                    check_free = excluded.check_free, \
                    check_paid = excluded.check_paid, \
                    probe_daily = excluded.probe_daily, route_retry_limit = excluded.route_retry_limit, \
                    assembly_step_limit = excluded.assembly_step_limit",
            )
            .bind(next.check_free as i64)
            .bind(next.check_paid as i64)
            .bind(next.probe_daily as i64)
            .bind(next.route_retry_limit)
            .bind(next.assembly_step_limit),
        )
        .await?;
        Ok(next)
    }

    /// Record an inference probe. Only daily probes (`enforce`) count toward
    /// retirement: three consecutive failures remove the model from the lists.
    pub async fn record_probe(
        &self,
        id: i64,
        ok: bool,
        error: Option<&str>,
        latency_ms: i64,
        enforce: bool,
    ) -> Result<bool> {
        // Manual probes report status but must not advance the retirement
        // counter; only daily probes (`enforce`) count toward three strikes.
        let failures = if ok {
            0
        } else if enforce {
            self.model_catalog_entry(id)
                .await?
                .map(|e| e.probe_failures + 1)
                .unwrap_or(1)
        } else {
            self.model_catalog_entry(id)
                .await?
                .map(|e| e.probe_failures)
                .unwrap_or(0)
        };
        self.write_one(
            sqlx::query(
                "UPDATE model_catalog SET probe_status = ?, probe_error = ?,                  probe_latency_ms = ?, probed_at = ?, probe_failures = ? WHERE id = ?",
            )
            .bind(if ok { "ok" } else { "error" })
            .bind(error)
            .bind(latency_ms)
            .bind(super::now_iso())
            .bind(failures)
            .bind(id),
        )
        .await?;
        if ok {
            if self
                .model_catalog_entry(id)
                .await?
                .is_some_and(|e| e.status == "retired")
            {
                self.reactivate_model(id).await?;
            }
        } else if enforce && failures >= 3 {
            let reason = format!(
                "retired after 3 consecutive failed probes (last: {})",
                error.unwrap_or("unknown error")
            );
            self.retire_model(id, &reason).await?;
            return Ok(true);
        }
        Ok(false)
    }

    /// A real task (not the daily probe) failed because the provider rejected
    /// the adapter's request with 401/429. Mark the entry unusable now so
    /// `next_fallback` and role selection skip it, and count it toward the
    /// same three-strike retirement as failed checks/probes. A later
    /// successful daily probe reactivates it, so this is not permanent.
    pub async fn record_runtime_failure(&self, id: i64, reason: &str) -> Result<bool> {
        let Some(entry) = self.model_catalog_entry(id).await? else {
            return Ok(false);
        };
        let failures = entry.probe_failures + 1;
        self.write_one(
            sqlx::query(
                "UPDATE model_catalog SET probe_status = 'error', probe_error = ?, \
                 probe_failures = ?, probed_at = ? WHERE id = ?",
            )
            .bind(reason.chars().take(500).collect::<String>())
            .bind(failures)
            .bind(super::now_iso())
            .bind(id),
        )
        .await?;
        if failures >= 3 {
            self.retire_model(
                id,
                &format!("retired after 3 consecutive runtime provider failures: {reason}"),
            )
            .await?;
            return Ok(true);
        }
        Ok(false)
    }

    /// A model missing from the provider's /models list is deferred, not
    /// removed immediately: three consecutive misses retire it.
    pub async fn record_check_failure(&self, id: i64, reason: &str) -> Result<bool> {
        let failures = self
            .model_catalog_entry(id)
            .await?
            .map(|e| e.probe_failures + 1)
            .unwrap_or(1);
        self.write_one(
            sqlx::query(
                "UPDATE model_catalog SET probe_failures = ?, last_check_error = ? WHERE id = ?",
            )
            .bind(failures)
            .bind(reason)
            .bind(id),
        )
        .await?;
        if failures >= 3 {
            self.retire_model(
                id,
                &format!("retired after 3 consecutive failed checks: {reason}"),
            )
            .await?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub async fn upsert_discovered(
        &self,
        provider: &str,
        model_id: &str,
        base_url: &str,
        token: &str,
    ) -> Result<bool> {
        let existing: Option<(i64,)> = sqlx::query_as(
            "SELECT id FROM model_catalog_discovered WHERE provider = ? AND model_id = ?",
        )
        .bind(provider)
        .bind(model_id)
        .fetch_optional(&self.pool)
        .await?;
        let now = super::now_iso();
        if existing.is_some() {
            self.write_one(
                sqlx::query(
                    "UPDATE model_catalog_discovered SET last_seen_at = ?, base_url = ?, \
                     token = ? WHERE provider = ? AND model_id = ?",
                )
                .bind(&now)
                .bind(base_url)
                .bind(token)
                .bind(provider)
                .bind(model_id),
            )
            .await?;
            Ok(false)
        } else {
            self.write_one(
                sqlx::query(
                    "INSERT INTO model_catalog_discovered \
                     (provider, model_id, base_url, token, first_seen_at, last_seen_at) \
                     VALUES (?, ?, ?, ?, ?, ?)",
                )
                .bind(provider)
                .bind(model_id)
                .bind(base_url)
                .bind(token)
                .bind(&now)
                .bind(&now),
            )
            .await?;
            Ok(true)
        }
    }

    pub async fn list_discovered(&self) -> Result<Vec<DiscoveredModel>> {
        let rows: Vec<(i64, String, String, String, String, String, String)> = sqlx::query_as(
            "SELECT id, provider, model_id, base_url, token, first_seen_at, last_seen_at \
             FROM model_catalog_discovered ORDER BY first_seen_at DESC, id",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| DiscoveredModel {
                id: r.0,
                provider: r.1,
                model_id: r.2,
                base_url: r.3,
                token: r.4,
                first_seen_at: r.5,
                last_seen_at: r.6,
            })
            .collect())
    }

    pub async fn discovered_entry(&self, id: i64) -> Result<Option<DiscoveredModel>> {
        let row: Option<(i64, String, String, String, String, String, String)> = sqlx::query_as(
            "SELECT id, provider, model_id, base_url, token, first_seen_at, last_seen_at \
             FROM model_catalog_discovered WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| DiscoveredModel {
            id: r.0,
            provider: r.1,
            model_id: r.2,
            base_url: r.3,
            token: r.4,
            first_seen_at: r.5,
            last_seen_at: r.6,
        }))
    }

    pub async fn delete_discovered(&self, id: i64) -> Result<()> {
        self.write_one(sqlx::query("DELETE FROM model_catalog_discovered WHERE id = ?").bind(id))
            .await?;
        Ok(())
    }

    pub async fn start_check_run(&self) -> Result<i64> {
        let r = self
            .write_one(
                sqlx::query("INSERT INTO model_catalog_check_runs (started_at) VALUES (?)")
                    .bind(super::now_iso()),
            )
            .await?;
        Ok(r.last_insert_rowid())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn finish_check_run(
        &self,
        id: i64,
        checked: i64,
        available: i64,
        retired: i64,
        discovered: i64,
        failed: i64,
        probed: i64,
        probe_ok: i64,
        probe_failed: i64,
    ) -> Result<()> {
        self.write_one(
            sqlx::query(
                "UPDATE model_catalog_check_runs SET finished_at = ?, checked = ?, \
                 available = ?, retired = ?, discovered = ?, failed = ?, \
                 probed = ?, probe_ok = ?, probe_failed = ? WHERE id = ?",
            )
            .bind(super::now_iso())
            .bind(checked)
            .bind(available)
            .bind(retired)
            .bind(discovered)
            .bind(failed)
            .bind(probed)
            .bind(probe_ok)
            .bind(probe_failed)
            .bind(id),
        )
        .await?;
        Ok(())
    }

    pub async fn last_check_run(&self) -> Result<Option<serde_json::Value>> {
        let row: Option<(
            String,
            Option<String>,
            i64,
            i64,
            i64,
            i64,
            i64,
            i64,
            i64,
            i64,
        )> = sqlx::query_as(
            "SELECT started_at, finished_at, checked, available, retired, discovered, failed, \
             probed, probe_ok, probe_failed \
             FROM model_catalog_check_runs ORDER BY id DESC LIMIT 1",
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| {
            serde_json::json!({
                "started_at": r.0,
                "finished_at": r.1,
                "checked": r.2,
                "available": r.3,
                "retired": r.4,
                "discovered": r.5,
                "failed": r.6,
                "probed": r.7,
                "probe_ok": r.8,
                "probe_failed": r.9,
            })
        }))
    }
}

#[derive(Debug, Clone)]
pub struct DiscoveredModel {
    pub id: i64,
    pub provider: String,
    pub model_id: String,
    pub base_url: String,
    /// Encrypted with the same catalog AEAD; never returned in cleartext.
    pub token: String,
    pub first_seen_at: String,
    pub last_seen_at: String,
}

impl DiscoveredModel {
    pub fn public_view(&self, token: Option<&str>) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "provider": self.provider,
            "model_id": self.model_id,
            "base_url": self.base_url,
            "token_set": !self.token.is_empty(),
            "token_tail": token.unwrap_or_default().chars().rev().take(4)
                .collect::<Vec<_>>().into_iter().rev().collect::<String>(),
            "first_seen_at": self.first_seen_at,
            "last_seen_at": self.last_seen_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_view_has_no_token() {
        let e = CatalogEntry {
            id: 1,
            tier: "paid".into(),
            provider: "openai".into(),
            base_url: "https://api.openai.com/v1".into(),
            token: "v1.deadbeef".into(),
            model: "gpt-5".into(),
            label: String::new(),
            enabled: true,
            status: "active".into(),
            retired_reason: None,
            retired_at: None,
            last_checked_at: None,
            last_check_error: None,
            probe_failures: 0,
            probe_status: "untested".into(),
            probe_error: None,
            probe_latency_ms: None,
            probed_at: None,
            created_at: "now".into(),
            updated_at: "now".into(),
        };
        let v = e.public_view(Some("sk-abc123"));
        assert!(v.get("token").is_none());
        assert_eq!(v["token_set"], true);
        assert_eq!(v["token_tail"], "c123");
        assert_eq!(e.env_keys().0, "OPENAI_API_KEY");
    }
}
