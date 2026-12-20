### Changed

- **mail:** [no-plugin] `Mailer::send` checks the bounce/complaint
  suppression list once per message instead of once per recipient. The
  `mail::suppression::SuppressionStore` trait gains a provided
  `is_suppressed_many`, which `PgSuppressionStore` answers with one
  `address = ANY($1)` query: a send to 2,000 recipients issues 1 statement
  instead of 2,000. A custom store that does not override it keeps working
  through the default, which calls `is_suppressed` per address as before.
  Which recipients are skipped is unchanged.
