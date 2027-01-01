### Added

- **cli:** `autumn flags audit` compares the feature flags the code reads with
  the flags in the store. It names keys the store does not hold, which are
  off for everyone (a misspelt key hides a feature without an error), flags
  that nobody has changed for `--stale-days` (30) and so may be checks to
  delete, and stored flags that nothing reads. It exits 2 on a key the store
  does not hold, and with `--strict` on any finding.
