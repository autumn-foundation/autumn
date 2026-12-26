-- Run on the database that the profile left. Needs psql.
-- The enqueue as it was: this statement ran once for each deleted row.
CREATE TEMP TABLE batch AS
SELECT gen_random_uuid()::text AS id, 'PgBhCommentRepository' AS handler_key, 'delete' AS hook_name,
       json_build_object('op', 'Delete', 'actor', NULL, 'request_id', gen_random_uuid(), 'now', NOW(), 'invalidate_keys', '[]'::json)::text AS context,
       row_to_json(c)::text AS record
FROM (SELECT * FROM bh_comments WHERE flagged ORDER BY id LIMIT 1000) c;
PREPARE enqueue(text, text, text, text, text) AS
INSERT INTO autumn_repository_commit_hooks (id, handler_key, hook_name, context, record, status, attempt, max_attempts, initial_backoff_ms, enqueued_at, run_at) VALUES ($1, $2, $3, $4::JSONB, $5::JSONB, 'enqueued', 1, 5, 1000, NOW(), NOW()) ON CONFLICT (id) DO NOTHING;
BEGIN;
SELECT format('EXPLAIN (ANALYZE, BUFFERS, WAL, VERBOSE, SETTINGS, TIMING OFF) EXECUTE enqueue(%L, %L, %L, %L, %L)',
              id, handler_key, hook_name, context, record)
FROM batch LIMIT 1 \gexec
ROLLBACK;
