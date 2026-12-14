-- EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) of one unchanged reindex of
-- record :rid, in the given :variant. Run on a throwaway clone: it writes.
\set ON_ERROR_STOP 1
\ir workload.sql
CREATE OR REPLACE FUNCTION explain_reindex(variant text, rid bigint) RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE r record; sql text; line text;
BEGIN
  SELECT * INTO r FROM src_keep WHERE id = rid;
  sql := 'EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) ' || reindex_sql(variant);
  FOR line IN EXECUTE sql USING 'posts', 'english', rid, NULL::text,
      jsonb_build_object('title', r.title, 'body', r.body)::text, r.title || ' ' || r.body, NULL::text,
      r.title, r.body, ARRAY[rid] LOOP
    RETURN NEXT line;
  END LOOP;
END $$;
SELECT explain_reindex(:'variant', :rid);
