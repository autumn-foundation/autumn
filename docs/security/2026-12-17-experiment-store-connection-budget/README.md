# 2026-12-17: Anonymous visitors could use up Postgres connections through the experiment store

## Surface

`autumn_web::experiments::pg::PgExperimentStore`, the per-actor lookups that
`ExperimentService::assign` makes on every request that assigns a variant:
`get_override`, `get_assignment`, `has_assignment_in_group` and
`record_assignment`. The `Experiments` extractor reaches them through
`Experiments::assign_async`. Feature `postgres` (default). Released in 0.8.0
or earlier, through 0.12.0.

## Threat model

Against an app that runs an A/B test on a public page the way
`docs/guide/experiments.md` shows (the `Experiments` extractor, a
`PgExperimentStore` registered with `AppBuilder::with_experiment_store`, an
actor per anonymous session), an attacker with no account and no session can
send a burst of requests to that page and hold one Postgres backend per
request in flight. Past the server's `max_connections`, every new connection
to that database fails: the app's own pool cannot replace a connection, jobs
and migrations cannot connect, and nor can any other service on the same
server. The app author did nothing the docs warn against; anonymous actors are
the extractor's documented default.

## Problem

Each per-actor lookup ran on a new `PgConnection::establish` (trunk-dev), or on
one of up to four kept connections and otherwise a new one (open PR #4088).
Neither had a cap on connections in use. The app's pool caps itself
(`database.pool_size`, default 10), and the prod admission ceiling is
`pool_size × 32` = 320 requests in flight, so the store could hold several
times the server's default `max_connections` (100). The sibling stores do not
have this shape: `PgFlagStore` and `PgConfigStore` read from snapshots and
connect only on writes and refreshes, and their writes are serialized.

## Reproduction

`crates/autumn-web/tests/integration/experiments_pg_integration.rs`,
`anonymous_visitors_cannot_open_a_postgres_backend_each` (Docker):

```
cargo test -p autumn-web --test integration_tests -- --ignored \
  experiments_pg_integration::anonymous_visitors_cannot_open_a_postgres_backend_each
```

The test holds `ACCESS EXCLUSIVE` on `autumn_experiment_overrides`, so each
visitor's first lookup waits on its connection, sends 32 anonymous requests
through `TestApp` to a route that takes `Experiments`, and counts the backends
waiting on the lock. `trunk-failure.txt`: 32 visitors held 32 backends, on
trunk-dev ba14b1f and on #4088. With 120 visitors against
`max_connections = 100`, the store's own lookups failed with
`FATAL: sorry, too many clients already`. The tests ran from a binary holding
only this module, because the consolidated binary needs more memory than the
machine had.

## Fix

The store's per-actor connections are a small bounded set:
`PerActorConns { idle, open }` under one mutex with a `Condvar`.
`MAX_CONNECTIONS = 8` counts idle and in-use connections, from the moment a
call reserves one, before it connects. A call takes an idle connection, or
reserves a new one while fewer than 8 are open, or waits up to
`CONNECTION_WAIT` (5 s, the store's connect timeout) for one to come back,
then returns a store error. A `ConnSlot` guard gives the place back on any
error or panic, so a failed call cannot shrink the budget. `IDLE_CONNECTIONS`
(4) and the closed-connection retry are unchanged.

`after.txt`: the test passes (at most 8 backends, every visitor gets a
variant), the 13 other Postgres store tests pass, and 150 visitors (above
`max_connections`) are all served.

## Variants checked

- `PgFlagStore` (`feature_flags.rs`): reads from the snapshot; writes take
  `write_lock` and then connect, and are admin actions. Not affected.
- `PgConfigStore` (`runtime_config.rs`): `get_raw` connects on a cache miss.
  Keys come from app code, and a value (also a missing one) is cached for
  `cache_ttl` (default 1 s), so the requests that can connect at once are
  those that miss in the same instant. Not a sustained hold; not changed.
- Snapshot refreshes of all three stores: one at a time (`refreshing` flag)
  on a kept connection. Not affected.
- Experiment admin writes (`upsert`, `set_state`, ...): `connect()` per write,
  authenticated. Not changed.
- `sharding.rs` directory listener: one long-lived connection. Not affected.

## Compatibility

No public signature changes. Under more than eight concurrent lookups per
store, the extra lookups now wait instead of connecting. A lookup that waits
more than five seconds returns `ExperimentStoreError::Backend`, which
`assign` returns as before for a database error. Fragment:
`changelog.d/experiments-pg-connection-budget.md` (Security).
