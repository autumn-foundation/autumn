-- What the cascade sends to soft-delete the comments of one post: the locked id
-- read, then one update for each 1,000 comments. The post is the one with the
-- number of live comments nearest to 1,000 after a run of the harness. Rolled back.
\set QUIET on
\set ECHO queries
SELECT post_id AS post FROM sc_comments WHERE deleted_at IS NULL
GROUP BY post_id ORDER BY abs(COUNT(*) - 1000), post_id LIMIT 1 \gset
SELECT array_agg(id ORDER BY id) AS comments
FROM (SELECT id FROM sc_comments WHERE post_id = :post AND deleted_at IS NULL ORDER BY id LIMIT 1000) c \gset
PREPARE soft (bigint[]) AS
UPDATE sc_comments SET deleted_at = NOW() WHERE id = ANY ($1) AND deleted_at IS NULL;
BEGIN;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, WAL)
SELECT id FROM "sc_comments" WHERE "post_id" = :post AND "deleted_at" IS NULL ORDER BY id FOR UPDATE;
\set ECHO none
EXPLAIN (ANALYZE, BUFFERS, SETTINGS, WAL) EXECUTE soft (:'comments');
ROLLBACK;
