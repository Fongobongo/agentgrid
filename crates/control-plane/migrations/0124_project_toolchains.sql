-- Languages a project needs on its nodes. The node installs missing ones
-- from a whitelist on the first task and exposes their shims in the child PATH.
CREATE TABLE IF NOT EXISTS project_toolchains (
    repository TEXT NOT NULL,
    language   TEXT NOT NULL,
    PRIMARY KEY (repository, language)
);
