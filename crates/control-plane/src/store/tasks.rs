//! Task CRUD + events. Extracted from `store.rs`.

use super::{
    event_type_of, now_iso, page_limit, row_to_task_view, Store, DEFAULT_EVENT_PAGE, KEYSET_ORDER,
    KEYSET_PREDICATE,
};
use agentgrid_common::{CreateTaskRequest, EventSearchHit, TaskEvent, TaskStatus, TaskView};
use anyhow::Result;
use sqlx::Row;
use uuid::Uuid;

/// Resolve a task's lifetime: an explicit request value always wins, otherwise
/// the store's configured default (`AGENTGRID_DEFAULT_TASK_TIMEOUT_SECS`).
pub(crate) fn resolved_timeout(requested: Option<u64>, default_secs: u64) -> i64 {
    requested.unwrap_or(default_secs) as i64
}

impl Store {
    /// GitHub webhook delivery dedup (audit CP-4): delivery is at-least-once,
    /// and every replay used to mint a fresh task — duplicate full agent runs
    /// for the same issue/CI failure/PR. Records the delivery GUID with
    /// INSERT OR IGNORE and returns false when the GUID was already seen
    /// (the handler then drops the replay). Uses the write txn (single
    /// writer) so two concurrent replays cannot both insert.
    pub async fn webhook_delivery_fresh(&self, guid: &str) -> Result<bool> {
        let n = self
            .write_one(
                sqlx::query(
                    "INSERT OR IGNORE INTO webhook_deliveries (guid, seen_at) VALUES (?, ?)",
                )
                .bind(guid)
                .bind(now_iso()),
            )
            .await?
            .rows_affected();
        Ok(n == 1)
    }

    /// Forget a delivery GUID, so a retry of the same delivery can create the
    /// task. Used when task creation failed *after* the GUID was recorded:
    /// keeping the record would turn one transient failure into a permanently
    /// dropped webhook.
    pub async fn webhook_delivery_forget(&self, guid: &str) -> Result<()> {
        self.write_one(sqlx::query("DELETE FROM webhook_deliveries WHERE guid = ?").bind(guid))
            .await?;
        Ok(())
    }

    /// Insert the task row inside an already-open fenced write transaction.
    async fn insert_task(
        req: &CreateTaskRequest,
        tx: &mut sqlx::sqlite::SqliteConnection,
        default_timeout_secs: u64,
    ) -> Result<TaskView> {
        let id = Uuid::new_v4().to_string();
        let now = now_iso();
        let timeout_secs = resolved_timeout(req.timeout_secs, default_timeout_secs);
        sqlx::query(
            "INSERT INTO tasks (id, repository, prompt, adapter, role_id, fallback_role, requested_node_id, base_commit, parent_acp_session_id, network_mode, status, created_at, timeout_secs, validation_command, security_profile, group_id, agent_id, consensus_group_id, consensus_member, opencode_override, adapter_env_overrides, github_push, github_repo, github_issue, github_base_ref, github_create, max_attempts, consensus_mode, review_of, max_tokens, max_cost_cents, retry_on_node_loss) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'queued', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(&req.repository)
        .bind(&req.prompt)
        .bind(&req.adapter)
        .bind(req.role_id)
        .bind(req.fallback_role.as_deref())
        .bind(&req.requested_node_id)
        .bind(&req.base_commit)
        .bind(&req.parent_acp_session_id)
        .bind(&req.network_mode)
        .bind(&now)
        .bind(timeout_secs)
        .bind(&req.validation_command)
        .bind(&req.security_profile)
        .bind(&req.group_id)
        .bind(&req.agent_id)
        .bind(&req.consensus_group_id)
        .bind(&req.consensus_member)
        .bind(req.opencode_override.as_ref().map(|o| serde_json::to_string(o).unwrap_or_default()))
        .bind(serde_json::to_string(&req.adapter_env_overrides).unwrap_or_else(|_| "{}".into()))
        .bind(req.github_push)
        .bind(&req.github_repo)
        .bind(req.github_issue)
        .bind(&req.github_base_ref)
        .bind(req.github_create)
        .bind(req.max_attempts)
        .bind(req.consensus_mode.as_deref().unwrap_or("solve"))
        .bind(&req.review_of)
        .bind(req.max_tokens.map(|v| v as i64))
        .bind(req.max_cost_cents.map(|v| v as i64))
        .bind(req.retry_on_node_loss.unwrap_or(true))
        .execute(&mut *tx)
        .await?;
        Ok(TaskView {
            id,
            repository: req.repository.clone(),
            prompt: req.prompt.clone(),
            adapter: req.adapter.clone(),
            role_id: req.role_id,
            status: TaskStatus::Queued,
            created_at: now,
            finished_at: None,
            assigned_attempt_id: None,
            validation_command: req.validation_command.clone(),
            error_code: None,
            requested_node_id: req.requested_node_id.clone(),
            base_commit: req.base_commit.clone(),
            parent_acp_session_id: req.parent_acp_session_id.clone(),
            network_mode: req.network_mode.clone(),
            security_profile: req.security_profile.clone(),
            group_id: req.group_id.clone(),
            agent_id: req.agent_id.clone(),
            // Echo what was persisted, not the request: the row stores these
            // (consensus fan-out posts them as a CreateTaskRequest), so
            // returning None here made `POST /v1/tasks` disagree with the very
            // next `GET /v1/tasks/{id}` for the same task.
            consensus_group_id: req.consensus_group_id.clone(),
            consensus_member: req.consensus_member.clone(),
            opencode_override: req.opencode_override.clone(),
            adapter_env_overrides: req.adapter_env_overrides.clone(),
            github_repo: req.github_repo.clone(),
            github_issue: req.github_issue,
            github_base_ref: req.github_base_ref.clone(),
            github_create: req.github_create,
            rework_of: None,
            max_attempts: req.max_attempts,
            // `solve` is the column default and the read path filters it out
            // (`row_to_task_view`), so echoing the raw request is what keeps
            // this response equal to the next GET.
            consensus_mode: req.consensus_mode.clone(),
            review_of: req.review_of.clone(),
            max_tokens: req.max_tokens,
            max_cost_cents: req.max_cost_cents,
        })
    }

    /// Decide which per-role fallback chain a task belongs to and give it
    /// enough retry budget to use the chain (unless the caller asked for more
    /// attempts explicitly).
    pub async fn resolve_fallback_role(&self, req: &mut CreateTaskRequest) -> Result<()> {
        if req.fallback_role.is_none() {
            let role = match req.role_id {
                Some(id) => self
                    .get_role(id)
                    .await?
                    .map(|r| r.name)
                    .unwrap_or_else(|| "worker".into()),
                None => "worker".into(),
            };
            req.fallback_role = Some(role);
        }
        let chain = self.role_fallbacks(req.fallback_role.as_deref().unwrap_or("worker")).await?;
        if !chain.is_empty() && req.max_attempts <= 1 {
            req.max_attempts = (chain.len() as u32).saturating_add(1);
        }
        Ok(())
    }

    /// Merge the project's non-secret environment into a task. Explicit
    /// per-task values win, so a one-off override is never clobbered.
    pub async fn apply_project_environment(&self, req: &mut CreateTaskRequest) -> Result<()> {
        for (k, v) in self.project_environment(&req.repository).await? {
            req.adapter_env_overrides.entry(k).or_insert(v);
        }
        Ok(())
    }

    pub async fn create_task(&self, req: &CreateTaskRequest) -> Result<TaskView> {
        let mut req = req.clone();
        self.apply_worker_default(&mut req).await?;
        // Stage 20: the specialized role wins over the worker default — its
        // adapter/model/network choice is explicit, not a fallback.
        self.apply_role(&mut req).await?;
        self.resolve_fallback_role(&mut req).await?;
        self.apply_project_environment(&mut req).await?;
        let mut tx = self.write_txn().await?;
        let view = Self::insert_task(&req, &mut tx, self.limits.default_task_timeout_secs).await?;
        tx.commit().await?;
        Ok(view)
    }

    /// Create a task at most once per client key. `key` is a SHA-256 digest
    /// supplied by the route (immutable user id + `Idempotency-Key`); it is
    /// never stored in the clear. `legacy_key` is the pre-upgrade digest based
    /// on the username, tried on lookup and rewritten to `key` on a match so
    /// clients keep idempotency across the deployment. `request_hash`
    /// fingerprints the request: a different body is a conflict, not a replay.
    /// Lookup and insert share one `BEGIN IMMEDIATE` transaction, so two
    /// concurrent retries cannot both create a task. `Ok((None, _))` means
    /// key reuse with a different body.
    pub async fn create_task_idempotent(
        &self,
        req: &CreateTaskRequest,
        key: &str,
        legacy_key: Option<&str>,
        request_hash: &str,
    ) -> Result<(Option<TaskView>, bool)> {
        let mut req = req.clone();
        self.apply_worker_default(&mut req).await?;
        self.apply_role(&mut req).await?;
        self.resolve_fallback_role(&mut req).await?;
        self.apply_project_environment(&mut req).await?;
        let mut tx = self.write_txn().await?;
        let rows = sqlx::query(
            "SELECT key, task_id, request_hash FROM idempotency WHERE key = ? OR key = ?",
        )
        .bind(key)
        .bind(legacy_key.unwrap_or(key))
        .fetch_all(&mut *tx)
        .await?;
        if let Some(row) = rows
            .iter()
            .find(|r| r.get::<String, _>("request_hash") == request_hash)
        {
            let found_key = row.get::<String, _>("key");
            if found_key != key {
                sqlx::query("UPDATE idempotency SET key = ? WHERE key = ?")
                    .bind(key)
                    .bind(&found_key)
                    .execute(&mut *tx)
                    .await?;
            }
            let id = row.get::<String, _>("task_id");
            tx.commit().await?;
            let view = self
                .show_task(&id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("idempotent task {id} disappeared"))?;
            return Ok((Some(view), false));
        }
        if !rows.is_empty() {
            // The key exists but this is a different request body.
            tx.commit().await?;
            return Ok((None, false));
        }
        let view = Self::insert_task(&req, &mut tx, self.limits.default_task_timeout_secs).await?;
        sqlx::query(
            "INSERT INTO idempotency (key, task_id, request_hash, created_at) VALUES (?, ?, ?, ?)",
        )
        .bind(key)
        .bind(&view.id)
        .bind(request_hash)
        .bind(now_iso())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((Some(view), true))
    }

    pub async fn list_tasks(&self) -> Result<Vec<TaskView>> {
        // Hardening P2 item 20: server-side maximum limit so a client (or a huge
        // DB) cannot pull an unbounded row set in one request.
        self.list_tasks_filtered(None, None, None, None, Some(1000))
            .await
    }

    /// Audit X-C3: full-table status counts for /metrics. `list_tasks()`
    /// caps at MAX_TASKS oldest rows, which froze every task gauge and
    /// outcome counter (and silently skewed alerting) once the table grew
    /// past the cap.
    pub async fn task_status_counts(&self) -> Result<Vec<(String, i64)>> {
        let rows: Vec<(String, i64)> =
            sqlx::query_as("SELECT status, COUNT(*) FROM tasks GROUP BY status")
                .fetch_all(&self.pool)
                .await?;
        Ok(rows)
    }

    /// Stage 12 observability: terminal task counts by error_code (NULL =
    /// succeeded). Full-table GROUP BY like task_status_counts — keeps the
    /// `resource_limit:*` vs `agent_failed` split alertable.
    pub async fn task_error_code_counts(&self) -> Result<Vec<(Option<String>, i64)>> {
        let rows: Vec<(Option<String>, i64)> = sqlx::query_as(
            "SELECT error_code, COUNT(*) FROM tasks \
             WHERE status IN ('failed','cancelled') GROUP BY error_code",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Audit X-C3: durations (seconds) of the most recent terminal tasks —
    /// histogram input for /metrics, newest first so the window tracks live
    /// traffic instead of the oldest page.
    pub async fn recent_terminal_task_seconds(&self, limit: i64) -> Result<Vec<i64>> {
        let rows: Vec<(Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT finished_at, created_at FROM tasks \
             WHERE finished_at IS NOT NULL AND started_at IS NOT NULL \
             ORDER BY created_at DESC, id DESC LIMIT ?",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for (f, c) in rows {
            if let (Some(f), Some(c)) = (f, c) {
                if let (Ok(fdt), Ok(cdt)) = (
                    chrono::DateTime::parse_from_rfc3339(&f),
                    chrono::DateTime::parse_from_rfc3339(&c),
                ) {
                    out.push((fdt - cdt).num_seconds().max(0));
                }
            }
        }
        Ok(out)
    }

    /// Hardening P2 item 20: list tasks with optional server-side filters
    /// (`status`, `repository`, `node_id`) plus the same row cap. Each filter
    /// is exact match; `None` means no predicate. Symbol/leftover lexic of
    /// `active_attempts` are not involved.
    ///
    /// Cursor pagination (hardening P2 item 20): `after` is a keyset cursor
    /// `(created_at, id)` — rows strictly after it are returned (stable order
    /// by `created_at, id` even when timestamps collide). `limit` caps the
    /// page (server-enforced ceiling).
    pub async fn list_tasks_filtered(
        &self,
        status: Option<&str>,
        repository: Option<&str>,
        node_id: Option<&str>,
        after: Option<(String, String)>,
        limit: Option<u64>,
    ) -> Result<Vec<TaskView>> {
        let limit = page_limit(limit);
        // Build the query with only the present filters as bound params. The
        // `node_id` filter joins the latest attempt's node via a correlated
        // subquery on `assigned_attempt_id`.
        let mut sql = String::from(
            "SELECT id, repository, prompt, adapter, role_id, status, created_at, finished_at, assigned_attempt_id, validation_command, error_code, requested_node_id, base_commit, parent_acp_session_id, network_mode, security_profile, group_id, agent_id, \
                    (SELECT provenance FROM attempts WHERE task_id = tasks.id ORDER BY number DESC LIMIT 1) AS attempt_provenance, \
                    consensus_group_id, consensus_member, opencode_override, github_repo, github_issue, github_base_ref, github_create, max_tokens, max_cost_cents, rework_of, max_attempts, consensus_mode, review_of \
             FROM tasks WHERE 1=1",
        );
        if after.is_some() {
            sql.push_str(KEYSET_PREDICATE);
        }
        if status.is_some() {
            sql.push_str(" AND status = ?");
        }
        if repository.is_some() {
            sql.push_str(" AND repository = ?");
        }
        if node_id.is_some() {
            sql.push_str(" AND assigned_attempt_id IN (SELECT id FROM attempts WHERE node_id = ?)");
        }
        sql.push_str(KEYSET_ORDER);
        // audited: clauses are compile-time constants; values are bound
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()));
        if let Some((created_at, id)) = &after {
            // The keyset predicate has three placeholders: created_at > ?, and
            // the tie-break (created_at = ? AND id > ?).
            q = q.bind(created_at).bind(created_at).bind(id);
        }
        if let Some(s) = status {
            q = q.bind(s);
        }
        if let Some(r) = repository {
            q = q.bind(r);
        }
        if let Some(n) = node_id {
            q = q.bind(n);
        }
        let rows = q.bind(limit).fetch_all(&self.pool).await?;
        Ok(rows.iter().map(row_to_task_view).collect())
    }

    /// Plan 1.3 (#6): full-text search over task prompt/repository via the
    /// FTS5 mirror (migration 0055), ranked by bm25, capped at 50 rows.
    pub async fn search_tasks(&self, query: &str) -> Result<Vec<TaskView>> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(Vec::new());
        }
        // FTS5 query syntax: wrap the query in quotes so user punctuation
        // does not break out of the tokenizer; a literal double quote inside
        // the query is dropped (cannot be escaped in a quoted phrase).
        let clean: String = q.chars().filter(|c| *c != '"').collect();
        let fts = format!("\"{clean}\"");
        let rows = sqlx::query(
            "SELECT tasks.id, tasks.repository, tasks.prompt, tasks.adapter, tasks.status, tasks.created_at, tasks.finished_at, \
                    tasks.assigned_attempt_id, tasks.validation_command, tasks.error_code, tasks.requested_node_id, \
                    tasks.base_commit, tasks.parent_acp_session_id, tasks.network_mode, tasks.security_profile, tasks.group_id, tasks.agent_id, \
                    (SELECT provenance FROM attempts WHERE task_id = tasks.id ORDER BY number DESC LIMIT 1) AS attempt_provenance, \
                    tasks.consensus_group_id, tasks.consensus_member, tasks.opencode_override, \
                    tasks.github_repo, tasks.github_issue, tasks.github_base_ref, tasks.github_create, tasks.max_tokens, tasks.max_cost_cents, tasks.rework_of, tasks.max_attempts, tasks.consensus_mode, tasks.review_of \
             FROM tasks JOIN tasks_fts ON tasks_fts.rowid = tasks.rowid \
             WHERE tasks_fts MATCH ? \
             ORDER BY bm25(tasks_fts) LIMIT 50",
        )
        .bind(&fts)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(row_to_task_view).collect())
    }

    /// Competitor-gap feature: full-text search over past task events (agent
    /// logs, tool calls, results) via the `events_fts` mirror (migration
    /// 0063). Ranked by bm25; the payload comes from `task_events` (joined
    /// through `attempts` for the owning task), so the contentless FTS index
    /// never needs a back-join on its own.
    pub async fn search_events(
        &self,
        query: &str,
        limit: Option<u64>,
    ) -> Result<Vec<EventSearchHit>> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(Vec::new());
        }
        // Same sanitization as search_tasks: strip literal quotes so user
        // punctuation cannot break out of the FTS5 phrase syntax.
        let clean: String = q.chars().filter(|c| *c != '"').collect();
        let fts = format!("\"{clean}\"");
        let limit = page_limit(limit);
        let rows = sqlx::query(
            "SELECT a.task_id, te.attempt_id, te.sequence, te.type, te.payload \
             FROM task_events te \
             JOIN attempts a ON a.id = te.attempt_id \
             JOIN events_fts ON events_fts.rowid = te.ingest_id \
             WHERE events_fts.payload_text MATCH ? \
             ORDER BY bm25(events_fts) LIMIT ?",
        )
        .bind(&fts)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|r| EventSearchHit {
                task_id: r.try_get("task_id").unwrap_or_default(),
                attempt_id: r.try_get("attempt_id").unwrap_or_default(),
                sequence: r.try_get("sequence").unwrap_or_default(),
                event_type: r.try_get("type").unwrap_or_default(),
                payload: r.try_get("payload").unwrap_or_default(),
            })
            .collect())
    }
    pub async fn list_tags(&self, task_id: &str) -> Result<Vec<String>> {
        let rows = sqlx::query("SELECT tag FROM task_tags WHERE task_id = ? ORDER BY tag")
            .bind(task_id)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.iter().filter_map(|r| r.try_get("tag").ok()).collect())
    }

    /// Plan 1.3 (#13): add a tag (idempotent — UNIQUE(pk) makes re-add a no-op).
    pub async fn add_tag(&self, task_id: &str, tag: &str) -> Result<()> {
        let tag = tag.trim();
        if tag.is_empty() {
            return Ok(());
        }
        self.write_one(
            sqlx::query(
                "INSERT OR IGNORE INTO task_tags (task_id, tag, created_at) VALUES (?, ?, ?)",
            )
            .bind(task_id)
            .bind(tag)
            .bind(now_iso()),
        )
        .await?;
        Ok(())
    }

    /// Plan 1.3 (#13): remove a tag. Returns whether it existed.
    pub async fn remove_tag(&self, task_id: &str, tag: &str) -> Result<bool> {
        let r = self
            .write_one(
                sqlx::query("DELETE FROM task_tags WHERE task_id = ? AND tag = ?")
                    .bind(task_id)
                    .bind(tag),
            )
            .await?;
        Ok(r.rows_affected() > 0)
    }

    pub async fn show_task(&self, id: &str) -> Result<Option<TaskView>> {
        let row = sqlx::query(
            "SELECT id, repository, prompt, adapter, role_id, status, created_at, finished_at, assigned_attempt_id, validation_command, error_code, requested_node_id, base_commit, parent_acp_session_id, network_mode, security_profile, group_id, agent_id, \
                    (SELECT provenance FROM attempts WHERE task_id = tasks.id ORDER BY number DESC LIMIT 1) AS attempt_provenance, \
                    consensus_group_id, consensus_member, opencode_override, adapter_env_overrides, github_repo, github_issue, github_base_ref, github_create, max_tokens, max_cost_cents, rework_of, max_attempts, consensus_mode, review_of \
             FROM tasks WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.as_ref().map(row_to_task_view))
    }

    /// Competitor-gap feature (convergence metrics): link a rework task to
    /// the attempt it was created from (`POST /v1/attempts/{id}/rework`).
    /// Kept out of `CreateTaskRequest` on purpose — only the rework route
    /// ever sets it, so the ~20 other constructors stay untouched.
    pub async fn set_task_rework_of(&self, task_id: &str, attempt_id: &str) -> Result<()> {
        self.write_one(
            sqlx::query("UPDATE tasks SET rework_of = ? WHERE id = ?")
                .bind(attempt_id)
                .bind(task_id),
        )
        .await?;
        Ok(())
    }

    /// Hardening P0 item 9: read events for a task ordered by the global
    /// `ingest_id` cursor. `after_ingest` resumes after that global cursor;
    /// `limit` caps the page (server enforces a hard cap). The legacy
    /// `after_sequence` cursor is honoured as a per-attempt filter so pre-0037
    /// clients keep working; results still carry `ingest_id`.
    /// Plan 6.7 (#579): `tail` returns the LAST N events ascending (no
    /// cursor walk) for fast Task details; applies only when no forward
    /// cursor is set, clamped to 1..=MAX_TAIL_EVENTS.
    pub async fn get_events(
        &self,
        task_id: &str,
        after_ingest: Option<u64>,
        after_sequence: u64,
        limit: Option<u64>,
        tail: Option<u64>,
    ) -> Result<Vec<TaskEvent>> {
        let limit = limit.unwrap_or(DEFAULT_EVENT_PAGE).min(DEFAULT_EVENT_PAGE) as i64;
        // Plan 6.7 (#579): tail mode — newest N first, reversed to ascending
        // below so the wire shape matches forward paging exactly.
        let tail_rows = match tail {
            Some(n) if n > 0 && after_ingest.is_none() && after_sequence == 0 => {
                let n = n.min(MAX_TAIL_EVENTS) as i64;
                Some(
                    sqlx::query(
                        "SELECT e.attempt_id, e.sequence, e.type, e.payload, e.created_at, e.ingest_id \
                         FROM task_events e \
                         JOIN attempts a ON a.id = e.attempt_id \
                         WHERE a.task_id = ? \
                         ORDER BY e.ingest_id DESC LIMIT ?",
                    )
                    .bind(task_id)
                    .bind(n)
                    .fetch_all(&self.pool)
                    .await?,
                )
            }
            _ => None,
        };
        if let Some(mut rows) = tail_rows {
            rows.reverse();
            return rows_to_events(rows);
        }
        let rows = match after_ingest {
            Some(after) => sqlx::query(
                "SELECT e.attempt_id, e.sequence, e.type, e.payload, e.created_at, e.ingest_id \
                     FROM task_events e \
                     JOIN attempts a ON a.id = e.attempt_id \
                     WHERE a.task_id = ? AND e.ingest_id > ? \
                     ORDER BY e.ingest_id ASC LIMIT ?",
            )
            .bind(task_id)
            .bind(after as i64)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?,
            None => {
                // Legacy per-attempt cursor: filter each attempt's sequence.
                sqlx::query(
                    "SELECT e.attempt_id, e.sequence, e.type, e.payload, e.created_at, e.ingest_id \
                     FROM task_events e \
                     JOIN attempts a ON a.id = e.attempt_id \
                     WHERE a.task_id = ? AND e.sequence > ? \
                     ORDER BY e.ingest_id ASC LIMIT ?",
                )
                .bind(task_id)
                .bind(after_sequence as i64)
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
            }
        };
        rows_to_events(rows)
    }

    /// Age in seconds of the oldest `queued` task (plan 0.3 stage 0 metric);
    /// None when nothing is queued.
    pub async fn oldest_queued_age_secs(&self) -> Result<Option<f64>> {
        let row = sqlx::query(
            "SELECT (julianday('now') - julianday(MIN(created_at))) * 86400.0 AS age \
             FROM tasks WHERE status = 'queued'",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(row.try_get::<Option<f64>, _>("age")?)
    }
}

/// Plan 6.7 (#579): tail-mode ceiling — the Task-details fast path serves
/// at most this many trailing events (plan range 500–2000).
pub const MAX_TAIL_EVENTS: u64 = 2000;

/// Map raw `task_events` rows to `TaskEvent` (shared by forward paging and
/// tail mode so both serve the identical wire shape).
fn rows_to_events(rows: Vec<sqlx::sqlite::SqliteRow>) -> Result<Vec<TaskEvent>> {
    use sqlx::Row;
    let mut events = Vec::with_capacity(rows.len());
    for r in rows {
        let payload_text: String = r.try_get("payload")?;
        events.push(TaskEvent {
            attempt_id: r.try_get("attempt_id")?,
            sequence: r.try_get::<i64, _>("sequence")? as u64,
            r#type: event_type_of(&r.try_get::<String, _>("type")?),
            payload: serde_json::from_str(&payload_text).unwrap_or(serde_json::Value::Null),
            created_at: r.try_get("created_at")?,
            ingest_id: r.try_get::<i64, _>("ingest_id")? as u64,
        });
    }
    Ok(events)
}

/// Insert a queued task inside the caller's transaction. Same shape as
/// [`Store::create_task`]; shared by the atomic agent-budget path so the
/// budget check and the attributed insert commit together.
pub(crate) async fn insert_task_tx(
    req: &CreateTaskRequest,
    tx: &mut sqlx::SqliteConnection,
    default_timeout_secs: u64,
) -> Result<TaskView> {
    let id = Uuid::new_v4().to_string();
    let now = now_iso();
    let timeout_secs = req.timeout_secs.unwrap_or(default_timeout_secs) as i64;
    sqlx::query(
            "INSERT INTO tasks (id, repository, prompt, adapter, role_id, fallback_role, requested_node_id, base_commit, parent_acp_session_id, network_mode, status, created_at, timeout_secs, validation_command, security_profile, group_id, agent_id, consensus_group_id, consensus_member, opencode_override, adapter_env_overrides, github_push, github_repo, github_issue, github_base_ref, max_attempts, consensus_mode, review_of, max_tokens, max_cost_cents, retry_on_node_loss) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'queued', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
    .bind(&id)
    .bind(&req.repository)
    .bind(&req.prompt)
    .bind(&req.adapter)
    .bind(req.role_id)
    .bind(req.fallback_role.as_deref())
    .bind(&req.requested_node_id)
    .bind(&req.base_commit)
    .bind(&req.parent_acp_session_id)
    .bind(&req.network_mode)
    .bind(&now)
    .bind(timeout_secs)
    .bind(&req.validation_command)
    .bind(&req.security_profile)
    .bind(&req.group_id)
    .bind(&req.agent_id)
    .bind(&req.consensus_group_id)
    .bind(&req.consensus_member)
    .bind(req.opencode_override.as_ref().map(|o| serde_json::to_string(o).unwrap_or_default()))
    .bind(serde_json::to_string(&req.adapter_env_overrides).unwrap_or_else(|_| "{}".into()))
    .bind(req.github_push)
    .bind(&req.github_repo)
    .bind(req.github_issue)
    .bind(&req.github_base_ref)
    .bind(req.max_attempts)
        .bind(req.consensus_mode.as_deref().unwrap_or("solve"))
        .bind(&req.review_of)
        .bind(req.max_tokens.map(|v| v as i64))
        .bind(req.max_cost_cents.map(|v| v as i64))
        .bind(req.retry_on_node_loss.unwrap_or(true))
        .execute(tx)
        .await?;
    Ok(TaskView {
        id,
        repository: req.repository.clone(),
        prompt: req.prompt.clone(),
        adapter: req.adapter.clone(),
        role_id: req.role_id,
        status: TaskStatus::Queued,
        created_at: now,
        finished_at: None,
        assigned_attempt_id: None,
        validation_command: req.validation_command.clone(),
        error_code: None,
        requested_node_id: req.requested_node_id.clone(),
        base_commit: req.base_commit.clone(),
        parent_acp_session_id: req.parent_acp_session_id.clone(),
        network_mode: req.network_mode.clone(),
        security_profile: req.security_profile.clone(),
        group_id: req.group_id.clone(),
        agent_id: req.agent_id.clone(),
        consensus_group_id: None,
        consensus_member: None,
        opencode_override: req.opencode_override.clone(),
        adapter_env_overrides: req.adapter_env_overrides.clone(),
        github_repo: req.github_repo.clone(),
        github_issue: req.github_issue,
        github_base_ref: req.github_base_ref.clone(),
        github_create: req.github_create,
        rework_of: None,
        max_attempts: req.max_attempts,
        consensus_mode: req.consensus_mode.clone(),
        review_of: req.review_of.clone(),
        max_tokens: req.max_tokens,
        max_cost_cents: req.max_cost_cents,
    })
}
