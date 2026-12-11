### Changed

- **jobs:** [no-plugin] the Postgres job backend keeps its enqueue, claim, ack, retry,
  dead-letter and lease-renewal statements prepared on each connection.
  Each ran as an uncached raw query before, so every job paid an extra round
  trip per statement to prepare and close it. A job now costs about a third
  fewer instructions and allocations in the worker, and 3 round trips instead
  of 6. Behind a transaction-mode pooler this needs the same
  `max_prepared_statements` setting the rest of diesel-async already needs
  (`docs/guide/connection-poolers.md`).
