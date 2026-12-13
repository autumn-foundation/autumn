-- Drop the two history indexes that no framework query reads.
--
-- Each versioned write appends one row to this table and updates every index.
-- History reads filter on (table_name, record_id), so they use _record and
-- _tenant_record only. No framework query reads by time alone or by actor.
-- An app that reads this way must make its own index, with its own name.
--
-- DROP INDEX locks the table for a short time. The migrator sets
-- lock_timeout and tries again, so writes do not wait long behind it.

DROP INDEX IF EXISTS idx_autumn_version_history_time;

DROP INDEX IF EXISTS idx_autumn_version_history_actor;
