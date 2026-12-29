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
        watch(tg, ctl, p, file.path());
    }
}

fn watch(tg: &Telegram, ctl: &ControlPlane, p: Pending, checkpoint: PathBuf) {
    let ctl = ctl.clone();
    let tg = Telegram::from_state(Arc::clone(&tg.state));
    tracing::info!("Resuming Telegram notification for {}", p.run);
    tokio::spawn(async move {
        let progress = (Arc::clone(&ctl.client), tg.url("sendMessage"), p.chat);
        let typing = tg.typing(&ctl.client, p.chat).await;
        let Ok(summary) = ctl
            .await_run_answer(&p.run, Some(&progress), false, true)
            .await
        else {
            return;
        };
        drop(typing);
        if tg.state.config().enabled && allowed(p.chat, &tg.state) {
            let answer = if p.conversation.is_empty() {
                summary
            } else {
                let Ok(answer) = ctl.project_reply(&p.conversation, summary).await else {
                    return;
                };
                answer
            };
            send_telegram_text(&ctl.client, &tg.url("sendMessage"), p.chat, &answer, None).await;
            let _ = std::fs::remove_file(checkpoint);
            ctl.offer_summary(p.chat, &answer, &tg.url("sendMessage"))
                .await;
        }
    });
}

// Both Telegram callbacks and the reconciler can see the same recovery.
// Reserve the checkpoint before either starts polling or sending messages.
pub(super) fn claim(
    ctl: &ControlPlane,
    chat: i64,
    conversation: &str,
    run: &str,
) -> Option<PathBuf> {
    static CLAIM: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = CLAIM.lock().ok()?;
    if path(ctl, run)?.exists() {
        return None;
    }
    save(ctl, chat, conversation, run)
}

fn candidates(ctl: &ControlPlane) -> std::collections::HashMap<String, Pending> {
    let mut tickets = std::collections::HashMap::new();
    let Some(dir) = ctl.token_file.as_ref().and_then(|p| p.parent()) else {
        return tickets;
    };
    let Ok(files) = std::fs::read_dir(dir) else {
        return tickets;
    };
    let mut conflicts = std::collections::HashSet::new();
    for file in files.flatten() {
        let name = file.file_name();
        let Some(task) = name
            .to_str()
            .and_then(|n| n.strip_prefix("recovery-"))
            .and_then(|n| n.strip_suffix(".json"))
        else {
            continue;
        };
        if !file.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let Ok(bytes) = std::fs::read(file.path()) else {
            continue;
        };
        let Ok(t) = serde_json::from_slice::<super::recovery::Ticket>(&bytes) else {
            continue;
        };
        // Series reports have no project conversation and own their delivery.
        if t.task != task
            || t.conversation.is_empty()
            || !path(ctl, &t.run).is_some_and(|p| !p.exists())
        {
            continue;
        }
        let key = t.run.clone();
        let p = Pending {
            chat: t.chat,
            conversation: t.conversation,
            run: t.run,
        };
        if let Some(old) = tickets.insert(key.clone(), p) {
            if old.chat != t.chat || old.conversation != tickets[&key].conversation {
                conflicts.insert(key);
            }
        }
    }
    tickets.retain(|run, _| !conflicts.contains(run));
    tickets
}

// An API restart has no waiting Telegram callback. Match only runs whose
// original notification established an unambiguous chat and conversation.
async fn reconcile(tg: &Telegram, ctl: &ControlPlane) -> anyhow::Result<()> {
    let mut tickets = candidates(ctl);
    tickets.retain(|_, p| allowed(p.chat, &tg.state));
    let mut uri = "/v1/workflow-runs?limit=100".to_owned();
    while !tickets.is_empty() {
        let page: serde_json::Value = ctl
            .get(&uri)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        for run in page["items"].as_array().into_iter().flatten() {
            let Some(id) = run["id"].as_str() else {
                continue;
            };
            let Some(p) = tickets.remove(id) else {
                continue;
            };
            if run["assembly"] != true
                || run["status"] != "running"
                || !tg.state.config().enabled
                || !allowed(p.chat, &tg.state)
            {
                continue;
            }
            if let Some(checkpoint) = claim(ctl, p.chat, &p.conversation, id) {
                watch(tg, ctl, p, checkpoint);
            }
        }
        let Some((at, id)) = page["next_cursor"].as_str().and_then(|c| c.split_once(',')) else {
            break;
        };
        let next = format!(
            "/v1/workflow-runs?limit=100&after_created_at={}&after_id={}",
            super::enc(at),
            super::enc(id)
        );
        if next == uri {
            break;
        }
        uri = next;
    }
    Ok(())
}

pub(super) fn follow_recoveries(tg: &Telegram, ctl: &ControlPlane) {
    let tg = Telegram::from_state(Arc::clone(&tg.state));
    let ctl = ctl.clone();
    tokio::spawn(async move {
        loop {
            if tg.state.config().enabled {
                if let Err(e) = reconcile(&tg, &ctl).await {
                    tracing::warn!("Failed to check resumed assemblies: {}", tg.scrub(&e));
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_unambiguous_project_recoveries_can_claim_one_watcher() {
        let dir = std::env::temp_dir().join(format!("ag-resumed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut ctl = ControlPlane::new(
            Arc::new(reqwest::Client::new()),
            "http://localhost",
            "private",
        );
        ctl.token_file = Some(dir.join("gateway.token"));
        let ticket = |task: &str, run: &str, chat: i64, conversation: &str| {
            let data =
                serde_json::json!({"task":task,"run":run,"chat":chat,"conversation":conversation});
            std::fs::write(dir.join(format!("recovery-{task}.json")), data.to_string()).unwrap();
        };
        ticket("first", "wfr-main", 10, "project");
        ticket("second", "wfr-main", 10, "project");
        ticket("series", "wfr-series", 10, "");
        ticket("bad", "wfr-../bad", 10, "project");
        ticket("left", "wfr-conflict", 10, "one");
        ticket("right", "wfr-conflict", 20, "two");
        let routes = candidates(&ctl);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes["wfr-main"].chat, 10);
        let claims: Vec<_> = (0..2)
            .map(|_| {
                let ctl = ctl.clone();
                std::thread::spawn(move || claim(&ctl, 10, "project", "wfr-main"))
            })
            .collect();
        assert_eq!(
            claims.into_iter().filter_map(|t| t.join().unwrap()).count(),
            1
        );
        assert!(candidates(&ctl).is_empty());
        assert_eq!(
            conversation(&ctl, "wfr-main", 10).as_deref(),
            Some("project")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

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
