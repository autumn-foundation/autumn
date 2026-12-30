### Fixed

- **db:** an unset `database.statement_timeout` no longer turns off a timeout
  set with `ALTER ROLE` or `ALTER DATABASE`. Each checkout sent
  `SET statement_timeout = 0`; it now sends `DEFAULT`, so the role's timeout
  applies. This covers `Db`, repositories, framework transactions and the
  shard directory lookup. An explicit `"0s"` still turns the timeout off. If
  your role has a timeout that was ignored until now, statements that run
  longer are cancelled from this release on (issue #4305).
- **docs:** the connection pooler guide says how to clear the `30s` that the
  `prod` profile sets, which wins over a role timeout (issue #4305).
