# Jobs dashboard counter poll: count, do not list

Harness: `schema.sql` (the shipped `autumn_jobs` migrations), `fixture.sql`,
`extract_sql.py` (the SQL that `crates/autumn-web/src/job/` ships, and which
part of it the counter route asks for), `gen_workload.py`,
`run.sh <finished jobs per day> <ready rows>`.
Artifacts: `baseline-<per day>-<ready>.txt` (the baseline commit),
`after-<per day>-<ready>.txt`, `poll-before.txt` (the statements of one poll at
the baseline commit).

Reproduce: Postgres 16 with `pg_stat_statements` preloaded and autovacuum off,
PG* env set. Then `./run.sh 10000 10`, and so on for 50000 10, 50000 10000 and
250000 10. `run.sh` measures the SQL of the checkout, so check out the baseline
commit for the baseline. Row ages are relative to the fixture build: run both
versions back to back.

## Workload

The counter row of the admin jobs dashboard (`GET /admin/jobs/counters`)
refreshes itself every 2 seconds in every open tab. The harness replays one
minute with one tab open: 30 polls, and one worker process that recovers stale
claims and surveys the queue depth every 5 seconds and runs the minute's jobs
(enqueue, claim, ack).

Fixture: 7 days of finished jobs at N a day, N / 5 scheduled jobs due over the
next 3 days, 16 running jobs, and 10 ready jobs (a queue that keeps up) or
10,000 (a backlog). 5% of the payloads are in TOAST. The last VACUUM was 8
hours ago.

## Cause

The fragment shows five totals. The route got them from
`JobAdminBackend::snapshot`, which also reads the first page of each of the five
lists: 5 of the 9 statements of a poll, 101 rows that nobody sees.

The ready list is the expensive one. The planner sees that most rows of
`autumn_jobs` have a `run_at` in the past (they are history), so it expects most
enqueued rows to be ready too. It walks a whole index over the enqueued rows and
drops the scheduled ones with a filter: 10,000 rows removed to return 10.

The route now calls `JobAdminBackend::counts`. The Postgres backend answers with
the 4 count statements of the snapshot, unchanged. The default of the trait
takes a snapshot, so every other backend does what it did.

## Result

`pg_stat_statements`, the whole minute. "Page reads" are the 5 list statements.

| N a day | ready | page reads, before | share | buffers, before | after | statements, before | after |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 10,000 | 10 | 37,616 | 32.2% | 116,704 | 79,087 (-32.2%) | 313 | 163 |
| 50,000 | 10 | 306,452 | 52.5% | 583,291 | 276,839 (-52.5%) | 397 | 247 |
| 250,000 | 10 | 1,523,205 | 30.3% | 5,021,435 | 3,498,230 (-30.3%) | 814 | 664 |
| 50,000 | 10,000 | 245,741 | 27.1% | 905,946 | 660,228 (-27.1%) | 397 | 247 |

Statements per poll: 9 before, 4 after. WAL bytes are equal within 4 bytes. No
statement wrote a temp block in any run. No index or schema change.

## Equivalence

The 4 count statements are the same text with the same binds, in the same order:

```
diff <(grep -v LIMIT poll-before.txt) <(python3 extract_sql.py /tmp/x && cat /tmp/x/poll.txt)
```

prints nothing. The Docker test
`pg_admin_counts_equal_the_snapshot_totals_and_read_no_job` compares the counts
with the totals of a snapshot: an empty table, more ready jobs than a page holds,
and finished jobs on both sides of the 24-hour and 7-day limits.

## Not done

- **A tighter filter on the ready list.** `run_at` is `NOT NULL`, so
  `run_at IS NULL OR run_at <= NOW()` could be `run_at <= NOW()`, an index
  condition. The list then reads 87 buffers instead of 12,475 on one build of
  the 50,000 / 10 fixture. After a fresh `ANALYZE` the gain falls to 59%, and
  with 10,000 ready jobs it is zero: the planner takes
  `idx_autumn_jobs_enqueued_dashboard` and filters again. A page load still
  runs that list once.
- **The totals.** The `COUNT(*)`s of completed (24 h) and failed (7 days) jobs
  are most of what is left. They must read those index entries, and the heap rows
  that no VACUUM has marked all-visible. A cached total would show stale counts,
  which is a product decision.
- **SQLite and Redis.** Their backends keep the default `counts`.
