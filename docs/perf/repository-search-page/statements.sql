-- The SQL the #[repository(searchable)] search_page codegen issues today, on a
-- tenant-scoped, soft-deleted model (read_surface.rs, pg arm), byte for byte
-- after `format!`: COUNT, then the ranked id page, then the typed hydration
-- query diesel builds for `id.eq_any(..)` + the soft-delete and tenant filters.
-- `plain` is the across_tenants (or non-tenant model) shape: no tenant filter.
PREPARE count_plain(text, text) AS SELECT COUNT(*) AS count FROM "posts" WHERE search_vector @@ websearch_to_tsquery($1::regconfig, $2) AND deleted_at IS NULL;
PREPARE count_tenant(text, text, text) AS SELECT COUNT(*) AS count FROM "posts" WHERE search_vector @@ websearch_to_tsquery($1::regconfig, $2) AND deleted_at IS NULL AND tenant_id = $3;
PREPARE page_plain(text, text, bigint, bigint) AS SELECT id FROM "posts" WHERE search_vector @@ websearch_to_tsquery($1::regconfig, $2) AND deleted_at IS NULL ORDER BY ts_rank_cd(search_vector, websearch_to_tsquery($1::regconfig, $2)) DESC, id DESC LIMIT $3 OFFSET $4;
PREPARE page_tenant(text, text, text, bigint, bigint) AS SELECT id FROM "posts" WHERE search_vector @@ websearch_to_tsquery($1::regconfig, $2) AND deleted_at IS NULL AND tenant_id = $3 ORDER BY ts_rank_cd(search_vector, websearch_to_tsquery($1::regconfig, $2)) DESC, id DESC LIMIT $4 OFFSET $5;
PREPARE hydrate_plain(bigint[]) AS SELECT "posts"."id", "posts"."tenant_id", "posts"."title", "posts"."body", "posts"."published", "posts"."created_at", "posts"."updated_at", "posts"."deleted_at" FROM "posts" WHERE "posts"."id" = ANY($1) AND "posts"."deleted_at" IS NULL;
PREPARE hydrate_tenant(bigint[], text) AS SELECT "posts"."id", "posts"."tenant_id", "posts"."title", "posts"."body", "posts"."published", "posts"."created_at", "posts"."updated_at", "posts"."deleted_at" FROM "posts" WHERE "posts"."id" = ANY($1) AND "posts"."deleted_at" IS NULL AND "posts"."tenant_id" = $2;
