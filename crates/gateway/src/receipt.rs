//! Short Telegram acknowledgements, kept out of conversation history.
use std::time::Duration;

fn start(text: &str, voice: bool) -> Option<String> {
    let mut words = text.split_whitespace();
    let first = words.next()?;
    let (action, subject) = match first.split('@').next()? {
        "/run" => {
            words.next()?;
            words.next()?;
            ("Готовлю запуск задачи", words.collect::<Vec<_>>().join(" "))
        }
        "/assemble" => {
            words.next()?;
            ("Готовлю сборку", words.collect::<Vec<_>>().join(" "))
        }
        _ if first.starts_with('/') => return None,
        _ if super::ordered_publication(text) => {
            return Some(
                "Проверю порядок задач и подготовлю отдельные коммиты для каждого пункта.".into(),
            )
        }
        _ if super::plan_status_question(text) => {
            return Some("Проверю план проекта и подготовлю ответ.".into())
        }
        _ => (
            "Начинаю разбирать запрос",
            text.split_whitespace().collect::<Vec<_>>().join(" "),
        ),
    };
    if subject.is_empty() {
        return None;
    }
    if voice {
        return Some(format!("{action}."));
    }
    let mut chars = subject.chars();
    let mut preview: String = chars.by_ref().take(140).collect();
    if chars.next().is_some() {
        preview.push('…');
    }
    Some(format!("{action} «{preview}»"))
}

fn notice(text: &str, voice: bool, working: bool) -> Option<String> {
    let action = working.then(|| start(text, voice)).flatten();
    if !voice {
        return action;
    }
    let mut transcript = format!("🎙 Распознал\n{}", text.trim());
    if let Some(action) = action {
        transcript.push_str("\n\n");
        transcript.push_str(&action);
    }
    Some(transcript)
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

pub(super) async fn send(
    client: &reqwest::Client,
    url: &str,
    chat_id: i64,
    message_id: i64,
    text: &str,
    voice: bool,
    working: bool,
) {
    let Some(body) = notice(text, voice, working) else {
        return;
    };
    for chunk in chunks(&body) {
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
    fn transcript_is_literal_and_not_repeated() {
        let text = "Проверь **README**\nи <config> 🧪";
        let reply = notice(text, true, true).unwrap();
        assert_eq!(
            reply,
            format!("🎙 Распознал\n{text}\n\nНачинаю разбирать запрос.")
        );
        assert_eq!(notice("1", true, false).unwrap(), "🎙 Распознал\n1");
        assert!(notice("1", false, false).is_none());
        assert!(notice("/nodes", false, false).is_none());
    }

    #[test]
    fn start_message_describes_the_request() {
        assert!(notice("Что из плана осталось?", false, true)
            .unwrap()
            .contains("Проверю план"));
        assert_eq!(
            notice("/run@bot repo dsh почини тесты", false, true).unwrap(),
            "Готовлю запуск задачи «почини тесты»"
        );
        assert_eq!(
            notice("/assemble dsh собрать проект", false, true).unwrap(),
            "Готовлю сборку «собрать проект»"
        );
        assert!(notice("/run", false, true).is_none());
        let reply = notice(&"я".repeat(900), false, true).unwrap();
        assert!(reply.ends_with("…»") && reply.chars().count() < 180);
    }

    #[test]
    fn long_transcripts_are_preserved_across_telegram_messages() {
        let text = "а🦀б".repeat(2500);
        let parts = chunks(&text);
        assert!(parts.iter().all(|p| p.encode_utf16().count() <= 3900));
        assert_eq!(parts.concat(), text);
    }
}
