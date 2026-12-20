-- The statements PgSuppressionStore sends, byte for byte as Diesel renders
-- them (checked against pg_stat_statements after a Mailer::send on a real
-- pool). Diesel keeps each one prepared on its connection, so the harness
-- PREPAREs them once and EXECUTEs them, the same plan-cache path.
--
-- before: is_suppressed, one per recipient of Mailer::send.
PREPARE is_suppressed(text) AS
  SELECT COUNT(*) FROM "mail_suppressions" WHERE ("mail_suppressions"."address" = $1);
-- after: is_suppressed_many, one per send (per 50,000 distinct addresses).
PREPARE is_suppressed_many(text[]) AS
  SELECT "mail_suppressions"."address" FROM "mail_suppressions" WHERE ("mail_suppressions"."address" = ANY($1));
