### Fixed

- **canary:** only replicas in the canary cohort obey the rollback flag
  `tmp/autumn-canary-rollback.json` (#4064). A stable replica in the same
  directory used to drain and exit with the canary, and drained again at each
  start while the flag was there. The cohort is `AUTUMN_CANARY=true` or
  `AUTUMN_DEPLOY_VERSION=canary`. A canary with a custom
  `AUTUMN_DEPLOY_VERSION` must also set `AUTUMN_CANARY=true`, and
  `CanaryState::is_canary` is now `true` for it.
