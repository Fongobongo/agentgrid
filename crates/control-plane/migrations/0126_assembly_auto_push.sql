-- Freeze the project's policy at run creation. Historic runs never publish.
ALTER TABLE repositories ADD COLUMN push_mode TEXT NOT NULL DEFAULT 'default'
    CHECK (push_mode IN ('default','branch','off'));
ALTER TABLE workflow_runs ADD COLUMN push_mode TEXT NOT NULL DEFAULT 'off'
    CHECK (push_mode IN ('default','branch','off'));
