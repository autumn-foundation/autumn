### Changed

- **experiments:** `PgExperimentStore` keeps up to four connections open
  between per-actor lookups (override, sticky assignment, exclusion-group
  check, first assignment) instead of logging in to Postgres for each one. An
  `assign` used to open two to four new sessions; with password (SCRAM) auth
  each login cost about 10 ms of client CPU. Each replica now holds up to four
  idle backends for the store. A kept connection that died while idle is
  replaced on the next lookup.
