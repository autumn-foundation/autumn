### Performance

- **data-retention:** a Postgres sweep of job history and experiment
  assignments no longer reads again the pages that earlier batches emptied
  (issue #3889). Each batch starts at the block where the last batch stopped,
  with a Tid Range Scan on Postgres 14 and later. At 1,000,000 jobs and
  `shared_buffers = 2GB`, a backlog pass reads 92% fewer buffers. A row that a
  concurrent update moved during its batch is now deleted in the same pass.
