-- The automatic scan never changes the operator's list. A new manual
-- selection invalidates the previous report, including stale missing paths.
ALTER TABLE repositories ADD COLUMN plan_manual TEXT NOT NULL DEFAULT '[]';
ALTER TABLE repositories ADD COLUMN plan_scan TEXT;
ALTER TABLE repositories ADD COLUMN plan_version INTEGER NOT NULL DEFAULT 0;
