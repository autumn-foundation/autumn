# ADR 0062: Send Timeout Settings Without Waiting for the Reply

- Status: Accepted
- Date: 2026-12-24
- Deciders: Autumn maintainers
- Tags: database, performance, postgres

## Context

Each Postgres checkout sends `SET statement_timeout` before the borrower's
first statement, because a pooled connection keeps the session values of its
last borrower. The checkout waited for the reply. A handler with one query
made two round trips. A handler that calls N repository methods checks out N
connections and made N extra round trips. A transaction did the same with its
`SET LOCAL` pair after `BEGIN`.

The awaited `SET` had a second function. It proved that the connection was
alive, so the pool could use `RecyclingMethod::Fast` (#2485).

## Decision

1. **The timeout settings are sent, and the reply is not awaited.** Postgres
   runs the messages of a connection in order, so the value is in force for
   the next statement. tokio-postgres reads and drops the reply. This applies
   to the `Db` checkout, the generated repositories, the shard directory
   lookup and the `SET LOCAL` pair.
2. **The pool proves that an idle connection is alive.** A `post_recycle` hook
   does an awaited round trip on a connection that was not checked out for one
   second. The pool replaces a connection that fails it or does not answer in
   `connect_timeout_secs`.
3. **A checkout with a failure-capsule marker still waits.** The recorder must
   have filed the marker before the handler's own statements.

## Consequences

- A checkout on a busy pool makes no round trip. The gain grows with the
  network distance to Postgres.
- An idle dead connection is replaced. Before, that request got a `503`.
- A connection that dies less than a second after its last checkout fails at
  the handler's first statement, with the status that the handler gives to a
  database error. Before, it failed at the checkout with a `503`.
- An error from the `SET` itself is not reported. The value is `DEFAULT` or an
  integer that is capped to the range Postgres accepts, so Postgres has no reason to refuse
  it. In a transaction, a refused `SET LOCAL` aborts the transaction, so its
  next statement fails.

## Alternatives

- **Skip the `SET` when the value did not change.** App code can change the
  session value, and the framework cannot see it. A stale value would apply to
  the next borrower.
- **Put the `SET` and the query in one message.** The query uses the extended
  protocol, and the `SET` uses the simple protocol. diesel-async offers no way
  to join them.
- **Merge `BEGIN` and the `SET LOCAL` pair.** If the pair fails, Postgres is in
  a transaction that diesel's transaction manager does not know about. It also
  changes the wire text that failure capsules match.
