-- The author leg of a `delete_many` of 100 comments, as it is sent now, without
-- and with `counter_cache_tenant`. Run it on the fixture that the harness leaves
-- (64,000 posts). Rolled back.
\set QUIET on
SELECT string_agg(id::text, ',') AS ids FROM (SELECT id FROM cb_comments WHERE id % 997 = 5 ORDER BY id LIMIT 100) s \gset
\echo '-- without a tenant check'
BEGIN;
EXPLAIN (ANALYZE, BUFFERS, SETTINGS, WAL)
UPDATE cb_users SET comment_count = comment_count - b.__value
FROM (SELECT p.id AS __parent, f.__value
      FROM (SELECT c.author_id AS __parent, COUNT(*) AS __value
            FROM cb_comments AS c
            WHERE c.id IN (:ids) AND c.author_id IS NOT NULL
            GROUP BY c.author_id) AS f
      JOIN cb_users AS p ON p.id = f.__parent
      ORDER BY p.id FOR NO KEY UPDATE OF p) AS b
WHERE cb_users.id = b.__parent;
ROLLBACK;
\echo '-- with a tenant check'
BEGIN;
EXPLAIN (ANALYZE, BUFFERS, SETTINGS, WAL)
UPDATE cb_users SET comment_count = comment_count - b.__value
FROM (SELECT p.id AS __parent, f.__value
      FROM (SELECT c.author_id AS __parent, COUNT(*) AS __value
            FROM cb_comments AS c
            JOIN cb_users ON cb_users.id = c.author_id
              AND c.tenant_id IS NOT DISTINCT FROM cb_users.tenant_id
            WHERE c.id IN (:ids) AND c.author_id IS NOT NULL
            GROUP BY c.author_id) AS f
      JOIN cb_users AS p ON p.id = f.__parent
      ORDER BY p.id FOR NO KEY UPDATE OF p) AS b
WHERE cb_users.id = b.__parent;
ROLLBACK;
