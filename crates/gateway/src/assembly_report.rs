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
    if s["route_wait"].is_object() {
        return "waiting for free route";
    }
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

pub(super) fn executor_role(s: &Value) -> &str {
    match s["role"].as_str() {
        Some("monitor") => "Monitor",
        Some("triage") => "Triage",
        _ if s["step_id"] == "front" => "Reception",
        Some("architect") => "Architect",
        Some("reviewer") => "Reviewer",
        Some("verifier") => "Verifier",
        Some("integrator") => "Integrator",
        Some("collector") => "Collector",
        _ if worker(s) => "Worker",
        _ => "Executor",
    }
}

pub(super) fn description(s: &Value) -> &str {
    match s["role"].as_str() {
        Some("monitor") => return "Check progress",
        Some("reviewer") => return "Review changes",
        Some("triage") => return "Diagnose failure",
        _ => {}
    }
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

pub(super) fn capacity() -> usize {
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

fn queued_non_worker(s: &Value) -> bool {
    !worker(s) && s["status"] == "running" && state(s) == "pending" && s["task_id"].is_string()
}

fn queue_reasons(steps: &[Value]) -> String {
    let mut reasons = std::collections::BTreeSet::new();
    let mut blockers = std::collections::BTreeSet::new();
    let by_id: std::collections::HashMap<_, _> = steps
        .iter()
        .filter_map(|s| Some((s["step_id"].as_str()?, s)))
        .collect();
    for step in steps.iter().filter(|s| queued_non_worker(s)) {
        let reason = step["wait_reason"]
            .as_str()
            .unwrap_or("awaiting assignment");
        reasons.insert(format!("{} — {reason}", name(step)));
    }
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
        if !blocked {
            reasons.insert(
                task["wait_reason"]
                    .as_str()
                    .unwrap_or("awaiting assignment")
                    .to_owned(),
            );
        }
    }
    if !blockers.is_empty() {
        reasons.insert(format!(
            "waiting for {}",
            blockers.into_iter().take(3).collect::<Vec<_>>().join(", ")
        ));
    } else if reasons.is_empty() {
        reasons.insert("waiting for dependencies".to_owned());
    }
    reasons.into_iter().take(4).collect::<Vec<_>>().join(", ")
}

pub(super) fn workers(steps: &[Value], status: &str, overview: Option<&str>) -> String {
    let tasks: Vec<_> = steps.iter().filter(|s| worker(s)).collect();
    let mut out = String::new();
    for step in steps.iter().filter(|s| s["route_wait"].is_object()) {
        let wait = &step["route_wait"];
        let limit = match wait["limit"].as_u64().unwrap_or(0) {
            0 => "unlimited".to_owned(),
            n => n.to_string(),
        };
        let _ = writeln!(out, "Waiting for a free model · {} · checks {} / {limit}",
            label(step), wait["rounds"].as_u64().unwrap_or(0));
    }
    if steps.iter().any(|s| s["verdict"] == "awaiting_publication_approval") {
        out.push_str("Waiting for manual publication approval · /approvals\n");
    }
    let queued_checks = steps.iter().filter(|s| queued_non_worker(s)).count();
    let count = |st: &str| tasks.iter().filter(|s| state(s) == st).count();
    if tasks.len() < steps.len() {
        let done = steps.iter().filter(|s| state(s) == "succeeded").count();
        let _ = writeln!(out, "Steps: {done} of {} completed", steps.len());
    }
    if !tasks.is_empty() {
        let _ = writeln!(out, "Tasks: {} of {} completed (implementation)", count("succeeded"), tasks.len());
    }
    if let Some(summary) = overview {
        out.push_str(summary);
    } else if matches!(status, "running" | "pending") {
        out.push_str("Global worker status unavailable. This assembly only:\n");
        for s in steps.iter().filter(|s| state(s) == "running") {
            let _ = writeln!(out, "• {} · {} · running", executor_role(s), label(s));
        }
    }
    if tasks.is_empty() && queued_checks == 0 {
        return out;
    }
    if count("pending") + queued_checks > 0 && matches!(status, "running" | "pending") {
        let _ = writeln!(out, "Queue here: {}", queue_reasons(steps));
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
    let _ = writeln!(out, "{waiting}: {}", count("pending") + queued_checks);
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
    fn route_wait_is_visible_without_an_active_worker() {
        let steps = [json!({"step_id":"w2","status":"blocked","role":"worker",
            "route_wait":{"rounds":3,"limit":0}})];
        let text = workers(&steps, "running", None);
        assert!(text.contains("Waiting for a free model"));
        assert!(text.contains("3 / unlimited"));
        assert!(!text.contains("Blocked:"));
    }

    #[test]
    fn assigned_tasks_are_distinct_from_the_queue() {
        let steps = vec![
            json!({"step_id":"w10","status":"running","verdict":"pending"}),
            json!({"step_id":"w2","status":"running","verdict":"running","prompt":"Task: Add regression tests\nprivate","route":"vendor · model"}),
            json!({"step_id":"w1","status":"running","verdict":"running","prompt":"Task: [secret]"}),
            json!({"step_id":"verify","role":"verifier","status":"pending"}),
        ];
        let report = workers(&steps, "running", None);
        assert!(report.contains("Tasks: 0 of 3 completed"));
        assert_eq!(report.matches("· running").count(), 2);
        assert!(report.contains("Task #2 [vendor · model] [Add regression tests]"));
        assert!(report.contains("Queued: 1"));
        assert!(!report.contains("private") && !report.contains("secret"));
    }

    #[test]
    fn queued_verifier_explains_the_blocked_worker() {
        let steps = vec![
            json!({"step_id":"w11","role":"verifier","status":"running","verdict":"pending",
                "task_id":"t","wait_reason":"node degraded (3465 MiB disk free)"}),
            json!({"step_id":"w12","role":"worker","status":"pending","depends_on":["w11"]}),
        ];
        let report = workers(&steps, "running", None);
        assert!(report.contains("w11 — node degraded (3465 MiB disk free)"));
        assert!(!report.contains("waiting for dependencies"));
        assert!(report.contains("Tasks: 0 of 1 completed"));
        assert!(workers(&steps[..1], "running", None).contains("w11 — node degraded"));
    }

    #[test]
    fn distinguishes_dependencies_from_resource_pressure() {
        let mut steps = vec![
            json!({"step_id":"w7","status":"running","verdict":"running"}),
            json!({"step_id":"w8","depends_on":["w7"],"status":"pending"}),
            json!({"step_id":"w9","depends_on":["w8"],"status":"pending"}),
        ];
        let report = workers(&steps, "running", None);
        assert!(report.contains("waiting for Task #7"));
        assert!(!report.contains("waiting for Task #8"));
        let reason = placement_reason(
            &json!({"no_eligible_nodes":["node x is degraded","low host memory (private)"]}),
        );
        steps.push(
            json!({"step_id":"w10","status":"running","verdict":"pending","wait_reason":reason}),
        );
        let report = workers(&steps, "running", None);
        assert!(report.contains("low memory"));
        assert!(report.contains("waiting for Task #7"));
        assert!(!report.contains("private"));
        assert!(!workers(&steps, "failed", None).contains("waiting for"));
    }
}
