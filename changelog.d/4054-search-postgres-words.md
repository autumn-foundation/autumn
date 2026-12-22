### Breaking Changes

- **Breaking:** **search:** run `autumn search reindex` once after you upgrade
  an app that uses the Postgres search backend. Until then, a query for a whole
  email, file name, URL or version misses the rows an older release indexed
  ([migration guide](docs/migrations/next.md#search-rebuild-each-postgres-index)).

### Fixed

- **search:** the Postgres search backend finds a word inside an email, host
  name, file name, path, URL or version, as `MemorySearchBackend` does
  (issue #4054). `support` now finds `support@example.com`.
