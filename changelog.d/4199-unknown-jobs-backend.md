### Fixed

- **Breaking:** **jobs:** an unknown `jobs.backend`, such as `"postgresql"` or
  `"Postgres"`, now stops the boot in every role
  ([migration guide](docs/migrations/next.md#config-an-unknown-jobsbackend-stops-the-boot)).
  Until now it started the in-memory `local` queue, so queued jobs were lost at
  the next restart. `autumn doctor` fails on it too. A blank
  `AUTUMN_JOBS__BACKEND` no longer replaces the configured backend. (#4199)
