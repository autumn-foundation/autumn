### Added

- **cli:** `autumn canary verdict --by-route --errors` gives every route its
  own server error test. `--errors` used to refuse `--by-route`, and on the
  whole log a burst of `5xx` on one quiet route is diluted by every other
  route: a canary failing 15 of 40 checkouts next to 2,000 healthy item reads
  passed (`p = 0.028`). Now each `METHOD route` with `--min-requests` statuses
  in both logs gets a one-sided Fisher exact test next to its latency test,
  the significance is split over every test (Bonferroni), and the report and
  the `--rollback` reason name the failing route (`POST /checkout 5xx 37.50%
  vs stable 0.00%`).
