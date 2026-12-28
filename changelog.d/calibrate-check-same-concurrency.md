### Fixed

- **cli:** `autumn calibrate --check` now compares a rebuild with
  `capacity.lock` at the contract's own concurrency. It compared the two
  saturation points before, which can be at different concurrencies for the
  same build, so an unchanged build could fail with "P99 latency regressed
  500%", and a build that lost 30% of its throughput could pass that half of
  the gate. A rebuild that fails more than 1% of its requests at that
  concurrency now fails the check too.
