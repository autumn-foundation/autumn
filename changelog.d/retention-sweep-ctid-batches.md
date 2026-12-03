### Performance

- **retention:** each batch of a Postgres retention sweep now deletes its rows
  by `ctid`. Before, the delete found each row of the batch again through the
  primary key. A pass over 1,000,000 rows reads 19% fewer buffers on
  `autumn_jobs`, 54% fewer on `autumn_job_tracking`, 47% fewer on
  `autumn_repository_commit_hooks` and 31% fewer on
  `autumn_experiment_assignments`. A full pass deletes the same rows. A row
  that a different session updates during a batch can stay until a later
  batch or run.
