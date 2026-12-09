-- Health state for the free model catalog. The daily checker records when an
-- entry was last probed, retires entries whose model disappeared from the
-- provider's /v1/models list (with a human-readable reason and date), and
-- keeps a queue of newly discovered models for operator review.
ALTER TABLE model_catalog ADD COLUMN status TEXT NOT NULL DEFAULT 'active';
ALTER TABLE model_catalog ADD COLUMN retired_reason TEXT;
ALTER TABLE model_catalog ADD COLUMN retired_at TEXT;
ALTER TABLE model_catalog ADD COLUMN last_checked_at TEXT;
ALTER TABLE model_catalog ADD COLUMN last_check_error TEXT;

CREATE TABLE IF NOT EXISTS model_catalog_discovered (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    provider      TEXT NOT NULL,
    model_id      TEXT NOT NULL,
    base_url      TEXT NOT NULL DEFAULT '',
    token         TEXT NOT NULL DEFAULT '',
    first_seen_at TEXT NOT NULL,
    last_seen_at  TEXT NOT NULL,
    UNIQUE (provider, model_id)
);

CREATE TABLE IF NOT EXISTS model_catalog_check_runs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    started_at  TEXT NOT NULL,
    finished_at TEXT,
    checked     INTEGER NOT NULL DEFAULT 0,
    available   INTEGER NOT NULL DEFAULT 0,
    retired     INTEGER NOT NULL DEFAULT 0,
    discovered  INTEGER NOT NULL DEFAULT 0,
    failed      INTEGER NOT NULL DEFAULT 0
);
