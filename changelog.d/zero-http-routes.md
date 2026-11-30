### Changed

- **app:** an app may register no `.routes()` handlers. `run()` and
  `autumn openapi export` no longer refuse it with "No routes registered".
  A worker or scheduler process, or an app whose services a plugin mounts
  with `.merge()`/`.nest()` (a gRPC plugin, for example), now starts and
  serves the framework endpoints (`/health`, actuator) plus those routers.
  It no longer needs a placeholder route.
