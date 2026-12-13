-- The two statements PostgresSearchStore::keyword_search issues per search
-- (crates/autumn-search/src/postgres.rs), byte-for-byte for the `$n` text it
-- formats: with no filter (`_plain`) and with SearchFilter::tenant
-- (`_tenant`, `AND tenant_id = $4`). First the total, then the page.
PREPARE count_plain(text, text, text) AS
SELECT COUNT(*)::bigint AS total FROM autumn_search_documents WHERE index_name = $1 AND search_vector @@ plainto_tsquery($2::text::regconfig, $3);

PREPARE page_plain(text, text, text, bigint, bigint) AS
SELECT record_id, ts_rank_cd('{0.1, 0.2, 0.5, 1.0}'::float4[], search_vector, plainto_tsquery($2::text::regconfig, $3))::double precision AS score FROM autumn_search_documents WHERE index_name = $1 AND search_vector @@ plainto_tsquery($2::text::regconfig, $3) ORDER BY score DESC, record_id ASC LIMIT $4 OFFSET $5;

PREPARE count_tenant(text, text, text, text) AS
SELECT COUNT(*)::bigint AS total FROM autumn_search_documents WHERE index_name = $1 AND search_vector @@ plainto_tsquery($2::text::regconfig, $3) AND tenant_id = $4;

PREPARE page_tenant(text, text, text, text, bigint, bigint) AS
SELECT record_id, ts_rank_cd('{0.1, 0.2, 0.5, 1.0}'::float4[], search_vector, plainto_tsquery($2::text::regconfig, $3))::double precision AS score FROM autumn_search_documents WHERE index_name = $1 AND search_vector @@ plainto_tsquery($2::text::regconfig, $3) AND tenant_id = $4 ORDER BY score DESC, record_id ASC LIMIT $5 OFFSET $6;
