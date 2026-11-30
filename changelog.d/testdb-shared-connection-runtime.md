### Fixed

- **test:** a `TestDb::shared()` connection no longer fails with
  `connection closed` when the test that opened it finishes. Each
  `#[tokio::test]` has its own runtime, and the pool's connections ran
  their socket task on whichever test's runtime opened them, so a test
  that checked out such a connection lost it mid-query when that other
  test returned. `TestDb` now opens its connections on one runtime that
  lives as long as the process.
- **db:** the connection pool's recycle check (`SELECT $1`, run when a
  request reuses an idle connection) is no longer counted as one of the
  request's queries. It showed up as one extra query in `Server-Timing`,
  per-request cost metering and `TestResponse::query_count` /
  `assert_max_queries` whenever the request got a reused connection.
