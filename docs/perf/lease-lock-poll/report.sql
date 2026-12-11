-- Lease lock poll harness report: per-statement counters for the run.
\pset footer off
SELECT CASE WHEN query LIKE 'INSERT%' OR query LIKE 'WITH%' THEN 'acquire'
            WHEN query LIKE 'UPDATE%' THEN 'renew' ELSE left(query, 30) END AS stmt,
       calls, rows,
       shared_blks_hit + shared_blks_read AS buffers,
       shared_blks_hit AS hit, shared_blks_read AS read,
       shared_blks_dirtied AS dirtied,
       temp_blks_read + temp_blks_written AS temp,
       wal_records, wal_fpi, wal_bytes,
       round(wal_bytes::numeric / greatest(calls, 1), 1) AS wal_bytes_per_call
FROM pg_stat_statements
WHERE query LIKE '%autumn_lease_locks%' AND dbid = (SELECT oid FROM pg_database WHERE datname = current_database())
ORDER BY 1;
SELECT relname, seq_scan, idx_scan, n_tup_ins, n_tup_upd, n_tup_hot_upd, n_dead_tup, n_live_tup
FROM pg_stat_user_tables WHERE relname = 'autumn_lease_locks';
SELECT xact_commit, xact_rollback FROM pg_stat_database WHERE datname = current_database();
SELECT name, owner, generation, xmax::text::bigint <> 0 AS row_locked_since_last_write
FROM autumn_lease_locks WHERE name = 'reports.nightly';
SELECT wal_records, wal_fpi, wal_bytes, wal_write, wal_sync FROM pg_stat_wal;
