### Added

- **perf:** [no-plugin] the Ledger capture plans SQLite statements with
  `EXPLAIN QUERY PLAN`. A `SCAN` of a table is a `full-scan` finding, an
  automatic index an `auto-index` finding, and `USE TEMP B-TREE` a `sort`
  finding. A new `ledger-sqlite` CI lane runs the `sqlite_*` suites with the
  capture and fails on a statement with no profile. Write the profiles with
  `scripts/ledger-profile-sqlite.sh`.
