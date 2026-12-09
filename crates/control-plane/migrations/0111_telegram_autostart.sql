-- Optional auto-start of the supervised gateway process when the control
-- plane boots. Only one CP (the HA leader) should own the process.
ALTER TABLE telegram_integration ADD COLUMN autostart INTEGER NOT NULL DEFAULT 0;
