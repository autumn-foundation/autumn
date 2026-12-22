### Changed

- **test:** `TestDb` runs `postgres:16-alpine` in place of `postgres:11-alpine`.
  This is the version that the CI and compose files of a generated app use. If
  your CI pulls the test image before the tests, pull the new tag.

### Fixed

- **test:** `TestDb::isolated(&MIGRATIONS)` works in an app with a searchable
  model. The migration adds a stored generated column, which Postgres 11
  refuses, so the call panicked with a syntax error (#4102). When a migration
  fails, the message now names the server version.
- **starters:** the `cms` starter's Docker tests run the shipped migrations as
  written. They no longer replace the search column with a trigger.
