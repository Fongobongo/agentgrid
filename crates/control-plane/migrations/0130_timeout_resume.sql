-- Keep unfinished work separate from successful dependency and review results.
ALTER TABLE workflow_steps ADD COLUMN resume_attempt_id TEXT REFERENCES attempts(id) ON DELETE SET NULL;
ALTER TABLE workflow_steps ADD COLUMN timeout_resumes INTEGER NOT NULL DEFAULT 0;
CREATE INDEX workflow_resume_attempt ON workflow_steps(resume_attempt_id) WHERE resume_attempt_id IS NOT NULL;

-- Existing runs may already have retried under the previous policy.
UPDATE workflow_steps SET timeout_resumes=1 WHERE id IN (
    SELECT e.subject FROM audit_events e
    JOIN tasks t ON t.id=substr(e.payload,instr(e.payload,' ')+1)
    WHERE e.action='workflow.auto_recovery' AND t.error_code IN ('timeout','agent_timeout')
);
