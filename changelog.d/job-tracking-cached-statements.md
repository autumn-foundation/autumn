### Changed

- **perf:** [no-plugin] The Postgres tracked-job store (`jobs.backend =
  "postgres"`, `enqueue_tracked`) keeps its statements prepared on each
  connection instead of preparing and closing them on every call: the
  record insert, the record read, the progress and settling writes, and the
  retry reset. A tracked job reads and writes its record about nine times
  (create, running, each `set_progress`, settle), and the status route reads
  it on every poll. On Postgres, a tracked job with two progress reports
  costs 37% fewer instructions, 33% fewer allocations and 12 `sendto` calls
  instead of 26 (`job_pg_tracked` bench). SQL text and results are
  unchanged.
