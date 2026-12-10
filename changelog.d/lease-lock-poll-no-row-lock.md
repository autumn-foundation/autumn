### Changed

- **lock:** [no-plugin] a `LeaseLock` waiter that polls a held lease no longer locks the
  lease row. Each losing poll used to take a row lock through
  `ON CONFLICT DO UPDATE`, which cost one transaction id, one WAL record and
  one WAL flush per poll (4 per second per waiter at the default poll
  interval) and made the holder's renew wait behind the pollers. Such a poll
  now reads the row and writes nothing. Grants are unchanged.
