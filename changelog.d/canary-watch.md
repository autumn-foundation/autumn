### Added

- **cli:** `autumn canary watch --baseline stable.log --candidate -` reads the
  canary's log as it is written (`kubectl logs -f … |`) and stops a bad canary
  at the line where it is shown slower (more requests above stable's p95) or
  failing more (`5xx`) than stable. The tests are anytime-valid: the chance
  that a healthy canary ever raises the alarm stays under `--significance`
  however long the stream runs, which rerunning `canary verdict` on a growing
  log does not give. Exits 2 on the alarm (`--rollback` writes the flag), 0
  when the stream or `--max-requests` ends without one.
