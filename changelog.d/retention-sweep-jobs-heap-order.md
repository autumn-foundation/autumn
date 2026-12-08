### Performance

- **retention:** a Postgres retention sweep reads `autumn_jobs` in heap order,
  not in the order of `idx_autumn_jobs_status_finished`. That index also
  returns the `ttl` unique jobs that the filter keeps, and each batch fetched
  them again. An hourly pass over 1,000,000 jobs reads 29% fewer buffers. A
  backlog pass reads 86% fewer at the default `shared_buffers` of 128 MB, and
  59% more at 2 GB, where each batch scans again from the first page. A pass
  that stops at the batch cap deletes jobs near the order of insert.
- **retention:** each batch of a SQLite retention sweep finds its rows by
  `rowid`. Before, it found each row again through the index of the text
  primary key. A pass over 400,000 jobs takes 71% less time when the database
  has no statistics, and 13% less after `ANALYZE`.
