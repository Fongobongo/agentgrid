ALTER TABLE model_catalog_check_settings ADD COLUMN assembly_step_limit INTEGER NOT NULL DEFAULT 0
    CHECK (assembly_step_limit BETWEEN 0 AND 4294967295);
