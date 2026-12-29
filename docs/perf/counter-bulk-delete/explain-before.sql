-- The author leg of a `delete_many` of 100 comments, as it was sent before.
-- Run it on the fixture that the harness leaves (64,000 posts). Rolled back.
\set QUIET on
SELECT string_agg(id::text, ',') AS ids FROM (SELECT id FROM cb_comments WHERE id % 997 = 5 ORDER BY id LIMIT 100) s \gset
BEGIN;
EXPLAIN (ANALYZE, BUFFERS, SETTINGS, WAL)
UPDATE cb_users SET comment_count = comment_count -
  (SELECT COUNT(*) FROM cb_comments AS c
   WHERE c.author_id = cb_users.id AND c.id IN (:ids))
WHERE cb_users.id IN
  (SELECT c.author_id FROM cb_comments AS c
   WHERE c.id IN (:ids) AND c.author_id IS NOT NULL
     AND c.author_id = cb_users.id);
ROLLBACK;
