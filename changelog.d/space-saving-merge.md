### Added

- **autumn-sketch:** `SpaceSaving::merge` (and `HeavyHitters::merge`) fold
  per-replica heavy-hitter tables of one capacity into a table for the whole
  fleet (issue #4082). The merged table keeps every single-table promise for
  both streams: `count` is never below a key's true total, `guaranteed()` is
  never above it, and no key over `total / capacity` is missing, also after
  it observes more. `SpaceSaving::from_hitters(capacity, total, hitters)`
  rebuilds a table from another process's `top(capacity)` and `total()`, and
  refuses hitters no table could report (`InvalidHitters`).

### Documentation

- **autumn-sketch:** `Reservoir::merge` now says that the merged sample is a
  random draw from the reservoir's generator, so merges with different seeds
  give different (each uniform) samples (issue #4082).
