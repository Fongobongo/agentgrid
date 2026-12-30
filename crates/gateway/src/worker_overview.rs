//! Shared display slots for concurrent assemblies. A slot follows its task
//! until it finishes, even when a lower numbered slot becomes free.
use crate::{
    assembly_report::{capacity, executor_role, label, state},
    enc, pending_run, step_models, ControlPlane,
};
use serde_json::Value;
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

#[derive(serde::Deserialize)]
struct ActiveTask {
    id: String,
    status: String,
    assigned_attempt_id: Option<String>,
}

#[derive(serde::Deserialize)]
struct Page {
    items: Vec<ActiveTask>,
    next_cursor: Option<String>,
}

#[derive(Default)]
struct Activity {
    // Keep only identifiers and status from the global task list. Never render
    // a task prompt, route or run ID from another chat.
    tasks: BTreeMap<String, String>,
    steps: HashMap<String, (String, Value)>,
}

impl Activity {
    fn add(&mut self, task: ActiveTask) {
        if task.assigned_attempt_id.is_some()
            && matches!(task.status.as_str(), "assigned" | "running" | "validating")
        {
            self.tasks.insert(task.id, task.status);
        }
    }

    fn attach(&mut self, run: &str, projection: &Value) -> Option<()> {
        for step in projection["steps"].as_array()? {
            if state(step) != "running" {
                continue;
            }
            let id = step["task_id"].as_str()?;
            // A transition between snapshots must not produce a false zero.
            if !self.tasks.contains_key(id) {
                return None;
            }
            self.steps.insert(id.to_owned(), (run.into(), step.clone()));
        }
        Some(())
    }

    fn auxiliary(&mut self, run: &str, workflow: &Value) {
        for step in workflow["steps"].as_array().into_iter().flatten() {
            for (key, role) in [("monitor_task_id", "monitor"), ("triage_task_id", "triage")] {
                if let Some(id) = step[key].as_str().filter(|id| self.tasks.contains_key(*id)) {
                    self.steps.insert(
                        id.into(),
                        (
                            run.into(),
                            serde_json::json!({
                                "step_id":step["step_id"], "role":role, "task_id":id
                            }),
                        ),
                    );
                }
            }
        }
    }

    fn render(
        &self,
        run: &str,
        visible: &BTreeMap<String, bool>,
        slots: &mut Slots,
        capacity: usize,
        reserve: usize,
    ) -> String {
        let rows: Vec<_> = self
            .tasks
            .keys()
            .map(|task| Row {
                run: self
                    .steps
                    .get(task)
                    .map(|s| s.0.clone())
                    .unwrap_or_default(),
                chat: None,
                task: Some(task.clone()),
            })
            .collect();
        let busy = slots.assign(&rows);
        let here = rows.iter().filter(|row| row.run == run).count();
        let priority = self
            .steps
            .values()
            .filter(|(_, s)| {
                (s["step_id"] == "front" && s["role"] == "architect") || s["role"] == "monitor"
            })
            .count();
        let regular = busy.len().saturating_sub(priority);
        let free = capacity
            .saturating_sub(regular)
            .min((capacity + reserve).saturating_sub(busy.len()));
        let mut out = format!("Executors: {} active globally · {here} here\n", busy.len());
        for (number, index) in busy {
            let row = &rows[index];
            let Some(task) = row.task.as_ref() else {
                continue;
            };
            let details = match self.steps.get(task) {
                Some((owner, s)) if owner == run || visible.get(owner) == Some(&true) => {
                    let suffix = if owner == run {
                        String::new()
                    } else {
                        format!(" · {}", owner.chars().take(12).collect::<String>())
                    };
                    format!("{} · {}{suffix}", executor_role(s), label(s))
                }
                Some(_) => "another assembly".to_owned(),
                None => "other task".to_owned(),
            };
            let _ = writeln!(out, "• #{number} {details} · {}", self.tasks[task]);
        }
        let _ = writeln!(
            out,
            "Regular slots: {regular} of {capacity} busy · {free} free"
        );
        let others = visible
            .len()
            .saturating_sub(usize::from(visible.contains_key(run)));
        if others > 0 {
            let _ = writeln!(out, "Other active assemblies: {others}");
            for (id, _) in visible
                .iter()
                .filter(|(id, show)| id.as_str() != run && **show)
                .take(4)
            {
                let _ = writeln!(out, "/show {id}");
            }
        }
        out
    }
}

impl ControlPlane {
    async fn active_tasks(&self, status: &str) -> Option<Vec<ActiveTask>> {
        let path = format!("/v1/tasks?status={status}&limit=1000");
        let mut uri = path.clone();
        let mut all = Vec::new();
        loop {
            let page = self
                .get(&uri)
                .send()
                .await
                .ok()?
                .error_for_status()
                .ok()?
                .json::<Page>()
                .await
                .ok()?;
            all.extend(page.items);
            let Some(cursor) = page.next_cursor else {
                return Some(all);
            };
            let (at, id) = cursor.split_once(',')?;
            uri = format!("{path}&after_created_at={}&after_id={}", enc(at), enc(id));
        }
    }

    pub(super) async fn overview(
        &self,
        run: &str,
        chat: i64,
        projection: &Value,
    ) -> Option<String> {
        tokio::time::timeout(
            Duration::from_secs(5),
            self.executor_overview(run, chat, projection),
        )
        .await
        .ok()?
    }

    async fn executor_overview(&self, run: &str, chat: i64, projection: &Value) -> Option<String> {
        // The series endpoint identifies assemblies and their chat owners.
        // Its worker rows omit other roles, so occupancy comes from all live tasks.
        let (assigned, running, validating, runs) = tokio::join!(
            self.active_tasks("assigned"),
            self.active_tasks("running"),
            self.active_tasks("validating"),
            async {
                self.get("/v1/assembly-series/workers")
                    .send()
                    .await
                    .ok()?
                    .error_for_status()
                    .ok()?
                    .json::<Vec<Row>>()
                    .await
                    .ok()
            }
        );
        let mut a = Activity::default();
        for t in assigned?.into_iter().chain(running?).chain(validating?) {
            a.add(t)
        }
        let mut visible = BTreeMap::new();
        for row in runs? {
            let owner = row
                .chat
                .map(|id| id == chat)
                .unwrap_or_else(|| pending_run::belongs_to(self, &row.run, chat));
            visible.insert(row.run, owner);
        }
        if !visible.contains_key(run) {
            return None;
        }
        a.attach(run, projection)?;
        for id in visible.keys().filter(|id| id.as_str() != run) {
            if a.tasks.len() == a.steps.len() {
                break;
            }
            let other = self
                .get(&format!("/v1/workflow-runs/{}/projection", enc(id)))
                .send()
                .await
                .ok()?
                .error_for_status()
                .ok()?
                .json::<Value>()
                .await
                .ok()?;
            a.attach(id, &other)?;
        }
        for id in visible.keys() {
            if a.tasks.len() == a.steps.len() {
                break;
            }
            let detail = self
                .get(&format!("/v1/workflow-runs/{}", enc(id)))
                .send()
                .await
                .ok()?
                .error_for_status()
                .ok()?
                .json::<Value>()
                .await
                .ok()?;
            a.auxiliary(id, &detail);
        }
        for (id, (owner, step)) in &mut a.steps {
            if step["route"].is_string() || (owner != run && visible.get(owner) != Some(&true)) {
                continue;
            }
            if let Ok(resp) = self
                .get(&format!("/v1/tasks/{}", enc(id)))
                .timeout(Duration::from_millis(800))
                .send()
                .await
            {
                if let Ok(task) = resp.json::<Value>().await {
                    if task["id"] == id.as_str() {
                        step["route"] = step_models::route(&task).into()
                    }
                }
            }
        }
        let reserve =
            usize::from(std::env::var("AGENTGRID_RESERVE_FRONT_SLOT").as_deref() == Ok("1"));
        let mut slots = self.slots.lock().ok()?;
        Some(a.render(run, &visible, &mut slots, capacity(), reserve))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn active(id: &str, status: &str) -> ActiveTask {
        ActiveTask {
            id: id.into(),
            status: status.into(),
            assigned_attempt_id: Some(format!("attempt-{id}")),
        }
    }

    #[test]
    fn one_integrator_occupies_a_slot_and_is_shown_once_in_both_reports() {
        let mut a = Activity::default();
        let projection = json!({"steps":[
            {"step_id":"fix-1","role":"integrator","status":"running","verdict":"running","task_id":"a",
             "route":"vendor · model","prompt":"Task: Correct the rejected changes (3 of 5)\nprivate"},
            {"step_id":"w7","role":"worker","status":"pending","depends_on":["fix-1"]}
        ]});
        assert!(a.attach("one", &projection).is_none());
        a.add(active("a", "assigned"));
        a.add(active("a", "running"));
        a.add(active("b", "queued"));
        a.attach("one", &projection).unwrap();
        let overview = a.render("one", &BTreeMap::new(), &mut Slots::default(), 4, 1);
        for report in [
            crate::assembly_progress("one", &projection, Duration::ZERO, Some(&overview)),
            crate::fmt_run_summary("one", "running", &projection, "", Some(&overview)),
        ] {
            assert!(report.contains("1 active globally · 1 here"));
            assert!(report.contains("1 of 4 busy · 3 free"));
            assert_eq!(
                report
                    .matches("Integrator · fix-1 [vendor · model]")
                    .count(),
                1
            );
            assert!(!report.contains("private"));
        }
    }

    #[test]
    fn all_roles_are_listed_and_reserved_work_is_separate() {
        let mut a = Activity::default();
        let mut steps = Vec::new();
        for role in [
            "worker",
            "integrator",
            "reviewer",
            "verifier",
            "collector",
            "architect",
            "front",
        ] {
            let state = if role == "verifier" {
                "validating"
            } else {
                "running"
            };
            a.add(active(role, state));
            steps.push(json!({"step_id":role,"task_id":role,"role":if role=="front" {"architect"} else {role},
                "verdict":"running","status":"running"}));
        }
        a.attach("one", &json!({"steps":steps})).unwrap();
        a.add(active("m", "assigned"));
        a.add(active("t", "running"));
        a.auxiliary(
            "one",
            &json!({"steps":[{"step_id":"w1","monitor_task_id":"m","triage_task_id":"t"}]}),
        );
        a.add(active("other", "running"));
        a.attach("two",&json!({"steps":[{"step_id":"secret","task_id":"other","status":"running","role":"worker","route":"hidden"}]})).unwrap();
        let output = a.render(
            "one",
            &BTreeMap::from([("one".into(), true), ("two".into(), false)]),
            &mut Slots::default(),
            10,
            1,
        );
        for role in [
            "Worker",
            "Integrator",
            "Reviewer",
            "Verifier",
            "Collector",
            "Architect",
            "Reception",
            "Monitor",
            "Triage",
        ] {
            assert!(output.contains(&format!("{role} ·")), "{output}");
        }
        assert_eq!(output.matches("• #").count(), 10);
        assert!(output.contains("10 active globally · 9 here"));
        assert!(output.contains("8 of 10 busy · 1 free"));
        assert!(output.contains("· validating") && output.contains("· assigned"));
        assert!(!output.contains("secret") && !output.contains("hidden"));
    }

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
