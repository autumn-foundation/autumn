\echo == WAL bytes (pg_current_wal_lsn delta, whole run)
SELECT pg_wal_lsn_diff(:lsn1, :lsn0) AS wal_bytes;
\echo == statements by buffers (pg_stat_statements)
WITH s AS (
  SELECT left(regexp_replace(regexp_replace(query, '^PREPARE \w+\([^)]*\) AS ', ''), '\s+', ' ', 'g'), 90) AS q, calls,
         shared_blks_hit + shared_blks_read AS buffers, shared_blks_dirtied AS dirtied,
         temp_blks_written AS temp, wal_records, wal_fpi, wal_bytes, rows
  FROM pg_stat_statements WHERE dbid = (SELECT oid FROM pg_database WHERE datname = current_database())
    AND query !~* '^(CHECKPOINT|SELECT pg_|DEALLOCATE)'
)
SELECT q, calls, buffers, round(100.0 * buffers / sum(buffers) OVER (), 1) AS "buf%",
       round(100.0 * calls / sum(calls) OVER (), 1) AS "calls%", dirtied, temp, wal_records, wal_fpi, wal_bytes,
       round(100.0 * wal_bytes / NULLIF(sum(wal_bytes) OVER (), 0), 1) AS "wal%", rows
FROM s ORDER BY buffers DESC LIMIT 10;
\echo == table (pg_stat_user_tables)
SELECT n_tup_ins, n_tup_upd, n_tup_hot_upd, n_tup_del, n_live_tup, n_dead_tup, seq_scan, seq_tup_read, idx_scan
FROM pg_stat_user_tables WHERE relname = 'autumn_job_tracking';
\echo == indexes (pg_stat_user_indexes)
SELECT indexrelname, idx_scan, idx_tup_read, pg_relation_size(indexrelid) AS bytes
FROM pg_stat_user_indexes WHERE relname = 'autumn_job_tracking' ORDER BY indexrelname;
\echo == I/O (pg_statio_user_tables)
SELECT heap_blks_read + heap_blks_hit AS heap, idx_blks_read + idx_blks_hit AS idx,
       toast_blks_read + toast_blks_hit AS toast, pg_relation_size('autumn_job_tracking') AS heap_bytes
FROM pg_statio_user_tables WHERE relname = 'autumn_job_tracking';
