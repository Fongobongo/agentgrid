-- Per-project model bindings for the brain and executor roles. An unset role
-- falls back to the front (input) model, so a new project works immediately.
CREATE TABLE IF NOT EXISTS project_agent_models (
    repository TEXT NOT NULL,
    role       TEXT NOT NULL,
    model_id   INTEGER NOT NULL,
    PRIMARY KEY (repository, role)
);
