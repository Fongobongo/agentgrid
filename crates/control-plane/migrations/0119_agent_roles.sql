-- Specialized node agents (Stage 20): a brain/planner step can split work
-- into a programmer and a tester, each with its own system prompt, pinned
-- skills, MCP server subset, command guard and network policy. Inspired by
-- the role files of Orca Ensemble / Orkas / agency-orchestrator.
CREATE TABLE IF NOT EXISTS agent_roles (
    id                 INTEGER PRIMARY KEY AUTOINCREMENT,
    name               TEXT NOT NULL UNIQUE,
    system_prompt      TEXT NOT NULL DEFAULT '',
    adapter            TEXT NOT NULL DEFAULT 'opencode',
    model_id           INTEGER,
    pinned_skills_json TEXT NOT NULL DEFAULT '[]',
    mcp_servers_json   TEXT NOT NULL DEFAULT '[]',
    guard_allow        TEXT NOT NULL DEFAULT '',
    guard_deny         TEXT NOT NULL DEFAULT '',
    network_mode       TEXT NOT NULL DEFAULT '',
    read_only          INTEGER NOT NULL DEFAULT 0,
    enabled            INTEGER NOT NULL DEFAULT 1,
    created_at         TEXT NOT NULL
);

-- A task created for a specialized role. The CP resolves the role at create
-- time (adapter/model/network/guard) and ships the whole config on the
-- assignment; this column keeps the audit trail queryable.
ALTER TABLE tasks ADD COLUMN role_id INTEGER;
CREATE INDEX IF NOT EXISTS idx_tasks_role_id ON tasks (role_id);
