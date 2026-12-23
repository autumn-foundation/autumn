### Fixed

- **jobs:** a job that Postgres refuses because of its own data no longer
  counts as an outage of the queue. Before, ten enqueues with a NUL character
  in their arguments opened the `job_queue` circuit breaker, and every enqueue
  in the process failed for 60 seconds. The bad enqueue still returns its
  error (issue #3995).
