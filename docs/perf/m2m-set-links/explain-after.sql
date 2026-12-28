-- The one statement that `set_tags` sends to save the unchanged tags of post
-- 3, which has 25 links after a run of the harness. Then the delete and the
-- insert of a call that swaps one tag. Rolled back.
\set QUIET on
\set ECHO queries
BEGIN;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, WAL)
SELECT tag_id FROM mt_post_tags WHERE post_id = 3 FOR UPDATE;
SELECT MIN(tag_id) AS stale FROM mt_post_tags WHERE post_id = 3 \gset
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, WAL)
DELETE FROM mt_post_tags WHERE post_id = 3 AND tag_id = ANY (ARRAY[:stale]);
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, WAL)
INSERT INTO mt_post_tags (post_id, tag_id) VALUES (3, 7) ON CONFLICT (post_id, tag_id) DO NOTHING;
ROLLBACK;
