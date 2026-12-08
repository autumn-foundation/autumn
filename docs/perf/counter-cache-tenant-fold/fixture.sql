-- Tenant-scoped counter cache fixture: the shape of a multi-tenant comment
-- store whose `comments.post_id` leg is declared
-- `#[belongs_to(Post, counter_cache, counter_cache_tenant = "tenant_id")]`.
-- 200 tenants, 20,000 posts, 1,000,000 comments. Tenant size is zipf-skewed
-- (tenant k owns posts in proportion to 1/k^1.1), comments are zipf-skewed over
-- posts, and the maintained counter starts exact. Seeded, so every run builds the
-- same rows.
SELECT setseed(0.3742);

CREATE TABLE posts (
    id BIGSERIAL PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    title TEXT NOT NULL,
    comment_count BIGINT NOT NULL DEFAULT 0
);
CREATE TABLE comments (
    id BIGSERIAL PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    post_id BIGINT NOT NULL REFERENCES posts(id),
    body TEXT NOT NULL
);
CREATE INDEX comments_post_id_idx ON comments (post_id);

-- Tenant k gets a share of the 20,000 posts proportional to 1/k^1.1.
WITH w AS (
    SELECT k, 1.0 / power(k, 1.1) AS w FROM generate_series(1, 200) k
), shares AS (
    SELECT k, greatest(1, round(20000 * w / sum(w) OVER ()))::int AS n FROM w
)
INSERT INTO posts (tenant_id, title)
SELECT 't' || lpad(k::text, 3, '0'), 'post ' || g
FROM shares, generate_series(1, n) g
ORDER BY k, g;

-- 1,000,000 comments, post drawn by a zipf-ish inverse CDF over post ids
-- (low ids, which are the biggest tenants' first posts, are hot).
INSERT INTO comments (tenant_id, post_id, body)
SELECT p.tenant_id, p.id, repeat('x', 40 + (random() * 160)::int)
FROM (
    SELECT 1 + floor((SELECT max(id) FROM posts) * power(random(), 3))::bigint AS pid
    FROM generate_series(1, 1000000)
) c JOIN posts p ON p.id = c.pid;

UPDATE posts p SET comment_count = c.n
FROM (SELECT post_id, count(*) AS n FROM comments GROUP BY post_id) c
WHERE c.post_id = p.id;
