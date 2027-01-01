-- Plans of the three token lookups for one live token. Changes nothing.
\ir lookups.sql
BEGIN;
SELECT confirm_token_digest AS confirm FROM users
WHERE confirm_token_digest IS NOT NULL AND pending_email IS NULL ORDER BY id DESC LIMIT 1 \gset
SELECT confirm_token_digest AS change FROM users
WHERE confirm_token_digest IS NOT NULL AND pending_email IS NOT NULL ORDER BY id DESC LIMIT 1 \gset
SELECT reset_token_digest AS reset FROM users
WHERE reset_token_digest IS NOT NULL ORDER BY id DESC LIMIT 1 \gset
\pset format unaligned
\pset tuples_only on
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, TIMING OFF) EXECUTE reset_password(:'reset', '2020-01-01');
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, TIMING OFF) EXECUTE confirm_email_change(:'change', '2020-01-01');
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, TIMING OFF) EXECUTE confirm_email(:'confirm', '2020-01-01');
-- A digest that no account has: what a used link or a made-up link costs.
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, TIMING OFF) EXECUTE confirm_email('none', '2020-01-01');
ROLLBACK;
