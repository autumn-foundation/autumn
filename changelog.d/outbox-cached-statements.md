### Changed

- **perf:** [no-plugin] the transactional outbox keeps its per-message
  statements (write, inbox `seen`, mark sent, nack, dead letter) prepared on
  each connection instead of preparing and closing them on every run. On
  Postgres, one outbox message costs 30.5 syscalls instead of 46.0 and 27%
  fewer instructions (`outbox_relay` bench). SQL text and results are
  unchanged.
