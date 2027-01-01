\pset footer off
CREATE TEMP TABLE s AS
SELECT left(regexp_replace(query, '\s+', ' ', 'g'), 60) || ' ... ' ||
       right(regexp_replace(query, '\s+', ' ', 'g'), 95) AS statement,
       calls, rows, shared_blks_hit + shared_blks_read AS buffers, shared_blks_read AS read,
       temp_blks_written AS temp, wal_records, wal_bytes
FROM pg_stat_statements
WHERE dbid = (SELECT oid FROM pg_database WHERE datname = current_database())
  AND query !~* 'pg_stat|^(begin|commit|set|rollback|show)|checkpoint';
\echo
\echo == workload
SELECT sum(calls) AS statements, sum(buffers) AS buffers, sum(temp) AS temp,
       sum(wal_records) AS wal_records, sum(wal_bytes) AS wal_bytes FROM s;
\echo == top 10 by buffers
SELECT statement, calls, buffers, round(100 * buffers / sum(buffers) OVER (), 2) AS pct_buffers,
       buffers / calls AS per_call, temp FROM s ORDER BY buffers DESC, statement LIMIT 10;
\echo == top 10 by calls
SELECT statement, calls, round(100 * calls / sum(calls) OVER (), 2) AS pct_calls FROM s
ORDER BY calls DESC, statement LIMIT 10;
\echo == top 10 by WAL
SELECT statement, calls, wal_records, wal_bytes FROM s ORDER BY wal_bytes DESC, statement LIMIT 10;
\echo == tables
SELECT relname, seq_scan, seq_tup_read, idx_scan, n_tup_ins, n_tup_upd, n_tup_hot_upd
FROM pg_stat_user_tables ORDER BY relname;
\echo == indexes of users
SELECT indexrelname, idx_scan, pg_relation_size(indexrelid) AS bytes
FROM pg_stat_user_indexes WHERE relname = 'users' ORDER BY 1;
