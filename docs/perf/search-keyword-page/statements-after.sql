-- The change: one statement per search. The page and the total come from the
-- same scan: `COUNT(*) OVER ()` is evaluated over the whole match set before
-- ORDER BY/LIMIT/OFFSET cut it to the page, so every returned row carries
-- the total. `OFFSET 0` keeps the subquery from being pulled up, so the
-- window buffers only (record_id, score) and the sort stays a top-N
-- heapsort. Same text the new PostgresSearchStore::keyword_search formats.
-- (A page past the end returns no rows and so no total; the code then falls
-- back to the shipped COUNT statement, count_* below.)
PREPARE count_plain(text, text, text) AS
SELECT COUNT(*)::bigint AS total FROM autumn_search_documents WHERE index_name = $1 AND search_vector @@ plainto_tsquery($2::text::regconfig, $3);

PREPARE page_plain(text, text, text, bigint, bigint) AS
SELECT record_id, score, COUNT(*) OVER ()::bigint AS total FROM (SELECT record_id, ts_rank_cd('{0.1, 0.2, 0.5, 1.0}'::float4[], search_vector, plainto_tsquery($2::text::regconfig, $3))::double precision AS score FROM autumn_search_documents WHERE index_name = $1 AND search_vector @@ plainto_tsquery($2::text::regconfig, $3) OFFSET 0) AS hits ORDER BY score DESC, record_id ASC LIMIT $4 OFFSET $5;

PREPARE count_tenant(text, text, text, text) AS
SELECT COUNT(*)::bigint AS total FROM autumn_search_documents WHERE index_name = $1 AND search_vector @@ plainto_tsquery($2::text::regconfig, $3) AND tenant_id = $4;

PREPARE page_tenant(text, text, text, text, bigint, bigint) AS
SELECT record_id, score, COUNT(*) OVER ()::bigint AS total FROM (SELECT record_id, ts_rank_cd('{0.1, 0.2, 0.5, 1.0}'::float4[], search_vector, plainto_tsquery($2::text::regconfig, $3))::double precision AS score FROM autumn_search_documents WHERE index_name = $1 AND search_vector @@ plainto_tsquery($2::text::regconfig, $3) AND tenant_id = $4 OFFSET 0) AS hits ORDER BY score DESC, record_id ASC LIMIT $5 OFFSET $6;
