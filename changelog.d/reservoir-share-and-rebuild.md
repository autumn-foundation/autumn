### Added

- **autumn-sketch:** `Reservoir::share(test)` (and `Sampler::share`) estimates
  what share of the whole stream matched a test from the sample, as a `Share`
  with `fraction()`, `estimated_count()`, `standard_error()` and an exact
  `interval(confidence)`: the finite-population (hypergeometric) form of the
  Clopper-Pearson interval, which covers the true share at least
  `confidence` of the time, rare matches included. It is a point while the
  reservoir has room and never claims fewer matches than the sample shows
  (issue #4083).
- **autumn-sketch:** `Reservoir::from_sample(capacity, seen, items)` (and
  `from_sample_with_seed`) rebuilds a reservoir from a stored sample and its
  `seen` count, so a later merge weighs it by its whole stream, not by its
  sample. It refuses a sample no reservoir could hold (`InvalidSample`).
  `Sampler::from_reservoir` is now public, to share a rebuilt reservoir
  (issue #4083).
- **autumn-sketch:** `MinHash::standard_error_at(similarity)` gives the
  standard error of `jaccard` at a similarity, `sqrt(J (1 - J) / slots)`
  (issue #4084).

### Fixed

- **autumn-sketch:** `MinHash::standard_error` returned `1/sqrt(slots)`, two
  times the worst-case standard error. It now returns `0.5/sqrt(slots)`, the
  error at a similarity of 0.5 and the measured spread there (issue #4084).
