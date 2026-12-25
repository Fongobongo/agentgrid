//! Telegram summaries for failed assemblies. Never forward provider bodies,
//! stderr, commands, reasoning, prompts or environment variables to the chat.
use super::{enc, ControlPlane};
use anyhow::Result;
use serde_json::Value;
use std::time::Duration;

fn failed(s: &Value) -> bool {
    matches!(s["status"].as_str(), Some("failed" | "blocked")) || s["verdict"] == "failed"
}

fn brief(s: &Value) -> String {
    let code = s["error_code"].as_str().unwrap_or("");
    let diagnostic = &s["diagnostic"];
    // A hard deadline takes precedence over incidental HTTP errors in tool logs.
    if matches!(code, "timeout" | "agent_timeout") {
        let mut reason = "Истекло время выполнения задачи.".to_owned();
        if let Some(secs) = diagnostic["seconds"].as_u64() {
            reason.push_str(&format!(
                " Шаг выполнялся {} мин {} с.",
                secs / 60,
                secs % 60
            ));
        }
        if s["has_patch"] == true {
            reason.push_str(" Сохранён незавершённый патч.");
        }
        return reason;
    }
    if diagnostic["reason"] == "omp_output_limit" {
        return "Модель несколько раз исчерпала лимит длины ответа без текста или вызова инструмента.".into();
    }
    let reason = match diagnostic["http"].as_u64() {
        Some(401) => "Провайдер отклонил авторизацию (HTTP 401).",
        Some(403) => "Провайдер запретил доступ (HTTP 403).",
        Some(429) => "Превышен лимит запросов модели (HTTP 429).",
        Some(n @ 400..=599) => return format!("Провайдер вернул HTTP {n}."),
        _ => match diagnostic["reason"].as_str() {
            Some("max-tokens") => "Модель исчерпала лимит токенов ответа.",
            Some("blocked") => "DSH заблокировал выполнение.",
            Some("interrupted" | "aborted") => "Выполнение DSH прервано.",
            _ => match code {
                "validation_failed" => "Проверка изменений завершилась ошибкой.",
                "validation_timeout" => "Истекло время проверки изменений.",
                "infrastructure_failed" => "Ошибка подготовки или выполнения задачи на узле.",
                "cancelled" => "Выполнение отменено.",
                "spool_full" => "На узле заполнена очередь событий.",
                _ if s["step_id"] == "arch" => "Архитектор не завершил подготовку плана.",
                _ if s["status"] == "blocked" => "Шаг заблокирован.",
                _ => "Агент не завершил задачу.",
            },
        },
    };
    match diagnostic["exit"].as_i64().filter(|n| *n != 0) {
        Some(exit) => format!("{reason} Код выхода {exit}."),
        None => reason.to_owned(),
    }
}

fn label(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| {
        !s.is_empty()
            && s.len() <= 64
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
    })
}

fn extract(events: &[Value], attempt: &Value, task: &Value) -> Value {
    let mut result = serde_json::json!({
        "route":super::step_models::route(task),
        "attempt":attempt["id"], "number":attempt["number"], "max":task["max_attempts"],
        "adapter":attempt["adapter"], "exit":attempt["exit_code"]
    });
    let time = |key: &str| chrono::DateTime::parse_from_rfc3339(attempt[key].as_str()?).ok();
    if let (Some(start), Some(end)) = (time("started_at"), time("finished_at")) {
        result["seconds"] = (end - start).num_seconds().max(0).into();
    }
    for event in events
        .iter()
        .rev()
        .filter(|e| e["attempt_id"] == attempt["id"])
    {
        let payload = &event["payload"];
        // Older OMP adapters recorded terminal notices as JSON log lines.
        if attempt["adapter"] == "omp" && result["reason"].is_null() {
            let exhausted = match event["type"].as_str() {
                Some("error") => payload["kind"] == "omp_output_limit",
                Some("stdout") => payload["text"]
                    .as_str()
                    .filter(|text| {
                        text.len() <= 4096 && text.contains("Length-stop recovery gave up")
                    })
                    .and_then(|text| serde_json::from_str::<Value>(text).ok())
                    .is_some_and(|v| {
                        v["type"] == "notice"
                            && v["level"] == "error"
                            && v["source"] == "compaction"
                            && v["message"]
                                .as_str()
                                .is_some_and(|m| m.starts_with("Length-stop recovery gave up"))
                    }),
                _ => false,
            };
            if exhausted {
                result["reason"] = "omp_output_limit".into();
            }
        }
        match event["type"].as_str() {
            Some("tool") if result["tool"].is_null() => {
                if let Some(name) = label(&payload["name"]) {
                    result["tool"] = name.into();
                }
            }
            Some("error") if payload["kind"] == "dsh_turn_end" => {
                result["reason"] = payload["reason"].clone();
                result["http"] = payload["http_status"].clone();
                result["provider_code"] = payload["provider_code"].clone();
            }
            Some("stderr" | "error" | "result")
                if result["http"].is_null()
                    && (event["type"] != "result" || payload["is_error"] == true) =>
            {
                let text = payload["text"].as_str().unwrap_or("");
                for status in [401, 403, 429, 500, 502, 503, 504] {
                    if text.contains(&format!("HTTP {status}"))
                        || (status == 429 && text.contains("429 Too Many Requests"))
                    {
                        result["http"] = status.into();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    result
}

impl ControlPlane {
    async fn failure_data(&self, task_id: &str) -> Result<Value> {
        let path = format!("/v1/tasks/{}", enc(task_id));
        let events: Vec<Value> = self
            .get(&format!("{path}/events?tail=32"))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let id = events
            .last()
            .and_then(|e| e["attempt_id"].as_str())
            .ok_or_else(|| anyhow::anyhow!("no attempt events"))?;
        let attempt: Value = self
            .get(&format!("/v1/attempts/{}", enc(id)))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let task: Value = self
            .get(&path)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        anyhow::ensure!(
            attempt["task_id"] == task_id
                && attempt["id"] == id
                && attempt["finished_at"] == task["finished_at"],
            "not the terminal attempt"
        );
        Ok(extract(&events, &attempt, &task))
    }

    pub(super) async fn add_failure_data(&self, projection: &mut Value) {
        let Some(steps) = projection["steps"].as_array_mut() else {
            return;
        };
        // Failure diagnostics must never prevent delivery of the original report.
        let _ = tokio::time::timeout(Duration::from_secs(4), async {
            for step in steps.iter_mut().filter(|s| failed(s)).take(3) {
                if let Some(task) = step["task_id"].as_str() {
                    if let Ok(data) = self.failure_data(task).await {
                        step["route"] = data["route"].clone();
                        step["diagnostic"] = data;
                    }
                }
            }
        })
        .await;
    }
}

pub(super) fn explain(id: &str, projection: &Value, details: bool) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let steps = projection["steps"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    for step in steps
        .iter()
        .filter(|s| failed(s))
        .take(if details { 3 } else { 1 })
    {
        let sid = label(&step["step_id"]).unwrap_or("шаг");
        let sid = super::step_models::step_name(sid);
        let _ = writeln!(out, "⚠ {sid} — {}", brief(step));
        if !details {
            break;
        }
        let d = &step["diagnostic"];
        if let Some(route) = step["route"].as_str() {
            let _ = writeln!(out, "[{route}]");
        }
        if let Some(adapter) = label(&d["adapter"]) {
            let _ = write!(out, "{adapter}");
            if let Some(secs) = d["seconds"].as_i64() {
                let _ = write!(out, " · {} мин {} с", secs / 60, secs % 60);
            }
            if let (Some(n), Some(max)) = (d["number"].as_u64(), d["max"].as_u64()) {
                let _ = write!(out, " · попытка {n} из {max}");
            }
            out.push('\n');
        }
        if let Some(tool) = label(&d["tool"]) {
            let _ = writeln!(out, "Последний инструмент — {tool}");
        }
        if let Some(code) = label(&step["error_code"]) {
            let _ = writeln!(out, "Ошибка — {code}");
        }
        if let Some(code) = label(&d["provider_code"]) {
            let _ = writeln!(out, "Ответ провайдера — {code}");
        }
        if let Some(task) = label(&step["task_id"]) {
            let _ = writeln!(out, "Задача {task}");
        }
        if let Some(attempt) = label(&d["attempt"]) {
            let _ = writeln!(out, "Запуск {attempt}");
        }
    }
    if !details && !out.is_empty() {
        let _ = writeln!(out, "/why {id}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn failed_arch_is_explained_without_leaking_transcripts() {
        let task = json!({"max_attempts":1,"prompt":"private"});
        let attempt = json!({"id":"a","adapter":"dsh","number":1,"exit_code":1,
            "started_at":"2026-12-22T16:09:08Z","finished_at":"2026-12-22T16:14:56Z"});
        let events = [
            json!({"attempt_id":"old","type":"error","payload":{"text":"HTTP 403"}}),
            json!({"attempt_id":"a","type":"tool","payload":{"name":"read","input":"private"}}),
            json!({"attempt_id":"a","type":"result","payload":{"text":"private HTTP 401"}}),
        ];
        let projection = json!({"steps":[{"status":"failed","error_code":"agent_failed",
            "step_id":"arch","task_id":"task","diagnostic":extract(&events,&attempt,&task)}]});
        let short = explain("wfr-test", &projection, false);
        assert!(short.contains("Код выхода 1") && short.contains("/why wfr-test"));
        let details = explain("wfr-test", &projection, true);
        assert!(details.contains("5 мин 48 с") && details.contains("попытка 1 из 1"));
        assert!(details.contains("read"));
        assert!(!details.contains("private") && !details.contains("HTTP"));
    }

    #[test]
    fn recognizes_both_omp_limit_formats_without_echoing_logs() {
        let notice = json!({"type":"notice","source":"compaction","level":"error",
            "message":"Length-stop recovery gave up after 3 consecutive attempts private"});
        for event in [
            json!({"type":"stdout","attempt_id":"a","payload":{"text":notice.to_string()}}),
            json!({"type":"error","attempt_id":"a","payload":{"kind":"omp_output_limit"}}),
        ] {
            let data = extract(&[event], &json!({"id":"a","adapter":"omp"}), &Value::Null);
            assert_eq!(data["reason"], "omp_output_limit");
            assert!(!data.to_string().contains("private"));
        }
    }

    #[test]
    fn timeout_reports_elapsed_time_and_recoverable_patch() {
        let s = json!({"error_code":"timeout", "has_patch":true,
            "diagnostic":{"seconds":3605,"exit":-1,"http":429}});
        let text = brief(&s);
        assert!(text.contains("60 мин 5 с") && text.contains("патч"));
        assert!(!text.contains("429") && !text.contains("-1"));
        assert!(!brief(&json!({"error_code":"timeout"})).contains("патч"));
    }

    #[test]
    fn typed_provider_error_wins_over_generic_agent_failure() {
        let events = [json!({"attempt_id":"a","type":"error","payload":{
            "kind":"dsh_turn_end","http_status":429,"provider_code":"RATE_LIMIT","text":"private"
        }})];
        let s = json!({"error_code":"agent_failed","diagnostic":
            extract(&events, &json!({"id":"a"}), &Value::Null)});
        assert!(brief(&s).contains("429"));
        assert!(!brief(&s).contains("private"));
        assert!(brief(&json!({"error_code":"validation_timeout"})).contains("проверки"));
    }
}
