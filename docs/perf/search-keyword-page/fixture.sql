-- Seeded, production-shaped fixture for autumn-search's Postgres keyword
-- search. The table and indexes are byte-for-byte SCHEMA_STATEMENTS in
-- crates/autumn-search/src/postgres.rs. Rows are what write_documents stores:
-- `fields` is the jsonb of every field, `content` the content field, and
-- `search_vector` the weighted concat setweight(to_tsvector(lang, v), w).
--
-- Three indexes share the table, as in an app with several #[searchable]
-- models: articles (title A, body B; 120,000 rows, 40 tenants, Zipf),
-- products (name A, description B; 30,000 rows, 40 tenants) and users
-- (name A, bio C; 10,000 rows, no tenant, so tenant_id is NULL).
-- Words come from a 20,000-word vocabulary with a Zipf (log-uniform rank)
-- frequency. Article bodies run 55..1,100 words (log-uniform), so some
-- search_vectors are TOASTed, as long documents are in production.
-- 8% of rows are reindexed after a VACUUM ANALYZE, leaving dead tuples.
DROP TABLE IF EXISTS autumn_search_documents, autumn_search_deletes, vocab, vocab_a;
CREATE TABLE autumn_search_deletes (
    index_name TEXT        NOT NULL,
    record_id  BIGINT      NOT NULL,
    deleted_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (index_name, record_id)
);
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
    PRIMARY KEY (index_name, record_id)
);

SELECT setseed(0.4242);
-- Pronounceable synthetic words (consonant-vowel syllables), so the english
-- stemmer treats them like words. Rank 1 is the most frequent.
CREATE TABLE vocab AS
SELECT r AS rank, w AS word FROM (
  SELECT r, string_agg(substr('bcdfghjklmnprstvz', 1 + (abs(hashint4(r * 31 + s)) % 17), 1)
                    || substr('aeiou', 1 + (abs(hashint4(r * 17 + s)) % 5), 1), '' ORDER BY s) AS w
    FROM generate_series(1, 20000) r, generate_series(1, 2 + r % 3) s GROUP BY r) x;
-- Some syllable strings collide; keep the first rank for each.
DELETE FROM vocab v USING vocab o WHERE o.word = v.word AND o.rank < v.rank;
CREATE UNIQUE INDEX ON vocab (rank);
ANALYZE vocab;
SELECT count(*) AS vocab_words FROM vocab;

CREATE TABLE vocab_a AS SELECT array_agg(word ORDER BY rank) AS a FROM vocab;
-- plpgsql, so the vocabulary array is read (and detoasted) once per call,
-- not once per word.
CREATE FUNCTION pg_temp.words(n int) RETURNS text LANGUAGE plpgsql VOLATILE AS $$
DECLARE
  a text[] := (SELECT vocab_a.a FROM vocab_a);
  m int := cardinality(a);
  out text[] := '{}';
BEGIN
  FOR i IN 1..n LOOP
    out := out || a[floor(exp(random() * ln(m)))::int];
  END LOOP;
  RETURN array_to_string(out, ' ');
END $$;

-- docs(index, id, tenant, field1, field2, weight2)
CREATE TEMP TABLE docs AS
SELECT 'articles'::text AS ix, i::bigint AS id,
       't' || lpad((floor(exp(random() * ln(40))))::int::text, 2, '0') AS tenant,
       pg_temp.words(3 + (random() * 7)::int) AS f1,
       pg_temp.words(floor(exp(4 + random() * 3))::int) AS f2, 'B' AS w2,
       'title' AS n1, 'body' AS n2
  FROM generate_series(1, 120000) i;
INSERT INTO docs
SELECT 'products', i, 't' || lpad((floor(exp(random() * ln(40))))::int::text, 2, '0'),
       pg_temp.words(2 + (random() * 4)::int), pg_temp.words(20 + (random() * 120)::int), 'B',
       'name', 'description'
  FROM generate_series(1, 30000) i;
INSERT INTO docs
SELECT 'users', i, NULL, pg_temp.words(2), CASE WHEN random() < 0.4 THEN '' ELSE pg_temp.words(5 + (random() * 40)::int) END, 'C',
       'name', 'bio'
  FROM generate_series(1, 10000) i;

-- Insert in a shuffled order, so one index's rows are spread over the heap.
INSERT INTO autumn_search_documents
  (index_name, record_id, tenant_id, language, fields, content, search_vector, updated_at)
SELECT ix, id, tenant, 'english', jsonb_build_object(n1, f1, n2, f2), f2,
       setweight(to_tsvector('english', f1), 'A') || setweight(to_tsvector('english', f2), w2::"char"),
       now() - (random() * interval '365 days')
  FROM docs ORDER BY hashint8(id * 7 + length(ix));

CREATE INDEX autumn_search_documents_vector_idx
    ON autumn_search_documents USING GIN (search_vector);
CREATE INDEX autumn_search_documents_tenant_idx
    ON autumn_search_documents (index_name, tenant_id);
CREATE INDEX autumn_search_deletes_pruning_idx ON autumn_search_deletes (deleted_at);
VACUUM ANALYZE autumn_search_documents;

-- Reindex 8% of rows (the conditional upsert rewrites every column), no vacuum.
UPDATE autumn_search_documents
   SET search_vector = search_vector, updated_at = now()
 WHERE abs(hashint8(record_id)) % 100 < 8;
