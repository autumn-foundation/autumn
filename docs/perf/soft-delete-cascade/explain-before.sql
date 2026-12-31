-- What the cascade sent to soft-delete the comments of one post: the locked id
-- read, then a read and an update for each comment. The post is the one with the
-- number of live comments nearest to 1,000 after a run of the harness. Rolled back.
\set QUIET on
\set ECHO queries
SELECT post_id AS post FROM sc_comments WHERE deleted_at IS NULL
GROUP BY post_id ORDER BY abs(COUNT(*) - 1000), post_id LIMIT 1 \gset
SELECT MIN(id) AS comment FROM sc_comments WHERE post_id = :post AND deleted_at IS NULL \gset
BEGIN;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, WAL)
SELECT id FROM "sc_comments" WHERE "post_id" = :post AND "deleted_at" IS NULL ORDER BY id FOR UPDATE;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, WAL)
SELECT * FROM sc_comments WHERE id = :comment LIMIT 1 FOR UPDATE;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, WAL)
UPDATE sc_comments SET deleted_at = NOW() WHERE id = :comment AND deleted_at IS NULL;
ROLLBACK;
