-- pg_stat_statements for the suppression table since the last reset.
SELECT calls,
       shared_blks_hit + shared_blks_read AS buffers,
       shared_blks_hit AS hit, shared_blks_read AS read,
       temp_blks_written AS temp_written,
       rows,
       left(regexp_replace(query, '\s+', ' ', 'g'), 110) AS query
FROM pg_stat_statements
WHERE query LIKE '%mail_suppressions%' AND query NOT LIKE '%pg_stat_statements%'
ORDER BY buffers DESC;
SELECT idx_scan, idx_tup_fetch, seq_scan, seq_tup_read
FROM pg_stat_user_tables WHERE relname = 'mail_suppressions';
