### Added

- **cli:** `autumn load-shed replay --log shop-1.log` counts the requests of an
  access log that the load-shedding ceiling would have refused. It rebuilds how
  many requests ran at the same time, replays them against the ceiling the app
  resolves (or `--limit <N>`), names the refused routes, and prints the lowest
  ceiling that refuses nothing. It exits `2` when a request would be refused.
