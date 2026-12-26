use crate::step_models::step_name;
use serde_json::Value;
use std::fmt::Write;

fn number(s: &Value) -> Option<u32> {
    s["step_id"].as_str()?.strip_prefix('w')?.parse().ok()
}

pub(super) fn worker(s: &Value) -> bool {
    s["role"] == "worker" || (s["role"].is_null() && number(s).is_some())
}

pub(super) fn state(s: &Value) -> &str {
    // A dispatched workflow step can still be queued for a node or retry.
    match s["status"].as_str() {
        Some(status @ ("failed" | "blocked" | "cancelled" | "skipped" | "succeeded")) => status,
        status => s["verdict"].as_str().or(status).unwrap_or(if worker(s) {
            "pending"
        } else {
            "unknown"
        }),
    }
}

pub(super) fn description(s: &Value) -> &str {
    match s["step_id"].as_str() {
        Some("front") => return "Review the request",
        Some("arch") => return "Plan the work",
        Some("collect") => return "Merge changes",
        Some("verify") => return "Verify the changes",
        _ => {}
    }
    let prompt = s["prompt"].as_str().unwrap_or("").trim();
    // Only the dedicated public title may be echoed. Never truncate a private prompt.
    if let Some(title) = public_title(prompt) {
        return title;
    }
    let hint = prompt.chars().take(240).collect::<String>().to_lowercase();
    if hint.contains("атомар") && hint.contains("реплик") {
        "Create the task and save the message atomically"
    } else if hint.contains("повторной доставки") || hint.contains("idempoten") {
        "Prevent duplicate deliveries"
    } else if s["role"] == "verifier" {
        "Verify the changes"
    } else if s["role"] == "collector" || s["role"] == "integrator" {
        "Merge changes"
    } else if hint.contains("тест") || hint.contains("test") {
        "Check test coverage"
    } else {
        "Work on the plan item"
    }
}

pub(super) fn public_title(prompt: &str) -> Option<&str> {
    if let Some(title) = prompt.lines().next().and_then(|l| l.strip_prefix("Task: ")) {
        let title = title.trim();
        if title.len() <= 70
            && title.split_whitespace().count() >= 2
            && title.split_whitespace().all(|w| w.len() <= 24)
            && title
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b" -.,()".contains(&c))
        {
            return Some(title);
        }
    }
    None
}

pub(super) fn name(s: &Value) -> String {
    let id = step_name(s["step_id"].as_str().unwrap_or("step"));
    if worker(s) {
        number(s).map_or_else(|| format!("Task {id}"), |n| format!("Task #{n}"))
    } else {
        id.to_owned()
    }
}

pub(super) fn label(s: &Value) -> String {
    let name = name(s);
    let route = s["route"].as_str().unwrap_or("route unavailable");
    format!("{name} [{route}] [{}]", description(s))
}

pub(super) fn latest_completed(steps: &[Value]) -> Option<&Value> {
    steps
        .iter()
        .filter(|s| worker(s) && state(s) == "succeeded")
        .max_by_key(|s| (s["finished_at"].as_str(), number(s)))
}

fn capacity() -> usize {
    let reserve = usize::from(std::env::var("AGENTGRID_RESERVE_FRONT_SLOT").as_deref() == Ok("1"));
    std::env::var("AGENTGRID_MAX_CONCURRENCY")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .map_or(4, |n| n.saturating_sub(reserve).max(1))
}

// Only expose known scheduler categories, never arbitrary diagnostics.
pub(super) fn placement_reason(data: &Value) -> &'static str {
    let reasons = data["no_eligible_nodes"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    for (marker, message) in [
        ("low host memory", "low memory"),
        ("worker memory budget", "memory reserved for active builds"),
        ("high load", "high CPU load"),
        ("worker CPU budget", "high CPU load"),
        ("low disk", "low disk space"),
        ("worker slots occupied", "worker capacity in use"),
        ("at capacity", "node at capacity"),
        (" is degraded", "node degraded"),
        (" is offline", "node offline"),
        ("missing adapter", "adapter unavailable"),
    ] {
        if reasons
            .iter()
            .any(|r| r.as_str().is_some_and(|s| s.contains(marker)))
        {
            return message;
        }
    }
    if data["nodes"].as_array().is_some_and(Vec::is_empty) || !reasons.is_empty() {
        "no eligible node"
    } else {
        "awaiting assignment"
    }
}

fn idle_reasons(steps: &[Value], status: &str, slots: usize) -> Vec<String> {
    if !matches!(status, "running" | "pending") {
        return vec![format!("assembly {status}"); slots];
    }
    let mut reasons = Vec::new();
    let mut blockers = std::collections::BTreeSet::new();
    let by_id: std::collections::HashMap<_, _> = steps
        .iter()
        .filter_map(|s| Some((s["step_id"].as_str()?, s)))
        .collect();
    for task in steps.iter().filter(|s| worker(s) && state(s) == "pending") {
        let mut blocked = false;
        for dep in task["depends_on"].as_array().into_iter().flatten() {
            if let Some(parent) = dep.as_str().and_then(|id| by_id.get(id)) {
                if state(parent) != "succeeded" {
                    blocked = true;
                    if state(parent) == "running" {
                        blockers.insert(name(parent));
                    }
                }
            }
        }
        if !blocked && reasons.len() < slots {
            reasons.push(
                task["wait_reason"]
                    .as_str()
                    .unwrap_or("awaiting assignment")
                    .to_owned(),
            );
        }
    }
    let rest = if !blockers.is_empty() {
        format!(
            "waiting for {}",
            blockers.into_iter().take(3).collect::<Vec<_>>().join(", ")
        )
    } else if steps.iter().any(|s| worker(s) && state(s) == "pending") {
        "no other ready tasks".to_owned()
    } else if steps.iter().any(|s| worker(s) && state(s) == "running") {
        "no additional tasks".to_owned()
    } else {
        "worker phase complete".to_owned()
    };
    reasons.resize(slots, rest);
    reasons
}

pub(super) fn workers(steps: &[Value], status: &str) -> String {
    let tasks: Vec<_> = steps.iter().filter(|s| worker(s)).collect();
    if tasks.is_empty() {
        return String::new();
    }
    let count = |st: &str| tasks.iter().filter(|s| state(s) == st).count();
    let mut active: Vec<_> = tasks.iter().filter(|s| state(s) == "running").collect();
    active.sort_by_key(|s| (s["started_at"].as_str(), number(s)));
    let slots = capacity().max(active.len());
    let mut out = format!(
        "Tasks: {} of {} completed\nWorkers: {} of {slots} busy\n",
        count("succeeded"),
        tasks.len(),
        active.len()
    );
    let idle = idle_reasons(steps, status, slots.min(8).saturating_sub(active.len()));
    for i in 0..slots.min(8) {
        if let Some(s) = active.get(i) {
            let _ = writeln!(out, "• Worker {} — {} · running", i + 1, label(s));
        } else {
            let _ = writeln!(
                out,
                "• Worker {} — idle ({})",
                i + 1,
                idle[i - active.len()]
            );
        }
    }
    if status == "succeeded" {
        if let Some(last) = latest_completed(steps) {
            let _ = writeln!(out, "Last completed: {}", label(last));
        }
    }
    let waiting = if matches!(status, "failed" | "cancelled" | "succeeded") {
        "Not run"
    } else {
        "Queued"
    };
    let _ = writeln!(out, "{waiting}: {}", count("pending"));
    for st in ["failed", "blocked", "skipped", "cancelled"] {
        let n = count(st);
        if n > 0 {
            let _ = writeln!(out, "{n} {st}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn assigned_tasks_are_distinct_from_the_queue() {
        let steps = vec![
            json!({"step_id":"w10","status":"running","verdict":"pending"}),
            json!({"step_id":"w2","status":"running","verdict":"running","prompt":"Task: Add regression tests\nprivate","route":"vendor · model"}),
            json!({"step_id":"w1","status":"running","verdict":"running","prompt":"Task: [secret]"}),
            json!({"step_id":"verify","role":"verifier","status":"pending"}),
        ];
        let report = workers(&steps, "running");
        assert!(report.contains("Tasks: 0 of 3 completed"));
        assert!(report.contains("Workers: 2 of 4 busy"));
        assert!(report.contains("Worker 2 — Task #2 [vendor · model] [Add regression tests]"));
        assert!(report.contains("Queued: 1"));
        assert!(!report.contains("private") && !report.contains("secret"));
    }

    #[test]
    fn distinguishes_dependencies_from_resource_pressure() {
        let mut steps = vec![
            json!({"step_id":"w7","status":"running","verdict":"running"}),
            json!({"step_id":"w8","depends_on":["w7"],"status":"pending"}),
            json!({"step_id":"w9","depends_on":["w8"],"status":"pending"}),
        ];
        let report = workers(&steps, "running");
        assert_eq!(report.matches("idle (waiting for Task #7)").count(), 3);
        assert!(!report.contains("waiting for Task #8"));
        let reason = placement_reason(
            &json!({"no_eligible_nodes":["node x is degraded","low host memory (private)"]}),
        );
        steps.push(
            json!({"step_id":"w10","status":"running","verdict":"pending","wait_reason":reason}),
        );
        let report = workers(&steps, "running");
        assert_eq!(report.matches("idle (low memory)").count(), 1);
        assert_eq!(report.matches("idle (waiting for Task #7)").count(), 2);
        assert!(!report.contains("private"));
        assert!(!workers(&steps, "failed").contains("waiting for"));
    }
}
