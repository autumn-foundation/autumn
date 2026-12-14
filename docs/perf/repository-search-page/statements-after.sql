-- The change: the ranked id page carries the match total as COUNT(*) OVER (),
-- so search_page reads the match set once. `OFFSET 0` keeps the subquery from
-- being pulled up, so the window holds only (id, score) and the sort stays a
-- top-N heapsort. A page past the end has no row to carry the total; the
-- codegen then runs the unchanged COUNT (kept here as the fallback).
-- Hydration is unchanged.
PREPARE count_plain(text, text) AS SELECT COUNT(*) AS count FROM "posts" WHERE search_vector @@ websearch_to_tsquery($1::regconfig, $2) AND deleted_at IS NULL;
PREPARE count_tenant(text, text, text) AS SELECT COUNT(*) AS count FROM "posts" WHERE search_vector @@ websearch_to_tsquery($1::regconfig, $2) AND deleted_at IS NULL AND tenant_id = $3;
PREPARE page_plain(text, text, bigint, bigint) AS SELECT id, COUNT(*) OVER ()::bigint AS total FROM (SELECT id, ts_rank_cd(search_vector, websearch_to_tsquery($1::regconfig, $2)) AS score FROM "posts" WHERE search_vector @@ websearch_to_tsquery($1::regconfig, $2) AND deleted_at IS NULL OFFSET 0) AS hits ORDER BY score DESC, id DESC LIMIT $3 OFFSET $4;
PREPARE page_tenant(text, text, text, bigint, bigint) AS SELECT id, COUNT(*) OVER ()::bigint AS total FROM (SELECT id, ts_rank_cd(search_vector, websearch_to_tsquery($1::regconfig, $2)) AS score FROM "posts" WHERE search_vector @@ websearch_to_tsquery($1::regconfig, $2) AND deleted_at IS NULL AND tenant_id = $3 OFFSET 0) AS hits ORDER BY score DESC, id DESC LIMIT $4 OFFSET $5;
PREPARE hydrate_plain(bigint[]) AS SELECT "posts"."id", "posts"."tenant_id", "posts"."title", "posts"."body", "posts"."published", "posts"."created_at", "posts"."updated_at", "posts"."deleted_at" FROM "posts" WHERE "posts"."id" = ANY($1) AND "posts"."deleted_at" IS NULL;
PREPARE hydrate_tenant(bigint[], text) AS SELECT "posts"."id", "posts"."tenant_id", "posts"."title", "posts"."body", "posts"."published", "posts"."created_at", "posts"."updated_at", "posts"."deleted_at" FROM "posts" WHERE "posts"."id" = ANY($1) AND "posts"."deleted_at" IS NULL AND "posts"."tenant_id" = $2;
