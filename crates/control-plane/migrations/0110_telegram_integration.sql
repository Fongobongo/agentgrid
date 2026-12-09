-- Chat-gateway settings managed from the web UI (Integrations -> Telegram).
-- Singleton row: the gateway reads the token + admin chat ids from CP with
-- GET /v1/integrations/telegram/client, so a UI edit takes effect without a
-- gateway restart. The UI-facing GET never returns the token, only whether
-- one is configured and its last four characters. The SQLite file is already
-- operator-only (0600 on install); store the token here as-is, like proxy
-- URLs, rather than sealing it to a node (the CP itself must forward it).
CREATE TABLE IF NOT EXISTS telegram_integration (
    id             INTEGER PRIMARY KEY CHECK (id = 1),
    enabled        INTEGER NOT NULL DEFAULT 0,
    bot_token      TEXT NOT NULL DEFAULT '',
    api_base       TEXT,
    admin_chat_ids TEXT NOT NULL DEFAULT '[]',
    updated_at     TEXT NOT NULL
);
