-- Derivation backfill fixture: a blog that adopts two #[derivation]s on a
-- table that already holds data. Seeded, so every run builds the same rows.
-- :posts parents; children = 10 per parent on average, zipf-skewed toward
-- old posts, heap order = comment creation order (not clustered by post).
SELECT setseed(0.42);

CREATE TABLE posts (
    id         BIGSERIAL PRIMARY KEY,
    title      TEXT        NOT NULL,
    created_at TIMESTAMPTZ NOT NULL,
    -- Added by the migration that adopted the derivations: the count with a
    -- default, the sum nullable (a derivation adopted on an existing table).
    published_comment_count BIGINT NOT NULL DEFAULT 0,
    visible_score           BIGINT
);

CREATE TABLE comments (
    id         BIGSERIAL PRIMARY KEY,
    post_id    BIGINT      NOT NULL REFERENCES posts (id),
    published  BOOLEAN     NOT NULL,
    score      INTEGER     NOT NULL,
    body       TEXT        NOT NULL,
    created_at TIMESTAMPTZ NOT NULL
);

INSERT INTO posts (title, created_at)
SELECT 'post ' || g || ' ' || md5(g::text), TIMESTAMPTZ '2024-01-01' + g * INTERVAL '3 minutes'
FROM generate_series(1, :posts) AS g;

-- post_id = posts * u^2.2: old posts collect most comments, the newest third
-- of posts get few or none. published 85%, score in [-5, 20] skewed low.
INSERT INTO comments (post_id, published, score, body, created_at)
SELECT 1 + floor((:posts - 1) * power(random(), 2.2))::bigint,
       random() < 0.85,
       floor(26 * power(random(), 1.7))::int - 5,
       repeat(md5(random()::text), 1 + floor(random() * 6)::int),
       TIMESTAMPTZ '2024-01-01' + g * INTERVAL '20 seconds'
FROM generate_series(1, :posts * 10) AS g;

CREATE INDEX comments_post_id_idx ON comments (post_id);

-- Moderation history: 4% of comments deleted, 2% of posts deleted with
-- their comments. Leaves dead tuples and id gaps, as a live table has.
DELETE FROM comments WHERE random() < 0.04;
DELETE FROM comments WHERE post_id IN (SELECT id FROM posts WHERE id % 50 = 7);
DELETE FROM posts WHERE id % 50 = 7;

CREATE TABLE _autumn_derivations (
    name            TEXT        PRIMARY KEY,
    definition_hash TEXT        NOT NULL,
    backfill_state  TEXT        NOT NULL
        CHECK (backfill_state IN ('pending', 'running', 'complete')),
    checkpoint      BIGINT,
    backfilled_rows BIGINT      NOT NULL DEFAULT 0,
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
