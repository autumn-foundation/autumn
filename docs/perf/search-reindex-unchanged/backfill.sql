-- Backfill replay for PostgresSearchStore::index_unless_newer(): the watermarked
-- UNION ALL batch, 500 rows per statement, over documents whose text is unchanged.
-- Needs workload.sql (set_clause) loaded first.
\set ON_ERROR_STOP 1
CREATE OR REPLACE FUNCTION run_backfill(variant text, total int, batch int) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
  wm text := now()::text;
  rows_sql text; sql text; lo int := 0;
BEGIN
  WHILE lo < total LOOP
    SELECT string_agg(format(
      'SELECT %L, %s::bigint, NULL::text, %L, %L::jsonb, %L, setweight(to_tsvector(%L::text::regconfig, %L), ''A'') || setweight(to_tsvector(%L::text::regconfig, %L), ''B''), NULL::double precision[] WHERE NOT EXISTS (SELECT 1 FROM autumn_search_deletes d WHERE d.index_name = %L AND d.record_id = %s AND d.deleted_at > %L::timestamptz)',
      'posts', s.id, 'english', jsonb_build_object('title', s.title, 'body', s.body)::text, s.title || ' ' || s.body,
      'english', s.title, 'english', s.body, 'posts', s.id, wm), ' UNION ALL ' ORDER BY s.id)
    INTO rows_sql FROM src_keep s WHERE s.id > lo AND s.id <= lo + batch;
    sql := 'INSERT INTO autumn_search_documents (index_name, record_id, tenant_id, language, fields, content, search_vector, embedding) '
        || rows_sql || ' ON CONFLICT (index_name, record_id) DO UPDATE SET '
        || set_clause(variant)
        || format(' WHERE autumn_search_documents.updated_at <= %L::timestamptz', wm);
    EXECUTE sql;
    lo := lo + batch;
  END LOOP;
END $$;
