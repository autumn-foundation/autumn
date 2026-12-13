-- Drop the two history indexes that no framework query reads.
-- The Postgres up.sql of the same name gives the reason.

DROP INDEX IF EXISTS idx_autumn_version_history_time;

DROP INDEX IF EXISTS idx_autumn_version_history_actor;
