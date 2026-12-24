SELECT pg_sleep(1) \g /dev/null
\echo '--- pg_stat_statements, by buffers'
SELECT calls, shared_blks_hit + shared_blks_read AS buffers,
       round(100.0 * (shared_blks_hit + shared_blks_read) / sum(shared_blks_hit + shared_blks_read) OVER (), 1) AS "buf %",
       round(100.0 * calls / sum(calls) OVER (), 1) AS "calls %",
       shared_blks_hit AS hit, shared_blks_read AS read, rows,
       temp_blks_written AS temp, wal_bytes,
       left(regexp_replace(regexp_replace(query, '^PREPARE .*? AS ', ''), '\s+', ' ', 'g'), 64) AS query
FROM pg_stat_statements
WHERE dbid = (SELECT oid FROM pg_database WHERE datname = current_database())
  AND query !~ 'pg_stat|pg_sleep|^(BEGIN|COMMIT|SET|CHECKPOINT)'
ORDER BY 2 DESC, 1 DESC;
SELECT sum(calls) AS calls, sum(shared_blks_hit + shared_blks_read) AS total_buffers, sum(wal_bytes) AS wal_bytes
FROM pg_stat_statements
WHERE dbid = (SELECT oid FROM pg_database WHERE datname = current_database())
  AND query !~ 'pg_stat|pg_sleep|^(BEGIN|COMMIT|SET|CHECKPOINT)';
\echo '--- pg_stat_user_tables / pg_stat_user_indexes'
SELECT relname, seq_scan, seq_tup_read, idx_scan, idx_tup_fetch FROM pg_stat_user_tables;
SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE idx_scan > 0 ORDER BY 1;
