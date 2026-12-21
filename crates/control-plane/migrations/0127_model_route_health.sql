-- Per-(adapter, provider, model, base_url) route health. The daily probe only
-- proves an endpoint answers; this records how a route behaves in real agent
-- runs, with a short block after failures and a bounded error history.
CREATE TABLE IF NOT EXISTS model_route_health (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    adapter TEXT NOT NULL,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    base_url TEXT NOT NULL DEFAULT '',
    adapter_probe_status TEXT NOT NULL DEFAULT 'untested',
    last_error TEXT,
    failures INTEGER NOT NULL DEFAULT 0,
    last_ok_at TEXT,
    last_error_at TEXT,
    blocked_until TEXT,
    cooldown_secs INTEGER NOT NULL DEFAULT 900,
    probe_latency_ms INTEGER,
    probed_at TEXT,
    updated_at TEXT NOT NULL,
    UNIQUE (adapter, provider, model, base_url)
);

CREATE TABLE IF NOT EXISTS model_route_errors (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    route_id INTEGER NOT NULL REFERENCES model_route_health(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    error TEXT NOT NULL,
    occurred_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_model_route_health_status
    ON model_route_health (adapter_probe_status, blocked_until);
CREATE INDEX IF NOT EXISTS idx_model_route_errors_route
    ON model_route_errors (route_id, occurred_at DESC);
