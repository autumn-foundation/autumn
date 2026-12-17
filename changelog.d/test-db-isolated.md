### Added

- **test:** `TestDb::isolated(&MIGRATIONS).await` gives each test a database of
  its own: a copy of a template that has the migrations applied. Tests that run
  in parallel do not share rows. The database is dropped with the handle.
  `TestApp::with_isolated_db` attaches it in one line. On SQLite it is the
  same call (a new temp file). Use the `TRUNCATE` pattern on `TestDb::shared`
  only for tests that run one at a time. See `docs/guide/testing.md`.
