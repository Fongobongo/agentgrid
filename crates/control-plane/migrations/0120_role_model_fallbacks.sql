-- Per-role ordered fallback chains. Every agent running under a role
-- (front / brain / worker / a specialized role name) retries a failed task
-- with the next model in its chain.
CREATE TABLE IF NOT EXISTS role_model_fallbacks (
    role            TEXT PRIMARY KEY,
    model_ids_json  TEXT NOT NULL DEFAULT '[]',
    created_at      TEXT NOT NULL
);

-- Which chain a task belongs to, captured at create time.
ALTER TABLE tasks ADD COLUMN fallback_role TEXT;
