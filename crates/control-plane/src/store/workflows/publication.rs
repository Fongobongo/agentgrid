use crate::store::{iso_plus_secs, now_iso, Store};
use anyhow::Result;
use uuid::Uuid;

impl Store {
    // Wait before scheduling the final verifier. No worker lease or model
    // session is held while a person reviews the assembled changes.
    pub(super) async fn publication_ready(&self, step: &str) -> Result<bool> {
        let mut tx = self.write_txn().await?;
        let expected: Option<i64> = sqlx::query_scalar(
            "SELECT json_array_length(s.depends_on) FROM workflow_steps s
             JOIN workflow_runs w ON w.id=s.run_id WHERE s.id=? AND w.manual_push_approval=1
             AND w.status='running' AND s.status='pending'",
        )
        .bind(step)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(expected) = expected else {
            return Ok(true);
        };
        let inputs: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
            "SELECT i.task,i.attempt,i.permission,p.status FROM publication_inputs i
             LEFT JOIN approvals p ON p.scope='assembly_publish' AND p.step_run_id=i.step
             AND p.attempt_id=i.attempt AND p.permission=i.permission
             WHERE i.step=? AND length(i.sha) IN (40,64)",
        )
        .bind(step)
        .fetch_all(&mut *tx)
        .await?;
        let mut blocked = inputs.is_empty() || inputs.len() as i64 != expected;
        let mut ready = true;
        for (task, attempt, permission, status) in inputs {
            match status.as_deref() {
                Some("allowed") => continue,
                Some("pending") => (),
                Some(_) => blocked = true,
                None => {
                    sqlx::query("INSERT INTO approvals
                        (id,task_id,attempt_id,permission,status,created_at,expires_at,step_run_id,scope)
                        VALUES (?,?,?,?,'pending',?,?,?,'assembly_publish')")
                        .bind(Uuid::new_v4().to_string()).bind(task).bind(attempt)
                        .bind(permission).bind(now_iso()).bind(iso_plus_secs(86400)).bind(step)
                        .execute(&mut *tx).await?;
                }
            }
            ready = false;
        }
        tx.commit().await?;
        if blocked {
            self.block_step_and_run(step).await?;
        }
        Ok(ready && !blocked)
    }
}
