-- The end state without the random digests and the clock, and the answer of
-- every token lookup for live, expired, used, unknown, empty and NULL digests.
\pset footer off
\echo == state after the requests
SELECT count(*) AS users, md5(string_agg(md5(concat_ws('|', id, email, failed_attempts,
         locked_at IS NULL, reset_token_digest IS NULL, reset_token_expires_at IS NULL,
         confirm_token_digest IS NULL, confirm_token_expires_at IS NULL,
         email_confirmed_at IS NULL, coalesce(pending_email, '-'))), '' ORDER BY id)) AS users_md5,
       (SELECT md5(string_agg(md5(concat_ws('|', id, user_id, ua_family)), '' ORDER BY id))
          FROM user_sessions) AS sessions_md5 FROM users;
SET client_min_messages = warning;
\ir lookups.sql
CREATE TEMP TABLE digests AS
WITH fixture AS (
    SELECT id, encode(sha256(('reset' || id)::bytea), 'hex') AS reset,
           encode(sha256(('confirm' || id)::bytea), 'hex') AS confirm,
           reset_token_digest, confirm_token_digest, pending_email
    FROM users WHERE id <= 10000)
(SELECT reset AS digest FROM fixture WHERE reset = reset_token_digest ORDER BY id LIMIT 60)
UNION ALL
(SELECT confirm FROM fixture WHERE confirm = confirm_token_digest AND pending_email IS NULL
 ORDER BY id LIMIT 60)
UNION ALL
(SELECT confirm FROM fixture WHERE confirm = confirm_token_digest AND pending_email IS NOT NULL
 ORDER BY id LIMIT 20)
UNION ALL (SELECT confirm || 'x' FROM fixture ORDER BY id LIMIT 20)
UNION ALL SELECT '' UNION ALL SELECT NULL;
CREATE TEMP TABLE answers (lookup text, at timestamp, digest text, id bigint, value text);
-- The newest time first: confirm_email uses up each link that it accepts.
DO $do$
DECLARE d text; at timestamp; lookup text; r record;
BEGIN
  FOREACH at IN ARRAY ARRAY['2027-01-01', '2024-01-06', '2020-01-01']::timestamp[] LOOP
    FOREACH lookup IN ARRAY ARRAY['reset_password', 'confirm_email_change', 'confirm_email'] LOOP
      FOR d IN SELECT digest FROM digests LOOP
        FOR r IN EXECUTE format('EXECUTE %I(%L, %L)', lookup, d, at) LOOP
          INSERT INTO answers VALUES (lookup, at, d, r.id, to_jsonb(r)::text);
        END LOOP;
      END LOOP;
    END LOOP;
  END LOOP;
END $do$;
\echo == answers of the lookups
SELECT lookup, at, count(*) AS rows, md5(string_agg(concat_ws('|', digest, value), ',' ORDER BY digest, id))
FROM answers GROUP BY 1, 2 ORDER BY 1, 2;
SELECT md5(string_agg(md5(concat_ws('|', id, email, confirm_token_digest IS NULL, email_confirmed_at IS NULL)),
       '' ORDER BY id)) AS users_md5_after_lookups FROM users;
