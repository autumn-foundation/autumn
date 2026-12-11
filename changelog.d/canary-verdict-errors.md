### Added

- **cli:** `autumn canary verdict --errors` also fails a canary that answers
  `5xx` more often than stable, by a one-sided Fisher exact test on the
  access log's `status` fields. A canary that fails fast looks faster, so the
  latency test alone passed it. The significance is split over the two tests,
  `--rollback` names every failed test, and the exit codes are unchanged. See
  `docs/guide/staged-deploys.md` "Did the canary fail more requests?".
