### Performance

- **data-retention:** a Postgres sweep of job history and experiment
  assignments no longer reads again the pages that earlier batches emptied
  (issue #3889). After a full batch, the next batch starts at the last block
  that the full batch selected, with a Tid Range Scan on Postgres 14 and
  later. At 1,000,000 jobs and `shared_buffers = 2GB`, a backlog pass reads
  92% fewer buffers. A row that a concurrent update moved during its batch is now
  deleted in the same pass.
