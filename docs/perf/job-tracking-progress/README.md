# `PgJobTrackingStore` progress writes: keep the indexed timestamps when fresh

Ledger run on the tracked-job store in `crates/autumn-web/src/job_tracking.rs`.
Every `mark_running` / `set_progress` / settle is `update_record`: a `SELECT`
of the record, then

```sql
UPDATE autumn_job_tracking SET record = $2::JSONB, updated_at = $3,
  expires_at = NOW() + make_interval(secs => $4::FLOAT8), version = version + 1
WHERE key = $1 AND expires_at > NOW()
```

`updated_at` (retention sweep) and `expires_at` (5-minute expiry cleanup) are
both indexed, and every write moved both. An update that changes an indexed
column is never HOT, so each progress report added a new entry to all three
indexes (pkey, `expires_at`, `updated_at`), and the pkey of a running job grew
one dead entry per report for every later status poll to step over.

**Change:** a write that leaves the record non-terminal (pending/running) uses
`PG_PROGRESS_RECORD_SQL`, which keeps `updated_at` and `expires_at` when the
last refresh is less than the slack old: 1% of the TTL, at most 60 s. The
columns then keep their values and Postgres updates the row in place (HOT) when
the page has room. A settling write (succeeded/failed) uses the old text and
always gets the full TTL. The record JSON and `version` change on every write,
as before. No schema change, no index change, no new lock.

Contract: after any write, a live record has at least `ttl - slack` left
(`ttl` before). The result of a finished job still lives the full TTL after the
job's last write.

## Workload and fixture

`fixture.sql` (seeded): `autumn_job_tracking` with one 24 h TTL of tracked jobs
at 200k / 1M / 3M rows (2.3 / 11.6 / 34.7 jobs a second), in enqueue order;
92% succeeded with a small JSON result, 5% failed, ~3% of the last 10 minutes
still running; owners 70% users / 25% sessions / 5% anonymous; records ~300 B
(no TOAST); the oldest five minutes already expired; 3% dead tuples
(autovacuum off). Schema as the three framework migrations write it.

`workload.py` (seeded): five minutes of traffic, n/288 jobs, 50 running at a
time with their steps interleaved: create (enqueue), `mark_running`, ten
`set_progress`, `complete`, and ~10 status polls per job between the writes.
Every statement is the store's text through `PREPARE`/`EXECUTE`. Then the
worker's expiry cleanup, `DELETE FROM autumn_job_tracking WHERE expires_at <= NOW()`.
A `CHECKPOINT` precedes each run, so WAL bytes include the full-page images
of first touches, as in production.

Steps of one job land within seconds of each other here. A job that reports
progress less often than once a minute (at a 24 h TTL) refreshes on every
write, exactly as before.

## Profile (baseline, 1M rows; `baseline-*.txt`)

| statement | calls | buffers | WAL bytes |
|---|---|---|---|
| progress/settle `UPDATE` | 35.0% | **56.4%** | **58.2%** |
| record `SELECT` (update_record + status poll) | 62.1% | 38.8% | 2.5% |
| create `INSERT … ON CONFLICT` | 2.9% | 4.3% | 37.8% (FPIs) |
| expiry cleanup `DELETE` | 0.0% | 0.5% | 1.5% |

`pg_stat_user_tables`: 41,664 updates, **0 HOT**. 3M rows: 56.2% of buffers,
0 of 124,992 HOT.

## Measurement (`summary.md`, from `summarize.py .`)

| rows | UPDATE buffers | UPDATE WAL records | UPDATE WAL bytes (FPI) | HOT updates | SELECT buffers | all buffers |
|---|---|---|---|---|---|---|
| 200,000 | 104,354 → 61,708 (-40.9%) | 35,259 → 13,771 (-60.9%) | 10,024,658 (775) → 6,495,541 (568) (-35.2%) | 0 → 6,841 of 8,328 | 68,402 → 61,138 (-10.6%) | 182,050 → 131,806 (-27.6%) |
| 1,000,000 | 605,454 → 365,641 (-39.6%) | 175,772 → 72,263 (-58.9%) | 53,055,647 (4,240) → 38,995,715 (3,610) (-26.5%) | 0 → 33,386 of 41,664 | 416,731 → 381,853 (-8.4%) | 1,075,936 → 799,696 (-25.7%) |
| 3,000,000 | 1,811,737 → 1,072,233 (-40.8%) | 526,739 → 207,115 (-60.7%) | 143,396,433 (10,767) → 98,283,127 (8,606) (-31.5%) | 0 → 102,522 of 124,992 | 1,246,191 → 1,138,799 (-8.6%) | 3,222,305 → 2,370,929 (-26.4%) |

All counters from `pg_stat_statements` and `pg_stat_user_tables`. The 18% of
updates still not HOT are the settling writes (by design) and progress writes
whose page was full. One progress write (`explain.txt`, `EXPLAIN (ANALYZE,
BUFFERS, VERBOSE, SETTINGS, WAL)`): 20 → 8 buffers, 5 → 2 WAL records,
352 → 128 WAL bytes; the scan node (pkey, 6 buffers) is unchanged, the rest
was index maintenance.

## Equivalence (`equivalence.txt`)

`equivalence.sh` replays the same seeded workload in both modes on the same
fixture: every read result (73,835 at 1M), every workload row's record and
version, every untouched fixture row, and the expiry cleanup (no expired row
left, no workload row removed) are identical at 200k and 1M. Only
`updated_at`/`expires_at` of a running job differ, by less than the slack.
The Docker test
`job_tracking_stores_integration::pg_clock_skew::progress_writes_keep_a_fresh_expiry_and_settling_refreshes_it`
pins the contract: fresh progress keeps both columns, a refresh older than the
slack moves both, a settling write always refreshes.

## Reproduce

```sh
# Postgres 16: shared_preload_libraries=pg_stat_statements, pg_stat_statements.track=all,
# autovacuum=off, max_wal_size=16GB, checkpoint_timeout=1h
export PGHOST=<socket dir>
cd docs/perf/job-tracking-progress
for m in baseline after; do for n in 200000 1000000 3000000; do
  JT_MODE=$m ./run.sh $n > $m-$n.txt
done; done
python3 summarize.py . > summary.md
./equivalence.sh 200000; ./equivalence.sh 1000000
./explain.sh > explain.txt
```
