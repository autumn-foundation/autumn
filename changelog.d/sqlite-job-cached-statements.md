### Changed

- **perf:** [no-plugin] The SQLite job runtime (`jobs.backend = "sqlite"`)
  keeps its per-job statements compiled on each connection instead of
  parsing and planning them again on every job: the enqueue insert, the TTL
  unique-key eviction, the ready probe, the claim, the success, retry and
  dead-letter writes, and the lease renewal. Compiling them was over half of
  the runtime's cost. A job enqueued, claimed and acked costs 58% fewer
  instructions and 55% fewer allocations (`job_sqlite_drain` bench). SQL
  text and results are unchanged.
