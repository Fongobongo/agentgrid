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
    for i in 0..slots.min(8) {
        if let Some(s) = active.get(i) {
            let _ = writeln!(out, "• Worker {} — {} · running", i + 1, label(s));
        } else {
            let _ = writeln!(out, "• Worker {} — idle", i + 1);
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
}
