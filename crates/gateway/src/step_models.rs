use super::{
    assembly_report::{state, worker},
    enc, ControlPlane,
};
use serde_json::Value;
use std::time::Duration;

pub(super) fn step_name(id: &str) -> &str {
    if id == "front" {
        "reception"
    } else {
        id
    }
}

// Read the task's current route after fallback, never today's catalog default.
pub(super) fn route(task: &Value) -> Option<String> {
    let adapter = task["adapter"].as_str()?;
    let raw = if adapter.starts_with("opencode") {
        task["opencode_override"]["model"].as_str()?
    } else {
        task["adapter_env_overrides"][agentgrid_common::model_env_key(adapter)].as_str()?
    };
    if raw.is_empty()
        || raw.len() > 160
        || !raw
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.:/@+".contains(&c))
        || raw.contains("://")
    {
        return None;
    }
    let Some((provider, model)) = raw.split_once('/') else {
        return Some(raw.to_string());
    };
    let provider = provider.strip_prefix("ag-").unwrap_or(provider);
    let model = model
        .strip_prefix(provider)
        .and_then(|s| s.strip_prefix('/'))
        .unwrap_or(model);
    Some(format!("{provider} · {model}"))
}

pub(super) fn pending(step: &Value) -> bool {
    state(step) == "pending"
}

// Fetch routes for the same rows the chat will display. Missing start
// timestamps must never displace a failed worker from the visible list.
pub(super) fn prioritize(steps: &mut [Value]) {
    steps.sort_by_key(|s| {
        let rank = if matches!(s["status"].as_str(), Some("failed" | "blocked"))
            || s["verdict"] == "failed"
        {
            0
        } else if pending(s) {
            3
        } else if s["status"] == "running" || s["verdict"] == "running" {
            1
        } else {
            2
        };
        (
            rank,
            std::cmp::Reverse(s["started_at"].as_str().unwrap_or("").to_owned()),
        )
    });
}

impl ControlPlane {
    async fn wait_reason(&self, data: &Value) -> String {
        let reason = super::assembly_report::placement_reason(data);
        if reason == "node degraded" {
            if let Some(mb) = self.degraded_free_disk(data).await {
                return format!("{reason} ({mb} MiB disk free)");
            }
        }
        reason.into()
    }

    // The node may degrade before reaching the scheduler's hard disk floor.
    // Report the observed space without attributing other failures to disk.
    async fn degraded_free_disk(&self, data: &Value) -> Option<u64> {
        let node = data["nodes"]
            .as_array()?
            .iter()
            .find(|n| n["status"] == "degraded")?["node_id"]
            .as_str()?;
        let info: Value = self
            .get(&format!("/v1/nodes/{}", enc(node)))
            .timeout(Duration::from_millis(350))
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?
            .json()
            .await
            .ok()?;
        if info["id"] != node {
            return None;
        }
        info["free_disk_mb"].as_u64().filter(|n| *n > 0)
    }

    pub(super) async fn add_step_routes(&self, projection: &mut Value) {
        let Some(steps) = projection["steps"].as_array_mut() else {
            return;
        };
        prioritize(steps);
        let last = super::assembly_report::latest_completed(steps)
            .and_then(|s| s["step_id"].as_str())
            .map(str::to_owned);
        // Bound extra lookups to visible rows, outside the regular polling loop.
        let _ = tokio::time::timeout(Duration::from_secs(4), async {
            // Only dispatched tasks have a scheduler decision. Unstarted
            // dependencies are explained locally from the workflow graph.
            for step in steps
                .iter_mut()
                .filter(|s| pending(s) && s["status"] == "running" && s["task_id"].is_string())
                .take(4)
            {
                let id = step["task_id"].as_str().unwrap();
                let path = format!("/v1/tasks/{}/eligibility", enc(id));
                if let Ok(Ok(data)) = tokio::time::timeout(Duration::from_millis(400), async {
                    self.get(&path)
                        .send()
                        .await?
                        .error_for_status()?
                        .json::<Value>()
                        .await
                })
                .await
                {
                    if data["task_id"] == id {
                        step["wait_reason"] = self.wait_reason(&data).await.into();
                    }
                }
            }
            for step in steps
                .iter_mut()
                .filter(|s| {
                    !pending(s)
                        && (!worker(s)
                            || state(s) != "succeeded"
                            || s["step_id"].as_str() == last.as_deref())
                })
                .take(20)
            {
                if step["route"].is_string() {
                    continue;
                }
                let Some(id) = step["task_id"].as_str() else {
                    continue;
                };
                let Ok(res) = self.get(&format!("/v1/tasks/{}", enc(id))).send().await else {
                    continue;
                };
                if !res.status().is_success() {
                    continue;
                }
                let Ok(task) = res.json::<Value>().await else {
                    continue;
                };
                if task["id"] == id {
                    if let Some(name) = route(&task) {
                        step["route"] = name.into();
                    }
                }
            }
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_reception_is_renamed_and_the_actual_provider_survives_fallback() {
        let mut steps = Vec::new();
        for (id, model) in [
            ("front", "ag-agentrouter/deepseek-v4.1-flash"),
            ("arch", "tokenharbor-front/deepseek-v4.1-flash:free"),
            ("w1", "nvidia/nvidia/nemotron"),
        ] {
            let task = json!({"adapter":"dsh","adapter_env_overrides":{
                "AGENTGRID_DSH_MODEL":model, "API_KEY":"private"}});
            steps.push(json!({"step_id":id,"route":route(&task),"verdict":"running"}));
        }
        let text = crate::fmt_run_summary("wfr-test", "running", &json!({"steps":steps}), "", None);
        assert!(text.contains("reception [agentrouter · deepseek-v4.1-flash]"));
        assert!(text.contains("arch [tokenharbor-front · deepseek-v4.1-flash:free]"));
        assert!(text.contains("Task #1 [nvidia · nemotron]"));
        assert!(!text.contains("private"));
    }
}
