-- Per-record reindex replay for PostgresSearchStore::index(). Loaded by run.sh.
\set ON_ERROR_STOP 1
CREATE OR REPLACE FUNCTION set_clause(variant text) RETURNS text LANGUAGE plpgsql IMMUTABLE AS $$
BEGIN
  IF variant = 'baseline' THEN
    -- Every column from EXCLUDED (trunk-dev).
    RETURN 'tenant_id = EXCLUDED.tenant_id, language = EXCLUDED.language, fields = EXCLUDED.fields, content = EXCLUDED.content, search_vector = EXCLUDED.search_vector, embedding = EXCLUDED.embedding, updated_at = NOW()';
  END IF;
  -- keep: an equal large column keeps its stored datum (and TOAST pointer).
  RETURN 'tenant_id = EXCLUDED.tenant_id, language = EXCLUDED.language, fields = CASE WHEN autumn_search_documents.fields IS DISTINCT FROM EXCLUDED.fields THEN EXCLUDED.fields ELSE autumn_search_documents.fields END, content = CASE WHEN autumn_search_documents.content IS DISTINCT FROM EXCLUDED.content THEN EXCLUDED.content ELSE autumn_search_documents.content END, search_vector = CASE WHEN autumn_search_documents.search_vector IS DISTINCT FROM EXCLUDED.search_vector THEN EXCLUDED.search_vector ELSE autumn_search_documents.search_vector END, embedding = CASE WHEN autumn_search_documents.embedding IS DISTINCT FROM EXCLUDED.embedding THEN EXCLUDED.embedding ELSE autumn_search_documents.embedding END, updated_at = NOW()';
END $$;
CREATE OR REPLACE FUNCTION reindex_sql(variant text) RETURNS text LANGUAGE plpgsql IMMUTABLE AS $$
DECLARE
  -- The statement PostgresSearchStore::index() sends for one document of a
  -- two-field (title A, body B) index with no pgvector column.
  base text := 'WITH upserted AS ( INSERT INTO autumn_search_documents (index_name, record_id, tenant_id, language, fields, content, search_vector, embedding) VALUES ($1, $3, $4, $2, $5::jsonb, $6, setweight(to_tsvector($2::text::regconfig, $8), ''A'') || setweight(to_tsvector($2::text::regconfig, $9), ''B''), $7::double precision[]) ON CONFLICT (index_name, record_id) DO UPDATE SET %s ), cleared AS ( SELECT record_id FROM autumn_search_deletes WHERE index_name = $1 AND record_id = ANY($10) ORDER BY record_id FOR UPDATE ) DELETE FROM autumn_search_deletes WHERE index_name = $1 AND record_id IN (SELECT record_id FROM cleared)';
BEGIN
  RETURN format(base, set_clause(variant));
END $$;
-- k reindexes of Zipf-skewed records (popular records are written more);
-- `changed` percent of them edit the title, the rest send the stored text.
CREATE OR REPLACE FUNCTION run_reindex(variant text, k int, changed int) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
  sql text := reindex_sql(variant);
  r record; i int; rid bigint; t text;
BEGIN
  PERFORM setseed(0.7);
  FOR i IN 1..k LOOP
    rid := 1 + floor(100000 * power(random(), 2))::bigint;
    SELECT * INTO r FROM src_keep WHERE src_keep.id = rid;
    t := r.title;
    IF random() * 100 < changed THEN t := t || ' edited' || i; END IF;
    EXECUTE sql USING 'posts', 'english', rid, NULL::text,
      jsonb_build_object('title', t, 'body', r.body)::text, t || ' ' || r.body, NULL::text,
      t, r.body, ARRAY[rid];
  END LOOP;
END $$;
