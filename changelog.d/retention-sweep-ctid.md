### Performance

- **retention:** a retention sweep pass over a backlog reads fewer buffers.
  Each batch now finds its rows by `ctid` on Postgres and by `rowid` on
  SQLite. Before, the `DELETE` found each row again through the primary-key
  index. On Postgres, batches of job tracking records and commit hooks read
  the stale rows in the order of the index that serves the predicate, so a
  batch does not read again the pages that earlier batches emptied. A pass
  over 1,000,000 rows reads fewer buffers than in the last release, at
  `shared_buffers` of 128 MB and of 2 GB: 57% and 10% fewer on `autumn_jobs`,
  35% and 87% on `autumn_job_tracking`, 42% and 75% on
  `autumn_repository_commit_hooks`, and 60% and 31% on
  `autumn_experiment_assignments`. On SQLite, a pass over 400,000 jobs takes
  71% less time when the database has no statistics. A full pass deletes the
  same rows. A pass that stops at the batch cap deletes the oldest hooks and
  tracking records first. Details: `docs/perf/retention-sweep/README.md`.
