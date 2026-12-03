### Performance

- **retention:** each batch of a retention sweep now finds its rows by
  `ctid` on Postgres and by `rowid` on SQLite. Before, the `DELETE` found
  each row again through the primary-key index. Job history also stops
  reading in index order: the index returned rows that the filter keeps,
  and every batch fetched them again. At 1,000,000 rows and the default
  `shared_buffers`, a pass reads 88% fewer buffers on `autumn_jobs`, 49% fewer
  on `autumn_job_tracking`, 43% fewer on `autumn_repository_commit_hooks`
  and 60% fewer on `autumn_experiment_assignments`. A jobs table smaller
  than a quarter of `shared_buffers` can read up to 38% more. A full pass
  deletes the same rows. Details: `docs/perf/retention-sweep/README.md`.
