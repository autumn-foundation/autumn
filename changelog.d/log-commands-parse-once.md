### Performance

- **cli:** `autumn canary verdict`, `canary watch`, `logs triage`, `slo check`
  and `slo replay` parse each log line once. They parsed a JSON line again for
  every field they read, up to five times a line. Reports and exit codes do
  not change.
