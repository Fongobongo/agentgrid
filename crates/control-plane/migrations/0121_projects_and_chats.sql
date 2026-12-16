-- Per-project environment: non-secret variables injected into every task
-- running in that repository's workspace. Credential-shaped keys are refused
-- by the node; use the sealed adapter-env channel for secrets.
CREATE TABLE IF NOT EXISTS project_environments (
    repository TEXT PRIMARY KEY,
    env_json   TEXT NOT NULL DEFAULT '{}',
    updated_at TEXT NOT NULL
);

-- Durable active chat session, so a gateway restart does not forget which
-- conversation a Telegram chat is continuing.
CREATE TABLE IF NOT EXISTS telegram_chat_conversation (
    chat_id        INTEGER PRIMARY KEY,
    conversation_id TEXT NOT NULL
);
