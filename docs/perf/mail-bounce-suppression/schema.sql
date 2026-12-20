-- The table PgSuppressionStore documents (crates/autumn-web/src/mail.rs,
-- `suppression::pg`). Apps provision it themselves.
DROP TABLE IF EXISTS mail_suppressions;
CREATE TABLE mail_suppressions (
    address       TEXT PRIMARY KEY,
    reason        TEXT NOT NULL,
    suppressed_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
