-- Selected project for chat work. The global selection is the default for
-- Telegram chats; a chat can override it via /project. Nodes clone repositories
-- by name from this registry (repositories table).
CREATE TABLE IF NOT EXISTS project_selection (
    id         INTEGER PRIMARY KEY CHECK (id = 1),
    repository TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS telegram_chat_projects (
    chat_id    INTEGER PRIMARY KEY,
    repository TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
