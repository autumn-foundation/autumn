-- One day of PgSyncBackend traffic against the fixture, then the nightly
-- gc_tombstones sweep. Every statement under measurement is the text from
-- crates/autumn-web/src/sync/server.rs, run through PREPARE/EXECUTE (the
-- extended-protocol path Diesel uses, custom plan per bind).
\pset pager off
CREATE EXTENSION IF NOT EXISTS pg_stat_statements;
\echo === variant :variant rows :n up_to :up_to
SELECT pg_relation_size('autumn_sync_rows')/8192 AS heap_blocks,
       pg_size_pretty(pg_total_relation_size('autumn_sync_rows')) AS total_size,
       (SELECT string_agg(indexrelid::regclass || '=' || pg_relation_size(indexrelid)/8192 || ' blocks', ', ' ORDER BY indexrelid::regclass::text)
          FROM pg_index WHERE indrelid = 'autumn_sync_rows'::regclass) AS index_blocks;
SELECT count(*) AS live_rows, count(*) FILTER (WHERE deleted) AS tombstones,
       count(*) FILTER (WHERE deleted AND version <= :up_to) AS tombstones_to_drop,
       count(*) FILTER (WHERE deleted AND version = :up_to) AS at_boundary
FROM autumn_sync_rows;
SELECT n_live_tup, n_dead_tup FROM pg_stat_user_tables WHERE relname = 'autumn_sync_rows';

-- ── One day of pushes: n/31 changes, 25 per push, one scope per push. ──
-- 70% edits and 10% deletes of existing live rows, 20% new rows.
DROP TABLE IF EXISTS push_plan;
CREATE TEMP TABLE push_plan AS
WITH picked AS (
  SELECT scope, collection, pk, hashtext(pk || 'del') % 8 = 0 AS del
  FROM autumn_sync_rows WHERE NOT deleted AND abs(hashtext(pk || 'day')) % 35 = 0
  UNION ALL
  SELECT 'tenant-' || floor(200 * power(((i * 7919) % 1000) / 1000.0, 2.5))::int, 'notes', 'new-' || i, false
  FROM generate_series(1, :n / 155) i
)
SELECT scope, collection, pk, del,
       dense_rank() OVER (ORDER BY scope, slot) AS push,
       5 * :n + row_number() OVER (ORDER BY scope, pk) AS version
FROM (SELECT *, (row_number() OVER (PARTITION BY scope ORDER BY pk) - 1) / 25 AS slot FROM picked) p;
SELECT count(*) AS changes, max(push) AS pushes, count(*) FILTER (WHERE del) AS deletes FROM push_plan;
PREPARE fetch_rows(text, text[], text[]) AS
  SELECT collection, pk, payload, version, deleted, updated_at, device_id, created_version
  FROM autumn_sync_rows
  WHERE scope = $1 AND (collection, pk) IN (SELECT * FROM UNNEST($2::text[], $3::text[])) FOR UPDATE;
PREPARE upsert_rows(text, text[], text[], jsonb[], bigint[], bool[], timestamptz[], text[], bigint[]) AS
  INSERT INTO autumn_sync_rows
  (scope, collection, pk, payload, version, deleted, updated_at, device_id, created_version)
  SELECT $1, t.* FROM UNNEST(
    $2::text[], $3::text[], $4::jsonb[], $5::bigint[], $6::bool[], $7::timestamptz[],
    $8::text[], $9::bigint[]
  ) AS t(collection, pk, payload, version, deleted, updated_at, device_id, created_version)
  ON CONFLICT (scope, collection, pk) DO UPDATE SET
  payload = excluded.payload, version = excluded.version,
  deleted = excluded.deleted, updated_at = excluded.updated_at,
  device_id = excluded.device_id,
  created_version = excluded.created_version;
CREATE TEMP TABLE push_sql AS
SELECT push,
  format('EXECUTE fetch_rows(%L, %L, %L)', min(scope), array_agg(collection ORDER BY pk), array_agg(pk ORDER BY pk)) AS fetch_sql,
  format('EXECUTE upsert_rows(%L, %L, %L, %L, %L, %L, %L, %L, %L)', min(scope),
    array_agg(collection ORDER BY pk), array_agg(pk ORDER BY pk),
    array_agg(CASE WHEN del THEN NULL ELSE jsonb_build_object('title', 'edit ' || pk, 'done', false,
      'tags', jsonb_build_array('a'), 'body', repeat(md5(pk), 12)) END ORDER BY pk),
    array_agg(version ORDER BY pk), array_agg(del ORDER BY pk),
    array_agg(timestamptz '2026-11-01 00:00:00+00' + push * interval '1 second' ORDER BY pk),
    array_agg('dev-' || push % 5000 ORDER BY pk), array_agg(version ORDER BY pk)) AS upsert_sql
FROM push_plan GROUP BY push;
-- A checkpoint before each write phase makes its full-page images deterministic.
CHECKPOINT;
SELECT pg_stat_statements_reset() IS NOT NULL AS reset \gset
SELECT pg_current_wal_lsn() AS lsn0 \gset
\o /dev/null
SELECT fetch_sql, upsert_sql FROM push_sql ORDER BY push \gexec
\o
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'lsn0') AS push_wal_bytes \gset
\echo === pushes (pg_stat_statements)
SELECT calls, rows, shared_blks_hit + shared_blks_read AS total_buffers, shared_blks_read, temp_blks_written, wal_bytes,
       left(regexp_replace(query, '\s+', ' ', 'g'), 50) AS query
FROM pg_stat_statements WHERE query LIKE 'PREPARE fetch_rows%' OR query LIKE 'PREPARE upsert_rows%' ORDER BY query;
\echo push_wal_bytes :push_wal_bytes

-- ── Pulls: 5,000 devices every 2 h = 60,000 pulls, each one hour behind. ──
PREPARE horizon(text) AS SELECT horizon AS version FROM autumn_sync_horizons WHERE scope = $1;
PREPARE pull(text, bigint, bigint) AS
  SELECT collection, pk, payload, version, deleted, updated_at, device_id, created_version
  FROM autumn_sync_rows WHERE scope = $1 AND version > $2 ORDER BY version LIMIT $3;
SELECT max(version) - (SELECT count(*) FROM push_plan) / 24 AS pull_cursor FROM autumn_sync_rows \gset
SELECT pg_stat_statements_reset() IS NOT NULL AS reset \gset
\o /dev/null
SELECT format('EXECUTE horizon(%1$L)', s), format('EXECUTE pull(%1$L, %2$s, 500)', s, :pull_cursor)
FROM (SELECT 'tenant-' || (floor(200 * power(((i * 7919) % 60000) / 60000.0, 2.5)))::int AS s
      FROM generate_series(1, 60000) i) d \gexec
\o
\echo === pulls (pg_stat_statements)
SELECT calls, rows, shared_blks_hit + shared_blks_read AS total_buffers, shared_blks_read,
       left(regexp_replace(query, '\s+', ' ', 'g'), 50) AS query
FROM pg_stat_statements WHERE query LIKE 'PREPARE horizon%' OR query LIKE 'PREPARE pull%' ORDER BY query;

-- ── The nightly sweep, under the push advisory lock as in gc_tombstones. ──
SELECT count(*) AS tombstones_to_drop_now FROM autumn_sync_rows WHERE deleted AND version <= :up_to;
\echo === EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) of the gc_tombstones DELETE
BEGIN;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS)
DELETE FROM autumn_sync_rows WHERE deleted AND version <= :up_to RETURNING scope, version;
ROLLBACK;
PREPARE gc(bigint) AS DELETE FROM autumn_sync_rows WHERE deleted AND version <= $1 RETURNING scope, version;
CHECKPOINT;
SELECT pg_stat_statements_reset() IS NOT NULL AS reset \gset
SELECT pg_stat_reset() IS NOT NULL AS reset2 \gset
SELECT pg_current_wal_lsn() AS lsn1 \gset
BEGIN;
SELECT pg_advisory_xact_lock(4707472509310160451) \gset
\pset tuples_only on
\pset format unaligned
\pset fieldsep '|'
EXECUTE gc(:up_to) \g :dropped_file
\pset tuples_only off
\pset format aligned
COMMIT;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'lsn1') AS gc_wal_bytes \gset
SELECT pg_sleep(1);
\echo === sweep (pg_stat_statements)
SELECT calls, rows, shared_blks_hit + shared_blks_read AS total_buffers, shared_blks_hit, shared_blks_read,
       temp_blks_written, wal_bytes, left(query, 60) AS query
FROM pg_stat_statements WHERE query LIKE 'PREPARE gc%';
\echo gc_wal_bytes :gc_wal_bytes
SELECT seq_scan, seq_tup_read, idx_scan, idx_tup_fetch FROM pg_stat_user_tables WHERE relname = 'autumn_sync_rows';
SELECT indexrelname, idx_scan, idx_tup_read FROM pg_stat_user_indexes WHERE relname = 'autumn_sync_rows' ORDER BY indexrelname;
