-- The three writes of an import, on the fixture that the profile left.
-- The plans are the same before and after the change. Only their number differs.
\pset format unaligned
\pset tuples_only on
\echo -- one row, as the row-by-row pass sends it
BEGIN;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, WAL, TIMING OFF, SUMMARY OFF)
INSERT INTO imp_contacts (account_id, email, name, phone, score)
VALUES (1, 'explain-one@example.com', 'One', NULL, 1) RETURNING id;
ROLLBACK;
\echo -- 20 rows, the first size of a split batch
BEGIN;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE OFF, SETTINGS, WAL, TIMING OFF, SUMMARY OFF)
INSERT INTO imp_contacts (account_id, email, name, phone, score)
SELECT 1 + g % 100, md5(g::text) || '-explain@example.com', 'Row ' || g, NULL, g FROM generate_series(1, 20) AS g RETURNING id;
ROLLBACK;
\echo -- 1,000 rows, one chunk
BEGIN;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE OFF, SETTINGS, WAL, TIMING OFF, SUMMARY OFF)
INSERT INTO imp_contacts (account_id, email, name, phone, score)
SELECT 1 + g % 100, md5(g::text) || '-explain@example.com', 'Row ' || g, NULL, g FROM generate_series(1, 1000) AS g RETURNING id;
ROLLBACK;
