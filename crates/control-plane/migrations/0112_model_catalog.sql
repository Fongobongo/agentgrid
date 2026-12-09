-- Operator-managed model catalog with two tiers. Entries carry a provider,
-- base URL, a write-only token and a model id. The token is encrypted at rest
-- with the same JWT-secret-derived AEAD as the Telegram token (different AAD).
-- A singleton row records which entry feeds the front ("input"), brain and
-- worker roles; id columns are intentionally not FKs so deleting an entry can
-- clear them without a cascading rewrite of tasks.
CREATE TABLE IF NOT EXISTS model_catalog (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    tier       TEXT NOT NULL CHECK (tier IN ('paid', 'free')),
    provider   TEXT NOT NULL,
    base_url   TEXT NOT NULL DEFAULT '',
    token      TEXT NOT NULL DEFAULT '',
    model      TEXT NOT NULL,
    label      TEXT NOT NULL DEFAULT '',
    enabled    INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS model_catalog_selection (
    id        INTEGER PRIMARY KEY CHECK (id = 1),
    front_id  INTEGER,
    brain_id  INTEGER,
    worker_id INTEGER
);

CREATE INDEX IF NOT EXISTS idx_model_catalog_tier ON model_catalog (tier, id);
