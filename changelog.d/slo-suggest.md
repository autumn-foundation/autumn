### Added

- **cli:** `autumn slo suggest --log access.log` reads the access log and
  prints a first set of `[[slo]]` tables to append to `autumn.toml`:
  availability and latency over all routes, and latency for the busiest routes
  (`--routes N`, default 3). Each objective leaves at least half of its error
  budget unspent on the log, and is only as tight as the log is long enough to
  show. SLOs that `autumn.toml` already declares are left out.
