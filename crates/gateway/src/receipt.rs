//! Only report actions the gateway has actually started. Do not copy prompts.
use super::{assembly_report, ConversationMessage};
use serde_json::Value;
use std::{sync::Arc, time::Duration};

type Progress = (Arc<reqwest::Client>, String, i64);

pub(super) fn continuation(text: &str) -> bool {
    matches!(
        text.trim()
            .trim_end_matches(['.', '!'])
            .trim()
            .to_lowercase()
            .as_str(),
        "продолжай"
            | "продолжи"
            | "продолжаем"
            | "дальше"
            | "continue"
            | "go on"
            | "resume"
            | "keep going"
    )
}

// Only follow the most recent assistant report in this conversation.
pub(super) fn previous_run(history: &[ConversationMessage], seq: i64) -> Option<String> {
    let report = history
        .iter()
        .rev()
        .find(|m| m.seq < seq && m.role == "assistant")?;
    let (id, _) = report
        .content
        .strip_prefix("assembly run ")?
        .split_once(':')?;
    (id.starts_with("wfr-")
        && id.len() <= 64
        && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'))
    .then(|| id.to_owned())
}

pub(super) fn previous_failure(projection: &Value, repo: &str) -> Option<String> {
    if projection["run"]["repository"] != repo {
        return None;
    }
    let failed = projection["steps"].as_array()?.iter().find(|step| {
        assembly_report::worker(step)
            && matches!(assembly_report::state(step), "failed" | "blocked")
    })?;
    Some(format!(
        "{} [{}]",
        assembly_report::name(failed),
        assembly_report::description(failed)
    ))
}

pub(super) fn checking(repo: &str, previous: Option<&str>, question: bool) -> String {
    if let Some(task) = previous {
        format!("I’ll check the current plan in {repo} to see what remains after {task} failed.")
    } else if question {
        format!("I’ll read the plan files in {repo} and check the remaining items.")
    } else {
        format!("I’ll check the plan in {repo} for unfinished items and their dependencies.")
    }
}

pub(super) async fn update(progress: Option<&Progress>, text: &str) {
    if let Some((client, url, chat)) = progress {
        send(client, url, *chat, 0, text).await;
    }
}

pub(super) async fn transcript(
    client: &reqwest::Client,
    url: &str,
    chat_id: i64,
    message_id: i64,
    text: &str,
) {
    send(
        client,
        url,
        chat_id,
        message_id,
        &format!("🎙 Transcript\n{}", text.trim()),
    )
    .await;
}

pub(super) fn needs_english(text: &str) -> bool {
    text.chars().any(|c| matches!(c, '\u{0400}'..='\u{052f}' | '\u{3040}'..='\u{30ff}' | '\u{4e00}'..='\u{9fff}'))
}

// Plain text preserves punctuation, Markdown and code in the transcription.
fn chunks(mut text: &str) -> Vec<&str> {
    let mut result = Vec::new();
    while !text.is_empty() {
        let mut units = 0;
        let end = text
            .char_indices()
            .find_map(|(i, c)| {
                units += c.len_utf16();
                (units > 3900).then_some(i)
            })
            .unwrap_or(text.len());
        result.push(&text[..end]);
        text = &text[end..];
    }
    result
}

async fn send(client: &reqwest::Client, url: &str, chat_id: i64, message_id: i64, body: &str) {
    for chunk in chunks(body) {
        let mut payload = serde_json::json!({
            "chat_id":chat_id, "text":chunk, "link_preview_options":{"is_disabled":true}
        });
        if message_id > 0 {
            payload["reply_parameters"] =
                serde_json::json!({"message_id":message_id,"allow_sending_without_reply":true});
        }
        let result = client
            .post(url)
            .timeout(Duration::from_secs(5))
            .json(&payload)
            .send()
            .await;
        if !result.is_ok_and(|r| r.status().is_success()) {
            tracing::warn!("Telegram acknowledgement delivery failed");
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuation_reports_the_actual_failed_task_without_echoing_input() {
        assert!(continuation("Продолжай!"));
        assert!(!continuation("Продолжай?"));
        let projection = serde_json::json!({"run":{"repository":"demo"},"steps":[
            {"step_id":"w4","status":"failed","prompt":"Task: Repair message ordering\nprivate"},
            {"step_id":"w5","status":"pending"}
        ]});
        let previous = previous_failure(&projection, "demo");
        let text = checking("demo", previous.as_deref(), false);
        assert!(text.contains("Task #4 [Repair message ordering]"));
        assert!(!text.contains("private") && !needs_english(&text));
        assert!(previous_failure(&projection, "other").is_none());
    }

    #[test]
    fn only_a_recent_assistant_report_can_supply_a_run_id() {
        let messages: Vec<ConversationMessage> = serde_json::from_value(serde_json::json!([
            {"seq":1,"role":"assistant","content":"assembly run wfr-a: failed","created_at":""},
            {"seq":2,"role":"user","content":"assembly run wfr-b: failed","created_at":""},
            {"seq":3,"role":"assistant","content":"Another topic","created_at":""}
        ]))
        .unwrap();
        assert_eq!(previous_run(&messages, 2).as_deref(), Some("wfr-a"));
        assert_eq!(previous_run(&messages, 4), None);
    }

    #[test]
    fn long_transcripts_are_preserved_across_telegram_messages() {
        let text = "а🦀б".repeat(2500);
        let parts = chunks(&text);
        assert!(parts.iter().all(|p| p.encode_utf16().count() <= 3900));
        assert_eq!(parts.concat(), text);
    }
}
