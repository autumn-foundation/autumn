### Fixed

- **cli:** the `kubectl logs` examples in the help of `autumn slo check`,
  `slo replay`, `slo suggest`, `logs triage`, `canary watch` and
  `routes usage` read every replica (`-l app=shop --tail=-1`). They named a
  Deployment, of which `kubectl logs` reads one pod, so the command judged one
  replica as the whole app.
