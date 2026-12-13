### Added

- **cli:** `autumn slo replay --log <FILE|->` runs the three burn-rate alerts
  `autumn slo generate` writes (14.4x over 1h/5m, 6x over 6h/30m, 1x over
  3d/6h) once a minute over an access log's timestamps, with exact counts and
  no Prometheus. It prints when each alert would have fired and resolved and
  its peak burn rate. Exit 2 when a page alert would have fired. See
  `docs/guide/slo.md` "Replay the alerts against a log".
