//! Resume ordinary project assembly notifications after a gateway restart.
//! Ordered series have their own durable CP delivery queue.
use super::{allowed, send_telegram_text, ControlPlane, Telegram};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(serde::Serialize, serde::Deserialize)]
struct Pending {
    chat: i64,
    conversation: String,
    run: String,
}

fn path(ctl: &ControlPlane, run: &str) -> Option<PathBuf> {
    if !run.starts_with("wfr-") || !run.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    Some(
        ctl.token_file
            .as_ref()?
            .with_file_name(format!("pending-{run}.json")),
    )
}

pub(super) fn save(
    ctl: &ControlPlane,
    chat: i64,
    conversation: &str,
    run: &str,
) -> Option<PathBuf> {
    let path = path(ctl, run)?;
    let tmp = path.with_extension("tmp");
    let data = serde_json::to_vec(&Pending {
        chat,
        conversation: conversation.into(),
        run: run.into(),
    })
    .ok()?;
    if std::fs::write(&tmp, data)
        .and_then(|_| std::fs::rename(&tmp, &path))
        .is_err()
    {
        tracing::warn!("Could not checkpoint Telegram assembly notification");
        return None;
    }
    Some(path)
}

pub(super) fn resume(tg: &Telegram, ctl: &ControlPlane) {
    let Some(dir) = ctl.token_file.as_ref().and_then(|p| p.parent()) else {
        return;
    };
    let Ok(files) = std::fs::read_dir(dir) else {
        return;
    };
    for file in files.flatten() {
        let name = file.file_name();
        let Some(run) = name
            .to_str()
            .and_then(|n| n.strip_prefix("pending-"))
            .and_then(|n| n.strip_suffix(".json"))
        else {
            continue;
        };
        if path(ctl, run).as_ref() != Some(&file.path())
            || !file.file_type().is_ok_and(|t| t.is_file())
        {
            continue;
        }
        let Ok(bytes) = std::fs::read(file.path()) else {
            continue;
        };
        let Ok(p) = serde_json::from_slice::<Pending>(&bytes) else {
            continue;
        };
        if p.run != run || !allowed(p.chat, &tg.state) {
            continue;
        }
        let ctl = ctl.clone();
        let tg = Telegram::from_state(Arc::clone(&tg.state));
        tracing::info!("Resuming Telegram notification for {run}");
        tokio::spawn(async move {
            let progress = (Arc::clone(&ctl.client), tg.url("sendMessage"), p.chat);
            let typing = tg.typing(&ctl.client, p.chat).await;
            let Ok(summary) = ctl.await_run_answer(&p.run, Some(&progress), false).await else {
                return;
            };
            drop(typing);
            if tg.state.config().enabled && allowed(p.chat, &tg.state) {
                let answer = if p.conversation.is_empty() {
                    summary
                } else {
                    let Ok(answer) = ctl.project_reply(&p.conversation, summary).await else { return };
                    answer
                };
                send_telegram_text(&ctl.client, &tg.url("sendMessage"), p.chat, &answer, None)
                    .await;
                let _ = std::fs::remove_file(file.path());
                ctl.offer_summary(p.chat, &answer, &tg.url("sendMessage")).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn checkpoint_contains_only_routing_ids() {
        let dir = std::env::temp_dir().join(format!("ag-notification-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut ctl = ControlPlane::new(
            Arc::new(reqwest::Client::new()),
            "http://localhost",
            "private",
        );
        ctl.token_file = Some(dir.join("gateway.token"));
        assert!(save(&ctl, 10, "cid", "wfr-../bad").is_none());
        let file = save(&ctl, 10, "cid", "wfr-123").unwrap();
        let data = std::fs::read_to_string(&file).unwrap();
        assert!(!data.contains("private"));
        let p: Pending = serde_json::from_str(&data).unwrap();
        assert_eq!(
            (p.chat, p.conversation.as_str(), p.run.as_str()),
            (10, "cid", "wfr-123")
        );
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}

pub(super) fn belongs_to(ctl: &ControlPlane, run: &str, chat: i64) -> bool {
    path(ctl, run)
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<Pending>(&bytes).ok())
        .is_some_and(|p| p.run == run && p.chat == chat)
}

pub(super) fn conversation(ctl: &ControlPlane, run: &str, chat: i64) -> Option<String> {
    let p: Pending = serde_json::from_slice(&std::fs::read(path(ctl, run)?).ok()?).ok()?;
    (p.run == run && p.chat == chat).then_some(p.conversation)
}
