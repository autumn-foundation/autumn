### Fixed

- **database:** Positive PostgreSQL timeouts below 1 ms now use 1 ms instead
  of disabling the timeout. Explicit zero still disables it. REPL timeout
  errors now report the client limit including the one-second grace period.
