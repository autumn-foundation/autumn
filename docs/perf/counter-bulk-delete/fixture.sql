-- A forum whose posts and users count their comments. {POSTS} is the size.
--
-- * Users: one for each two posts. 40 tenants of skewed size. A post, its
--   comments and their authors are in one tenant.
-- * Comments for each post: 40% of the posts have 0 to 3, 50% have 4 to 40,
--   9% have 41 to 200, 1% have 201 to 2,000. Authors are skewed: the low ids
--   of a tenant write most of the comments.
-- * 5% of the comments are dead tuples. The counters are exact.
DROP TABLE IF EXISTS cb_comments, cb_posts, cb_users CASCADE;

CREATE TABLE cb_users (
    id BIGSERIAL PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    name TEXT NOT NULL,
    comment_count BIGINT NOT NULL DEFAULT 0
);
CREATE TABLE cb_posts (
    id BIGSERIAL PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    comment_count BIGINT NOT NULL DEFAULT 0
);
CREATE TABLE cb_comments (
    id BIGSERIAL PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    post_id BIGINT NOT NULL REFERENCES cb_posts(id),
    author_id BIGINT NOT NULL REFERENCES cb_users(id),
    body TEXT NOT NULL,
    created_at TIMESTAMP NOT NULL DEFAULT NOW()
);

SELECT setseed(0.42);

-- Tenant t owns the ids from bound(t) to bound(t + 1), as a share of the table.
CREATE TEMP TABLE tenant AS
SELECT t, 'tenant-' || t AS name, power((t - 1) / 40.0, 2) AS lo, power(t / 40.0, 2) AS hi
FROM generate_series(1, 40) t;

INSERT INTO cb_users (id, tenant_id, name)
SELECT g, t.name, 'User ' || g
FROM generate_series(1, {POSTS} / 2) g JOIN tenant t ON (g - 1) >= t.lo * {POSTS} / 2 AND (g - 1) < t.hi * {POSTS} / 2;

INSERT INTO cb_posts (id, tenant_id, title, body)
SELECT g, t.name, 'Post number ' || g, left(repeat(md5(g::text) || ' ', 60), 200 + (1700 * power(random(), 3))::int)
FROM generate_series(1, {POSTS}) g JOIN tenant t ON (g - 1) >= t.lo * {POSTS} AND (g - 1) < t.hi * {POSTS};

SELECT setval('cb_users_id_seq', {POSTS} / 2), setval('cb_posts_id_seq', {POSTS});

-- In time order, so that the comments of a post are spread over the table.
INSERT INTO cb_comments (tenant_id, post_id, author_id, body, created_at)
SELECT c.tenant_id, c.post_id,
       1 + ceil(t.lo * {POSTS} / 2) + floor(power(random(), 2) * (ceil(t.hi * {POSTS} / 2) - ceil(t.lo * {POSTS} / 2))),
       left(repeat(md5(c.post_id::text || n::text) || ' ', 20), 40 + (560 * power(random(), 3))::int),
       TIMESTAMP '2026-01-01' + at * INTERVAL '300 days'
FROM (SELECT p.id AS post_id, p.tenant_id, n, random() AS at
      FROM (SELECT id, tenant_id,
                   CASE WHEN r < 0.40 THEN floor(random() * 4)::int
                        WHEN r < 0.90 THEN 4 + floor(random() * 37)::int
                        WHEN r < 0.99 THEN 41 + floor(random() * 160)::int
                        ELSE 201 + floor(random() * 1800)::int END AS comments
            FROM (SELECT id, tenant_id, random() AS r FROM cb_posts) x) p,
           generate_series(1, p.comments) AS n
      ORDER BY at) c JOIN tenant t ON t.name = c.tenant_id;
DROP TABLE tenant;

UPDATE cb_posts p SET comment_count = c.n
FROM (SELECT post_id, COUNT(*) AS n FROM cb_comments GROUP BY 1) c WHERE c.post_id = p.id;
UPDATE cb_users u SET comment_count = c.n
FROM (SELECT author_id, COUNT(*) AS n FROM cb_comments GROUP BY 1) c WHERE c.author_id = u.id;

CREATE INDEX cb_comments_post_id_idx ON cb_comments (post_id);
CREATE INDEX cb_comments_author_id_idx ON cb_comments (author_id);

VACUUM (FREEZE, ANALYZE) cb_users;
VACUUM (FREEZE, ANALYZE) cb_posts;
VACUUM (FREEZE, ANALYZE) cb_comments;

UPDATE cb_comments SET body = body || '.' WHERE id % 20 = 0;
ANALYZE cb_comments;
