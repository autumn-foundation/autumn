# Lease lock poll: a losing poll writes nothing

`LeaseLock` (`crates/autumn-web/src/lock/lease.rs`, #3053) keeps one row per
lock name in `autumn_lease_locks`. `lock()` and `lock_timeout()` poll with
`ACQUIRE` every 250 ms (`DEFAULT_LOCK_POLL_INTERVAL`) until the lease is
free. A holder renews every `ttl / 3` (10 s at the default 30 s lease).

Before this change `ACQUIRE` was a bare upsert:

```sql
INSERT INTO autumn_lease_locks AS l (...) VALUES ($1, $2, 1, now() + ..., now())
ON CONFLICT (name) DO UPDATE SET ... WHERE l.owner IS NULL OR l.expires_at <= now()
RETURNING generation
```

`ON CONFLICT DO UPDATE` locks the conflicting row **before** it checks the
`WHERE`. So a poll of a held lease, which the `WHERE` rejects, still took a
row lock: it was assigned a transaction id, wrote a heap-lock WAL record,
committed, and flushed WAL. The poller's xid stays in the row's `xmax`. Two
pollers that reach the row together queue on each other's xid
(`Lock:transactionid`), and so does the holder's renew.

## Harness

| File | What it does |
| --- | --- |
| `extract_sql.py` | Copies `ACQUIRE` and `RENEW` out of `lease.rs`. |
| `fixture.sql` | 64 lock names: 8 held, 16 expired with a dead owner, 40 released, generation histories up to 5,000, one dead version of each row. `reports.nightly` (generation 812) is held for the run. |
| `acquire.bench` | One waiter's poll as pgbench runs it. |
| `run.sh [SECONDS] [WAITERS]` | W waiters poll `reports.nightly` at 4 polls per second each, the holder renews every 10 s. Prints the `pg_stat_statements` profile, xids assigned, WAL (`pg_stat_wal`), table counters and wait-event samples (`report.sql`). |
| `explain.sh` | `EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS)` of one poll of a held lease and one of a free lease, and whether the poll was assigned an xid. |
| `equivalence.sh BASE` | Runs `ACQUIRE` as `BASE` issues it and as the working tree issues it, on 10 row states, and diffs what it returns and the row it leaves. |

Postgres 16.15, `pg_stat_statements` preloaded, autovacuum off,
`synchronous_commit = on` (the default).

## Profile

The workload is two statements. Before the change `ACQUIRE` is 98.8–99.9%
of calls and 97.4–99.8% of statement buffers (W = 2 to 32), and 85–99% of
statement WAL bytes. Its WAL is all heap-lock
records, and every poll's commit adds a WAL flush.

## Measurement (60 s per run)

| Counter (tool) | W=2 before | W=2 after | W=8 before | W=8 after | W=32 before | W=32 after |
| --- | --- | --- | --- | --- | --- | --- |
| polls (pgbench) | 513 | 479 | 2,047 | 1,871 | 7,830 | 7,535 |
| xids assigned (`txid_current()` delta) | 519 | 6 | 2,053 | 6 | 7,836 | 6 |
| ACQUIRE buffers per poll (`pg_stat_statements`) | 3.04 | 1.00 | 3.04 | 1.00 | 3.04 | 1.00 |
| ACQUIRE WAL bytes (`pg_stat_statements`) | 27,702 | 0 | 110,538 | 0 | 422,820 | 0 |
| ACQUIRE WAL records | 513 | 0 | 2,047 | 0 | 7,830 | 0 |
| WAL flushes, whole server (`pg_stat_wal.wal_sync`) | 522 | 9 | 2,056 | 9 | 7,839 | 9 |
| WAL bytes, whole server (LSN delta) | 54,600 | 5,160 | 204,608 | 5,208 | 759,096 | 6,848 |
| `Lock:transactionid` wait samples | 0 | 0 | 0 | 0 | 2 | 0 |

The 6 xids after are the holder's 6 renews. The poll count differs between
runs because pgbench paces the rate with random (Poisson) gaps; every
counter above is per poll or zero, so the comparison holds.

At the default settings one waiter is 4 xids per second, 345,600 a day. A
fleet with 10 waiting replicas burns 3.5 M xids a day on a lock nobody can
take, which brings anti-wraparound vacuum (`autovacuum_freeze_max_age`,
200 M) every ~57 days for that alone, and does 40 WAL flushes a second.

## Change

`ACQUIRE` becomes `INSERT … SELECT … WHERE NOT EXISTS (<live holder>) ON
CONFLICT …` with the same `ON CONFLICT` clause. When the statement's
snapshot sees a live holder the `SELECT` yields no row, so there is no
insert, no conflict, no row lock and no xid (`explain-after.txt`:
`One-Time Filter: (NOT $0)`, `Conflicting Tuples: 0`, `transaction id
assigned by the poll: none`). When it sees the lease free or expired, the
statement runs the old upsert, and the old `ON CONFLICT` guard decides on the
row it locks. No migration, no index, no new statement.

## Equivalence

`equivalence.sh 04f1ffa` (`equivalence.txt`): identical returned
generation and identical row after the poll in all 10 cases: no row,
released, released with a past expiry, held and expired, held and expiring
exactly at `now()`, held and live by 1 µs, held and live for 30 s, another
name held with this one free, another name held with no row for this one,
and generation at `bigint` max − 1.

One interleaving differs. A poll that starts while the holder's release is
in flight (the release has not committed when the poll takes its snapshot)
used to wait on the row lock, re-check the row and win. It now sees the
holder in its snapshot and returns no grant; the next poll, 250 ms later,
wins. That is a missed poll, never a wrong grant: grants are still decided
only by the `ON CONFLICT` guard on the locked row. The Verus model
(`verification/lease_fencing.rs`) gives `Acquire` a `seen_held` flag and
proves that a poll that saw a holder changes nothing; every existing proof
(unique, strictly increasing tokens, stale writes rejected) holds with the
stronger guard.

## Reproduce

```sh
export PGHOST=/var/run/postgresql PGDATABASE=lease   # a scratch database
for w in 2 8 32; do docs/perf/lease-lock-poll/run.sh 60 $w; done
docs/perf/lease-lock-poll/explain.sh
PGDATABASE=lease_eq docs/perf/lease-lock-poll/equivalence.sh 04f1ffa
```

Run `run.sh` on a quiet server: the xid and WAL totals are server-wide.
`LEASE_RS=<file>` runs any revision of `lease.rs`.
