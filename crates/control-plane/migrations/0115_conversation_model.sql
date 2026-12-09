-- Per-conversation model choice from the free model catalog. The gateway sets
-- it when a chat binds a model; subsequent turns apply that entry's model and
-- base URL to their tasks instead of the global worker default.
ALTER TABLE conversations ADD COLUMN catalog_id INTEGER;
