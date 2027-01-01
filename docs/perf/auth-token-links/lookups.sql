-- The three token lookups, as pg_stat_statements shows them for the app.
-- $1 is the digest, $2 the time of the request.
PREPARE reset_password(text, timestamp) AS
SELECT "users"."id", "users"."email" FROM "users"
WHERE "users"."reset_token_digest" = $1 AND "users"."reset_token_expires_at" > $2 LIMIT 1;
PREPARE confirm_email_change(text, timestamp) AS
SELECT "users"."id", "users"."pending_email" FROM "users"
WHERE "users"."confirm_token_digest" = $1 AND "users"."confirm_token_expires_at" > $2
  AND "users"."pending_email" IS NOT NULL LIMIT 1;
PREPARE confirm_email(text, timestamp) AS
UPDATE "users" SET "email_confirmed_at" = $2, "confirm_token_digest" = NULL,
       "confirm_token_expires_at" = NULL
WHERE "users"."confirm_token_digest" = $1 AND "users"."confirm_token_expires_at" > $2
  AND "users"."pending_email" IS NULL RETURNING "users"."id", "users"."email";
