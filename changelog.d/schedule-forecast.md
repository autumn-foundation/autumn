### Added

- **cli:** `autumn schedule forecast` prints when each `#[scheduled]` task runs
  next, before you deploy. It names a task that never runs (a cron expression
  the scheduler refuses, or a date that never comes) and a task that runs in
  UTC because its `tz` is unknown, and exits `2` for both. It also prints the
  runs that a clock change in the next year skips, moves or repeats, and the
  tasks that start in the same second.
- **time:** `autumn_web::time::forecast::CronForecast` gives the run times of a
  cron schedule by the scheduler's own rules. Opt-in feature `cron-forecast`.

### Fixed

- **graph:** `#[scheduled(cron = "5m")]` no longer shows as `every 5m` in
  `autumn graph`. The scheduler refuses the expression, so the graph now shows
  `5m (UTC)`.
