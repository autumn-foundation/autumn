# Job enqueue: one SQL text per uniqueness window, so a cached plan stays on the right index

Since #3972 the Postgres job runtime keeps `pg_insert_job`'s INSERT prepared
on each connection (`db::cached_sql`). A prepared statement may switch to a
generic plan from its sixth run (`plan_cache_mode = auto`). The INSERT's
dedup guard picked its predicate with `CASE WHEN $8 IS NOT NULL` (TTL window
or in-flight window). A custom plan folds that `CASE`; a generic plan cannot.
So the generic plan probed `idx_autumn_jobs_unique_key_enqueued`, the one index
that serves both branches, and filtered the key's whole finished history on
every running- and pending-window enqueue. A custom plan probes
`idx_autumn_jobs_unique_inflight`, which holds in-flight rows only (2 buffers).

The change: one constant SQL text per window kind, picked by whether a TTL is
bound. The in-flight text filters on `status IN ('enqueued', 'running')`, the
TTL text on `enqueued_at > NOW() - ttl`. Binds are unchanged. Two texts per
build, so the statement cache stays bounded.

## Harness

- `gen_prepared.py`: runs the shipped SQL (`../job-unique-enqueue/extract_sql.py`)
  as named prepared statements on one connection, the way `cached_sql` does.
- `run.sh [N] [hist]`: the `../job-unique-enqueue` fixture (`schema.sql`,
  `fixture.sql`: finished history over 7 days, 25% running-window,
  15% pending-window, 10% TTL-window, zipf keys) and workload mix (2,000
  enqueues, seeded). `MODE=force_custom_plan` replans every run, as an
  uncached `sql_query` did before #3972. Prints `pg_stat_statements`, table
  and index counters, the end-state md5, and `EXPLAIN (ANALYZE, BUFFERS,
  VERBOSE, SETTINGS)` of each window's statement after the warm-up.
- `equivalence.sh` + `equivalence_cases.sql`: 16 edge cases (TTL boundary,
  1 µs inside it, other name, key only in `pending_unique_key`, failed and
  in-flight rows, case-differing key, empty key, TTL 0, plain job), before
  and after, under `force_custom_plan` and `auto`; then the end-state md5 of
  the workload before and after.

Reproduce: Postgres 16 with `pg_stat_statements` preloaded, autovacuum off,
PG* env set.

```sh
git show <baseline commit>:crates/autumn-web/src/job/postgres.rs > /tmp/before.rs
JOB_RS=/tmp/before.rs ./run.sh 2000 1000000                         # baseline
JOB_RS=/tmp/before.rs MODE=force_custom_plan ./run.sh 2000 1000000  # uncached reference
./run.sh 2000 1000000                                              # after
BEFORE_RS=/tmp/before.rs SIZES=3000000 ./equivalence.sh
```

Artifacts: `baseline-<hist>.txt` (committed before the change),
`uncached-<hist>.txt`, `after-<hist>.txt`, `equivalence.txt`.

## Profile (baseline, `pg_stat_statements`, 2,000 enqueues)

| statement | calls | share of calls | buffers 100k / 1M / 3M | share of buffers |
| --- | --- | --- | --- | --- |
| enqueue INSERT (shared text) | 2,000 | 90.7% | 139,941 / 1,191,954 / 3,535,969 | 99.6–100% |
| TTL eviction `UPDATE` | 204 | 9.3% | 570 / 570 / 570 | 0.0–0.4% |

No temp blocks. At 1M the hot key `user:1` (running window, one in-flight
row) read 8,248 buffers and removed 9,153 finished rows by filter per
enqueue; the custom plan reads 2.

## Measurement (2,000 enqueues, same fixture, same session)

| | 100,000 | 1,000,000 | 3,000,000 |
| --- | --- | --- | --- |
| INSERT buffers, before (cached) | 139,941 | 1,191,954 | 3,535,969 |
| INSERT buffers, after (cached, both texts) | 22,260 | 25,411 | 26,110 |
| delta | −84.1% | −97.9% | −99.3% |
| INSERT buffers, uncached reference | 22,260 | 25,411 | 26,054 |
| index entries read by the dedup probes (`idx_tup_read`), before | 126,345 | 1,259,845 | 3,799,136 |
| index entries read by the dedup probes, after | 1,032 | 1,040 | 1,056 |
| temp blocks | 0 | 0 | 0 |
| statements | 2,204 | 2,204 | 2,204 |
| statement WAL bytes, before / after | 1,551,547 / 1,551,547 | 10,610,471 / 10,610,471 | 10,368,615 / 10,395,696 |

After matches the uncached reference exactly at 100k and 1M: the cached
statements plan as well as replanning every run did. The growth with history
is gone (before: ×25 from 100k to 3M; after: ×1.17). The 3M WAL and buffer
gaps are the TTL window moving with wall-clock time between runs (a
different number of TTL holds expire), not the plan; `equivalence.txt` runs
3M before and after back to back and gets the same end state.

## Equivalence

`equivalence.txt`: the 16 edge cases give the same (case, inserted) and the
same inserted ids before and after, under `force_custom_plan` and `auto`. The
workload end-state md5 matches before and after at 100k, 1M and 3M. In the
generic plans, the in-flight cases now probe `idx_autumn_jobs_unique_inflight`
and the TTL cases `idx_autumn_jobs_unique_key_enqueued`.

## Write cost

None: no index or schema change. WAL per run is unchanged (table above).
