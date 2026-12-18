-- Seeded autumn_search_documents fixture for k-NN in array mode (no pgvector).
-- psql -v n=<articles> -v dims=<width> -f fixture.sql
--
-- Schema and autumn_search_cosine() copied from
-- crates/autumn-search/src/postgres.rs SCHEMA_STATEMENTS. Without the
-- `vector` extension the store keeps embeddings in `embedding double
-- precision[]` and ranks with autumn_search_cosine(). Two indexes share the
-- table, as they do in an app:
--   articles: :n rows, embedded (`#[searchable(embed)]`), 40 tenants with a
--             Zipf skew (t01 holds ~27%), 1% empty embed text = zero vector
--             (the HashingEmbedder returns zeros for empty text);
--   products: :n/4 rows, keyword only, embedding NULL.
-- Embeddings cluster: 200 topic centroids, each document its centroid plus
-- noise, unit-normalised, as an embedder's output is. Body text lognormal
-- around 150 words (~1 KB), 1% up to 2,000 words. Same generator and seed as
-- docs/perf/vector-search-score-once, without the pgvector column. Each value
-- is rounded to f32, as the store writes a Vec<f32>: the zero low bytes make
-- pglz compress a 768-wide array from 6 KB to about 3.9 KB, still TOASTed.
CREATE OR REPLACE FUNCTION autumn_search_cosine(a DOUBLE PRECISION[], b DOUBLE PRECISION[])
     RETURNS DOUBLE PRECISION LANGUAGE sql IMMUTABLE AS $$
        SELECT COALESCE(
            SUM(t.x * t.y) / NULLIF(SQRT(SUM(t.x * t.x)) * SQRT(SUM(t.y * t.y)), 0),
            0
        )
        FROM unnest(a, b) AS t(x, y)
     $$;
SELECT setseed(0.2313);
DROP TABLE IF EXISTS autumn_search_documents, autumn_search_deletes, centroids;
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

CREATE TABLE centroids AS
SELECT c AS id, array_agg(random() - 0.5 ORDER BY i) AS v
FROM generate_series(1, 200) c, generate_series(1, :dims) i GROUP BY c;

CREATE OR REPLACE FUNCTION gen_text(nwords int) RETURNS text LANGUAGE sql AS $$
  SELECT string_agg(substr(md5(random()::text), 1, 3 + (g % 7)), ' ') FROM generate_series(1, nwords) g
$$;
CREATE OR REPLACE FUNCTION unit(v double precision[]) RETURNS double precision[] LANGUAGE sql AS $$
  SELECT array_agg(x / NULLIF(sqrt((SELECT sum(y * y) FROM unnest(v) y)), 0) ORDER BY o)
  FROM unnest(v) WITH ORDINALITY AS t(x, o)
$$;

CREATE TEMP TABLE src AS
SELECT i AS id,
       'a' || i AS slug,
       't' || lpad(GREATEST(1, LEAST(40, floor(exp(random() * ln(41)))::int))::text, 2, '0') AS tenant,
       1 + floor(200 * power(random(), 2))::int AS topic,
       random() < 0.01 AS empty_text,
       GREATEST(20, LEAST(2000, (exp(ln(150) + 0.7 * (random() + random() + random() - 1.5) * 2))::int)) AS words
FROM generate_series(1, :n) i;

INSERT INTO autumn_search_documents
    (index_name, record_id, tenant_id, language, fields, content, search_vector, embedding, updated_at)
SELECT 'articles', s.id, s.tenant, 'english',
       jsonb_build_object('title', s.slug, 'body', b.body),
       s.slug || ' ' || b.body,
       setweight(to_tsvector('english', s.slug), 'A') || setweight(to_tsvector('english', b.body), 'B'),
       CASE WHEN s.empty_text THEN array_fill(0::double precision, ARRAY[:dims])
            ELSE unit(ARRAY(SELECT c.v[k] + 0.35 * (random() - 0.5) FROM generate_series(1, :dims) k))::real[]::double precision[] END,
       now() - interval '30 days' * random()
FROM src s
JOIN centroids c ON c.id = s.topic
CROSS JOIN LATERAL (SELECT gen_text(s.words + (s.id * 0)) AS body) b;

INSERT INTO autumn_search_documents
    (index_name, record_id, tenant_id, language, fields, content, search_vector, embedding, updated_at)
SELECT 'products', i, 't' || lpad((1 + i % 40)::text, 2, '0'), 'english',
       jsonb_build_object('name', 'p' || i), 'p' || i || ' ' || gen_text(40),
       to_tsvector('english', 'p' || i), NULL, now()
FROM generate_series(1, :n / 4) i;

VACUUM ANALYZE autumn_search_documents;
