-- Profile of one run.sh workload. Buffers = shared_blks_hit + shared_blks_read.
\pset footer off
SELECT count(*) AS statements, sum(calls) AS calls,
       sum(shared_blks_hit + shared_blks_read) AS buffers,
       sum(shared_blks_read) AS disk_reads,
       sum(temp_blks_read + temp_blks_written) AS temp_blks,
       sum(wal_bytes) AS wal_bytes
  FROM pg_stat_statements WHERE dbid = (SELECT oid FROM pg_database WHERE datname = current_database())
   AND query NOT ILIKE '%pg_stat%' AND query NOT IN ('BEGIN', 'COMMIT');
\echo 'Statements by buffers (BEGIN/COMMIT counted in calls only)'
SELECT calls, shared_blks_hit + shared_blks_read AS buffers,
       round(100.0 * (shared_blks_hit + shared_blks_read) / sum(shared_blks_hit + shared_blks_read) OVER (), 1) AS pct_buffers,
       round(100.0 * calls / sum(calls) OVER (), 1) AS pct_calls,
       round((shared_blks_hit + shared_blks_read)::numeric / calls, 1) AS buf_per_call,
       rows, temp_blks_written AS temp_w, wal_bytes,
       left(regexp_replace(query, '\s+', ' ', 'g'), 90) AS query
  FROM pg_stat_statements
 WHERE dbid = (SELECT oid FROM pg_database WHERE datname = current_database())
   AND query NOT ILIKE '%pg_stat%'
 ORDER BY buffers DESC, calls DESC LIMIT 12;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'lsn0') AS wal_lsn_delta;
SELECT relname, seq_scan, seq_tup_read, idx_scan, idx_tup_fetch, n_tup_ins, n_tup_upd, n_tup_hot_upd
  FROM pg_stat_user_tables ORDER BY relname;
SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes ORDER BY indexrelname;
