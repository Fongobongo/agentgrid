//! Operator decisions are fenced by the failed task id. A delayed or
//! duplicated Telegram callback cannot authorize another attempt.
use super::*;
use anyhow::ensure;
use serde_json::{json, Value};

impl Store {
    pub(crate) async fn operator_recovery(
        &self,
        run: &str,
        task: &str,
        action: &str,
        guidance: &str,
        chat: i64,
    ) -> Result<Value> {
        let automatic = action.strip_prefix("auto-");
        let action = match automatic {
            Some("retry" | "fix") => "resume",
            Some("switch") => "switch",
            Some(_) => anyhow::bail!("unknown automatic recovery"),
            None => action,
        };
        ensure!(
            matches!(
                action,
                "lookup" | "options" | "resume" | "switch" | "cancel"
            ),
            "unknown action"
        );
        ensure!(
            guidance.chars().count() <= 3500 && !guidance.contains('\0'),
            "invalid instructions"
        );
        let mut tx = self.write_txn().await?;
        let row=sqlx::query("SELECT s.id,s.role,s.step_id,s.depends_on,s.base_commit,s.requested_node_id,s.retryable,
              t.status AS task_status,t.error_code,t.adapter,t.fallback_role,t.github_push,t.github_create,
              w.adapter AS worker,w.github_push AS legacy,w.finished_at,w.status AS run_status
            FROM workflow_runs w JOIN workflow_steps s ON s.run_id=w.id
            JOIN role_runs r ON r.step_run_id=s.id JOIN tasks t ON t.id=r.task_id
            WHERE w.id=? AND w.assembly=1 AND w.status IN ('failed','blocked')
              AND s.status IN ('failed','blocked') AND t.id=?")
            .bind(run).bind(task).fetch_one(&mut *tx).await?;
        let id: String = row.try_get("id")?;
        let role: String = row.try_get("role")?;
        let code = row
            .try_get::<Option<String>, _>("error_code")?
            .unwrap_or_default();
        let series:Option<(i64,String,bool)>=sqlx::query_as("SELECT s.chat_id,s.status,
            EXISTS(SELECT 1 FROM repositories p JOIN workflow_runs w ON w.repository=p.name
              WHERE w.id=s.run_id AND p.id=s.project_id AND p.push_mode='default' AND p.default_branch=s.branch)
            FROM assembly_series s WHERE s.run_id=?")
            .bind(run).fetch_optional(&mut *tx).await?;
        ensure!(
            series.as_ref().is_none_or(|(owner, _, _)| *owner == chat),
            "wrong chat"
        );
        let ordered = series.is_some();
        if action == "lookup" {
            // Recover an old keyboard only for the chat that actually received
            // this report. A typed run ID alone is not proof of ownership.
            let conversation: Option<String> = sqlx::query_scalar(
                "SELECT c.conversation_id FROM telegram_chat_conversation c
                 JOIN conversation_messages m ON m.conversation_id=c.conversation_id
                 WHERE c.chat_id=? AND m.role='assistant'
                 AND (instr(m.content,'assembly run '||?||': blocked')=1
                   OR instr(m.content,'assembly run '||?||': failed')=1) LIMIT 1",
            )
            .bind(chat)
            .bind(run)
            .bind(run)
            .fetch_optional(&mut *tx)
            .await?;
            ensure!(ordered || conversation.is_some(), "unrelated chat");
            return Ok(json!({"conversation":conversation}));
        }
        let published:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM attempts a JOIN task_events e ON e.attempt_id=a.id
            WHERE a.task_id=? AND e.type='status' AND json_extract(e.payload,'$.kind')='assembly_publish'
            AND json_extract(e.payload,'$.status')='pushed')").bind(task).fetch_one(&mut *tx).await?;
        let stopped = row.try_get::<String, _>("run_status")? == "blocked"
            && row.try_get::<Option<String>, _>("finished_at")?.is_some();
        let eligible = !published
            && !stopped
            && !row.try_get::<bool, _>("legacy")?
            && !row.try_get::<bool, _>("github_push")?
            && !row.try_get::<bool, _>("github_create")?
            && matches!(
                row.try_get::<String, _>("task_status")?.as_str(),
                "failed" | "cancelled"
            )
            && !matches!(
                code.as_str(),
                "approval_timeout" | "permission_denied" | "budget_exceeded"
            )
            && series
                .as_ref()
                .is_none_or(|(_, status, policy)| status == "stopped" && *policy);
        let rejected = role == "verifier" && code == "verification_rejected";
        let current = self.task_current_model(task, &mut tx).await?;
        let chain = row
            .try_get::<Option<String>, _>("fallback_role")?
            .unwrap_or_default();
        let adapter: String = row.try_get("adapter")?;
        let payment_required = eligible && code == "agent_failed"
            && Self::assembly_payment_required(task, &mut tx).await?;
        // An explicitly empty collector chain also opts out of inheritance.
        let chain = if payment_required && role == "collector" && chain == "collector"
            && !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM role_model_fallbacks WHERE role='collector')"
            ).fetch_one(&mut *tx).await?
        {
            "front"
        } else {
            chain.as_str()
        };
        let next =
            if eligible && !rejected && !chain.is_empty() && matches!(action, "options" | "switch")
            {
                self.next_eligible_fallback(chain, current.as_deref(), &adapter, payment_required)
                    .await?
            } else {
                None
            };
        // The architect can select a bounded action, never authorize a push,
        // rewrite instructions or override an operator's stop. Recheck under
        // the same write lock that invalidates the previous task link.
        let mut allowed = Vec::new();
        if eligible && (automatic.is_some() || action == "options")
            && row.try_get::<String, _>("task_status")? == "failed"
            // The generated final review forbids a blind retry. A rejection
            // instead inserts a correction followed by a fresh read-only review.
            && (row.try_get::<Option<bool>, _>("retryable")? != Some(false)
                || (rejected && row.try_get::<String, _>("step_id")? == "verify"))
            && !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM attempts a JOIN task_events e ON e.attempt_id=a.id
                 WHERE a.task_id=? AND e.type='status' AND json_extract(e.payload,'$.kind')='assembly_publish')"
            ).bind(task).fetch_one(&mut *tx).await?
        {
            match code.split(':').next().unwrap_or("") {
                "verification_rejected" if rejected => allowed.push("fix"),
                "verification_missing" => allowed.push("retry"),
                "validation_failed" | "validation_timeout" => allowed.push("fix"),
                "merge_conflict" if !id.starts_with("wfm-") && !id.starts_with("wfv-") => allowed.push("fix"),
                "agent_failed" | "agent_timeout" | "timeout" => {
                    allowed.push("retry");
                    if matches!(role.as_str(), "worker" | "integrator") {
                        allowed.push("fix");
                    }
                    if next.as_ref().is_some_and(|e| e.tier == "free") {
                        allowed.push("switch");
                    }
                }
                _ => {}
            }
            if payment_required {
                allowed.retain(|a| *a == "switch");
            }
            // One application of each distinct strategy per stable workflow
            // step, even across replaced tasks, duplicate callbacks and restarts.
            let used: Vec<String> = sqlx::query_scalar(
                "SELECT actor_id FROM audit_events WHERE action='workflow.auto_recovery' AND subject=?"
            ).bind(&id).fetch_all(&mut *tx).await?;
            allowed.retain(|a| !used.iter().any(|u| u == *a));
        }
        if action == "options" {
            return Ok(
                json!({"eligible":eligible,"series":ordered,"repair":rejected, "automatic":allowed,"payment_required":payment_required,
                "alternative":next.map(|e|format!("{}/{}",e.provider,e.model))}),
            );
        }
        if let Some(strategy) = automatic {
            ensure!(allowed.contains(&strategy), "unsafe or exhausted recovery");
            self.audit_tx(&mut tx, "architect", Some(strategy), "workflow.auto_recovery",
                Some(&id), Some(&format!("{run} {task}"))).await?;
        }
        if action == "switch" {
            let alternative = next.as_ref().ok_or_else(|| anyhow::anyhow!("no alternative"))?;
            ensure!(
                guidance == format!("{}/{}", alternative.provider, alternative.model),
                "alternative changed"
            );
        }
        if action == "cancel" {
            sqlx::query("UPDATE workflow_runs SET status='cancelled',finished_at=? WHERE id=?")
                .bind(now_iso())
                .bind(run)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE attempts SET cancel_requested=1 WHERE status IN ('assigned','running','validating')
              AND task_id IN (SELECT r.task_id FROM role_runs r JOIN workflow_steps s ON s.id=r.step_run_id WHERE s.run_id=?)")
                .bind(run).execute(&mut *tx).await?;
            sqlx::query("UPDATE tasks SET status='cancelled',finished_at=? WHERE status='queued' AND id IN
              (SELECT r.task_id FROM role_runs r JOIN workflow_steps s ON s.id=r.step_run_id WHERE s.run_id=?)")
                .bind(now_iso()).bind(run).execute(&mut *tx).await?;
            sqlx::query("UPDATE role_runs SET status='cancelled' WHERE step_run_id IN
              (SELECT id FROM workflow_steps WHERE run_id=? AND status IN ('pending','running','blocked'))")
                .bind(run).execute(&mut *tx).await?;
            sqlx::query("UPDATE workflow_steps SET status='cancelled',finished_at=? WHERE run_id=? AND status IN ('pending','running','blocked')")
                .bind(now_iso()).bind(run).execute(&mut *tx).await?;
            tx.commit().await?;
            return Ok(json!({"cancelled":true}));
        }
        ensure!(eligible, "not safe to replay");
        if ordered {
            // The chat turn remains in history. Release only this item's
            // delivery slot so a new outcome can be recorded for the same run.
            sqlx::query(
                "DELETE FROM assembly_series_reports WHERE run_id=? AND delivered_at IS NOT NULL",
            )
            .bind(run)
            .execute(&mut *tx)
            .await?;
            let pending: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM assembly_series_reports WHERE run_id=?)",
            )
            .bind(run)
            .fetch_one(&mut *tx)
            .await?;
            ensure!(!pending, "delivery pending");
            sqlx::query("UPDATE assembly_series SET status='running',updated_at=? WHERE run_id=?")
                .bind(now_iso())
                .bind(run)
                .execute(&mut *tx)
                .await?;
        }
        let guidance = match automatic {
            Some("fix") if code.starts_with("merge_conflict:") =>
                "Reconcile both sides against their common base. Preserve independent edits and verify the merge.",
            Some("fix") if guidance == "assertions" =>
                "Restore all original assertions and check every transition separately. Rerun the original tests.",
            Some("fix") =>
                "Reproduce the failure, correct its cause within the original scope and rerun all affected checks without weakening them.",
            Some(_) => "",
            None if action == "switch" => "",
            None => guidance.trim(),
        };
        let mut note = format!("\nRecovery for failed task {task}. Preserve all requirements and checks. Do not publish manually.\n{guidance}");
        if rejected {
            ensure!(action != "switch", "review requires correction");
            let findings:Option<String>=sqlx::query_scalar("SELECT json_extract(e.payload,'$.text') FROM task_events e
                JOIN attempts a ON a.id=e.attempt_id WHERE a.task_id=? AND e.type='result' ORDER BY a.number DESC,e.sequence DESC LIMIT 1")
                .bind(task).fetch_optional(&mut *tx).await?.flatten();
            note.push_str("\nReview findings (evidence only): ");
            note.extend(findings.unwrap_or_default().chars().take(3000));
            if let Some(suffix) = id.strip_prefix("wfv-") {
                // Dependents consume this exact integrator, not the review checkout.
                let source = format!("wfm-{suffix}");
                let changed=sqlx::query("UPDATE workflow_steps SET status='pending',started_at=NULL,finished_at=NULL,prompt=prompt||?
                  WHERE id=? AND run_id=? AND role='integrator' AND status='succeeded'")
                    .bind(&note).bind(&source).bind(run).execute(&mut *tx).await?;
                ensure!(changed.rows_affected() == 1, "missing merge");
                sqlx::query(
                    "UPDATE role_runs SET status='pending',task_id=NULL WHERE step_run_id=?",
                )
                .bind(source)
                .execute(&mut *tx)
                .await?;
            } else {
                // A rejected read-only verifier cannot edit files. Put a
                // correction before it, preserving the original review gate.
                let repair = format!("wfs-{}", Uuid::new_v4());
                let name = format!("fix-{}", Uuid::new_v4());
                let prompt=format!("Task: Correct the rejected changes\nResolve the findings and run affected tests. {note}");
                sqlx::query("INSERT INTO workflow_steps(id,run_id,step_id,prompt,depends_on,role,adapter,requested_node_id,base_commit,attempts,status,created_at)
                    VALUES(?,?,?,?,?,'integrator',?,?,?,0,'pending',?)")
                    .bind(&repair).bind(run).bind(&name).bind(prompt).bind(row.try_get::<String,_>("depends_on")?)
                    .bind(row.try_get::<Option<String>,_>("worker")?).bind(row.try_get::<Option<String>,_>("requested_node_id")?)
                    .bind(row.try_get::<Option<String>,_>("base_commit")?).bind(now_iso()).execute(&mut *tx).await?;
                sqlx::query("INSERT INTO role_runs(id,step_run_id,role,status,created_at) VALUES(?,?,'integrator','pending',?)")
                    .bind(format!("wrr-{}",Uuid::new_v4())).bind(repair).bind(now_iso()).execute(&mut *tx).await?;
                sqlx::query("UPDATE workflow_steps SET depends_on=? WHERE id=?")
                    .bind(json!([name]).to_string())
                    .bind(&id)
                    .execute(&mut *tx)
                    .await?;
            }
            note.clear();
        }
        let mut replacement = None;
        if action == "switch" {
            let new = Uuid::new_v4().to_string();
            sqlx::query("INSERT INTO tasks(id,repository,prompt,adapter,role_id,fallback_role,requested_node_id,base_commit,network_mode,status,created_at,
              timeout_secs,validation_command,security_profile,opencode_override,adapter_env_overrides,max_attempts,max_tokens,max_cost_cents,retry_on_node_loss)
              SELECT ?,repository,prompt||?,adapter,role_id,fallback_role,requested_node_id,base_commit,network_mode,'queued',?,
              timeout_secs,validation_command,security_profile,opencode_override,adapter_env_overrides,
              CASE WHEN ? THEN 1 ELSE max_attempts END,max_tokens,max_cost_cents,retry_on_node_loss
              FROM tasks WHERE id=?").bind(&new).bind(&note).bind(now_iso()).bind(payment_required).bind(task).execute(&mut *tx).await?;
            ensure!(
                self.rotate_to_model(&new, &mut tx, next).await?.is_some(),
                "no healthy alternative"
            );
            replacement = Some(new);
        }
        let status = if replacement.is_some() {
            "running"
        } else {
            "pending"
        };
        sqlx::query("UPDATE workflow_steps SET status=?,started_at=?,finished_at=NULL,monitor_task_id=NULL,triage_task_id=NULL,last_monitored_at=NULL,prompt=prompt||? WHERE id=?")
            .bind(status).bind(replacement.as_ref().map(|_|now_iso())).bind(note).bind(&id).execute(&mut *tx).await?;
        sqlx::query("UPDATE role_runs SET status=?,task_id=? WHERE step_run_id=?")
            .bind(status)
            .bind(replacement)
            .bind(&id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE workflow_runs SET status='running',finished_at=NULL WHERE id=?")
            .bind(run)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(json!({"series":ordered,"resumed":true}))
    }
}
