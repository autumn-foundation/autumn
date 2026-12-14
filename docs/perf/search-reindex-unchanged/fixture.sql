-- Seeded autumn_search_documents fixture: :n documents of a two-field index
-- (title weight A, body weight B, english), body length lognormal around :med
-- words. Vocabulary of 20k words with a skewed frequency. Schema copied from
-- crates/autumn-search/src/postgres.rs SCHEMA_STATEMENTS. src_keep keeps the
-- source text so the replay can send it again unchanged.
SELECT setseed(0.42);
DROP TABLE IF EXISTS autumn_search_documents, autumn_search_deletes, words;
CREATE TABLE autumn_search_deletes (
    index_name TEXT NOT NULL, record_id BIGINT NOT NULL,
    deleted_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), PRIMARY KEY (index_name, record_id));
CREATE INDEX autumn_search_deletes_pruning_idx ON autumn_search_deletes (deleted_at);
CREATE TABLE autumn_search_documents (
    index_name    TEXT        NOT NULL,
    record_id     BIGINT      NOT NULL,
    tenant_id     TEXT,
    language      TEXT        NOT NULL DEFAULT 'simple',
    fields        JSONB       NOT NULL DEFAULT '{}'::jsonb,
    content       TEXT        NOT NULL DEFAULT '',
    search_vector TSVECTOR    NOT NULL DEFAULT to_tsvector('simple', ''),
    embedding     DOUBLE PRECISION[],
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (index_name, record_id));
CREATE INDEX autumn_search_documents_vector_idx ON autumn_search_documents USING GIN (search_vector);
CREATE INDEX autumn_search_documents_tenant_idx ON autumn_search_documents (index_name, tenant_id);
-- 20k-word vocabulary with Zipf frequency
CREATE TABLE words AS SELECT i AS id, substr(md5(i::text), 1, 3 + (i % 7)) AS w FROM generate_series(1, 20000) i;
CREATE OR REPLACE FUNCTION gen_text(nwords int) RETURNS text LANGUAGE plpgsql AS $$
DECLARE vocab text[]; out text[] := '{}'; k int;
BEGIN
  SELECT array_agg(w ORDER BY id) INTO vocab FROM words;
  FOR k IN 1..nwords LOOP
    out := out || vocab[1 + floor(20000 * power(random(), 3))::int];
  END LOOP;
  RETURN array_to_string(out, ' ');
END $$;
-- body length: lognormal-ish, median ~380 words (~2.5 KB), 1% up to ~3000 words
CREATE TEMP TABLE src AS
SELECT i AS id, gen_text(4 + (random()*8)::int) AS title,
       gen_text(GREATEST(20, LEAST(3000, (exp(ln(:med) + 0.8 * (random()+random()+random()-1.5) * 2))::int))) AS body
FROM generate_series(1, :n) i;
INSERT INTO autumn_search_documents (index_name, record_id, tenant_id, language, fields, content, search_vector, embedding, updated_at)
SELECT 'posts', id, NULL, 'english',
       jsonb_build_object('title', title, 'body', body),
       title || ' ' || body,
       setweight(to_tsvector('english'::regconfig, title), 'A') || setweight(to_tsvector('english'::regconfig, body), 'B'),
       NULL, now() - interval '30 days' * random()
FROM src;
CREATE TABLE src_keep AS SELECT * FROM src;
VACUUM ANALYZE;
