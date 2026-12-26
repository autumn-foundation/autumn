-- Comment moderation fixture for bulk_delete_commit_hooks_profile.rs.
-- {COMMENTS} comments. 10% are flagged for moderation and wait in a queue that
-- a moderator clears with bulk deletes.
DROP TABLE IF EXISTS bh_comments CASCADE;
DROP TABLE IF EXISTS autumn_repository_commit_hooks CASCADE;
CREATE TABLE bh_comments (
    id BIGSERIAL PRIMARY KEY,
    post_id BIGINT NOT NULL,
    author TEXT NOT NULL,
    author_email TEXT NULL,
    body TEXT NOT NULL,
    flagged BOOLEAN NOT NULL DEFAULT FALSE
);

SELECT setseed(0.42);

-- Post popularity is skewed: post k gets about 1/sqrt(k) of the comments.
-- 40% of the e-mail addresses are NULL. Bodies are 32 to about 1,000 bytes,
-- most of them short. Flagged comments are spread over the whole heap.
INSERT INTO bh_comments (post_id, author, author_email, body, flagged)
SELECT 1 + floor(power(r1, 2) * {COMMENTS} / 20)::bigint,
       'user' || floor(r2 * 50000)::bigint,
       CASE WHEN r3 < 0.4 THEN NULL ELSE 'user' || floor(r2 * 50000)::bigint || '@example.com' END,
       repeat(md5(g::text), 1 + floor(power(r4, 3) * 30)::int),
       r5 < 0.1
FROM (
    SELECT g, random() AS r1, random() AS r2, random() AS r3, random() AS r4, random() AS r5
    FROM generate_series(1, {COMMENTS}) AS g
) s;
CREATE INDEX idx_bh_comments_post_id ON bh_comments (post_id);
CREATE INDEX idx_bh_comments_flagged ON bh_comments (id) WHERE flagged;
VACUUM (ANALYZE) bh_comments;
-- Edits since the last vacuum: 5% dead tuples.
UPDATE bh_comments SET body = body || ' (edited)' WHERE id % 20 = 7;
