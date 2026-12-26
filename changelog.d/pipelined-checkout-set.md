### Performance

- **db:** a Postgres checkout no longer waits for its `SET statement_timeout`.
  The `SET` goes on the wire ahead of the first query, so each `Db` checkout
  and each `#[repository]` call is one round trip shorter. The `SET LOCAL`
  timeouts of a transaction are sent the same way
  ([ADR 0062](docs/adr/0062-pipelined-session-timeouts.md)).
- **model:** the `INSERT` of a `#[model]` with no plain `Option` column stays
  prepared on the connection. Before, each insert prepared it again, which was
  one more round trip.

### Changed

- **db:** the Postgres pool pings a connection that was idle for a second and
  replaces one that is dead. Before, the request that got it failed with a
  `503`. A connection that dies within that second now fails at the handler's
  first statement, not at the checkout.
