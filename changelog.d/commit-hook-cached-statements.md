### Changed

- **perf:** [no-plugin] durable repository commit hooks
  (`commit_hooks = true`) keep their per-hook statements (enqueue, stage,
  mark succeeded, finalize, ack) prepared on each connection instead of
  preparing and closing them on every run. On Postgres, a hooked save and its
  `after_create_commit` run cost 53.0 syscalls instead of 72.5 and 17% fewer
  instructions (`repository_commit_hooks` bench). SQL text and results are
  unchanged.
