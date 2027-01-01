-- Keep only token positions and document sizes in FTS5. ingest_id is the
-- stable document id. The attempt and decoded JSON come from the base row.
DROP TRIGGER events_fts_ai;
DROP TRIGGER events_fts_bd;
DROP TRIGGER events_fts_bu;
DROP TABLE events_fts;
CREATE VIRTUAL TABLE events_fts USING fts5(
    payload_text, content='', contentless_delete=1, tokenize='porter unicode61'
);
INSERT INTO events_fts(rowid, payload_text)
    SELECT ingest_id, payload FROM task_events ORDER BY ingest_id;

-- SQLite preserves BLOBs even with TEXT affinity. Existing small rows stay
-- byte-for-byte unchanged. Do this before installing the update trigger.
UPDATE task_events SET payload = ag_event_pack(payload)
    WHERE type IN ('stdout','stderr','tool','log') AND length(CAST(payload AS BLOB)) >= 1024;

CREATE VIEW decoded_task_events AS
    SELECT id, attempt_id, sequence, type, ag_event_json(payload) AS payload,
           created_at, ingest_id FROM task_events;

CREATE TRIGGER events_fts_ai AFTER INSERT ON task_events BEGIN
    INSERT INTO events_fts(rowid, payload_text) VALUES (NEW.ingest_id, ag_event_json(NEW.payload));
END;
CREATE TRIGGER events_fts_bd BEFORE DELETE ON task_events BEGIN
    DELETE FROM events_fts WHERE rowid = OLD.ingest_id;
END;
CREATE TRIGGER events_fts_au AFTER UPDATE OF payload, ingest_id ON task_events BEGIN
    DELETE FROM events_fts WHERE rowid = OLD.ingest_id;
    INSERT INTO events_fts(rowid, payload_text) VALUES (NEW.ingest_id, ag_event_json(NEW.payload));
END;
