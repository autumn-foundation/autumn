### Fixed

- **cli:** `autumn dev-loop-bench --scaling` no longer inherits
  `CARGO_INCREMENTAL`. With `0`, which CI toolchain actions set, it timed full
  rebuilds of the app and reported them as warm incremental ones.
