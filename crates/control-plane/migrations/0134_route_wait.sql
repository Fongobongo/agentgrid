ALTER TABLE model_catalog_check_settings ADD COLUMN route_retry_limit INTEGER NOT NULL DEFAULT 0
    CHECK (route_retry_limit BETWEEN 0 AND 4294967295);

-- Only waiting steps have a due time. Retain the count across replacement
-- tasks so a model that passes a probe but rejects work cannot reset it.
CREATE TABLE workflow_route_wait (
    step TEXT PRIMARY KEY REFERENCES workflow_steps(id) ON DELETE CASCADE,
    task TEXT NOT NULL,
    rounds INTEGER NOT NULL DEFAULT 0,
    due INTEGER,
    chain TEXT NOT NULL
);
CREATE INDEX workflow_route_due ON workflow_route_wait(due) WHERE due IS NOT NULL;
