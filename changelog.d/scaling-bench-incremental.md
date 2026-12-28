### Fixed

- **cli:** `autumn dev-loop-bench --scaling` sets
  `CARGO_INCREMENTAL=1` for its builds. In CI, where Cargo turns incremental
  builds off, it timed full rebuilds of the app and reported them as warm
  incremental ones.
