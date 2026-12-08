### Added

- **cli:** `autumn slo check --log <FILE>` grades every `[[slo]]` table in
  `autumn.toml` against Autumn's access log, with no Prometheus. It counts the
  events the generated rules count (5xx bad for availability and left out of
  latency, `_unmatched` left out of all-routes latency), then prints each
  SLO's good ratio, the share of its error budget the log spent, and a
  verdict. A latency SLO also gets the tightest `threshold_ms` bucket the
  traffic meets. Exit 0 when every SLO is met, 2 when one is missed, 1 on a
  bad config or log. `--log -` reads standard input.
