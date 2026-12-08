-- 10,000 appends with the exact PG_INSERT_SQL text of
-- crates/autumn-web/src/version_history.rs, one statement each (each repository write
-- appends its own row inside its own transaction). recorded_at takes its
-- NOW() default. Runs right after a CHECKPOINT, so the first touch of every
-- page pays its full-page image, as the first writes after any checkpoint do.
\set ON_ERROR_STOP 1
PREPARE vh_ins(text, text, bigint, text, text, text, text) AS
INSERT INTO _autumn_version_history (table_name, tenant_id, record_id, op, actor, request_id, changes) VALUES ($1, $2, $3, $4, $5, $6, $7::jsonb);
SELECT format('EXECUTE vh_ins(%L, %L, %s, %L, %L, %L, %L);',
              table_name, tenant_id, record_id, op, actor, request_id, changes)
FROM ledger_ops_write ORDER BY k \gexec
