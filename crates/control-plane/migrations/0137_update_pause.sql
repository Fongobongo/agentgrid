-- Cluster-wide scheduling barrier, independent of manual node drains.
CREATE TABLE update_pause (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    owner TEXT NOT NULL,
    expires_at INTEGER NOT NULL
);
