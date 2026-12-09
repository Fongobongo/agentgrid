-- Local speech-to-text model catalog (Handy-style) and per-chat selection.
-- Models run on a node, never on a cloud STT service.
CREATE TABLE IF NOT EXISTS stt_models (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    name       TEXT NOT NULL UNIQUE,
    hf_id      TEXT NOT NULL,
    engine     TEXT NOT NULL DEFAULT 'faster-whisper',
    label      TEXT NOT NULL DEFAULT '',
    size_hint  TEXT NOT NULL DEFAULT '',
    enabled    INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS stt_selection (
    id       INTEGER PRIMARY KEY CHECK (id = 1),
    model_id INTEGER,
    node_id  TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS telegram_chat_stt (
    chat_id  INTEGER PRIMARY KEY,
    model_id INTEGER NOT NULL
);
