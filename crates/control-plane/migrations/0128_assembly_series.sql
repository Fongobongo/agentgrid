-- Persist the ordered work and its active run in the same commit.
CREATE TABLE assembly_series (
    id TEXT PRIMARY KEY,
    chat_id INTEGER NOT NULL,
    message_id INTEGER NOT NULL,
    conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    project_id TEXT NOT NULL,
    branch TEXT NOT NULL,
    goals TEXT NOT NULL,
    request TEXT NOT NULL,
    position INTEGER NOT NULL DEFAULT 0,
    run_id TEXT NOT NULL UNIQUE,
    last_sha TEXT,
    status TEXT NOT NULL DEFAULT 'running' CHECK(status IN ('running','stopped','succeeded')),
    updated_at TEXT NOT NULL,
    UNIQUE (chat_id, message_id)
);
CREATE UNIQUE INDEX one_active_series_per_project ON assembly_series(project_id) WHERE status='running';

-- Each completed item produces a durable chat reply and a delivery receipt.
CREATE TABLE assembly_series_reports (
    run_id TEXT PRIMARY KEY,
    series_id TEXT NOT NULL REFERENCES assembly_series(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    message_seq INTEGER NOT NULL,
    delivered_at TEXT,
    UNIQUE(series_id, position)
);
CREATE INDEX pending_series_reports ON assembly_series_reports(series_id, position) WHERE delivered_at IS NULL;
