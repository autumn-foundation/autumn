-- The plan of one parent's update before, and of one batch after, on the
-- fixture that the harness left behind. Run with `psql -f`.
\set ON_ERROR_STOP on
\pset tuples_only on
CREATE TEMP TABLE batch AS
SELECT id AS parent, 1 + id % 3 AS delta FROM cb_users WHERE id % (SELECT count(*) / 1000 FROM cb_users) = 0;
ANALYZE batch;
SELECT count(*) || ' parents of ' || (SELECT count(*) FROM cb_users) FROM batch;
BEGIN;
\echo '=== before: one of these for each parent'
PREPARE one(bigint, bigint) AS
UPDATE "cb_users" SET "comment_count" = "comment_count" + $1 WHERE "cb_users"."id" = $2;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) EXECUTE one(1, 7);
PREPARE run(bigint[], bigint[]) AS
UPDATE "cb_users" SET "comment_count" = "comment_count" + __autumn_cc_batch.__value
FROM (SELECT __autumn_cc_batch_p."id" AS __parent, __autumn_cc_batch_d.__value
      FROM unnest($1::bigint[], $2::bigint[]) AS __autumn_cc_batch_d(__parent, __value)
      JOIN "cb_users" AS __autumn_cc_batch_p ON __autumn_cc_batch_p."id" = __autumn_cc_batch_d.__parent
      ORDER BY __autumn_cc_batch_p."id"
      FOR NO KEY UPDATE OF __autumn_cc_batch_p) AS __autumn_cc_batch
WHERE "cb_users"."id" = __autumn_cc_batch.__parent;
SELECT array_agg(parent) AS p, array_agg(delta) AS d FROM batch \gset
\echo '=== after: one for the batch, plan for these values'
SET LOCAL plan_cache_mode = force_custom_plan;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) EXECUTE run(:'p', :'d');
\echo '=== after: the plan a kept statement can switch to'
SET LOCAL plan_cache_mode = force_generic_plan;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) EXECUTE run(:'p', :'d');
ROLLBACK;
