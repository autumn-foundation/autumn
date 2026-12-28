-- A blog: posts, tags and the post_tags join table. {POSTS} is the size.
--
-- * Tags: one for each 100 posts, at least 500. Popularity is skewed: a tag
--   with a low id is on many more posts.
-- * Links: 10% of the posts have no tag, 80% have 1 to 8, 10% have 9 to 25.
-- * Posts: bodies of about 200 to 3,000 bytes, 15% drafts (NULL published_at).
-- * 5% of the links and of the posts are dead tuples.
DROP TABLE IF EXISTS mt_post_tags, mt_tags, mt_posts CASCADE;

CREATE TABLE mt_posts (
    id BIGSERIAL PRIMARY KEY,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    published_at TIMESTAMP NULL
);
CREATE TABLE mt_tags (
    id BIGSERIAL PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    slug TEXT NOT NULL UNIQUE
);
CREATE TABLE mt_post_tags (
    post_id BIGINT NOT NULL REFERENCES mt_posts(id) ON DELETE CASCADE,
    tag_id BIGINT NOT NULL REFERENCES mt_tags(id) ON DELETE CASCADE,
    PRIMARY KEY (post_id, tag_id)
);

SELECT setseed(0.42);

INSERT INTO mt_posts (title, body, published_at)
SELECT 'Post number ' || g,
       left(repeat(md5(g::text) || ' ' || md5((g * 7)::text) || ' ', 45), 200 + (2800 * power(random(), 3))::int),
       CASE WHEN random() < 0.15 THEN NULL
            ELSE TIMESTAMP '2026-12-01' - (({POSTS} - g) * INTERVAL '2 minutes') END
FROM generate_series(1, {POSTS}) AS g;

INSERT INTO mt_tags (name, slug)
SELECT 'Tag ' || g, 'tag-' || g FROM generate_series(1, GREATEST(500, {POSTS} / 100)) AS g;

INSERT INTO mt_post_tags (post_id, tag_id)
SELECT p.id, 1 + floor(power(random(), 3) * GREATEST(500, {POSTS} / 100))::bigint
FROM (SELECT id, CASE WHEN r < 0.10 THEN 0
                      WHEN r < 0.90 THEN 1 + floor(random() * 8)::int
                      ELSE 9 + floor(random() * 17)::int END AS n
      FROM (SELECT id, random() AS r FROM mt_posts) x) p,
     generate_series(1, p.n)
ON CONFLICT DO NOTHING;

CREATE INDEX mt_post_tags_tag_id_idx ON mt_post_tags (tag_id);
CREATE INDEX mt_posts_published_idx ON mt_posts (published_at DESC, id DESC);

VACUUM (FREEZE, ANALYZE) mt_posts;
VACUUM (FREEZE, ANALYZE) mt_tags;
VACUUM (FREEZE, ANALYZE) mt_post_tags;

UPDATE mt_posts SET title = title || '.' WHERE id % 20 = 0;
UPDATE mt_post_tags SET tag_id = tag_id WHERE post_id % 20 = 0;
ANALYZE mt_posts;
ANALYZE mt_post_tags;
