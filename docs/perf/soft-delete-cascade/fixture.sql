-- A forum: posts and their comments, both soft-deleted. {POSTS} is the size.
--
-- * Comments for each post: 40% of the posts have 0 to 3, 50% have 4 to 40,
--   9% have 41 to 200, 1% have 201 to 2,000. Posts 1 to 8 are left for the
--   single calls of the harness, with 10, 100, 1,000 and 5,000 comments, twice.
-- * 4% of the comments are already soft-deleted. 30% have no author.
-- * 5% of the comments are dead tuples.
DROP TABLE IF EXISTS sc_comments, sc_posts CASCADE;

CREATE TABLE sc_posts (
    id BIGSERIAL PRIMARY KEY,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    deleted_at TIMESTAMP NULL
);
CREATE TABLE sc_comments (
    id BIGSERIAL PRIMARY KEY,
    post_id BIGINT NOT NULL REFERENCES sc_posts(id),
    author TEXT NULL,
    body TEXT NOT NULL,
    created_at TIMESTAMP NOT NULL DEFAULT NOW(),
    deleted_at TIMESTAMP NULL
);

SELECT setseed(0.42);

INSERT INTO sc_posts (title, body)
SELECT 'Post number ' || g, left(repeat(md5(g::text) || ' ', 60), 200 + (1700 * power(random(), 3))::int)
FROM generate_series(1, {POSTS}) AS g;

-- In time order, so that the comments of a post are spread over the table.
INSERT INTO sc_comments (post_id, author, body, created_at, deleted_at)
SELECT post_id,
       CASE WHEN random() < 0.30 THEN NULL ELSE 'user_' || floor(power(random(), 2) * 20000)::int END,
       left(repeat(md5(post_id::text || n::text) || ' ', 20), 40 + (560 * power(random(), 3))::int),
       TIMESTAMP '2026-01-01' + at * INTERVAL '300 days',
       CASE WHEN post_id > 8 AND random() < 0.04 THEN TIMESTAMP '2026-11-15' END
FROM (SELECT p.id AS post_id, n, random() AS at
      FROM (SELECT id,
                   CASE WHEN id <= 8 THEN (ARRAY[10, 100, 1000, 5000])[1 + (id - 1) % 4]
                        WHEN r < 0.40 THEN floor(random() * 4)::int
                        WHEN r < 0.90 THEN 4 + floor(random() * 37)::int
                        WHEN r < 0.99 THEN 41 + floor(random() * 160)::int
                        ELSE 201 + floor(random() * 1800)::int END AS comments
            FROM (SELECT id, random() AS r FROM sc_posts) x) p,
           generate_series(1, p.comments) AS n
      ORDER BY at) c;

CREATE INDEX sc_comments_post_id_idx ON sc_comments (post_id);

VACUUM (FREEZE, ANALYZE) sc_posts;
VACUUM (FREEZE, ANALYZE) sc_comments;

UPDATE sc_comments SET body = body || '.' WHERE id % 20 = 0;
ANALYZE sc_comments;
