//! Project selection for chat work: one global default plus per-Telegram-chat
//! overrides. Repository names refer to the existing `repositories` registry.

use std::collections::BTreeMap;

use anyhow::Result;

use super::Store;

impl Store {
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
