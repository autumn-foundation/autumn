-- Media room poll profile: what the room store's statements cost.
\pset pager off
\echo '== statements by buffers (shared hit + read) =='
SELECT calls,
       shared_blks_hit + shared_blks_read AS buffers,
       round(100.0 * (shared_blks_hit + shared_blks_read) / sum(shared_blks_hit + shared_blks_read) OVER (), 1) AS pct_buf,
       round(100.0 * calls / sum(calls) OVER (), 1) AS pct_calls,
       round((shared_blks_hit + shared_blks_read)::numeric / calls, 2) AS buf_per_call,
       shared_blks_dirtied AS dirtied,
       wal_records, wal_fpi, wal_bytes,
       temp_blks_written AS temp_w,
       left(regexp_replace(query, '\s+', ' ', 'g'), 150) AS query
FROM pg_stat_statements
WHERE query ILIKE '%media_room%'
ORDER BY buffers DESC;
\echo '== totals over the room statements =='
SELECT sum(calls) AS calls, sum(shared_blks_hit + shared_blks_read) AS buffers,
       sum(shared_blks_dirtied) AS dirtied, sum(wal_records) AS wal_records,
       sum(wal_fpi) AS wal_fpi, sum(wal_bytes) AS wal_bytes, sum(temp_blks_written) AS temp_w
FROM pg_stat_statements WHERE query ILIKE '%media_room%';
\echo '== statements by WAL bytes =='
SELECT calls, wal_bytes, round(100.0 * wal_bytes / nullif(sum(wal_bytes) OVER (), 0), 1) AS pct_wal,
       left(regexp_replace(query, '\s+', ' ', 'g'), 110) AS query
FROM pg_stat_statements WHERE query ILIKE '%media_room%' ORDER BY wal_bytes DESC LIMIT 10;
\echo '== tables =='
SELECT relname, seq_scan, seq_tup_read, idx_scan, n_tup_ins, n_tup_upd, n_tup_hot_upd, n_tup_del, n_live_tup, n_dead_tup
FROM pg_stat_user_tables WHERE relname LIKE 'media_room%' ORDER BY relname;
\echo '== indexes =='
SELECT relname, indexrelname, idx_scan, idx_tup_read, pg_relation_size(indexrelid) AS bytes
FROM pg_stat_user_indexes WHERE relname LIKE 'media_room%' ORDER BY relname, indexrelname;
\echo '== heap/index blocks (pg_statio) =='
SELECT relname, heap_blks_hit + heap_blks_read AS heap_blks, idx_blks_hit + idx_blks_read AS idx_blks,
       pg_relation_size(relid) AS heap_bytes
FROM pg_statio_user_tables WHERE relname LIKE 'media_room%' ORDER BY relname;
\echo '== WAL (pg_stat_wal, whole server) =='
SELECT wal_records, wal_fpi, wal_bytes, wal_sync FROM pg_stat_wal;
