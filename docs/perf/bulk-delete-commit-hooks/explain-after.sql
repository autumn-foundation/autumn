-- Run on the database that the profile left. Needs psql.
-- The enqueue as it is: one statement for up to 1,000 deleted rows.
CREATE TEMP TABLE batch AS
SELECT gen_random_uuid()::text AS id, 'PgBhCommentRepository' AS handler_key, 'delete' AS hook_name,
       json_build_object('op', 'Delete', 'actor', NULL, 'request_id', gen_random_uuid(), 'now', NOW(), 'invalidate_keys', '[]'::json)::text AS context,
       row_to_json(c)::text AS record
FROM (SELECT * FROM bh_comments WHERE flagged ORDER BY id LIMIT 1000) c;
PREPARE enqueue(text[], text[], text[], text[], text[]) AS
INSERT INTO autumn_repository_commit_hooks (id, handler_key, hook_name, context, record, status, attempt, max_attempts, initial_backoff_ms, enqueued_at, run_at) SELECT t.id, t.handler_key, t.hook_name, t.context::JSONB, t.record::JSONB, 'enqueued', 1, 5, 1000, NOW(), NOW() FROM UNNEST($1::TEXT[], $2::TEXT[], $3::TEXT[], $4::TEXT[], $5::TEXT[]) AS t(id, handler_key, hook_name, context, record) ON CONFLICT (id) DO NOTHING;
BEGIN;
SELECT format('EXPLAIN (ANALYZE, BUFFERS, WAL, VERBOSE, SETTINGS, TIMING OFF) EXECUTE enqueue(%L, %L, %L, %L, %L)',
              array_agg(id), array_agg(handler_key), array_agg(hook_name), array_agg(context), array_agg(record))
FROM batch \gexec
ROLLBACK;
