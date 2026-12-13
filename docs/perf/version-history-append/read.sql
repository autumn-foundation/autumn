-- One version_history() call = the generated COUNT then the page, with the
-- exact SQL text of crates/autumn-macros-repository/src/repository.rs (Postgres arm).
-- Output rows are printed so run.sh can hash them for result equivalence.
\set ON_ERROR_STOP 1
-- diesel's SqlQuery marks itself unsafe to cache, so diesel-async sends each
-- call as a fresh unnamed prepared statement: always a custom plan.
SET plan_cache_mode = force_custom_plan;
PREPARE vh_count(text, bigint, text) AS
SELECT COUNT(*)::bigint AS count FROM _autumn_version_history WHERE table_name = $1 AND record_id = $2 AND ($3::text IS NULL OR tenant_id = $3);
PREPARE vh_page(text, bigint, text, bigint, bigint) AS
SELECT id, table_name, record_id, op, actor, request_id, changes::text AS changes, recorded_at FROM _autumn_version_history WHERE table_name = $1 AND record_id = $2 AND ($3::text IS NULL OR tenant_id = $3) ORDER BY recorded_at ASC, id ASC LIMIT $4 OFFSET $5;
PREPARE vh_count_between(text, bigint, text, timestamptz, timestamptz) AS
SELECT COUNT(*)::bigint AS count FROM _autumn_version_history WHERE table_name = $1 AND record_id = $2 AND ($3::text IS NULL OR tenant_id = $3) AND ($4::timestamptz IS NULL OR recorded_at >= $4) AND ($5::timestamptz IS NULL OR recorded_at <= $5);
PREPARE vh_page_between(text, bigint, text, timestamptz, timestamptz, bigint, bigint) AS
SELECT id, table_name, record_id, op, actor, request_id, changes::text AS changes, recorded_at FROM _autumn_version_history WHERE table_name = $1 AND record_id = $2 AND ($3::text IS NULL OR tenant_id = $3) AND ($4::timestamptz IS NULL OR recorded_at >= $4) AND ($5::timestamptz IS NULL OR recorded_at <= $5) ORDER BY recorded_at ASC, id ASC LIMIT $6 OFFSET $7;
SELECT CASE WHEN t_from IS NULL THEN
         format('EXECUTE vh_count(%L, %s, %L); EXECUTE vh_page(%L, %s, %L, 25, 0);',
                table_name, record_id, tenant_id, table_name, record_id, tenant_id)
       ELSE
         format('EXECUTE vh_count_between(%L, %s, %L, %L, %L); EXECUTE vh_page_between(%L, %s, %L, %L, %L, 25, 0);',
                table_name, record_id, tenant_id, t_from, t_to, table_name, record_id, tenant_id, t_from, t_to)
       END
FROM ledger_ops_read ORDER BY k \gexec
