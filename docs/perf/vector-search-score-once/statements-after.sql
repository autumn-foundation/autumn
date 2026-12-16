-- The pgvector-mode k-NN statements after this change: each row's distance is
-- computed once. Filtered: an OFFSET 0 subquery scores each row, the outer
-- query drops NaN (zero-norm) scores before ORDER BY/LIMIT. Unfiltered: the
-- inner query orders by the distance it selects (still the ivfflat-servable
-- form) and the outer query turns the kept rows into similarities.
SET plan_cache_mode = force_custom_plan;
PREPARE seed(text, bigint) AS SELECT embedding::text AS embedding FROM autumn_search_documents WHERE index_name = $1 AND record_id = $2;
PREPARE seed_t(text, bigint, text) AS SELECT embedding::text AS embedding FROM autumn_search_documents WHERE index_name = $1 AND record_id = $2 AND tenant_id = $3;
PREPARE knn_open(text, text, bigint) AS SELECT record_id, (1 - distance)::double precision AS score FROM (SELECT record_id, (embedding_vec <=> $2::vector) AS distance FROM autumn_search_documents WHERE index_name = $1 AND embedding_vec IS NOT NULL ORDER BY (embedding_vec <=> $2::vector) ASC, record_id ASC LIMIT $3) AS nearest ORDER BY distance ASC, record_id ASC;
PREPARE knn_t(text, text, text, bigint) AS SELECT record_id, score FROM (SELECT record_id, (1 - (embedding_vec <=> $2::vector))::double precision AS score FROM autumn_search_documents WHERE index_name = $1 AND embedding_vec IS NOT NULL AND tenant_id = $3 OFFSET 0) AS scored WHERE score <> 'NaN'::double precision ORDER BY score DESC, record_id ASC LIMIT $4;
PREPARE knn_x(text, text, bigint[], bigint) AS SELECT record_id, score FROM (SELECT record_id, (1 - (embedding_vec <=> $2::vector))::double precision AS score FROM autumn_search_documents WHERE index_name = $1 AND embedding_vec IS NOT NULL AND NOT (record_id = ANY($3)) OFFSET 0) AS scored WHERE score <> 'NaN'::double precision ORDER BY score DESC, record_id ASC LIMIT $4;
PREPARE knn_tx(text, text, text, bigint[], bigint) AS SELECT record_id, score FROM (SELECT record_id, (1 - (embedding_vec <=> $2::vector))::double precision AS score FROM autumn_search_documents WHERE index_name = $1 AND embedding_vec IS NOT NULL AND tenant_id = $3 AND NOT (record_id = ANY($4)) OFFSET 0) AS scored WHERE score <> 'NaN'::double precision ORDER BY score DESC, record_id ASC LIMIT $5;
