-- Proactive front-model monitoring of running worker steps.
-- monitor_interval_secs=0 keeps the existing failure-driven behaviour.

ALTER TABLE workflow_runs ADD COLUMN monitor_interval_secs INTEGER NOT NULL DEFAULT 0;

ALTER TABLE workflow_steps ADD COLUMN monitor_task_id TEXT;
ALTER TABLE workflow_steps ADD COLUMN last_monitored_at TEXT;
