### Added

- **cli:** `autumn canary verdict --log-families` also fails a canary that logs
  a `WARN` or `ERROR` family more often per request than stable: an error
  stable never logged, or a known warning at a higher rate. Both logs are
  grouped into one set of families (as `autumn logs triage` groups them),
  and each family gets a one-sided Fisher exact test on the requests that
  logged it (matched by `request_id`, so a burst of retries in one request
  counts once), and the significance is split over
  them with Tarone's refinement of Bonferroni, so rare one-off families do not
  dilute the rest. A canary that is as fast as stable and answers `200` while
  it swallows a new error now exits 2, and `--rollback` names the family. Each
  log is read once, so `<(kubectl logs …)` works.
