//! Per-role model fallback chains (Stage 21). A chain belongs to a role —
//! `front`, `brain`, `worker`, or a specialized role name — so every agent
//! running under it gets the same failover policy. The CP rotates to the next
//! entry when a task with remaining retry budget fails.

use super::{now_iso, Store};
use super::model_catalog::CatalogEntry;
use anyhow::Result;
use sqlx::Row;
use std::collections::BTreeMap;

fn decode(v: &str) -> Vec<i64> {
    serde_json::from_str::<Vec<i64>>(v).unwrap_or_default()
}

/// Keep provider identity intact: DSH stores provider/model after a retry and
/// the gateway sends `ag-provider/model` initially. Shared by fallback
/// advancement and by runtime-failure attribution so both see the same model.
fn model_matches_entry(model: &str, entry: &CatalogEntry) -> bool {
    model == entry.model
        || model == format!("agentgrid-{}/{}", entry.id, entry.model)
        || model.split_once('/').is_some_and(|(provider, id)| {
            id == entry.model
                && (provider == entry.provider
                    || provider.strip_prefix("ag-") == Some(entry.provider.as_str()))
        })
}

impl Store {
    /// Replace a role's ordered chain. Unknown, disabled or unprobed entries
    /// are rejected so a fallback cannot make a failing agent worse.
    pub async fn set_role_fallbacks(&self, role: &str, ids: &[i64]) -> Result<()> {
        let role = role.trim().to_lowercase();
        if role.is_empty() || role.len() > 64 {
            anyhow::bail!("role must be 1..64 characters");
        }
        let mut unique = Vec::new();
        for id in ids {
            let entry = self
                .model_catalog_entry(*id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("unknown catalog model {id}"))?;
            if !entry.enabled || entry.probe_status != "ok" {
                anyhow::bail!("model {id} is not enabled and probe-verified");
            }
            if !unique.contains(id) {
                unique.push(*id);
            }
        }
        let now = now_iso();
        self.write_one(
            sqlx::query(
                "INSERT INTO role_model_fallbacks (role, model_ids_json, created_at) \
                 VALUES (?, ?, ?) ON CONFLICT(role) DO UPDATE SET \
                 model_ids_json = excluded.model_ids_json",
            )
            .bind(&role)
            .bind(serde_json::to_string(&unique)?)
            .bind(&now),
        )
        .await?;
        Ok(())
    }

    pub async fn clear_role_fallbacks(&self, role: &str) -> Result<()> {
        self.write_one(
            sqlx::query("DELETE FROM role_model_fallbacks WHERE role = ?")
                .bind(role.trim().to_lowercase()),
        )
        .await?;
        Ok(())
    }

    pub async fn role_fallbacks(&self, role: &str) -> Result<Vec<i64>> {
        // Share the model chain without giving merge tasks intake scheduling
        // priority or turning the integrator into a text-only assignment.
        let role = if matches!(role, "merge-front" | "verify-front") { "front" } else { role };
        let row = sqlx::query("SELECT model_ids_json FROM role_model_fallbacks WHERE role = ?")
            .bind(role.trim().to_lowercase())
            .fetch_optional(&self.pool)
            .await?;
        Ok(row
            .and_then(|r| r.try_get::<String, _>("model_ids_json").ok())
            .as_deref()
            .map(decode)
            .unwrap_or_default())
    }

    pub async fn all_role_fallbacks(&self) -> Result<BTreeMap<String, Vec<i64>>> {
        let rows = sqlx::query("SELECT role, model_ids_json FROM role_model_fallbacks ORDER BY role")
            .fetch_all(&self.pool)
            .await?;
        let mut out = BTreeMap::new();
        for r in rows {
            let role: String = r.try_get("role")?;
            let ids: String = r.try_get("model_ids_json")?;
            out.insert(role, decode(&ids));
        }
        Ok(out)
    }

    /// Before an auto-retry, move the task to the next model in its role's
    /// chain. Returns a short description for the audit note when it did.
    pub async fn rotate_task_model(
        &self,
        task_id: &str,
        tx: &mut sqlx::SqliteConnection,
    ) -> Result<Option<String>> {
        self.rotate_to_model(task_id, tx, None).await
    }

    pub(crate) async fn rotate_to_model(
        &self,
        task_id: &str,
        tx: &mut sqlx::SqliteConnection,
        selected: Option<CatalogEntry>,
    ) -> Result<Option<String>> {
        let row = sqlx::query(
            "SELECT fallback_role, adapter, prompt, repository, opencode_override, \
                    adapter_env_overrides FROM tasks WHERE id = ?",
        )
        .bind(task_id)
        .fetch_one(&mut *tx)
        .await?;
        let role: Option<String> = row.try_get("fallback_role")?;
        let Some(role) = role else {
            return Ok(None);
        };
        let adapter: String = row.try_get("adapter")?;
        let prompt: String = row.try_get("prompt")?;
        let repository: String = row.try_get("repository")?;
        let mut override_json: Option<String> = row.try_get("opencode_override")?;
        let mut env_json: String = row
            .try_get::<String, _>("adapter_env_overrides")
            .unwrap_or_else(|_| "{}".into());

        let mut req = agentgrid_common::CreateTaskRequest::new(prompt, repository, &adapter);
        req.opencode_override = override_json
            .as_deref()
            .and_then(|s| serde_json::from_str::<agentgrid_common::OpencodeOverride>(s).ok());
        req.adapter_env_overrides = serde_json::from_str(&env_json).unwrap_or_default();

        let catalog_chat = req
            .opencode_override
            .as_ref()
            .and_then(|o| o.catalog_scope())
            .is_some();
        let current = req
            .opencode_override
            .as_ref()
            .and_then(|o| o.model.as_deref())
            .or_else(|| {
                req.adapter_env_overrides
                    .iter()
                    .find(|(k, _)| k.contains("MODEL"))
                    .map(|(_, v)| v.as_str())
            });
        let entry = match selected {
            Some(entry) => Some(entry),
            None => self.next_fallback(&role, current, &adapter).await?,
        };
        let Some(entry) = entry else {
            return Ok(None);
        };
        // Clear the failed model so apply_catalog_entry can replace it.
        req.adapter_env_overrides
            .retain(|k, _| !k.contains("MODEL"));
        if catalog_chat {
            // Replace the endpoint, model and small_model together.
            req.opencode_override = Some(entry.opencode_chat_override());
        } else {
            if let Some(o) = req.opencode_override.as_mut() {
                o.model = None;
            }
            self.apply_catalog_entry(&entry, &mut req).await?;
        }
        override_json = req
            .opencode_override
            .as_ref()
            .map(|o| serde_json::to_string(o).unwrap_or_default());
        env_json = serde_json::to_string(&req.adapter_env_overrides)?;
        sqlx::query(
            "UPDATE tasks SET opencode_override = ?, adapter_env_overrides = ? WHERE id = ?",
        )
        .bind(override_json)
        .bind(&env_json)
        .bind(task_id)
        .execute(&mut *tx)
        .await?;
        Ok(Some(format!("{} ({})", entry.label, entry.model)))
    }

    /// Advance in configured order. If the primary is outside the chain,
    /// start at its head. Wrap only after all later candidates are exhausted.
    /// Used by `complete_attempt` before it re-queues a task.
    pub async fn next_fallback(
        &self,
        role: &str,
        current_model: Option<&str>,
        adapter: &str,
    ) -> Result<Option<CatalogEntry>> {
        self.next_eligible_fallback(role, current_model, adapter, false, &[]).await
    }

    pub(crate) async fn next_eligible_fallback(
        &self,
        role: &str,
        current_model: Option<&str>,
        adapter: &str,
        free_only: bool,
        tried: &[String],
    ) -> Result<Option<CatalogEntry>> {
        let mut first = None;
        let mut passed_current = false;
        for id in self.role_fallbacks(role).await? {
            let Some(entry) = self.model_catalog_entry(id).await? else {
                continue;
            };
            let is_current = current_model
                .is_some_and(|model| model_matches_entry(model, &entry));
            if is_current {
                passed_current = true;
            } else if (!free_only || entry.tier == "free")
                && !tried.iter().any(|model| model_matches_entry(model, &entry))
                && entry.enabled
                && entry.probe_status == "ok"
                && !self
                    .route_is_blocked(adapter, &entry.provider, &entry.model, &entry.base_url)
                    .await?
            {
                if passed_current {
                    return Ok(Some(entry));
                }
                first.get_or_insert(entry);
            }
        }
        Ok(first)
    }

    /// Only reconsider explicit throttling after the adapter cooldown. Failed
    /// auth, disabled entries and unconfigured providers stay out of recovery.
    pub(crate) async fn throttled_fallbacks(
        &self,
        role: &str,
        adapter: &str,
        current: Option<&str>,
        tried: &[String],
    ) -> Result<Vec<i64>> {
        let mut ids = Vec::new();
        for id in self.role_fallbacks(role).await? {
            let Some(entry) = self.model_catalog_entry(id).await? else { continue };
            let reason = entry.probe_error.as_deref().unwrap_or("").to_ascii_lowercase();
            if entry.enabled && entry.tier == "free" && entry.probe_status == "error"
                && (reason.starts_with("runtime provider rate limited:")
                    || reason.starts_with("http status client error (429 ")
                    || reason.starts_with("http 429"))
                && !current.is_some_and(|model| model_matches_entry(model, &entry))
                && !tried.iter().any(|model| model_matches_entry(model, &entry))
                && !self.route_is_blocked(adapter, &entry.provider, &entry.model, &entry.base_url).await?
            {
                ids.push(id);
            }
        }
        Ok(ids)
    }

    /// The model an attempt actually used, before `rotate_task_model` rewrites
    /// the task for its retry. Callers must capture this before rotation.
    pub(crate) async fn task_current_model(
        &self,
        task_id: &str,
        tx: &mut sqlx::SqliteConnection,
    ) -> Result<Option<String>> {
        let row = sqlx::query(
            "SELECT opencode_override, adapter_env_overrides FROM tasks WHERE id = ?",
        )
        .bind(task_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let override_model: Option<String> = row
            .try_get::<Option<String>, _>("opencode_override")
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str::<agentgrid_common::OpencodeOverride>(&s).ok())
            .and_then(|o| o.model);
        if override_model.is_some() {
            return Ok(override_model);
        }
        let env_json: String = row
            .try_get::<String, _>("adapter_env_overrides")
            .unwrap_or_else(|_| "{}".into());
        let env: BTreeMap<String, String> =
            serde_json::from_str(&env_json).unwrap_or_default();
        Ok(env
            .iter()
            .find(|(k, _)| k.contains("MODEL"))
            .map(|(_, v)| v.clone()))
    }

    /// Resolve the catalog entry behind a model string with the same identity
    /// rules as fallback advancement. Used to attribute real task failures.
    pub(crate) async fn catalog_entry_for_model(
        &self,
        model: &str,
    ) -> Result<Option<CatalogEntry>> {
        for entry in self.list_model_catalog().await? {
            if model_matches_entry(model, &entry) {
                return Ok(Some(entry));
            }
        }
        Ok(None)
    }
}
