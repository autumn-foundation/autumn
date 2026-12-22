### Fixed

- `#[scheduled(every = "…")]` and `#[cached(ttl = "…")]` now reject a
  malformed duration (`"1 hour"`, `"5"`, `"0s"`) at compile time, as
  `#[throttle(per)]` and `#[autumn_web::main(thread_keep_alive)]` already did.
  Before, a bad `every` panicked when the app registered its tasks, and a bad
  `ttl` panicked on every call of the cached function. Every spelling that
  worked before still works and means the same number of seconds.
