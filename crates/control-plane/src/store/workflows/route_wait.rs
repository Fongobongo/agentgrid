//! Durable free-route waits. Sleeping steps never hold a worker lease.
use super::*;
use crate::store::model_catalog::CatalogEntry;

pub(super) struct Cycle {
    pub target: Option<i64>,
    pub round: i64,
}

pub(crate) struct RouteCheck {
    pub run: String,
    pub step: String,
    pub task: String,
    pub round: i64,
    pub entries: Vec<CatalogEntry>,
}

impl Store {
    pub(super) async fn free_chain(&self, chain: &str) -> Result<Vec<CatalogEntry>> {
        let mut entries = Vec::new();
        for id in self.role_fallbacks(chain).await? {
            if let Some(entry) = self.model_catalog_entry(id).await? {
                if entry.enabled && entry.tier == "free" {
                    entries.push(entry);
                }
            }
        }
        Ok(entries)
    }

    pub(super) async fn waiting_for_route(&self, run: &str, step: &str) -> Result<bool> {
        let Some((task, due)) = sqlx::query_as::<_, (String, Option<i64>)>(
            "SELECT r.task_id,q.due FROM role_runs r JOIN tasks t ON t.id=r.task_id
             LEFT JOIN workflow_route_wait q ON q.step=r.step_run_id AND q.task=r.task_id
             WHERE r.step_run_id=? AND t.status='failed' AND t.error_code='agent_failed'",
        )
        .bind(step)
        .fetch_optional(&self.pool)
        .await?
        else {
            return Ok(false);
        };
        if due.is_some() {
            return Ok(true);
        }
        let result = self
            .recovery_decision(
                run,
                &task,
                "options",
                "",
                0,
                Some(Cycle {
                    target: None,
                    round: 0,
                }),
            )
            .await?;
        Ok(result["waiting"] == true)
    }

    pub(crate) async fn claim_route_check(&self) -> Result<Option<RouteCheck>> {
        let Some((step, run, task, chain, adapter, rounds)) = sqlx::query_as::<
            _,
            (String, String, String, String, String, i64),
        >(
            "SELECT q.step,s.run_id,q.task,q.chain,t.adapter,q.rounds FROM workflow_route_wait q
             JOIN workflow_steps s ON s.id=q.step JOIN workflow_runs w ON w.id=s.run_id
             JOIN role_runs r ON r.step_run_id=s.id AND r.task_id=q.task JOIN tasks t ON t.id=q.task
             WHERE q.due<=unixepoch() AND w.status='running' AND s.status='blocked'
             ORDER BY q.due LIMIT 1",
        )
        .fetch_optional(&self.pool)
        .await?
        else {
            return Ok(None);
        };
        let limit = self.check_settings().await?.route_retry_limit;
        let mut entries = Vec::new();
        let routes = self.free_chain(&chain).await?;
        let exhausted = routes.is_empty() || (limit != 0 && rounds >= i64::from(limit));
        if !exhausted {
            for entry in routes {
                if !self
                    .route_is_blocked(&adapter, &entry.provider, &entry.model, &entry.base_url)
                    .await?
                {
                    entries.push(entry);
                }
            }
        }
        // A crash leaves a finite probe lease, never an indefinite claim.
        let mut tx = self.write_txn().await?;
        let claimed = sqlx::query(
            "UPDATE workflow_route_wait SET due=unixepoch()+300
            WHERE step=? AND task=? AND rounds=? AND due<=unixepoch()",
        )
        .bind(&step)
        .bind(&task)
        .bind(rounds)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if claimed == 0 {
            return Ok(None);
        }
        if exhausted {
            sqlx::query("UPDATE workflow_route_wait SET due=NULL WHERE step=?")
                .bind(&step)
                .execute(&mut *tx)
                .await?;
        } else if !entries.is_empty() {
            sqlx::query("UPDATE workflow_route_wait SET rounds=rounds+1 WHERE step=?")
                .bind(&step)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        if exhausted || entries.is_empty() {
            return Ok(None);
        }
        // A provider can pass a small probe but reject the real request.
        // Rotate the starting point to avoid starving later routes.
        let offset = rounds as usize % entries.len();
        entries.rotate_left(offset);
        Ok(Some(RouteCheck {
            run,
            step,
            task,
            round: rounds + 1,
            entries,
        }))
    }

    pub(crate) async fn finish_route_check(
        &self,
        check: &RouteCheck,
        target: Option<i64>,
    ) -> Result<bool> {
        if let Some(id) = target {
            anyhow::ensure!(check.entries.iter().any(|e| e.id == id), "unprobed route");
            let result = self
                .recovery_decision(
                    &check.run,
                    &check.task,
                    "auto-switch",
                    "",
                    0,
                    Some(Cycle {
                        target: Some(id),
                        round: check.round,
                    }),
                )
                .await?;
            return Ok(result["resumed"] == true);
        }
        let limit = self.check_settings().await?.route_retry_limit;
        let delay = 60_i64 * (1 << check.round.min(4));
        let next = (limit == 0 || check.round < i64::from(limit))
            .then(|| chrono::Utc::now().timestamp() + delay);
        self.write_one(
            sqlx::query(
                "UPDATE workflow_route_wait SET due=?
            WHERE step=? AND task=? AND rounds=? AND due IS NOT NULL",
            )
            .bind(next)
            .bind(&check.step)
            .bind(&check.task)
            .bind(check.round),
        )
        .await?;
        Ok(false)
    }
}
