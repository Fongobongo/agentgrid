//! One Telegram typing loop per chat. Its last owner cancels the loop even
//! when a dispatch is dropped early, or a concurrent assembly finishes first.
use super::{allowed, typing_body, Telegram, TYPING_REFRESH_SECS};
use std::{sync::Arc, time::Duration};

pub(super) struct Typing(tokio::task::JoinHandle<()>);

impl Drop for Typing {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Telegram {
    pub(super) async fn typing(&self, client: &Arc<reqwest::Client>, chat: i64) -> Arc<Typing> {
        let (ready, started) = tokio::sync::oneshot::channel();
        let guard = {
            let mut active = self.state.typing.lock().unwrap_or_else(|e| e.into_inner());
            active.retain(|_, entry| entry.strong_count() > 0);
            if let Some(guard) = active.get(&chat).and_then(|entry| entry.upgrade()) {
                return guard;
            }
            let tg = Telegram::from_state(Arc::clone(&self.state));
            let client = Arc::clone(client);
            let guard = Arc::new(Typing(tokio::spawn(async move {
                let mut ready = Some(ready);
                let mut failed = false;
                let mut interval = tokio::time::interval(Duration::from_secs(TYPING_REFRESH_SECS));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    interval.tick().await;
                    if tg.state.config().enabled && allowed(chat, &tg.state) {
                        let result = client
                            .post(tg.url("sendChatAction"))
                            .timeout(Duration::from_secs(2))
                            .json(&typing_body(chat))
                            .send()
                            .await
                            .and_then(|r| r.error_for_status());
                        if let Err(e) = result {
                            if !failed {
                                tracing::warn!(status = ?e.status(), timeout = e.is_timeout(), "Telegram typing indicator failed");
                            }
                            failed = true;
                        } else {
                            failed = false;
                        }
                    }
                    if let Some(tx) = ready.take() {
                        let _ = tx.send(());
                    }
                }
            })));
            active.insert(chat, Arc::downgrade(&guard));
            guard
        };
        // Preserve the initial action even for a very fast agent reply.
        let _ = started.await;
        guard
    }
}
