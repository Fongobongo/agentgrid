-- Configurable daily checks and functional inference probes for the model
-- catalog. By default only free entries are checked daily; paid entries and
-- the inference probe can be enabled per tier by the operator.
CREATE TABLE IF NOT EXISTS model_catalog_check_settings (
    id          INTEGER PRIMARY KEY CHECK (id = 1),
    check_free  INTEGER NOT NULL DEFAULT 1,
    check_paid  INTEGER NOT NULL DEFAULT 0,
    probe_daily INTEGER NOT NULL DEFAULT 1
);

ALTER TABLE model_catalog ADD COLUMN probe_status TEXT NOT NULL DEFAULT 'untested';
ALTER TABLE model_catalog ADD COLUMN probe_error TEXT;
ALTER TABLE model_catalog ADD COLUMN probe_latency_ms INTEGER;
ALTER TABLE model_catalog ADD COLUMN probed_at TEXT;

ALTER TABLE model_catalog_check_runs ADD COLUMN probed INTEGER NOT NULL DEFAULT 0;
ALTER TABLE model_catalog_check_runs ADD COLUMN probe_ok INTEGER NOT NULL DEFAULT 0;
ALTER TABLE model_catalog_check_runs ADD COLUMN probe_failed INTEGER NOT NULL DEFAULT 0;
