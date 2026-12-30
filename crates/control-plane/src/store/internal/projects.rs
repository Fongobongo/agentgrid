//! Project selection for chat work: one global default plus per-Telegram-chat
//! overrides. Repository names refer to the existing `repositories` registry.

use std::collections::BTreeMap;

use anyhow::Result;

use super::Store;

impl Store {
    pub async fn project_plans(
        &self,
        repository: &str,
    ) -> Result<Option<agentgrid_common::plans::ProjectPlans>> {
        let row: Option<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT id || ':' || plan_version, plan_manual, plan_scan FROM repositories WHERE name=?")
            .bind(repository).fetch_optional(&self.pool).await?;
        row.map(|(revision, manual, scan)| {
            Ok(agentgrid_common::plans::ProjectPlans {
                revision,
                manual: serde_json::from_str(&manual)?,
                scan: scan.map(|s| serde_json::from_str(&s)).transpose()?,
            })
        })
        .transpose()
    }

    pub async fn update_project_plans(
        &self,
        repository: &str,
        plans: &agentgrid_common::plans::ProjectPlans,
    ) -> Result<bool> {
        // Compare both repository identity and version. A late scan cannot
        // overwrite a manual edit, a newer report or a recreated project.
        let scan = plans.scan.as_ref().map(serde_json::to_string).transpose()?;
        let manual = serde_json::to_string(&plans.manual)?;
        Ok(self.write_one(sqlx::query("UPDATE repositories SET plan_manual=?, plan_scan=?, plan_version=plan_version+1
            WHERE name=? AND (id || ':' || plan_version)=? AND (? IS NULL OR plan_manual=?)")
            .bind(&manual).bind(&scan).bind(repository).bind(&plans.revision).bind(&scan).bind(&manual))
            .await?.rows_affected()==1)
    }

    pub async fn project_push_settings(&self, repository: &str) -> Result<Option<(String, String)>> {
        Ok(sqlx::query_as("SELECT push_mode, push_approval FROM repositories WHERE name=?")
            .bind(repository).fetch_optional(&self.pool).await?)
    }

    pub async fn set_project_push_settings(&self, repository: &str, mode: &str, approval: &str) -> Result<bool> {
        Ok(self.write_one(sqlx::query("UPDATE repositories SET push_mode=?, push_approval=? WHERE name=?")
            .bind(mode).bind(approval).bind(repository)).await?.rows_affected() == 1)
    }

    pub async fn project_push_mode(&self, repository: &str) -> Result<Option<String>> {
        Ok(
            sqlx::query_scalar("SELECT push_mode FROM repositories WHERE name=?")
                .bind(repository)
                .fetch_optional(&self.pool)
                .await?,
        )
    }

    pub async fn set_project_push_mode(&self, repository: &str, mode: &str) -> Result<bool> {
        anyhow::ensure!(
            matches!(mode, "default" | "branch" | "off"),
            "invalid push mode"
        );
        Ok(self
            .write_one(
                sqlx::query("UPDATE repositories SET push_mode=? WHERE name=?")
                    .bind(mode)
                    .bind(repository),
            )
            .await?
            .rows_affected()
            == 1)
    }

    /// Languages the node must provide for this project's agents.
    pub async fn project_toolchains(&self, repository: &str) -> Result<Vec<String>> {
        let rows: Vec<(String,)> = sqlx::query_as(
            "SELECT language FROM project_toolchains WHERE repository = ? ORDER BY language",
        )
        .bind(repository)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|r| r.0).collect())
    }

    pub async fn set_project_toolchains(&self, repository: &str, languages: &[String]) -> Result<()> {
        const ALLOWED: &[&str] = &["rust", "node", "python", "go", "java", "ruby", "dotnet"];
        let mut unique = Vec::new();
        for lang in languages {
            let lang = lang.trim().to_lowercase();
            if !ALLOWED.contains(&lang.as_str()) {
                anyhow::bail!("unsupported toolchain '{lang}'");
            }
            if !unique.contains(&lang) {
                unique.push(lang);
            }
        }
        let mut tx = self.write_txn().await?;
        sqlx::query("DELETE FROM project_toolchains WHERE repository = ?")
            .bind(repository)
            .execute(&mut *tx)
            .await?;
        for lang in &unique {
            sqlx::query(
                "INSERT INTO project_toolchains (repository, language) VALUES (?, ?)",
            )
            .bind(repository)
            .bind(lang)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Model explicitly bound to a project role (`front`, `brain`, `worker`,
    /// or a specialized role name). None = not configured.
    pub async fn project_model(&self, repository: &str, role: &str) -> Result<Option<i64>> {
        let row: Option<(i64,)> = sqlx::query_as(
            "SELECT model_id FROM project_agent_models WHERE repository = ? AND role = ?",
        )
        .bind(repository)
        .bind(role.trim().to_lowercase())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| r.0))
    }

    pub async fn all_project_models(&self, repository: &str) -> Result<BTreeMap<String, i64>> {
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT role, model_id FROM project_agent_models WHERE repository = ? ORDER BY role",
        )
        .bind(repository)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    pub async fn set_project_model(
        &self,
        repository: &str,
        role: &str,
        model_id: Option<i64>,
    ) -> Result<()> {
        let role = role.trim().to_lowercase();
        if role.is_empty() {
            anyhow::bail!("role must not be empty");
        }
        if let Some(id) = model_id {
            if self.model_catalog_entry(id).await?.is_none() {
                anyhow::bail!("unknown catalog model {id}");
            }
            self.write_one(
                sqlx::query(
                    "INSERT INTO project_agent_models (repository, role, model_id) VALUES (?, ?, ?) \
                     ON CONFLICT(repository, role) DO UPDATE SET model_id = excluded.model_id",
                )
                .bind(repository)
                .bind(&role)
                .bind(id),
            )
            .await?;
        } else {
            self.write_one(
                sqlx::query(
                    "DELETE FROM project_agent_models WHERE repository = ? AND role = ?",
                )
                .bind(repository)
                .bind(&role),
            )
            .await?;
        }
        Ok(())
    }

    /// Effective model for a project role: explicit project binding, then the
    /// global role selection, then the front (input) model. This is what makes
    /// a new project usable before the operator configures every agent.
    pub async fn effective_model_id(&self, repository: &str, role: &str) -> Result<Option<i64>> {
        if let Some(id) = self.project_model(repository, role).await? {
            return Ok(Some(id));
        }
        let sel = self.model_catalog_selection().await?;
        let chosen = match role.trim().to_lowercase().as_str() {
            "front" => sel.front_id,
            "brain" => sel.brain_id,
            "worker" => sel.worker_id,
            _ => None,
        };
        Ok(chosen.or(sel.front_id))
    }

    /// Project-specific system prompt. Empty means the CP default profile.
    pub async fn project_prompt(&self, repository: &str) -> Result<String> {
        let row: Option<(String,)> = sqlx::query_as(
            "SELECT system_prompt FROM project_environments WHERE repository = ?",
        )
        .bind(repository)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| r.0).unwrap_or_default())
    }

    pub async fn set_project_prompt(&self, repository: &str, prompt: &str) -> Result<()> {
        self.write_one(
            sqlx::query(
                "INSERT INTO project_environments (repository, env_json, system_prompt, updated_at) \
                 VALUES (?, '{}', ?, ?) ON CONFLICT(repository) DO UPDATE SET \
                 system_prompt = excluded.system_prompt, updated_at = excluded.updated_at",
            )
            .bind(repository)
            .bind(prompt)
            .bind(super::now_iso()),
        )
        .await?;
        Ok(())
    }

    /// Non-secret environment for a project. Injected into every task whose
    /// repository matches, without overriding an explicit per-task value.
    pub async fn project_environment(&self, repository: &str) -> Result<BTreeMap<String, String>> {
        let row: Option<(String,)> = sqlx::query_as(
            "SELECT env_json FROM project_environments WHERE repository = ?",
        )
        .bind(repository)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row
            .and_then(|r| serde_json::from_str(&r.0).ok())
            .unwrap_or_default())
    }

    pub async fn set_project_environment(
        &self,
        repository: &str,
        env: &BTreeMap<String, String>,
    ) -> Result<()> {
        self.write_one(
            sqlx::query(
                "INSERT INTO project_environments (repository, env_json, updated_at) \
                 VALUES (?, ?, ?) ON CONFLICT(repository) DO UPDATE SET \
                 env_json = excluded.env_json, updated_at = excluded.updated_at",
            )
            .bind(repository)
            .bind(serde_json::to_string(env)?)
            .bind(super::now_iso()),
        )
        .await?;
        Ok(())
    }

    pub async fn clear_project_environment(&self, repository: &str) -> Result<()> {
        self.write_one(
            sqlx::query("DELETE FROM project_environments WHERE repository = ?")
                .bind(repository),
        )
        .await?;
        Ok(())
    }

    pub async fn project_selection(&self) -> Result<String> {
        let row: Option<(String,)> = sqlx::query_as(
            "SELECT repository FROM project_selection WHERE id = 1",
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| r.0).unwrap_or_default())
    }

    pub async fn set_project_selection(&self, repository: &str) -> Result<()> {
        self.write_one(
            sqlx::query(
                "INSERT INTO project_selection (id, repository) VALUES (1, ?) \
                 ON CONFLICT(id) DO UPDATE SET repository = excluded.repository",
            )
            .bind(repository),
        )
        .await?;
        Ok(())
    }

    pub async fn telegram_chat_project(&self, chat_id: i64) -> Result<Option<String>> {
        let row: Option<(String,)> = sqlx::query_as(
            "SELECT repository FROM telegram_chat_projects WHERE chat_id = ?",
        )
        .bind(chat_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| r.0))
    }

    pub async fn set_telegram_chat_project(
        &self,
        chat_id: i64,
        repository: &str,
    ) -> Result<()> {
        self.write_one(
            sqlx::query(
                "INSERT INTO telegram_chat_projects (chat_id, repository, updated_at) \
                 VALUES (?, ?, ?) \
                 ON CONFLICT(chat_id) DO UPDATE SET \
                    repository = excluded.repository, updated_at = excluded.updated_at",
            )
            .bind(chat_id)
            .bind(repository)
            .bind(super::now_iso()),
        )
        .await?;
        Ok(())
    }

    pub async fn repository_exists(&self, name: &str) -> Result<bool> {
        let row: Option<(i64,)> =
            sqlx::query_as("SELECT 1 FROM repositories WHERE name = ?")
                .bind(name)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.is_some())
    }
}
