-- Feed fixture for cursor_page_profile.rs. {POSTS} posts of a social app, with
-- the two feeds it serves: newest first and most liked first.
DROP TABLE IF EXISTS cp_posts;
CREATE TABLE cp_posts (
    id BIGSERIAL PRIMARY KEY,
    author_id BIGINT NOT NULL,
    title TEXT NOT NULL,
    body TEXT NULL,
    like_count INT NOT NULL DEFAULT 0,
    created_at TIMESTAMPTZ NOT NULL,
    deleted_at TIMESTAMP NULL
);
SELECT setseed(0.42);
-- * created_at follows id, except that every tenth block of 500 rows is an
--   import: the block shares one timestamp, 30 days in the past.
-- * like_count is skewed: about 52% of the posts have none, the median of the
--   rest is 7 and the largest is 2,000.
-- * 12% of the bodies are NULL. The others run from 0.1 to 2.5 KB.
-- * 4% of the posts are soft-deleted.
INSERT INTO cp_posts (author_id, title, body, like_count, created_at, deleted_at)
SELECT 1 + (power(random(), 3) * {POSTS} / 20)::bigint,
       'Post ' || n || ' ' || md5(n::text),
       CASE WHEN r1 < 0.12 THEN NULL
            ELSE (SELECT string_agg(md5(n || ':' || k), ' ') FROM generate_series(1, 3 + (r2 * r2 * 72)::int) k) END,
       CASE WHEN r3 < 0.52 THEN 0 ELSE LEAST(2000, ceil(3 * power(1 - (r3 - 0.52) / 0.48, -1.2)))::int END,
       TIMESTAMPTZ '2026-01-01 00:00:00+00' +
           CASE WHEN (n / 500) % 10 = 3 THEN (n / 500) * 500 * INTERVAL '30 seconds' - INTERVAL '30 days'
                ELSE n * INTERVAL '30 seconds' END,
       CASE WHEN r4 < 0.04 THEN TIMESTAMP '2026-11-01 00:00:00' END
FROM (SELECT n, random() AS r1, random() AS r2, random() AS r3, random() AS r4
      FROM generate_series(1, {POSTS}) AS n) s
ORDER BY n;
CREATE INDEX idx_cp_posts_author_id ON cp_posts (author_id);
CREATE INDEX idx_cp_posts_created_at_id ON cp_posts (created_at DESC, id DESC);
CREATE INDEX idx_cp_posts_like_count_id ON cp_posts (like_count DESC, id DESC);
VACUUM (ANALYZE) cp_posts;
-- Edits since the last vacuum: 5% dead tuples.
UPDATE cp_posts SET title = title || ' (edited)' WHERE id % 20 = 7;
ANALYZE cp_posts;
CHECKPOINT;
