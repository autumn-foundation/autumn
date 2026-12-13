# `PgSyncBackend::gc_tombstones`: partial index on tombstones

Ledger run on the tombstone GC sweep in `crates/autumn-web/src/sync/server.rs`:

```sql
SELECT pg_advisory_xact_lock(<push lock>);
DELETE FROM autumn_sync_rows WHERE deleted AND version <= $1 RETURNING scope, version;
```

The sweep holds the push advisory lock, so every `apply_push` of every scope
waits until it commits. The only index with `version` in it is
`(scope, version)`, and the sweep has no scope, so it was a Seq Scan of the
whole table at every size: the lock was held for a read of every row to drop
the oldest day of tombstones.

**Change:** `ensure_schema` creates
`autumn_sync_rows_tombstone_version_idx ON autumn_sync_rows (version) WHERE deleted`.
A new table gets it with the rest of the DDL. A table made by an earlier
release gets it from `CREATE INDEX CONCURRENTLY` on a background thread
(blocks no writes; takes `SHARE UPDATE EXCLUSIVE`; waits for older
transactions, so it stays off the startup path, as the outbox claim index does).

## Workload and fixture

One day of offline-sync traffic and the nightly sweep, against
`autumn_sync_rows` at 200k / 1M / 3M rows (`fixture.sql`, seeded):

* 200 scopes with Zipf-ish skew, 4 collections, 5,000 devices.
* 10% of rows are tombstones (payload NULL, as delete pushes write them); the
  rest carry a ~450-byte JSON document (~14.5 rows per heap page).
* Versions cover 31 days of one global sequence; physical order is
  unrelated to version (rows are rewritten for months), so each dropped
  tombstone sits on its own page. That is the index's worst case.
* 3% of rows rewritten after `VACUUM ANALYZE` (dead tuples), autovacuum off.

The day (`measure.sql`), every statement the production text through
`PREPARE`/`EXECUTE`:

* **Pushes**: n/31 changes (70% edits, 10% deletes, 20% new rows), 25 per
  push, one scope per push: the `FOR UPDATE` row fetch and the `UNNEST`
  upsert from `apply_push`.
* **Pulls**: 5,000 devices every 2 h (60,000 pulls), each an hour behind:
  the horizon read and the page read from `pull_since`.
* **Sweep**: under the push advisory lock, `up_to` = **retention** (a 30-day
  cut: the oldest day of tombstones) or **all** (`i64::MAX`, which the guide
  allows as "everything so far").

The push-dedup statements (`autumn_sync_applied`) are left out of the day;
`docs/perf/sync-applied-gc` measures them, and they would lower the sweep's
share without changing its delta.

## Reproduce

```sh
# Postgres 16: shared_preload_libraries=pg_stat_statements, pg_stat_statements.track=all,
# autovacuum=off, max_wal_size=16GB, checkpoint_timeout=1h
export PGHOST=<socket dir> PGDATABASE=<db>
for v in baseline partial; do for n in 200000 1000000 3000000; do for u in retention all; do
  docs/perf/sync-tombstone-gc/run.sh $v $n $u > docs/perf/sync-tombstone-gc/$v-$n-$u.txt
done; done; done
python3 docs/perf/sync-tombstone-gc/summarize.py
```

`baseline-*` were committed before the change. `partial-*` are the same
harness, fixture and session with the index (the `partial` variant creates it
before `VACUUM ANALYZE`).

## Measurement (pg_stat_statements total buffers, EXPLAIN rows, WAL from pg_stat_statements)

| rows | up_to | variant | sweep buffers | sweep disk reads | sweep rows read at scan | push buffers (fetch+upsert) | upsert WAL bytes | pull buffers (horizon+pull) | sweep share of day |
|---:|:--|:--|---:|---:|---:|---:|---:|---:|---:|
| 200,000 | retention | baseline | 15,272 | 0 | 201,290 | 122,024 | 16,879,124 | 367,606 | 3.0% |
| 200,000 | retention | partial | 1,870 | 0 | 628 | 123,199 | 16,919,402 | 367,606 | 0.4% |
| 200,000 | all | baseline | 54,962 | 0 | 201,290 | 122,024 | 16,879,124 | 367,606 | 10.1% |
| 200,000 | all | partial | 51,421 | 0 | 20,473 | 123,199 | 16,919,402 | 367,606 | 9.5% |
| 1,000,000 | retention | baseline | 77,692 | 55,804 | 1,006,451 | 615,563 | 73,331,655 | 613,974 | 5.9% |
| 1,000,000 | retention | partial | 9,644 | 0 | 3,239 | 621,966 | 73,554,653 | 613,974 | 0.8% |
| 1,000,000 | all | baseline | 278,204 | 71,214 | 1,006,451 | 615,563 | 73,331,655 | 613,974 | 18.5% |
| 1,000,000 | all | partial | 258,876 | 51,886 | 103,495 | 621,966 | 73,554,653 | 613,974 | 17.3% |
| 3,000,000 | retention | baseline | 233,293 | 197,858 | 3,019,354 | 1,842,125 | 217,314,760 | 999,301 | 7.6% |
| 3,000,000 | retention | partial | 29,022 | 0 | 9,744 | 1,851,828 | 217,947,896 | 998,371 | 1.0% |
| 3,000,000 | all | baseline | 833,392 | 213,804 | 3,019,354 | 1,842,099 | 217,358,637 | 999,370 | 22.7% |
| 3,000,000 | all | partial | 833,394 | 213,806 | 3,019,354 | 1,851,861 | 217,974,169 | 999,532 | 22.6% |

Day totals (sweep + pushes + pulls, retention cut): 504,902 → 492,675
(−2.4%) at 200k, 1,307,229 → 1,245,584 (−4.7%) at 1M, 3,074,719 → 2,879,221
(−6.4%) at 3M.

* **Sweep, retention cut: −87.8% / −87.6% / −87.6% buffers.** Rows read at the
  scan node −99.7% at every size (201,290 → 628, 1,006,451 → 3,239,
  3,019,354 → 9,744). Disk reads under the push lock 55,804 → 0 (1M) and
  197,858 → 0 (3M). The plan changes from Seq Scan to Bitmap Index Scan on
  the new index at all three sizes; the old plan's cost is the table, the new
  one's is the tombstones dropped.
* The sweep is 5.9% (1M) and 7.6% (3M) of the day's buffers, so it clears
  the 5% bar there; at 200k it is 3.0%, and the change is a small net win.
* **Sweep, `up_to = i64::MAX`:** the planner keeps the Seq Scan at 3M (10% of
  rows match), so nothing changes; at 200k and 1M it picks the index, −6.4%
  and −6.9%. No size regresses.
* Execution time (supporting only, not evidence): 3M retention 622 ms →
  214 ms, the time every push waits behind the sweep.
* Statement count is unchanged (1 sweep statement). No temp blocks on the
  retention cut. The `all` cut spills the `RETURNING` set (429 / 1,285 temp
  blocks at 1M / 3M) with or without the index.

## Write cost

* Index size: 57 / 275 / 822 blocks (0.4 / 2.1 / 6.4 MB) at 200k / 1M / 3M,
  0.3% of the table with its indexes.
* Only tombstones enter it. `version` is already in `(scope, version)`, so an
  upsert was never HOT, and a push that writes a live row adds no entry.
* Push upsert: buffers +1.3% / +1.4% / +0.7%, WAL bytes +0.24% / +0.30% /
  +0.29% (deletes are ~9% of the day's changes). The `FOR UPDATE` fetch and
  the pulls are unchanged.
* The sweep's WAL is identical (the deletes dominate it).

## Equivalence

Every variant drops the same rows and leaves the same table: `dropped_md5`
(sorted `scope|version` of the `RETURNING` set) and `survivors_md5` (sorted
`scope|collection|pk|version`) match baseline in all six runs. Edge cases:
`at_boundary` (tombstones at exactly `up_to`) is 0 by construction of the
fixture, so `crates/autumn-web/tests/integration/offline_sync_pg.rs`
`pg_tombstone_index_backs_the_gc_sweep` covers the boundary instead
(`up_to = 100` drops version 100), on a table seeded without the index and
upgraded by `ensure_schema`. Live rows (`deleted = false`) at or below the
bound are never dropped in either plan; the partial index cannot return them.
The shared conformance suite (horizons, revivals, resyncs) runs on the new
schema in `pg_backend_passes_conformance`.
