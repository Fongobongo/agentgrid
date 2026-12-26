//! Shared display slots for concurrent assemblies. A slot follows its task
//! until it finishes, even when a lower numbered slot becomes free.
use crate::{
    assembly_report::{capacity, label, state, worker},
    enc, pending_run, step_models, ControlPlane,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    fmt::Write,
    time::Duration,
};

#[derive(serde::Deserialize)]
struct Row {
    run: String,
    chat: Option<i64>,
    task: Option<String>,
    step: Option<String>,
    title: Option<String>,
}

#[derive(Default)]
pub(super) struct Slots(HashMap<String, usize>);

impl Slots {
    fn assign(&mut self, rows: &[Row]) -> BTreeMap<usize, usize> {
        self.0
            .retain(|id, _| rows.iter().any(|r| r.task.as_ref() == Some(id)));
        let mut occupied = BTreeMap::new();
        for (index, row) in rows.iter().enumerate() {
            let Some(task) = &row.task else { continue };
            let slot = if let Some(slot) = self.0.get(task) {
                *slot
            } else {
                let slot = (1..).find(|n| !self.0.values().any(|v| v == n)).unwrap();
                self.0.insert(task.clone(), slot);
                slot
            };
            occupied.insert(slot, index);
        }
        occupied
    }
}

impl ControlPlane {
    pub(super) async fn overview(
        &self,
        run: &str,
        chat: i64,
        projection: &Value,
    ) -> Option<String> {
        let steps = projection["steps"].as_array()?;
        let rows = self
            .get("/v1/assembly-series/workers")
            .timeout(Duration::from_secs(2))
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?
            .json::<Vec<Row>>()
            .await
            .ok()?;
        // Never combine two different revisions of this run.
        let local: Vec<_> = steps
            .iter()
            .filter(|s| worker(s) && state(s) == "running")
            .collect();
        if !rows.iter().any(|r| r.run == run)
            || rows
                .iter()
                .filter(|r| r.run == run && r.task.is_some())
                .count()
                != local.len()
            || local.iter().any(|s| {
                !rows.iter().any(|r| {
                    r.run == run && r.task.is_some() && r.task.as_deref() == s["task_id"].as_str()
                })
            })
        {
            return None;
        }
        let busy = self.slots.lock().ok()?.assign(&rows);
        let mut others = BTreeMap::new();
        for r in &rows {
            if r.run != run {
                others
                    .entry(r.run.as_str())
                    .or_insert_with(|| match r.chat {
                        Some(owner) => owner == chat,
                        None => pending_run::belongs_to(self, &r.run, chat),
                    });
            }
        }
        let slots = capacity();
        let mut out = format!(
            "Workers: {} of {slots} busy globally · {} here\n",
            busy.len(),
            local.len()
        );
        let mut remaining = Duration::from_secs(2);
        for (&slot, &index) in busy.iter().take(8) {
            let r = &rows[index];
            let task = r.task.as_deref()?;
            let details = if r.run == run {
                label(local.iter().find(|s| s["task_id"] == task)?)
            } else if others[r.run.as_str()] {
                let mut step = json!({"step_id":r.step,"role":"worker","prompt":r.title});
                let start = tokio::time::Instant::now();
                if !remaining.is_zero() {
                    let result = self
                        .get(&format!("/v1/tasks/{}", enc(task)))
                        .timeout(remaining.min(Duration::from_millis(800)))
                        .send()
                        .await;
                    if let Ok(resp) = result.and_then(|r| r.error_for_status()) {
                        if let Ok(data) = resp.json::<Value>().await {
                            if data["id"] == task {
                                step["route"] = step_models::route(&data).into();
                            }
                        }
                    }
                    remaining = remaining.saturating_sub(start.elapsed());
                }
                format!(
                    "{} · {}",
                    label(&step),
                    r.run.chars().take(12).collect::<String>()
                )
            } else {
                "another assembly".to_owned()
            };
            let _ = writeln!(out, "• Worker {slot} — {details} · running");
        }
        let free = slots.saturating_sub(busy.len());
        if free > 0 {
            let _ = writeln!(out, "Free slots: {free}");
        }
        if !others.is_empty() {
            let _ = writeln!(out, "Other active assemblies: {}", others.len());
            for (id, _) in others.iter().filter(|(_, visible)| **visible).take(4) {
                let _ = writeln!(out, "/show {id}");
            }
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn concurrent_runs_share_numbers_and_reuse_only_free_slots() {
        let mut slots = Slots::default();
        let mut rows: Vec<Row> = serde_json::from_value(json!([
            {"run":"one","task":"a","step":"w3"},
            {"run":"two","task":"b","step":"w8"},
            {"run":"planning"}
        ]))
        .unwrap();
        assert_eq!(slots.assign(&rows), BTreeMap::from([(1, 0), (2, 1)]));
        rows.reverse();
        assert_eq!(slots.assign(&rows), BTreeMap::from([(1, 2), (2, 1)]));
        rows.pop();
        assert_eq!(slots.assign(&rows), BTreeMap::from([(2, 1)]));
        rows[0].task = Some("c".into());
        assert_eq!(slots.assign(&rows), BTreeMap::from([(1, 0), (2, 1)]));
    }
}
