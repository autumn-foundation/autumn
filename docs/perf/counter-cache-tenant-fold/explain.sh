#!/usr/bin/env bash
# Plans one per-row and one folded counter UPDATE (EXPLAIN ANALYZE BUFFERS VERBOSE SETTINGS) on the fixture, rolled back.
# Run after run.sh, against the same database.
set -euo pipefail
export PGDATABASE="${DB:-ledger_cc_tenant_fold}"
PARENT="$(psql -X -At -c "SELECT id FROM posts WHERE tenant_id = 't001' ORDER BY id LIMIT 1")"
CHILD="$(psql -X -At -c "SELECT id FROM comments WHERE post_id = $PARENT ORDER BY id DESC LIMIT 1")"
psql -X <<SQL
BEGIN;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS)
UPDATE "posts" SET "comment_count" = "comment_count" + 1 WHERE "posts"."id" = $PARENT AND EXISTS (SELECT 1 FROM "comments" AS __autumn_cc_child_t WHERE __autumn_cc_child_t."id" = $CHILD AND "posts"."tenant_id" IS NOT DISTINCT FROM __autumn_cc_child_t."tenant_id");
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS)
UPDATE "posts" SET "comment_count" = "comment_count" + 1 WHERE "posts"."id" = $PARENT AND CAST("posts"."tenant_id" AS TEXT) IS NOT DISTINCT FROM 't001';
ROLLBACK;
SQL
