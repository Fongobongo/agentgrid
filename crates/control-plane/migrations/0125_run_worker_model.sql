-- Explicit model for executor steps of a run. A new project inherits the
-- global worker default when this is NULL.
ALTER TABLE workflow_runs ADD COLUMN worker_model TEXT;
