### Fixed

- **test:** a `TestDb::shared()` connection no longer fails with
  `connection closed` when the test that opened it finishes. Each
  `#[tokio::test]` has its own runtime, and the pool's connections ran
  their socket task on whichever test's runtime opened them, so a test
  that checked out such a connection lost it mid-query when that other
  test returned. `TestDb` now opens its connections on one runtime that
  lives as long as the process.
