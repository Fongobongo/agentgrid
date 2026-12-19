//! Repository registry. Extracted from `store.rs`.

use super::{now_iso, page_limit, Store, KEYSET_ORDER, KEYSET_PREDICATE};
use agentgrid_common::{CreateRepositoryRequest, RepositoryView};
use anyhow::Result;
use sqlx::Row;
use uuid::Uuid;

#[derive(Debug, Default)]
pub struct RepositoryPatch {
    pub name: Option<String>,
    pub git_url: Option<String>,
    pub default_branch: Option<String>,
    /// `Some` also allows clearing the command with `Some(String::new())`.
    pub validation_command: Option<String>,
}

impl Store {
    // ----- repositories (Stage 2.5) -----

    pub async fn create_repository(&self, req: &CreateRepositoryRequest) -> Result<RepositoryView> {
        let id = Uuid::new_v4().to_string();
        let now = now_iso();
        // Plan 6.9: structured requirements ride as JSON (NULL = none).
        // Validation happens at the route (400 on invalid); a corrupt blob
        // can only arrive out-of-band and degrades to None on read.
        let requirements = req
            .requirements
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        self.write_one(
            sqlx::query(
                "INSERT INTO repositories (id, name, git_url, default_branch, validation_command, created_at, requirements) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&id)
            .bind(&req.name)
            .bind(&req.git_url)
            .bind(&req.default_branch)
            .bind(&req.validation_command)
            .bind(&now)
            .bind(&requirements),
        )
        .await?;
        Ok(RepositoryView {
            id,
            name: req.name.clone(),
            git_url: req.git_url.clone(),
            default_branch: req.default_branch.clone(),
            validation_command: req.validation_command.clone(),
            created_at: now,
            requirements: req.requirements.clone(),
        })
    }

    pub async fn project_ids(&self) -> Result<std::collections::BTreeMap<String, String>> {
        let rows: Vec<(String, String)> = sqlx::query_as("SELECT name, id FROM repositories")
            .fetch_all(&self.pool).await?;
        Ok(rows.into_iter().collect())
    }

    pub async fn delete_repository(&self, id: &str) -> Result<bool> {
        let mut tx = self.write_txn().await?;
        let active: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM tasks WHERE repository = (SELECT name FROM repositories WHERE id = ?) AND status IN ('queued','assigned','running','validating')",
        ).bind(id).fetch_one(&mut *tx).await?;
        anyhow::ensure!(active == 0, "project has active tasks");
        // A newly registered project with the same name must not inherit
        // the deleted project's settings or chat selections.
        for statement in [
            "DELETE FROM project_environments WHERE repository = (SELECT name FROM repositories WHERE id = ?)",
            "DELETE FROM project_agent_models WHERE repository = (SELECT name FROM repositories WHERE id = ?)",
            "DELETE FROM project_toolchains WHERE repository = (SELECT name FROM repositories WHERE id = ?)",
            "DELETE FROM telegram_chat_projects WHERE repository = (SELECT name FROM repositories WHERE id = ?)",
            "UPDATE project_selection SET repository = '' WHERE repository = (SELECT name FROM repositories WHERE id = ?)",
        ] {
            sqlx::query(sqlx::AssertSqlSafe(statement)).bind(id).execute(&mut *tx).await?;
        }
        let result = sqlx::query("DELETE FROM repositories WHERE id = ?")
            .bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(result.rows_affected() != 0)
    }

    pub async fn update_repository(
        &self,
        id: &str,
        patch: RepositoryPatch,
    ) -> Result<Option<agentgrid_common::RepositoryView>> {
        // A failed UPDATE must not look like "no such repository" — 404 is
        // decided by the caller after reading the row, not by SQL ambiguity.
        self.write_one(
            sqlx::query(
                "UPDATE repositories SET name = COALESCE(?, name), \
                 git_url = COALESCE(?, git_url), \
                 default_branch = COALESCE(?, default_branch), \
                 validation_command = CASE WHEN ? = 1 THEN ? ELSE validation_command END \
                 WHERE id = ?",
            )
            .bind(patch.name.as_ref())
            .bind(patch.git_url.as_ref())
            .bind(patch.default_branch.as_ref())
            .bind(i64::from(patch.validation_command.is_some()))
            .bind(patch.validation_command.as_ref())
            .bind(id),
        )
        .await?;
        self.get_repository(id).await
    }

    pub async fn get_repository(
        &self,
        id: &str,
    ) -> Result<Option<agentgrid_common::RepositoryView>> {
        let row = sqlx::query(
            "SELECT id, name, git_url, default_branch, validation_command, created_at, requirements \
             FROM repositories WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| agentgrid_common::RepositoryView {
            id: r.try_get("id").unwrap_or_default(),
            name: r.try_get("name").unwrap_or_default(),
            git_url: r.try_get("git_url").unwrap_or_default(),
            default_branch: r.try_get("default_branch").unwrap_or_default(),
            validation_command: r.try_get("validation_command").ok().flatten(),
            created_at: r.try_get("created_at").unwrap_or_default(),
            requirements: r
                .try_get::<Option<String>, _>("requirements")
                .ok()
                .flatten()
                .and_then(|s| serde_json::from_str(&s).ok()),
        }))
    }

    pub async fn count_attempts(&self) -> Result<i64> {
        let row = sqlx::query("SELECT COUNT(*) AS c FROM attempts")
            .fetch_one(&self.pool)
            .await?;
        Ok(row.try_get::<i64, _>("c")?)
    }

    pub async fn list_repositories(
        &self,
        after: Option<(String, String)>,
        limit: Option<u64>,
    ) -> Result<Vec<RepositoryView>> {
        let limit = page_limit(limit);
        let mut sql = String::from(
            "SELECT id, name, git_url, default_branch, validation_command, created_at, requirements FROM repositories WHERE 1=1",
        );
        if after.is_some() {
            sql.push_str(KEYSET_PREDICATE);
        }
        sql.push_str(KEYSET_ORDER);
        // audited: clauses are compile-time constants; values are bound
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()));
        if let Some((created_at, id)) = &after {
            q = q.bind(created_at).bind(created_at).bind(id);
        }
        let rows = q.bind(limit).fetch_all(&self.pool).await?;
        Ok(rows
            .iter()
            .map(|r| RepositoryView {
                id: r.try_get("id").unwrap_or_default(),
                name: r.try_get("name").unwrap_or_default(),
                git_url: r.try_get("git_url").unwrap_or_default(),
                default_branch: r.try_get("default_branch").unwrap_or_default(),
                validation_command: r.try_get("validation_command").unwrap_or_default(),
                created_at: r.try_get("created_at").unwrap_or_default(),
                // Plan 6.9: corrupt/out-of-band blobs degrade to None —
                // a dashboard must never fail listing repositories.
                requirements: r
                    .try_get::<Option<String>, _>("requirements")
                    .ok()
                    .flatten()
                    .and_then(|s| serde_json::from_str(&s).ok()),
            })
            .collect())
    }
}
