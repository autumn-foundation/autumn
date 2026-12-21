### Changed

- **test-support:** `TestDb` now runs on testcontainers 0.29 and
  testcontainers-modules 0.16. This drops the unmaintained
  `astral-tokio-tar` (RUSTSEC-2026-0440) from the dependency tree of every app
  that turns on `test-support`. The Docker client now negotiates the API
  version when it starts, so a filtering proxy in front of Docker must allow
  `GET /version`. A container whose start fails is now removed.
