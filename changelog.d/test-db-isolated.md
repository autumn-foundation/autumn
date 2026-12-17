### Added

- **test:** `TestDb::isolated(&MIGRATIONS).await` gives each test a database of
  its own: a copy of a template that has the migrations applied. Tests that run
  in parallel do not share rows. The database is dropped with the handle.
  `TestApp::with_isolated_db` attaches it in one line. On SQLite it is the
  same call (a new temp file). Use the `TRUNCATE` pattern on `TestDb::shared`
  only for tests that run one at a time. See `docs/guide/testing.md`.
- **generate:** the `autumn generate scaffold` smoke tests now give each test a
  new empty database (`TestDb::isolated(&[])`). They no longer use
  `TestDb::shared` with `TRUNCATE`, so they run in parallel.
  `IsolatedDb::reset_table` empties a table in the middle of a test.
- **starters:** the `cms` starter's Docker tests give each test a new empty
  database (`TestDb::isolated`) with the migration applied, in place of one
  shared database that each test emptied with `TRUNCATE`. `support::test_db()`
  returns the database of the current test.
