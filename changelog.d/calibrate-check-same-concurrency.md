### Fixed

- **cli:** `autumn calibrate --check` now compares a rebuild with
  `capacity.lock` at the contract's own concurrency. Before, it compared two
  saturation points, which can sit at different concurrencies for the same
  build, so an unchanged build could fail with "P99 latency regressed 500%".
  The check now also fails when a rebuild fails more than 1% of its requests
  at that concurrency.
