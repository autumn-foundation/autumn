### Fixed

- **db:** a `Db` dropped inside an open transaction (a cancelled `Db::tx`, a
  client disconnect, a timeout) now closes its connection. It does not go back
  to the pool. Postgres rolls back at once and releases the locks. Before, the
  idle connection kept its row and advisory locks until the pool handed it out
  again (issue #3844).
