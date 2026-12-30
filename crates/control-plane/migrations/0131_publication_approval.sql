ALTER TABLE repositories ADD COLUMN push_approval TEXT NOT NULL DEFAULT 'automatic'
    CHECK (push_approval IN ('automatic','verifier','manual'));
-- Existing runs retain their original post_merge_review flag.
ALTER TABLE workflow_runs ADD COLUMN manual_push_approval INTEGER NOT NULL DEFAULT 0
    CHECK (manual_push_approval IN (0,1));

CREATE INDEX approvals_publication ON approvals(step_run_id, attempt_id)
    WHERE scope='assembly_publish';

-- Each final review has one or more immutable inputs. Replacing an input,
-- repository or destination invalidates its previous authorisation.
CREATE VIEW publication_inputs AS
SELECT s.id AS step, a.task_id AS task, a.id AS attempt, a.commit_sha AS sha,
       json_object('run', w.id, 'repository', r.name, 'remote', r.git_url,
                   'branch', CASE w.push_mode WHEN 'branch' THEN 'assembly/' || w.id ELSE r.default_branch END,
                   'commit', a.commit_sha) AS permission
FROM workflow_steps s JOIN workflow_runs w ON w.id=s.run_id
JOIN repositories r ON r.name=w.repository
JOIN json_each(s.depends_on) d
JOIN workflow_steps src ON src.run_id=w.id AND src.step_id=d.value AND src.status='succeeded'
JOIN role_runs rr ON rr.step_run_id=src.id
JOIN attempts a ON a.task_id=rr.task_id AND a.status='succeeded'
WHERE w.manual_push_approval=1 AND s.role='verifier'
AND a.number=(SELECT MAX(number) FROM attempts WHERE task_id=rr.task_id);
