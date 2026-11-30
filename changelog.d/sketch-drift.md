### Added

- **autumn-sketch:** `drift::compare(&baseline, &candidate)` runs a two-sample
  Kolmogorov-Smirnov test on two `DdSketch`es. `Drift::distance()` is the
  largest gap between the two cumulative distributions, and
  `is_significant(0.01)` says whether it is more than chance for those sample
  sizes. It catches a shape change that a single percentile hides, such as a
  slower median under an unchanged p99. Bucketing never makes the distance
  larger than the exact one, so it raises no false alarm of its own.
