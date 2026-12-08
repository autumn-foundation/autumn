### Added

- **cli:** `autumn canary verdict --by-route` judges each `METHOD route` of
  the access log on its own, so a route that carries 2% of the traffic and got
  ten times slower is named instead of averaged away. The significance is split
  over the routes tested (Bonferroni), so the false-alarm rate of the whole run
  stays at `--significance`. Routes with fewer than `--min-requests` (default
  30) on either side are listed but not tested, and past `--max-routes`
  (default 256) the rest share one sketch, so memory stays bounded. A
  `--rollback` flag names the slower routes.
