-- Edge cases for result equivalence, run after workload.sql in a clone. Each
-- step is the production per-record statement with hand-picked binds.
\set ON_ERROR_STOP 1
CREATE OR REPLACE FUNCTION edge(variant text, rid bigint, tenant text, lang text, title text, body text, emb text) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
  EXECUTE reindex_sql(variant) USING 'posts', lang, rid, tenant,
    jsonb_build_object('title', title, 'body', body)::text, title || ' ' || body, emb,
    title, body, ARRAY[rid];
END $$;
CREATE OR REPLACE FUNCTION run_edges(variant text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE r record;
BEGIN
  SELECT * INTO r FROM src_keep WHERE id = 1;
  PERFORM edge(variant, 1, NULL, 'english', r.title, r.body, '{0.1,0.2}');   -- embedding NULL -> value
  PERFORM edge(variant, 1, NULL, 'english', r.title, r.body, NULL);          -- value -> NULL
  SELECT * INTO r FROM src_keep WHERE id = 2;
  PERFORM edge(variant, 2, 'tenant-a', 'english', r.title, r.body, NULL);    -- tenant NULL -> value
  PERFORM edge(variant, 2, NULL, 'english', r.title, r.body, NULL);          -- tenant value -> NULL
  SELECT * INTO r FROM src_keep WHERE id = 3;
  PERFORM edge(variant, 3, NULL, 'simple', r.title, r.body, NULL);           -- language change: new tsvector, same content
  SELECT * INTO r FROM src_keep WHERE id = 4;
  PERFORM edge(variant, 4, NULL, 'english', r.title, '', NULL);              -- body emptied
  PERFORM edge(variant, 4, NULL, 'english', r.title, r.body, NULL);          -- and back
  SELECT * INTO r FROM src_keep WHERE id = 5;
  PERFORM edge(variant, 5, NULL, 'english', r.title, r.body, '{0,1}');
  PERFORM edge(variant, 5, NULL, 'english', r.title, r.body, '{-0,1}');      -- equal by =, different bytes
  PERFORM edge(variant, 200001, NULL, 'english', 'new record', 'never indexed', NULL);  -- insert arm
  INSERT INTO autumn_search_deletes (index_name, record_id) VALUES ('posts', 6);
  SELECT * INTO r FROM src_keep WHERE id = 6;
  PERFORM edge(variant, 6, NULL, 'english', r.title, r.body, NULL);          -- unchanged, tombstone cleared
END $$;
