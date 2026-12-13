-- Production-shaped autumn_sync_rows fixture (seeded, deterministic).
-- :n rows whose versions cover 31 days of one global sequence (2 versions per
-- row: the sequence is also spent on rows rewritten since), so a 30-day
-- tombstone retention sweep drops the oldest day of tombstones.
--   * 200 scopes, Zipf-ish skew; 4 collections; 5,000 devices.
--   * 10% of rows are tombstones (deleted, payload NULL, as delete pushes
--     write them); the rest carry a ~450-byte JSON document.
--   * Physical order is unrelated to version (rows are rewritten in place of
--     dead tuples over months), so a tombstone's page is effectively random.
--   * 3% of rows are then rewritten without a vacuum, leaving dead tuples.
-- Table and index DDL match PG_SCHEMA_DDL in crates/autumn-web/src/sync/server.rs.
SELECT setseed(0.42);
DROP TABLE IF EXISTS autumn_sync_rows;
DROP TABLE IF EXISTS autumn_sync_horizons;
CREATE TABLE autumn_sync_rows (
    scope TEXT NOT NULL,
    collection TEXT NOT NULL,
    pk TEXT NOT NULL,
    payload JSONB,
    version BIGINT NOT NULL,
    deleted BOOLEAN NOT NULL DEFAULT FALSE,
    updated_at TIMESTAMPTZ NOT NULL,
    device_id TEXT NOT NULL DEFAULT '',
    created_version BIGINT NOT NULL,
    PRIMARY KEY (scope, collection, pk)
) WITH (autovacuum_enabled = false);
CREATE TABLE autumn_sync_horizons (scope TEXT PRIMARY KEY, horizon BIGINT NOT NULL);
INSERT INTO autumn_sync_rows
SELECT s.scope, s.collection, s.pk,
       CASE WHEN s.deleted THEN NULL ELSE jsonb_build_object(
         'title', 'item ' || s.i, 'done', s.i % 3 = 0, 'tags', jsonb_build_array('a', 'b'),
         'body', repeat(md5(s.i::text), 12)) END,
       s.version, s.deleted,
       timestamptz '2026-11-01 00:00:00+00' - interval '31 days'
         + (s.version::double precision / (2 * :n)) * interval '31 days',
       'dev-' || (s.i % 5000),
       greatest(1, s.version - (s.i % 1000))
FROM (
  SELECT i,
         'tenant-' || (floor(200 * power(random(), 2.5)))::int AS scope,
         (ARRAY['notes', 'tasks', 'contacts', 'events'])[1 + i % 4] AS collection,
         'pk-' || i AS pk,
         1 + floor(random() * 2 * :n)::bigint AS version,
         random() < 0.10 AS deleted,
         random() AS ord
  FROM generate_series(1, :n) i
) s
ORDER BY s.ord;
CREATE INDEX autumn_sync_rows_scope_version_idx ON autumn_sync_rows (scope, version);
\if :{?variant_ddl}
:variant_ddl
\endif
VACUUM (ANALYZE) autumn_sync_rows;
-- Dead tuples: 3% of rows rewritten (edits moved to the newest versions).
UPDATE autumn_sync_rows SET version = version + 2 * :n, updated_at = updated_at + interval '1 second'
WHERE hashtext(pk) % 33 = 0 AND NOT deleted;
ANALYZE autumn_sync_rows;
