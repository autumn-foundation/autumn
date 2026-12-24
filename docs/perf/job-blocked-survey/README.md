# Blocked-on-concurrency survey: count the running jobs once

Harness: `schema.sql` (the shipped `autumn_jobs` migrations), `fixture.sql`,
`extract_sql.py` (the SQL that `crates/autumn-web/src/job/` ships),
`gen_workload.py`, `report.sql`, `run.sh <blocked rows> <keys>`,
`equivalence.sh`.
Artifacts: `baseline-<N>-<keys>.txt` (the baseline commit),
`after-<N>-<keys>.txt`, `survey_before.sql`, `equivalence.txt`.

Reproduce: Postgres 16 with `pg_stat_statements` preloaded and autovacuum off,
PG* env set. Then `./run.sh 50000 500`, and so on for 5000/50000/200000 ×
0/500, and `./equivalence.sh`. `run.sh` measures the SQL of the checkout, so
check out the baseline commit for the baseline. Run nothing else on the server
during a run.

## Workload

A worker process whose jobs declare a `concurrency` limit runs a maintenance
pass every 5 seconds (`PG_MAINTENANCE_INTERVAL`): stale-claim recovery, then
`pg_update_concurrency_blocked_gauges`. A second task runs the queue-depth
survey on the same interval. The harness replays 3 of those ticks. After each
one it runs 50 enqueue + claim + ack cycles, half of them with the limit. Every
worker process repeats the maintenance work, so its cost scales with the number
of replicas.

Fixture: 1,000,000 finished rows over 7 days, 20,000 unlimited ready rows,
20,000 future rows, 30 running unlimited jobs, and N ready rows of one job with
limit 2. With `keys = 0` those rows share one full pool. With `keys = 500` each
row has a tenant key, the rows per key follow a power law, and the busiest 100
tenants have both slots running.

## Cause

The survey counted the running jobs in a correlated subquery, so Postgres ran it
once per waiting row (`SubPlan`, `loops = N`). `IS NOT DISTINCT FROM` cannot use
the index on `(name, concurrency_key)`, so each run also read every running row
of that job name: 200 index entries per waiting row with 100 busy tenants.

Now one uncorrelated subquery builds the running counts, keyed by
`[name, concurrency_key]`, and each waiting row looks up its key. Postgres runs
it once per survey (`InitPlan`). `pg_claim_sql_single_queue` already reads its
counts this way (`docs/perf/job-claim-concurrency`).

## Result

Buffers (`shared_blks_hit + shared_blks_read`, `pg_stat_statements`) of the 3
surveys, and of the whole workload:

| N | keys | survey, before | after | share before | workload, before | after |
| --- | --- | --- | --- | --- | --- | --- |
| 5,000 | 0 | 29,521 | 5,179 (-82.5%) | 19.2% | 153,773 | 129,427 (-15.8%) |
| 50,000 | 0 | 257,414 | 7,962 (-96.9%) | 48.4% | 532,355 | 282,899 (-46.9%) |
| 200,000 | 0 | 1,016,254 | 15,916 (-98.4%) | 56.3% | 1,803,687 | 803,349 (-55.5%) |
| 5,000 | 500 | 19,392 | 5,204 (-73.2%) | 46.2% | 41,994 | 27,806 (-33.8%) |
| 50,000 | 500 | 157,362 | 8,129 (-94.8%) | 86.9% | 181,084 | 31,851 (-82.4%) |
| 200,000 | 500 | 616,617 | 16,508 (-97.3%) | 95.9% | 643,149 | 43,040 (-93.3%) |

Entries read from `idx_autumn_jobs_concurrency_running` over the workload
(`pg_stat_user_indexes`), 500 keys: 3,019,649 / 30,019,649 / 120,019,649 before,
35,339 at each N after. At N = 200,000 the sort of the blocked rows spilled
(1,260 and 732 temp blocks in 3 surveys) and no longer does: the new plan is
parallel, and each worker sorts a part. WAL is equal, and there is no schema
change.

What is left is the scan of the ready rows. The claims are most of the
remaining cost with `keys = 0`: a claim walks past the blocked rows.

## Equivalence

`equivalence.txt`: the gauges are equal at every tick of every run above, on
the claim harness's edge-case fixture, and on 2,000 random job tables with NULL,
`''` and `'null'` keys, names and keys that need JSON escapes, limits of NULL,
-1, 0 and up, mixed limits in one group, running rows without a limit, and
`run_at` at `NOW()` and 1 µs on each side of it.

## Trade-off

The new subquery reads the whole running set. The old one read only the running
rows of the waiting row's job name. With 10 waiting rows, and R running jobs of
another name that were just written and lie one per heap page, a survey reads
25 / 25 / 37 buffers before and 49 / 424 / 1,677 after (R = 50 / 500 / 2,000).
So a large running set with almost no limited backlog costs more than before,
at most about one buffer per running job every 5 seconds. The old cost grew
with waiting rows × running rows and had no such bound.
