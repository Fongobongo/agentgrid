//! Singleton Telegram integration settings. The gateway pulls these from CP
//! (`GET /v1/integrations/telegram/client`); the UI sees a redacted view.
//!
//! The bot token is encrypted at rest with a key derived from the CP's JWT
//! secret (see `internal/telegram_secret.rs`). Unlike adapter env it cannot be
//! sealed to a node: the CP itself must forward it to Telegram.

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::Store;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelegramIntegration {
    pub enabled: bool,
    pub bot_token: String,
    pub api_base: Option<String>,
    pub admin_chat_ids: Vec<i64>,
    /// CP starts the supervised gateway process at boot (leader only in HA).
    pub autostart: bool,
    pub updated_at: String,
}

impl TelegramIntegration {
    fn empty() -> Self {
        Self {
            enabled: false,
            bot_token: String::new(),
            api_base: None,
            admin_chat_ids: Vec::new(),
            autostart: false,
            updated_at: String::new(),
        }
    }

    /// What the settings UI gets: enough to show state, never the secret.
    /// `token` is the decrypted value supplied by the route layer; `None` means
    /// a token is stored but cannot be opened (JWT secret rotated).
    pub fn public_view_with(&self, token: Option<&str>) -> serde_json::Value {
        let tail = token
            .map(|t| {
                t.chars()
                    .rev()
                    .take(4)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<String>()
            })
            .unwrap_or_default();
        serde_json::json!({
            "enabled": self.enabled,
            "bot_token_set": !self.bot_token.is_empty(),
            "bot_token_tail": tail,
            "api_base": self.api_base,
            "admin_chat_ids": self.admin_chat_ids,
            "autostart": self.autostart,
            "updated_at": self.updated_at,
        })
    }

    pub fn public_view(&self) -> serde_json::Value {
        self.public_view_with(Some(&self.bot_token))
    }

    /// What the gateway gets. Admin-only route; the token is required there.
    pub fn client_view_with(&self, token: Option<&str>) -> serde_json::Value {
        serde_json::json!({
            "enabled": self.enabled,
            "bot_token": token.unwrap_or_default(),
            "bot_token_unreadable": !self.bot_token.is_empty() && token.is_none(),
            "api_base": self.api_base,
            "admin_chat_ids": self.admin_chat_ids,
        })
    }

    pub fn client_view(&self) -> serde_json::Value {
        self.client_view_with(Some(&self.bot_token))
    }
}

/// Partial update: `None` means "keep the current value". An explicit empty
/// `bot_token` / `api_base` clears that field.
#[derive(Debug, Default, Deserialize)]
pub struct TelegramIntegrationPatch {
    pub enabled: Option<bool>,
    pub bot_token: Option<String>,
    pub api_base: Option<String>,
    pub admin_chat_ids: Option<Vec<i64>>,
    pub autostart: Option<bool>,
}

impl Store {
    pub async fn telegram_integration(&self) -> Result<TelegramIntegration> {
        let row: Option<(i64, String, Option<String>, String, i64, String)> = sqlx::query_as(
            "SELECT enabled, bot_token, api_base, admin_chat_ids, autostart, updated_at \
             FROM telegram_integration WHERE id = 1",
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(match row {
            Some((enabled, bot_token, api_base, ids, autostart, updated_at)) => {
                TelegramIntegration {
                    enabled: enabled != 0,
                    bot_token,
                    api_base: api_base.filter(|s| !s.trim().is_empty()),
                    admin_chat_ids: serde_json::from_str(&ids).unwrap_or_default(),
                    autostart: autostart != 0,
                    updated_at,
                }
            }
            None => TelegramIntegration::empty(),
        })
    }

    pub async fn set_telegram_integration(
        &self,
        patch: TelegramIntegrationPatch,
    ) -> Result<TelegramIntegration> {
        let cur = self.telegram_integration().await?;
        let clean = |s: String| {
            let s = s.trim().to_string();
            if s.is_empty() {
                None
            } else {
                Some(s)
            }
        };
        let next = TelegramIntegration {
            enabled: patch.enabled.unwrap_or(cur.enabled),
            bot_token: patch.bot_token.map(|s| s.trim().to_string()).unwrap_or(cur.bot_token),
            api_base: patch.api_base.map(clean).unwrap_or(cur.api_base),
            admin_chat_ids: patch.admin_chat_ids.unwrap_or(cur.admin_chat_ids),
            autostart: patch.autostart.unwrap_or(cur.autostart),
            updated_at: super::now_iso(),
        };
        let ids = serde_json::to_string(&next.admin_chat_ids)?;
        self.write_one(
            sqlx::query(
                "INSERT INTO telegram_integration \
                    (id, enabled, bot_token, api_base, admin_chat_ids, autostart, updated_at) \
                 VALUES (1, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT(id) DO UPDATE SET \
                    enabled = excluded.enabled, \
                    bot_token = excluded.bot_token, \
                    api_base = excluded.api_base, \
                    admin_chat_ids = excluded.admin_chat_ids, \
                    autostart = excluded.autostart, \
                    updated_at = excluded.updated_at",
            )
            .bind(next.enabled as i64)
            .bind(next.bot_token.clone())
            .bind(next.api_base.clone())
            .bind(ids)
            .bind(next.autostart as i64)
            .bind(next.updated_at.clone()),
        )
        .await?;
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_view_never_includes_the_token() {
        let c = TelegramIntegration {
            enabled: true,
            bot_token: "123456:secret-token".into(),
            api_base: None,
            admin_chat_ids: vec![42],
            autostart: false,
            updated_at: "now".into(),
        };
        let v = c.public_view();
        assert_eq!(v["bot_token_set"], true);
        assert_eq!(v["bot_token_tail"], "oken");
        assert!(v.get("bot_token").is_none());
        assert_eq!(v["admin_chat_ids"][0], 42);
    }

    #[test]
    fn client_view_includes_the_token() {
        let c = TelegramIntegration {
            enabled: true,
            bot_token: "123:abc".into(),
            api_base: Some("https://api.example".into()),
            admin_chat_ids: vec![],
            autostart: false,
            updated_at: "now".into(),
        };
        let v = c.client_view();
        assert_eq!(v["bot_token"], "123:abc");
        assert_eq!(v["api_base"], "https://api.example");
    }
}
