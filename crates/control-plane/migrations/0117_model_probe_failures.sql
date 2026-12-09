-- Consecutive failed daily checks before a model is removed from the lists.
-- A single failed probe only marks the entry; three in a row retire it.
ALTER TABLE model_catalog ADD COLUMN probe_failures INTEGER NOT NULL DEFAULT 0;
