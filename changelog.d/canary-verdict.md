### Added

- **cli:** `autumn canary verdict --baseline <log> --candidate <log>` decides
  whether a canary is slower than stable from the whole latency distribution,
  not one percentile. It reads bare millisecond numbers or Autumn access-log
  lines (JSON or text, `duration_ms`), sketches each log in fixed memory and
  runs a one-sided Kolmogorov-Smirnov test. It exits `2` when the canary is
  slower and `0` when it is not, and `--rollback` writes the canary rollback
  flag on a slowdown. A faster canary never fails.
- **autumn-sketch:** `Drift` now tells the two directions apart:
  `slowdown()`, `speedup()`, `one_sided_critical_distance()` and
  `is_significant_slowdown()`. Each one-sided distance is, like `distance()`,
  never larger than the exact value.
