-- Durable control-plane migration jobs (UI: choose an enrolled host and move
-- the CP service + SQLite database there over SSH). Opt-in at runtime via
-- AGENTGRID_MIGRATION_ENABLED=1; credentials are never stored here.

CREATE TABLE IF NOT EXISTS cp_migrations (
    id           TEXT PRIMARY KEY,
    host         TEXT NOT NULL,
    name         TEXT NOT NULL,
    mode         TEXT NOT NULL,          -- compose | systemd
    server_url   TEXT NOT NULL,
    state        TEXT NOT NULL,          -- running | succeeded | failed
    steps        TEXT NOT NULL DEFAULT '[]',
    error        TEXT,
    started_at   TEXT NOT NULL,
    finished_at  TEXT
);

CREATE INDEX IF NOT EXISTS idx_cp_migrations_started
    ON cp_migrations (started_at DESC);
