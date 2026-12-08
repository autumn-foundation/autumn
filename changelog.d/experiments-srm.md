### Added

- **cli:** `autumn experiments srm <name>` checks an A/B experiment for a
  sample ratio mismatch: a chi-square test of the actors bucketed into each
  variant against the split the weights predict. Overrides are left out, and
  only assignments since the weights were last set (plus a `--settle`
  grace, default 300s) count. Exits 3 on a
  mismatch, so it can gate a dashboard or CI step. See
  `docs/guide/experiments.md`.
