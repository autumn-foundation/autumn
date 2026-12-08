-- Make the two indexes again, with their shipped definitions. On a large
-- table each build blocks history writes until it ends.

CREATE INDEX IF NOT EXISTS idx_autumn_version_history_time
    ON _autumn_version_history (table_name, recorded_at ASC);

CREATE INDEX IF NOT EXISTS idx_autumn_version_history_actor
    ON _autumn_version_history (actor, recorded_at DESC);
