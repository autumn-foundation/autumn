### Added

- **cli:** `autumn jobs forecast` says when the workers catch up with each
  Postgres job queue. It reads the backlog, the run times and the rate of new
  jobs from the job table, and plays the queues forward by the rules of the job
  runtime (order, weights, caps, reserved slots, pins, concurrency limits).
  `--workers` and `--replicas` try another setup. It exits `3` when a queue does
  not catch up within `--within`, and names the number of workers that would be
  enough.
- **jobs:** `autumn_web::job::forecast::ForecastWorkers` gives the queue a worker
  of a process serves next, by the runtime's own rules. Opt-in feature
  `job-forecast`.
