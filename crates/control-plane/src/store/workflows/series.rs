//! Durable ordered assemblies. The workflow ticker owns advancement, so the
//! Telegram process can disappear at any point without replaying a build.
use super::{now_iso, Store};
use agentgrid_common::AssemblyRequest;
use anyhow::{ensure, Result};
use sqlx::Row;
use uuid::Uuid;

impl Store {
    pub async fn lookup_series(
        &self,
        chat: i64,
        message: i64,
    ) -> Result<Option<serde_json::Value>> {
        let series = sqlx::query("SELECT id,run_id,status,position,json_array_length(goals) AS total,last_sha FROM assembly_series WHERE chat_id=? AND message_id=?")
            .bind(chat).bind(message).fetch_optional(&self.pool).await?;
        let Some(row) = series else { return Ok(None) };
        Ok(Some(serde_json::json!({
            "id":row.try_get::<String,_>("id")?,
            "run_id":row.try_get::<String,_>("run_id")?,
            "status":row.try_get::<String,_>("status")?,
            "position":row.try_get::<i64,_>("position")? + 1,
            "total":row.try_get::<i64,_>("total")?,
            "last_sha":row.try_get::<Option<String>,_>("last_sha")?,
        })))
    }

    pub async fn start_assembly_series(
        &self,
        chat: i64,
        message: i64,
        conversation: &str,
        goals: &[String],
        mut req: AssemblyRequest,
        limit: usize,
    ) -> Result<String> {
        let repo = req.repository.as_deref().unwrap_or_default();
        ensure!(
            !repo.is_empty() && message > 0 && !goals.is_empty(),
            "missing series input"
        );
        ensure!(
            req.auto_push
                && req.auto_approve_plan
                && req.post_merge_review
                && req.base_commit.is_none()
                && req.context.is_none(),
            "requires reviewed default-branch publication"
        );
        let mut unique = std::collections::HashSet::new();
        ensure!(
            goals
                .iter()
                .all(|g| !g.trim().is_empty() && g.len() <= limit && unique.insert(g.trim())),
            "invalid or duplicate goal"
        );
        let mut tx = self.write_txn().await?;
        if let Some(id) =
            sqlx::query_scalar("SELECT id FROM assembly_series WHERE chat_id=? AND message_id=?")
                .bind(chat)
                .bind(message)
                .fetch_optional(&mut *tx)
                .await?
        {
            return Ok(id);
        }
        let (project,branch): (String,String) = sqlx::query_as(
            "SELECT r.id,r.default_branch FROM repositories r JOIN conversations c ON c.repository=r.name
             JOIN telegram_chat_conversation t ON t.conversation_id=c.id
             WHERE r.name=? AND r.push_mode='default' AND c.id=? AND t.chat_id=?")
            .bind(repo).bind(conversation).bind(chat).fetch_one(&mut *tx).await?;
        req.goal = goals[0].clone();
        let run = Self::insert_assembly(&mut tx, &req, limit).await?;
        let id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO assembly_series
            (id,chat_id,message_id,conversation_id,project_id,branch,goals,request,run_id,updated_at)
            VALUES (?,?,?,?,?,?,?,?,?,?)")
            .bind(&id).bind(chat).bind(message).bind(conversation).bind(project).bind(branch)
            .bind(serde_json::to_string(goals)?).bind(serde_json::to_string(&req)?)
            .bind(run.id).bind(now_iso()).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(id)
    }

    pub(crate) async fn advance_assembly_series(&self) -> Result<()> {
        let runs: Vec<String> = sqlx::query_scalar(
            "SELECT s.run_id FROM assembly_series s JOIN workflow_runs w ON w.id=s.run_id
             WHERE s.status='running' AND w.status IN ('succeeded','failed','cancelled','blocked')",
        )
        .fetch_all(&self.pool)
        .await?;
        for run in runs {
            if let Err(e) = self.advance_series_item(&run).await {
                tracing::warn!(%run, "series transition rolled back: {e}");
            }
        }
        Ok(())
    }

    async fn advance_series_item(&self, run: &str) -> Result<()> {
        // Recheck the cursor inside BEGIN IMMEDIATE. Even two concurrent
        // tickers can commit only one report and one successor for this run.
        let mut tx = self.write_txn().await?;
        let Some(row) = sqlx::query(
            "SELECT s.*, w.status AS outcome, r.push_mode AS mode, r.default_branch AS current_branch
             FROM assembly_series s JOIN workflow_runs w ON w.id=s.run_id
             LEFT JOIN repositories r ON r.id=s.project_id AND r.name=w.repository
             WHERE s.run_id=? AND s.status='running'
             AND w.status IN ('succeeded','failed','cancelled','blocked')")
            .bind(run).fetch_optional(&mut *tx).await? else { return Ok(()) };
        let id: String = row.try_get("id")?;
        let cid: String = row.try_get("conversation_id")?;
        let branch: String = row.try_get("branch")?;
        let outcome: String = row.try_get("outcome")?;
        let pos: i64 = row.try_get("position")?;
        let goals: Vec<String> = serde_json::from_str(row.try_get("goals")?)?;
        let mut req: AssemblyRequest = serde_json::from_str(row.try_get("request")?)?;
        let policy_matches = row.try_get::<Option<String>, _>("mode")?.as_deref()
            == Some("default")
            && row.try_get::<Option<String>, _>("current_branch")?.as_ref() == Some(&branch);
        // Only a daemon receipt for the final successful review can unlock
        // the next item. Never infer publication from a model's prose.
        let sha: Option<String> = sqlx::query_scalar(
            "SELECT a.commit_sha FROM workflow_steps s JOIN role_runs rr ON rr.step_run_id=s.id
             JOIN tasks t ON t.id=rr.task_id JOIN attempts a ON a.task_id=t.id
             JOIN task_events e ON e.attempt_id=a.id
             WHERE s.run_id=? AND s.role='verifier' AND s.status='succeeded'
             AND (s.step_id='verify' OR (s.repair_round>0 AND s.step_id='verify-r'||s.repair_round))
             AND s.repair_round=(SELECT MAX(repair_round) FROM workflow_steps WHERE run_id=s.run_id AND role='verifier')
             AND t.status='succeeded' AND a.status='succeeded'
             AND a.number=(SELECT MAX(number) FROM attempts WHERE task_id=t.id)
             AND e.ingest_id=(SELECT MAX(ingest_id) FROM task_events WHERE attempt_id=a.id
                  AND type='status' AND json_extract(payload,'$.kind')='assembly_publish')
             AND json_extract(e.payload,'$.status')='pushed' AND json_extract(e.payload,'$.branch')=?
             AND json_extract(e.payload,'$.sha')=a.commit_sha
             AND length(a.commit_sha) IN (40,64) AND a.commit_sha NOT GLOB '*[^0-9A-Fa-f]*'
             ORDER BY s.repair_round DESC LIMIT 1")
            .bind(run).bind(&branch).fetch_optional(&mut *tx).await?;
        let next = pos as usize + 1;
        let goal = goals[pos as usize]
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let title: String = goal.chars().take(180).collect();
        let mut report = format!("Пункт {next}/{} · {run}\n{title}\n", goals.len());
        let mut status = "stopped";
        let mut successor = None;
        if outcome != "succeeded" {
            report.push_str(&format!("Серия остановлена. Статус сборки — {outcome}."));
        } else if let Some(commit) = sha.as_deref() {
            report.push_str(&format!("Отправлено в {branch} · {commit}"));
            if next == goals.len() {
                status = "succeeded";
                report.push_str("\nСерия завершена.");
            } else if !policy_matches {
                report.push_str(
                    "\nСерия остановлена. Проект, ветка или режим публикации изменились.",
                );
            } else {
                req.goal = goals[next].clone();
                req.base_commit = Some(commit.to_owned());
                // Every goal was validated against the server limit at registration.
                let new = Self::insert_assembly(&mut tx, &req, req.goal.len()).await?;
                report.push_str(&format!("\nСледующий пункт · {}", new.id));
                successor = Some(new.id);
                status = "running";
            }
        } else {
            report.push_str("Серия остановлена. Нет подтверждения push проверенного коммита.");
        }
        let seq = Self::insert_chat_turn(&mut tx, &cid, "assistant", &report, None).await?;
        sqlx::query("INSERT INTO assembly_series_reports(run_id,series_id,position,message_seq) VALUES(?,?,?,?)")
            .bind(run).bind(&id).bind(pos).bind(seq).execute(&mut *tx).await?;
        sqlx::query("UPDATE assembly_series SET run_id=COALESCE(?,run_id),position=?,last_sha=COALESCE(?,last_sha),status=?,updated_at=? WHERE id=?")
            .bind(&successor).bind(pos+i64::from(successor.is_some())).bind(sha).bind(status)
            .bind(now_iso()).bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn series_reports(&self) -> Result<Vec<serde_json::Value>> {
        let rows: Vec<(String, i64, String)> = sqlx::query_as(
            "SELECT p.run_id,s.chat_id,m.content FROM assembly_series_reports p
             JOIN assembly_series s ON p.series_id=s.id JOIN conversation_messages m
             ON m.conversation_id=s.conversation_id AND m.seq=p.message_seq
             WHERE p.delivered_at IS NULL ORDER BY m.created_at,p.position",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|(run_id,chat_id,text)|serde_json::json!({ "run_id":run_id,"chat_id":chat_id,"text":text })).collect())
    }

    pub async fn ack_series_report(&self, run: &str) -> Result<()> {
        self.write_one(sqlx::query("UPDATE assembly_series_reports SET delivered_at=? WHERE run_id=? AND delivered_at IS NULL")
            .bind(now_iso()).bind(run)).await?;
        Ok(())
    }
}
