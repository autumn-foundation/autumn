-- Accounts as `autumn generate auth User` stores them. Run after the app's own
-- migration, on an empty database: psql -v users=1000000 -f fixture.sql
--
-- 6% never confirmed their email and keep an expired confirmation digest.
-- 1.5% asked for a password reset and never used it. 0.3% have an email change
-- that waits for its link. 1.3 sessions and 0.3 remember-me rows per account.
-- 5% of the accounts have a dead row version (a mistyped password).
\set ON_ERROR_STOP on
-- Bcrypt of the driver's password, at cost 4 to keep the sign-ins fast.
\set digest '\'$2b$04$PSdiSyuWmnPBMm19iSPvkOObVWHvnoE/2GCB8cgeZUUoN4nQJBUGy\''

INSERT INTO users (email, password_digest, failed_attempts,
                   reset_token_digest, reset_token_expires_at,
                   confirm_token_digest, confirm_token_expires_at,
                   email_confirmed_at, pending_email, created_at)
SELECT 'user' || g || '@' || (ARRAY['example.com','mail.example.org','corp.example.net'])[1 + g % 3],
       :digest, 0,
       CASE WHEN r.reset < 0.015 THEN encode(sha256(('reset' || g)::bytea), 'hex') END,
       CASE WHEN r.reset < 0.015 THEN t.at + interval '40 days' END,
       CASE WHEN r.kind < 0.063 THEN encode(sha256(('confirm' || g)::bytea), 'hex') END,
       CASE WHEN r.kind < 0.063 THEN t.at + interval '1 day' END,
       CASE WHEN r.kind >= 0.06 THEN t.at + interval '5 minutes' END,
       CASE WHEN r.kind >= 0.06 AND r.kind < 0.063 THEN 'new' || g || '@example.com' END,
       t.at
FROM generate_series(1, :users) AS g
CROSS JOIN LATERAL (
    -- A hash, not random(), so every run has the same accounts.
    SELECT (hashint8extended(g, 1) & 1048575) / 1048576.0 AS reset,
           (hashint8extended(g, 2) & 1048575) / 1048576.0 AS kind
) AS r
CROSS JOIN LATERAL (
    SELECT timestamp '2024-01-01' + (g::float8 / :users) * interval '1000 days' AS at
) AS t
ORDER BY g;

INSERT INTO user_sessions (user_id, token_digest, ip, user_agent, ua_family, ua_os, ua_device,
                           last_seen_at, created_at)
SELECT 1 + (hashint8extended(g, 3) & 2147483647) % :users,
       encode(sha256(('session' || g)::bytea), 'hex'),
       '203.0.113.' || g % 250,
       'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/142.0 Safari/537.36',
       'Chrome', 'Linux', 'desktop',
       timestamp '2026-09-01' + (g % 86400) * interval '1 second', timestamp '2026-09-01'
FROM generate_series(1, (:users * 1.3)::bigint) AS g;

INSERT INTO user_remember_tokens (series, user_id, token_hash, expires_at)
SELECT encode(sha256(('series' || g)::bytea), 'hex'),
       1 + (hashint8extended(g, 4) & 2147483647) % :users,
       encode(sha256(('remember' || g)::bytea), 'hex'),
       timestamp '2027-06-01'
FROM generate_series(1, (:users * 0.3)::bigint) AS g;

VACUUM (FREEZE, ANALYZE);
UPDATE users SET failed_attempts = 1 WHERE id % 20 = 0;
ANALYZE users;
