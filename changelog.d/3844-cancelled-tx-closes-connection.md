### Fixed

- **db:** a `Db` dropped inside an open transaction (a cancelled `Db::tx`, a
  client disconnect, a timeout) now closes its connection. It does not go back
  to the pool. Postgres rolls back and releases the transaction's locks.
  Before this fix, the idle connection kept its row locks and
  transaction-level advisory locks until the pool gave it to a different
  request (issue #3844).
- **metrics:** `autumn_db_connections_discarded_total` counts these closes
  (issue #3844).
