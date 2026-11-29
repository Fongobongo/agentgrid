-- Front/brain model roles, hybrid watchdog, and same-actor post-merge review.
-- All columns are additive and defaulted, so N/N-1 nodes and older rows keep
-- their existing behaviour.

ALTER TABLE tasks ADD COLUMN adapter_env_overrides TEXT NOT NULL DEFAULT '{}';

ALTER TABLE workflow_runs ADD COLUMN front_adapter TEXT;
ALTER TABLE workflow_runs ADD COLUMN front_model TEXT;
ALTER TABLE workflow_runs ADD COLUMN brain_adapter TEXT;
ALTER TABLE workflow_runs ADD COLUMN brain_model TEXT;
ALTER TABLE workflow_runs ADD COLUMN watchdog_after INTEGER NOT NULL DEFAULT 0;
ALTER TABLE workflow_runs ADD COLUMN post_merge_review INTEGER NOT NULL DEFAULT 0;
-- The verifier is the brain actor: same node + ACP session as the architect.
ALTER TABLE workflow_runs ADD COLUMN brain_node_id TEXT;
ALTER TABLE workflow_runs ADD COLUMN brain_acp_session_id TEXT;

ALTER TABLE workflow_steps ADD COLUMN triage_task_id TEXT;
ALTER TABLE workflow_steps ADD COLUMN repair_round INTEGER NOT NULL DEFAULT 0;
