-- Seeded, production-shaped fixture for the Postgres arm of the
-- #[repository(searchable)] search_page codegen
-- (crates/autumn-macros-repository/src/repository/read_surface.rs).
--
-- usage: psql -v rows=<N> -f fixture.sql
--
-- `posts` is a tenant-scoped, soft-deleted, searchable model as
-- `autumn generate scaffold … --searchable` writes it: `search_vector` is the
-- STORED generated column schema_edit/search.rs adds (title weight A, body
-- weight B) with a GIN index, and tenant-scoped tables carry a btree on
-- tenant_id. 40 tenants with a Zipf share. Words come from a 20,000-word
-- vocabulary with a Zipf (log-uniform rank) frequency. Bodies run
-- 55..1,100 words (log-uniform), so long search_vectors are TOASTed. 5% of
-- rows are soft-deleted. 8% of rows are edited after the VACUUM ANALYZE, so
-- the table carries dead tuples as a live one does.
DROP TABLE IF EXISTS posts, vocab, vocab_a;
CREATE TABLE posts (
    id            BIGSERIAL   PRIMARY KEY,
    tenant_id     TEXT        NOT NULL,
    title         TEXT        NOT NULL,
    body          TEXT        NOT NULL,
    published     BOOLEAN     NOT NULL DEFAULT TRUE,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    deleted_at    TIMESTAMPTZ
);
ALTER TABLE posts ADD COLUMN search_vector tsvector GENERATED ALWAYS AS (setweight(to_tsvector('english'::regconfig, coalesce("title"::text, '')), 'A') || setweight(to_tsvector('english'::regconfig, coalesce("body"::text, '')), 'B')) STORED;

SELECT setseed(0.4242);
-- Pronounceable synthetic words (consonant-vowel syllables), so the english
-- stemmer treats them like words. Rank 1 is the most frequent.
CREATE TABLE vocab AS
SELECT r AS rank, w AS word FROM (
  SELECT r, string_agg(substr('bcdfghjklmnprstvz', 1 + (abs(hashint4(r * 31 + s)) % 17), 1)
                    || substr('aeiou', 1 + (abs(hashint4(r * 17 + s)) % 5), 1), '' ORDER BY s) AS w
    FROM generate_series(1, 20000) r, generate_series(1, 2 + r % 3) s GROUP BY r) x;
DELETE FROM vocab v USING vocab o WHERE o.word = v.word AND o.rank < v.rank;
CREATE UNIQUE INDEX ON vocab (rank);
ANALYZE vocab;

CREATE TABLE vocab_a AS SELECT array_agg(word ORDER BY rank) AS a FROM vocab;
-- plpgsql, so the vocabulary array is read once per call, not once per word.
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

INSERT INTO posts (tenant_id, title, body, created_at, updated_at, deleted_at)
SELECT 't' || lpad((floor(exp(random() * ln(40))))::int::text, 2, '0'),
       pg_temp.words(3 + (random() * 7)::int),
       pg_temp.words(floor(exp(4 + random() * 3))::int),
       ts, ts,
       CASE WHEN random() < 0.05 THEN ts + interval '3 days' END
  FROM (SELECT i, now() - (random() * interval '730 days') AS ts
          FROM generate_series(1, :rows) i) g;

CREATE INDEX idx_posts_search_vector ON posts USING gin(search_vector);
CREATE INDEX idx_posts_tenant_id ON posts (tenant_id);
VACUUM ANALYZE posts;

-- Edit 8% of rows after the vacuum (an edit rewrites the generated column).
UPDATE posts SET title = title || '', updated_at = now()
 WHERE abs(hashint8(id)) % 100 < 8;
ANALYZE posts;

SELECT count(*) AS rows, count(*) FILTER (WHERE deleted_at IS NOT NULL) AS soft_deleted,
       count(DISTINCT tenant_id) AS tenants,
       pg_size_pretty(pg_relation_size('posts')) AS heap,
       pg_size_pretty(pg_relation_size(reltoastrelid)) AS toast,
       pg_size_pretty(pg_relation_size('idx_posts_search_vector')) AS gin
  FROM posts, pg_class WHERE pg_class.oid = 'posts'::regclass GROUP BY reltoastrelid;
SELECT n_live_tup, n_dead_tup FROM pg_stat_user_tables WHERE relname = 'posts';
