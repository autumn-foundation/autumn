-- Profile of the last run: statements by buffers and by calls, WAL, scans.
\pset pager off
SELECT pg_size_pretty(pg_current_wal_lsn() - :'lsn0'::pg_lsn) AS wal_total,
       pg_current_wal_lsn() - :'lsn0'::pg_lsn AS wal_bytes;

WITH s AS (
    SELECT left(regexp_replace(query, '\s+', ' ', 'g'), 110) AS stmt, calls, rows,
           shared_blks_hit + shared_blks_read AS buffers,
           shared_blks_hit AS hit, shared_blks_read AS read,
           shared_blks_dirtied AS dirtied, temp_blks_written AS temp_w, wal_bytes
    FROM pg_stat_statements
    WHERE query NOT ILIKE '%pg_stat%' AND query NOT IN ('BEGIN', 'COMMIT')
      AND dbid = (SELECT oid FROM pg_database WHERE datname = current_database())
)
SELECT stmt, calls, rows, buffers,
       round(100.0 * buffers / sum(buffers) OVER (), 1) AS pct_buf,
       round(100.0 * calls / sum(calls) OVER (), 1) AS pct_calls,
       hit, read, dirtied, temp_w, wal_bytes
FROM s ORDER BY buffers DESC LIMIT 12;

SELECT sum(calls) AS statements,
       sum(shared_blks_hit + shared_blks_read) AS total_buffers,
       sum(temp_blks_written) AS temp_blks_written,
       sum(wal_bytes) AS stmt_wal_bytes
FROM pg_stat_statements
WHERE query NOT ILIKE '%pg_stat%'
  AND dbid = (SELECT oid FROM pg_database WHERE datname = current_database());

SELECT relname, seq_scan, seq_tup_read, idx_scan, idx_tup_fetch, n_tup_upd, n_tup_hot_upd, n_dead_tup
FROM pg_stat_user_tables ORDER BY relname;
SELECT relname, heap_blks_read + heap_blks_hit AS heap_blks, idx_blks_read + idx_blks_hit AS idx_blks
FROM pg_statio_user_tables ORDER BY relname;
