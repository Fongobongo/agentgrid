//! Stateful multi-turn conversations. Extracted from `store.rs`.

use super::{now_iso, Store};
use anyhow::Result;
use sqlx::Row;
use uuid::Uuid;

impl Store {
    // ----- conversations (stateful multi-turn chat) -----

    pub async fn create_conversation(
        &self,
        adapter: &str,
        repository: &str,
    ) -> Result<agentgrid_common::Conversation> {
        let id = Uuid::new_v4().to_string();
        let now = now_iso();
        self.write_one(
            sqlx::query(
                "INSERT INTO conversations (id, adapter, repository, created_at) VALUES (?, ?, ?, ?)",
            )
            .bind(&id)
            .bind(adapter)
            .bind(repository)
            .bind(&now),
        )
        .await?;
        Ok(agentgrid_common::Conversation {
            id,
            adapter: adapter.to_string(),
            repository: repository.to_string(),
            created_at: now,
        })
    }

    /// Bind a catalog entry to a conversation (Telegram `/model` choice).
    pub async fn set_conversation_catalog(&self, id: &str, catalog_id: i64) -> Result<()> {
        self.write_one(
            sqlx::query("UPDATE conversations SET catalog_id = ? WHERE id = ?")
                .bind(catalog_id)
                .bind(id),
        )
        .await?;
        Ok(())
    }

    /// Clear a chat's model binding (back to the adapter default).
    pub async fn clear_conversation_catalog(&self, id: &str) -> Result<()> {
        self.write_one(
            sqlx::query("UPDATE conversations SET catalog_id = NULL WHERE id = ?")
                .bind(id),
        )
        .await?;
        Ok(())
    }

    /// Durable active session for a Telegram chat (survives gateway restart).
    pub async fn chat_conversation(&self, chat_id: i64) -> Result<Option<String>> {
        let row: Option<(String,)> = sqlx::query_as(
            "SELECT conversation_id FROM telegram_chat_conversation WHERE chat_id = ?",
        )
        .bind(chat_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| r.0))
    }

    pub async fn set_chat_conversation(&self, chat_id: i64, conversation_id: &str) -> Result<()> {
        self.write_one(
            sqlx::query(
                "INSERT INTO telegram_chat_conversation (chat_id, conversation_id) VALUES (?, ?) \
                 ON CONFLICT(chat_id) DO UPDATE SET conversation_id = excluded.conversation_id",
            )
            .bind(chat_id)
            .bind(conversation_id),
        )
        .await?;
        Ok(())
    }

    pub async fn clear_chat_conversation(&self, chat_id: i64) -> Result<()> {
        self.write_one(
            sqlx::query("DELETE FROM telegram_chat_conversation WHERE chat_id = ?")
                .bind(chat_id),
        )
        .await?;
        Ok(())
    }

    /// Delete a session and its messages; chats bound to it are unbound.
    pub async fn delete_conversation(&self, id: &str) -> Result<bool> {
        let mut tx = self.write_txn().await?;
        sqlx::query("DELETE FROM conversation_messages WHERE conversation_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let res = sqlx::query("DELETE FROM conversations WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM telegram_chat_conversation WHERE conversation_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn conversation_catalog(&self, id: &str) -> Result<Option<i64>> {
        let row = sqlx::query("SELECT catalog_id FROM conversations WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.and_then(|r| r.try_get::<Option<i64>, _>("catalog_id").ok().flatten()))
    }

    pub async fn get_conversation(
        &self,
        id: &str,
    ) -> Result<Option<agentgrid_common::Conversation>> {
        let row = sqlx::query(
            "SELECT id, adapter, repository, created_at FROM conversations WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| agentgrid_common::Conversation {
            id: r.try_get("id").unwrap_or_default(),
            adapter: r.try_get("adapter").unwrap_or_default(),
            repository: r.try_get("repository").unwrap_or_default(),
            created_at: r.try_get("created_at").unwrap_or_default(),
        }))
    }

    /// List all conversations, newest-first.
    pub async fn list_conversations(&self) -> Result<Vec<agentgrid_common::Conversation>> {
        let rows = sqlx::query(
            "SELECT id, adapter, repository, created_at FROM conversations ORDER BY created_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| agentgrid_common::Conversation {
                id: r.try_get("id").unwrap_or_default(),
                adapter: r.try_get("adapter").unwrap_or_default(),
                repository: r.try_get("repository").unwrap_or_default(),
                created_at: r.try_get("created_at").unwrap_or_default(),
            })
            .collect())
    }

    /// Append a message; returns its sequence number. `task_id` is the task that
    /// produced (assistant) or carried (user) the message.
    pub async fn append_conversation_message(
        &self,
        conversation_id: &str,
        role: &str,
        content: &str,
        task_id: Option<&str>,
    ) -> Result<i64> {
        let mut tx = self.write_txn().await?;
        let seq = Self::insert_chat_turn(&mut tx, conversation_id, role, content, task_id).await?;
        tx.commit().await?;
        Ok(seq)
    }

    pub(crate) async fn insert_chat_turn(
        tx: &mut sqlx::SqliteConnection,
        conversation_id: &str,
        role: &str,
        content: &str,
        task_id: Option<&str>,
    ) -> Result<i64> {
        let now = now_iso();
        // Hardening P2 item 21: allocate the message sequence atomically inside
        // a single INSERT (subquery + INSERT are one statement in SQLite, so
        // the MAX/INSERT pair cannot interleave across concurrent appends).
        // The UNIQUE(conversation_id, seq) index is the DB-side backstop.
        let id = Uuid::new_v4().to_string();
        let seq: i64 = sqlx::query_scalar(
            "INSERT INTO conversation_messages (id, conversation_id, seq, role, content, task_id, created_at) \
             VALUES (?, ?, (SELECT COALESCE(MAX(seq), 0) + 1 FROM conversation_messages WHERE conversation_id = ?), ?, ?, ?, ?) \
             RETURNING seq",
        )
        .bind(&id)
        .bind(conversation_id)
        .bind(conversation_id)
        .bind(role)
        .bind(content)
        .bind(task_id)
        .bind(&now)
        .fetch_one(&mut *tx)
        .await?;
        Ok(seq)
    }

    /// Audit X-C6b: close the conversation loop after a task succeeds —
    /// `compose_conversation_prompt` renders `assistant:` turns, but nothing
    /// ever wrote them, so multi-turn prompts silently omitted what the
    /// agent had answered. Echoes the attempt's latest `result` event as an
    /// assistant turn on the conversation that spawned the task. Best-effort
    /// by contract: callers log failures and move on. The NOT EXISTS guard
    /// makes completion redelivery idempotent (no duplicate turns).
    pub async fn append_conversation_assistant_for_attempt(&self, attempt_id: &str) -> Result<()> {
        let Some((task_id, conversation_id)): Option<(String, String)> = sqlx::query_as(
            "SELECT t.id, c.conversation_id \
             FROM attempts a \
             JOIN tasks t ON t.id = a.task_id \
             JOIN conversation_messages c ON c.task_id = t.id \
             WHERE a.id = ? AND t.status = 'succeeded' \
               AND NOT EXISTS (\
                   SELECT 1 FROM conversation_messages m \
                    WHERE m.task_id = t.id AND m.role = 'assistant') \
             ORDER BY c.seq ASC LIMIT 1",
        )
        .bind(attempt_id)
        .fetch_optional(&self.pool)
        .await?
        else {
            return Ok(());
        };
        // The answer text is the latest `result` event payload: either a bare
        // string or an object carrying `text` (same shapes the gateway's
        // answer watcher understands).
        let payload: Option<String> = sqlx::query_scalar(
            "SELECT payload FROM decoded_task_events \
             WHERE attempt_id = ? AND type = 'result' \
             ORDER BY sequence DESC LIMIT 1",
        )
        .bind(attempt_id)
        .fetch_optional(&self.pool)
        .await?;
        let text = payload
            .and_then(|p| serde_json::from_str::<serde_json::Value>(&p).ok())
            .map(|v| match v {
                serde_json::Value::String(s) => s,
                ref v => v
                    .get("text")
                    .and_then(|t| t.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| v.to_string()),
            })
            .unwrap_or_default();
        if text.trim().is_empty() {
            return Ok(());
        }
        self.append_conversation_message(&conversation_id, "assistant", &text, Some(&task_id))
            .await?;
        Ok(())
    }

    pub async fn list_conversation_messages(
        &self,
        conversation_id: &str,
        after_seq: i64,
        limit: i64,
    ) -> Result<Vec<agentgrid_common::ConversationMessage>> {
        let limit = limit.clamp(1, 1000);
        let rows = sqlx::query(
            "SELECT seq, role, content, task_id, created_at FROM conversation_messages \
             WHERE conversation_id = ? AND seq > ? ORDER BY seq ASC LIMIT ?",
        )
        .bind(conversation_id)
        .bind(after_seq)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|r| agentgrid_common::ConversationMessage {
                seq: r.try_get("seq").unwrap_or_default(),
                role: r.try_get("role").unwrap_or_default(),
                content: r.try_get("content").unwrap_or_default(),
                task_id: r.try_get("task_id").unwrap_or_default(),
                created_at: r.try_get("created_at").unwrap_or_default(),
            })
            .collect())
    }

    /// Audit X-C6: attach the spawned task id to the already-persisted user
    /// turn. The message is appended BEFORE `create_task` so a failed task
    /// creation can no longer leave a live agent running on an unlogged turn.
    pub async fn set_conversation_message_task(
        &self,
        conversation_id: &str,
        seq: i64,
        task_id: Option<&str>,
    ) -> Result<()> {
        self.write_one(
            sqlx::query(
                "UPDATE conversation_messages SET task_id = ? \
                 WHERE conversation_id = ? AND seq = ?",
            )
            .bind(task_id)
            .bind(conversation_id)
            .bind(seq),
        )
        .await?;
        Ok(())
    }

    /// Stage 11.5: the most recent ACP session id produced by a finished task
    /// in this conversation, so the next task can resume it. `None` when there
    /// is no resumable session (first turn, or the prior attempt was not ACP).
    pub async fn last_conversation_acp_session(
        &self,
        conversation_id: &str,
    ) -> Result<Option<String>> {
        let row = sqlx::query(
            "SELECT a.acp_session_id AS sid \
             FROM conversation_messages m \
             JOIN attempts a ON a.task_id = m.task_id \
             WHERE m.conversation_id = ? AND a.acp_session_id IS NOT NULL \
             ORDER BY m.seq DESC LIMIT 1",
        )
        .bind(conversation_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.and_then(|r| r.try_get::<Option<String>, _>("sid").ok().flatten()))
    }
}
