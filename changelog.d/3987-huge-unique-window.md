### Fixed

- **jobs:** a very large `#[job(unique_for_ms = N)]`, such as
  `u64::MAX` for "dedupe forever", no longer fails every enqueue on Postgres
  and Redis. The window is capped at about 292 years there. A very large
  `jobs.postgres.visibility_timeout_ms` gets the same cap, so the
  stale-claim recovery query no longer fails (issue #3987).
