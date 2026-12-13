-- EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) of the read and the append,
-- on the hottest tenant-scoped and the hottest unscoped record of the read
-- workload, under the generic plan (what a cached prepared statement settles
-- on after five executions) and a custom plan.
\set ON_ERROR_STOP 1
\pset pager off
SELECT table_name AS t_tbl, record_id AS t_rec, tenant_id AS t_ten FROM ledger_ops_read
 WHERE tenant_id IS NOT NULL GROUP BY 1,2,3 ORDER BY count(*) DESC, 2 LIMIT 1 \gset
SELECT table_name AS u_tbl, record_id AS u_rec FROM ledger_ops_read
 WHERE tenant_id IS NULL GROUP BY 1,2 ORDER BY count(*) DESC, 2 LIMIT 1 \gset
PREPARE vh_page(text, bigint, text, bigint, bigint) AS
SELECT id, table_name, record_id, op, actor, request_id, changes::text AS changes, recorded_at FROM _autumn_version_history WHERE table_name = $1 AND record_id = $2 AND ($3::text IS NULL OR tenant_id = $3) ORDER BY recorded_at ASC, id ASC LIMIT $4 OFFSET $5;
PREPARE vh_count(text, bigint, text) AS
SELECT COUNT(*)::bigint AS count FROM _autumn_version_history WHERE table_name = $1 AND record_id = $2 AND ($3::text IS NULL OR tenant_id = $3);
\echo --- tenant-scoped page, generic plan
SET plan_cache_mode = force_generic_plan;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) EXECUTE vh_page(:'t_tbl', :t_rec, :'t_ten', 25, 0);
\echo --- tenant-scoped count, generic plan
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) EXECUTE vh_count(:'t_tbl', :t_rec, :'t_ten');
\echo --- tenant-scoped page, custom plan
SET plan_cache_mode = force_custom_plan;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) EXECUTE vh_page(:'t_tbl', :t_rec, :'t_ten', 25, 0);
\echo --- unscoped page, generic plan
SET plan_cache_mode = force_generic_plan;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) EXECUTE vh_page(:'u_tbl', :u_rec, NULL, 25, 0);
RESET plan_cache_mode;
\echo --- one append (rolled back)
BEGIN;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, WAL)
INSERT INTO _autumn_version_history (table_name, tenant_id, record_id, op, actor, request_id, changes)
VALUES (:'t_tbl', :'t_ten', :t_rec, 'update', 'user:17', md5('x'), '[{"column":"body","before":"a","after":"b","sensitive":false}]'::jsonb);
ROLLBACK;
