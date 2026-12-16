-- Per-project agent rules. Empty means "use the CP default profile" (the
-- active AgentProfile for the adapter, or AGENTGRID_AGENT_PROFILE on the node).
ALTER TABLE project_environments ADD COLUMN system_prompt TEXT NOT NULL DEFAULT '';
