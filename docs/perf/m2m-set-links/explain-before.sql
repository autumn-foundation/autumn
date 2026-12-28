-- The statements that `set_tags` sent to save the unchanged tags of post 3,
-- which has 25 links after a run of the harness. Rolled back.
\set QUIET on
\set ECHO queries
BEGIN;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, WAL)
DELETE FROM mt_post_tags WHERE post_id = 3;
ROLLBACK;
BEGIN;
SELECT format('INSERT INTO mt_post_tags (post_id, tag_id) VALUES %s ON CONFLICT (post_id, tag_id) DO NOTHING',
              string_agg(format('(3, %s)', tag_id), ', ' ORDER BY tag_id)) AS insert_links
FROM mt_post_tags WHERE post_id = 3 \gset
DELETE FROM mt_post_tags WHERE post_id = 3;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, WAL) :insert_links;
ROLLBACK;
