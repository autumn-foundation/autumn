# Retention sweep: read each batch in index order

> **Changed later.** Every Postgres batch now finds its rows by `ctid`
> (`../retention-sweep-ctid`). Jobs no longer read in index order. New Ledger
> profiles replace the ones that "Ledger catalog" names. See
> [Jobs in heap order, and SQLite batches by rowid](#jobs-in-heap-order-and-sqlite-batches-by-rowid).
> Heap-order batches now start where the last batch stopped. See
> [Heap-order batches start at a block](#heap-order-batches-start-at-a-block)
> at the end.

Harness: `extract_sql.py` prints the Postgres SQL that `sweep_postgres` in
`crates/autumn-web/src/data_retention.rs` issues, read from the source (or from a file
given as its argument). `fixture.sql`, `run.sh <rows> [window_days]`,
`explain.sh <rows> [skip]`, `equivalence.sh <before-rev> <after-rev> [rows]`,
`catalog_record.py <dir>`.
Artifacts: `baseline-<rows>.txt` and `explain-before-1000000.txt` (the
baseline commit); `after-<rows>.txt`, `explain-after-1000000.txt`,
`equivalence.txt`; `trial-assignments-ordered-*.txt` (the negative result
below).

Reproduce: Postgres 16 with `pg_stat_statements` preloaded,
`shared_buffers = 2GB`, autovacuum off, the `crates/autumn-web/migrations` set applied to
the database, PG* env set. `run.sh 1000000` on the baseline commit and on the
change, then `explain.sh 1000000` on each, then
`equivalence.sh <baseline> <change> 1000000`.

`shared_buffers` matters. Postgres starts a sequential scan where the last one
on the table stopped (`synchronize_seqscans`) only when the table is larger
than a quarter of `shared_buffers`. With the 128 MB default, a 1M-row fixture
crosses that line and the problem below hides. A production server sized at
25% of RAM keeps a 1 GB table under the line from 16 GB of RAM up.

## Workload

`autumn db retention` and the framework retention task: one pass per
sweepable Postgres dataset. A pass resolves the cutoff on the database,
counts the stale rows, deletes them in batches of 500 (each batch its own
autocommit statement) until a batch deletes nothing or 1,000 batches ran, and
counts again. `run.sh` issues those statements in that order, as custom plans
(diesel-async prepares a raw `sql_query` as an unnamed statement on every
call).

Fixture, per table, at 100,000, 400,000 and 1,000,000 rows: 90 days of
history written in time order, so the oldest rows are at the front of the
heap, denser toward now (traffic grew 3x over the window). Ids are random
UUIDs. A 30-day window makes about 44% of each table stale. 5% of rows take
an `UPDATE` and `ANALYZE` runs without `VACUUM`, so there are dead tuples.

* `autumn_jobs`: 90% completed, 7% failed with a `last_error`, 3% discarded.
  5% carry a `unique_key`, one in five of those with the `ttl` window that the
  sweep keeps. 0.5% in flight. 48,742 heap blocks at 1M.
* `autumn_job_tracking`: a ~300 byte JSON record each. 52,517 blocks at 1M.
* `autumn_repository_commit_hooks`: 94% completed, 3% failed, 3%
  `after_hook_failed`, handler keys skewed 70/15/10/5. 24,160 blocks at 1M.
* `autumn_experiment_assignments`: 40 experiments, 30 archived (swept) and 10
  running, concluded or draft (kept), assignments skewed toward the
  low-numbered ones. 9,814 blocks at 1M.

## Profile

At 1M rows the batch `DELETE` is 99% of each pass's buffers (`autumn_jobs`:
13,055,441 of 13,152,931; the two counts are the rest). Buffers per batch grow
with the stale set at every size, which is the problem:

| rows | `autumn_jobs` | `autumn_job_tracking` | `autumn_repository_commit_hooks` |
|--:|--:|--:|--:|
| 100,000 | 3,800 | 3,901 | 2,685 |
| 400,000 | 7,457 | 7,887 | 5,002 |
| 1,000,000 | 14,802 | 16,253 | 8,627 |

## Plan

Before, batch 401 of the 1M `autumn_jobs` pass (`explain-before-1000000.txt`):

```
Delete on autumn_jobs                               Buffers: shared hit=12382
  ->  Nested Loop
        ->  HashAggregate
              ->  Subquery Scan on "ANY_subquery"
                    ->  Limit
                          ->  Seq Scan on autumn_jobs autumn_jobs_1   (actual rows=500)
                                Rows Removed by Filter: 2013          Buffers: shared hit=9882
        ->  Index Scan using autumn_jobs_pkey on autumn_jobs  (loops=500)  Buffers: shared hit=2000
```

After (`explain-after-1000000.txt`):

```
Delete on autumn_jobs                               Buffers: shared hit=7560
  ->  ...
                          ->  Index Scan Backward using idx_autumn_jobs_status_finished
                                on autumn_jobs autumn_jobs_1          (actual rows=500)
                                                                      Buffers: shared hit=5016
```

`autumn_job_tracking` batch 401: 13,559 buffers, of them 10,559 in a
`Seq Scan`, before; 3,734, of them 686 in an `Index Scan using
idx_autumn_job_tracking_updated_at`, after.

## Mechanism

The batch is
`DELETE … WHERE <predicate> AND id IN (SELECT id … WHERE <predicate> LIMIT 500)`.
The sub-select has no `ORDER BY`, so the planner reads it as a sequential
scan from block 0: it expects to find 500 matches in the first few pages, and
on a fresh table it would. But the stale rows are the old rows, at the front
of the heap, and the rows the earlier batches of the pass deleted are still
there as dead tuples: nothing vacuums between batches. Batch `k` reads every
page that batches `1..k-1` emptied before it finds a live stale row, so a pass
over `S` stale rows reads about `S²/1000/rows_per_page` pages. At 1M rows the
sub-selects of the `autumn_jobs` pass read 29,055,229 tuples
(`pg_stat_user_tables.seq_tup_read`) to delete 440,134.

Each of the three tables already has an index that serves the predicate,
added for this sweep in `20260831191622_retention_sweep_indexes` (and
`idx_autumn_jobs_status_finished` for jobs). Ordering the sub-select by that
index makes the planner walk it. A batch then steps over index entries of the
rows it deleted, not heap pages, and the first scan that passes a dead entry
marks it, so the next skips it without a heap fetch.

## Change

`sweep_order(dataset)` in `crates/autumn-web/src/data_retention.rs`, appended to the
sub-select as ` ORDER BY <order>`:

* `autumn_jobs`: `status DESC, finished_at`, `idx_autumn_jobs_status_finished
  (status, finished_at DESC)` read backward.
* `autumn_repository_commit_hooks`: `finished_at`, the partial
  `idx_autumn_commit_hooks_finished`.
* `autumn_job_tracking`: `updated_at`, `idx_autumn_job_tracking_updated_at`.
* `autumn_experiment_assignments`: none. See the negative result.

Oldest first in each, so a pass that stops at the 1,000-batch cap leaves the
youngest stale rows for the next tick. Before, it left whatever the heap order
left. No migration, no new index, no schema change.

## Measurement

Batch `DELETE`, one full pass, `pg_stat_statements` (`shared_blks_hit +
shared_blks_read`). `temp_blks_written` is 0 in every run, before and after.
Statement count is unchanged: the same number of batches at every size.

| rows | table | buffers before | buffers after | delta |
|--:|:--|--:|--:|--:|
| 100,000 | `autumn_jobs` | 342,020 | 294,011 | -14.0% |
| 100,000 | `autumn_job_tracking` | 351,092 | 245,288 | -30.1% |
| 100,000 | `autumn_repository_commit_hooks` | 244,293 | 244,293 | 0 (already an index scan) |
| 400,000 | `autumn_jobs` | 2,632,272 | 1,731,273 | -34.2% |
| 400,000 | `autumn_job_tracking` | 2,823,443 | 1,050,454 | -62.8% |
| 400,000 | `autumn_repository_commit_hooks` | 1,790,602 | 1,041,606 | -41.8% |
| 1,000,000 | `autumn_jobs` | 13,055,441 | 7,129,421 | -45.4% |
| 1,000,000 | `autumn_job_tracking` | 14,481,722 | 3,388,344 | -76.6% |
| 1,000,000 | `autumn_repository_commit_hooks` | 7,695,544 | 2,927,345 | -62.0% |

Tuples read by sequential scans over the pass, `pg_stat_user_tables` (the two
counts are sequential scans in both columns):

| 1,000,000 rows | `seq_tup_read` before | after |
|:--|--:|--:|
| `autumn_jobs` | 29,055,229 | 1,569,866 |
| `autumn_job_tracking` | 26,838,308 | 1,555,312 |
| `autumn_repository_commit_hooks` | 26,838,674 | 1,554,818 |

The plan shape changes at every size where the planner chose the sequential
scan, and buffers per batch stop growing with the stale set on
`autumn_job_tracking` (2,725 → 2,934 → 3,803) and
`autumn_repository_commit_hooks` (2,685 → 2,910 → 3,282). On `autumn_jobs`
they still grow (3,267 → 4,905 → 8,083), more slowly than before (3,800 →
7,457 → 14,802): the index returns the `ttl` unique jobs, the filter keeps
them, and each later batch fetches them from the heap again.

The buffer totals are stable between runs (`autumn_jobs` at 1M: 7,129,431 and
7,129,421 in two runs). WAL bytes are not: they are mostly full-page images,
whose count depends on where the checkpoints fall. The rows a pass deletes are
the same, so no WAL claim is made either way.

### Negative result: experiment assignments

The first version ordered `autumn_experiment_assignments` by `assigned_at`
too (`trial-assignments-ordered-*.txt`). It is worse at every size: 134,439 →
166,123 at 100k, 1,093,079 → 1,478,571 at 400k, 3,856,916 → 6,203,842 at 1M
(+61%). The `NOT EXISTS` keeps every assignment of a live experiment. In
`assigned_at` order those rows come back from the index on every batch, and
each one is a heap fetch, where the sequential scan reads them a page at a
time. That dataset keeps the planner's order, and its statement text (and
Ledger fingerprint) is unchanged.

## Equivalence

`equivalence.sh 307f0404 74470c05 1000000` (`equivalence.txt`). For each
revision it loads the fixture, adds the edge cases, runs one full pass of
every table with that revision's statements at one fixed cutoff, and hashes
the surviving rows of each table sorted by primary key. The two revisions
leave identical tables. Edge cases: 50 rows of each table exactly at the
cutoff (kept: the predicate is `<`) and 50 one microsecond before it (swept),
a terminal job and hook with a NULL `finished_at` (kept), a `ttl` unique job
(kept) beside a `running` one (swept) and one with a NULL window (kept, see
below), an old enqueued job and an old `pending_after_hook` hook (kept), and
old assignments of a deleted experiment (swept) and of a draft one (kept).
The fixture's clock is pinned for the check, so both loads are the same rows;
assignments hash by `(experiment, actor)`, because `TRUNCATE` does not restart
their id sequence.

A finding on the way, unchanged by this PR: a job with a `unique_key` and a
NULL `unique_window` is never swept. `NOT (unique_key IS NOT NULL AND
unique_window = 'ttl')` is `NOT (true AND NULL)`, which is NULL, so the
predicate never matches it. Both revisions keep that row. `job.rs` writes
both columns from one uniqueness setting, so only a row written another way
(by hand, or by an app's own SQL) is affected.

The set of rows a full pass deletes cannot change: the predicate is the same,
and the loop runs until a batch deletes nothing. Only which rows go in which
batch changes. The outer `DELETE` still re-checks the predicate, so a row
that stops qualifying after the sub-select survives as before. Isolation,
transactions and locks are unchanged: each batch is still one autocommit
statement that locks the rows it deletes.

## Write cost

None. No index is added, and no migration runs.

## Ledger catalog

The three changed statements have new fingerprints. Their profiles
(`docs/perf/ledger/queries/4708b378a4d4a0b1.toml`, `e781da630199fafb.toml`,
`7c6b620cb30dff6f.toml`) come from `catalog_record.py` and
`scripts/perf/ledger_catalog.py update`. The profiles of the replaced
statements are removed.

A later change replaced these three profiles. See `../retention-sweep-ctid`.

## Jobs in heap order, and SQLite batches by rowid

Harness: `ctid-variants.py`, `ctid-matrix.sh`, `ctid-summary.py`, `steady.sh`,
`sqlite-rowid-bench.py`. Artifacts are in `ctid/`.

### Change

`../retention-sweep-ctid` made each Postgres batch find its rows by `ctid`.
That is variant B below. This change adds two steps:

* Jobs stop reading in index order (variant C).
  `idx_autumn_jobs_status_finished` returns the `ttl` unique jobs that the
  filter keeps, and each batch fetches them again. Hooks and tracking records
  keep their index order.
* On SQLite, the batch is `rowid IN (SELECT rowid …)`. Before, `id IN` found
  each row again through the index of the text key.

These measurements were taken before the `ctid` change landed. They include
its variant, B, and the last release, R. `explain-pg11-ctid.txt` shows the
`Tid Scan` plan on Postgres 11.

### Variants

`ctid-variants.py` writes six variants of the source before both changes
(`1e9446f`):

| | finds rows by | index order for |
|:--|:--|:--|
| R (last release) | key | none |
| A (`1e9446f`, not released) | key | jobs, hooks, tracking |
| B (`../retention-sweep-ctid`) | `ctid` | jobs, hooks, tracking |
| **C (this change)** | `ctid` | hooks, tracking |
| D | `ctid` | none |
| E | key | hooks, tracking |

### Backlog pass

The fixture and pass of `run.sh`, 30-day window, Postgres 16, at two values
of `shared_buffers`. The table gives the buffers of the batch `DELETE` over
one full pass, from `pg_stat_statements`. Every variant runs the same number
of statements. The deleted rows differ by at most 2, because the fixture's
cutoff follows the clock. `temp_blks_written` is 0 everywhere.

A sequential scan of a table larger than `shared_buffers / 4` starts where
the last scan stopped (`synchronize_seqscans`). At 128 MB (4,096 pages) that
is true of every table at 1,000,000 rows. At 2 GB it is true of no table
here.

Only the jobs batch differs between B and C. Its buffers per pass:

| shared_buffers | rows | B | C (this change) | C against B |
|:--|--:|--:|--:|--:|
| 128 MB | 100,000 | 293,735 | 103,633 | −65% |
| 128 MB | 400,000 | 1,869,441 | 412,755 | −78% |
| 128 MB | 1,000,000 | 7,306,214 | 1,032,589 | −86% |
| 2 GB | 100,000 | 331,130 | 204,977 | −38% |
| 2 GB | 400,000 | 1,833,418 | 2,087,267 | +14% |
| 2 GB | 1,000,000 | 7,340,290 | 11,690,557 | +59% |

Against the last release, 1,000,000 rows:

| shared_buffers | table | R (release) | A (`1e9446f`) | C (this change) | C against R |
|:--|:--|--:|--:|--:|--:|
| 128 MB | `autumn_jobs` | 2,397,473 | 8,586,273 | 1,032,589 | −57% |
| 128 MB | `autumn_job_tracking` | 2,876,424 | 3,704,230 | 1,872,420 | −35% |
| 128 MB | `autumn_repository_commit_hooks` | 3,262,153 | 3,297,241 | 1,876,262 | −42% |
| 128 MB | `autumn_experiment_assignments` | 1,997,979 | 1,997,992 | 806,102 | −60% |
| 2 GB | `autumn_jobs` | 13,055,441 | 8,491,737 | 11,690,557 | −10% |
| 2 GB | `autumn_job_tracking` | 14,481,704 | 3,696,211 | 1,885,105 | −87% |
| 2 GB | `autumn_repository_commit_hooks` | 7,695,544 | 3,237,044 | 1,913,045 | −75% |
| 2 GB | `autumn_experiment_assignments` | 3,856,916 | 3,856,903 | 2,665,016 | −31% |

`ctid-summary.py ctid` prints every cell. C reads fewer buffers than R in
every cell.

### Steady tick

`steady.sh`: the pass after the backlog is gone. It sweeps the fixture at 30
days, runs `VACUUM ANALYZE`, moves the cutoff one hour, and measures that
pass. 1,000,000 rows. The results are the same at 128 MB and 2 GB:

| table | R | A | B | C |
|:--|--:|--:|--:|--:|
| `autumn_jobs` | 22,686 | 31,383 | 29,751 | 21,051 |
| `autumn_job_tracking` | 1,032 | 1,033 | 1,527 | 1,531 |
| `autumn_repository_commit_hooks` | 873 | 874 | 1,391 | 1,391 |
| `autumn_experiment_assignments` | 36,315 | 36,315 | 34,200 | 34,200 |

In a steady tick the stale rows are few and close together. For hooks and
tracking, the key form then plans a hash semi-join over a short index range
and does not probe the primary key. The `Tid Scan` reads one buffer per row.
That is about 500 more buffer hits per tick, with no extra reads.

### Why jobs have no index order

* In a steady tick, heap order reads fewer buffers than index order (21,051
  against 29,751 for B).
* In a backlog pass with synchronized scans, heap order reads 7 times fewer
  buffers than B (1,032,589 against 7,306,214 at 128 MB).
* In a backlog pass without synchronized scans, B reads fewer buffers at
  400,000 rows and more. At 100,000 rows and 2 GB, C reads fewer (204,977
  against 331,130). At 1,000,000 rows and 2 GB, C reads 4.35M more than B. That equals the
  steady-tick difference of about 500 hourly ticks.
* Index order deletes `failed` jobs before old `completed` ones. Heap order is
  near the order of insert, so a pass that stops at the cap leaves the newest
  stale rows.

Without synchronized scans, each batch reads from the first page again. The
cap stops the growth that comes from pages earlier batches emptied. It does
not stop the reads of pages that hold kept rows before the first stale row.
A cursor that each batch passes to the next one removes both. See
[Heap-order batches start at a block](#heap-order-batches-start-at-a-block).

### Concurrent updates

The `DELETE` checks the predicate again at delete time, as before. On
Postgres 16, a test session held two stale rows locked. It replayed one to
`enqueued` and updated the other. The batch waited. Then it kept the replayed
row and skipped the updated row, whose `ctid` had changed. The next batch
deleted the updated row. `a_job_replayed_while_a_batch_waits_on_it_survives`
in `framework_retention_pg.rs` tests this.

### SQLite

`sqlite-rowid-bench.py`: 400,000 jobs with a text key, half of them stale,
SQLite 3.53. Median of three passes (`ctid/sqlite-400000*.txt`):

| | `id IN` | `rowid IN` |
|:--|--:|--:|
| no `ANALYZE` | 24.7 s | 7.2 s (−71%) |
| after `ANALYZE` | 5.8 s | 5.1 s (−13%) |

### Equivalence

`equivalence.sh 1e9446f <this change> 1000000` (`equivalence-ctid.txt`). Both
revisions leave identical tables. The edge cases are those of the first
"Equivalence" section.

### Ledger catalog

The jobs batch has a new profile, `0d1389f5360a67ac`, from `catalog_record.py`
and `scripts/perf/ledger_catalog.py update`. It replaces `cd4b4da6e2411405`.
The other three batches keep the profiles of `../retention-sweep-ctid`. The SQLite
profiles come from a capture of `sqlite_framework_retention`:
`4c5860a0e4126c27`, `c6d552a579b343ce` and `e4a14c18a6e0de2e`. Their plans
find each row by `rowid`, not through `sqlite_autoindex_*`. The profiles of
the replaced statements are removed.

## Heap-order batches start at a block

Issue #3889. Harness: `batch-loop.sh` runs one batch loop for `run.sh`,
`steady.sh` and `equivalence.sh`. Artifacts are in `cursor/`.

### Change

Jobs and experiment assignments have no index order (`sweep_order` is
`None`). Each of their batches was one `DELETE` whose sub-select read from
block 0. Now a batch is two statements:

```sql
SELECT ctid::TEXT AS tid FROM <table> WHERE <predicate> AND ctid >= $3::tid LIMIT $2
DELETE FROM <table> WHERE <predicate> AND ctid = ANY(ARRAY(SELECT unnest($2::tid[])))
```

`$3` is the first tuple id of the start block. Postgres 14 and later can read
the `SELECT` with a Tid Range Scan, in block order. The `DELETE` reads its
tuple ids through a sub-select. With a plain `ANY($2::tid[])`, the planner
counts 500 tuple ids, and on a small table it plans a sequential scan for
each batch. The sub-select hides the count, so the planner uses a Tid Scan,
as it did for the one-statement batch. `next_start` in
`crates/autumn-web/src/data_retention/heap_cursor.rs` picks the next start:

* After a full `SELECT`, the next batch starts at the last block that the
  full `SELECT` selected.
* After a short or empty `SELECT`, the next batch starts a new lap at
  block 0. A synchronized scan can wrap. A concurrent update can move a row
  before the start. The next lap reads those rows.
* The pass ends only when a batch from block 0 deletes nothing. That is the
  stop rule from before, so a full pass deletes the same rows.

`verification/retention_heap_cursor.rs` is a copy of these rules with a
Verus spec and proofs. Hooks and tracking records keep their one-statement
batch in index order.

A batch with an empty `SELECT` sends no `DELETE`. A batch that only selects
also counts toward `SWEEP_MAX_BATCHES`.

### Rejected: one statement with `RETURNING`

`DELETE … RETURNING (ctid::text::point)[0]` gives the last block in one
statement. A `RETURNING` clause makes the delete fetch each deleted row once
more. At 1,000,000 rows the jobs pass then reads 1,418,766 buffers at both
values of `shared_buffers`. That is 37% more than before at 128 MB. The
client learns the last block from the `SELECT` instead.

### Backlog pass

`run.sh 1000000`, 30-day window, Postgres 16. Buffers of one full pass
(`SELECT` and `DELETE` together), from `pg_stat_statements`. Before is the
last commit without this change, `f5f78cc`:

| shared_buffers | table | before | after | delta |
|:--|:--|--:|--:|--:|
| 128 MB | `autumn_jobs` | 1,032,589 | 978,630 | −5% |
| 2 GB | `autumn_jobs` | 11,690,558 | 978,630 | −92% |
| 128 MB | `autumn_experiment_assignments` | 806,102 | 790,859 | −2% |
| 2 GB | `autumn_experiment_assignments` | 2,665,016 | 790,857 | −70% |

The jobs pass at 2 GB now reads what it reads at 128 MB. The result no
longer depends on `synchronize_seqscans`. The batch count is the same (882
and 770). The WAL of the jobs pass at 128 MB is the same: 25,370,231 bytes before
and after. Hooks and tracking records do not change. `temp_blks_written` is 0.

A checkpoint during a pass adds full-page images to the WAL. One 128 MB run
wrote 3 times the WAL for that reason. The artifact is from a run that
started after a `CHECKPOINT`. Run `CHECKPOINT` before `run.sh` to compare
WAL.

### Steady tick

`steady.sh 1000000`, 2 GB (`cursor/steady-*.txt`): the pass after the
backlog is gone, with the cutoff one hour later. Buffers of the pass:

| table | before | after |
|:--|--:|--:|
| `autumn_jobs` | 21,051 | 22,344 (+6%) |
| `autumn_experiment_assignments` | 34,217 | 34,473 (+1%) |

In a steady tick there are few stale jobs, and the planner reads the jobs
`SELECT` through `idx_autumn_jobs_status_finished`. Then `ctid >= $3` is
only a filter, and the first batch does not take the first rows in block
order. The second batch starts at the last block of the first. It finds no
stale rows after that block. A new lap from block 0 deletes the rest, and an
empty batch from block 0 ends the pass. So the jobs tick sends four
`SELECT`s and two `DELETE`s, not three `DELETE`s, and reads 1,293 more
buffers. The call counts are from `pg_stat_statements` per statement; the
artifact shows the highest count per table. The backlog pass at 2 GB saves
10,711,928 buffers. That is the extra cost of about 8,000 hourly ticks.
Hooks and tracking records change by less than 1%, which is run noise.

### Postgres 13 and older

There is no Tid Range Scan. `ctid >= $3::tid` is a filter on a sequential
scan, which reads from block 0 as before. A pass deletes the same rows. The
last lap reads the table once more.

### Equivalence

`equivalence.sh f5f78cc 4b96c31 1000000` (`cursor/equivalence.txt`). Both
revisions leave identical tables, with the edge cases of the first
"Equivalence" section.

One Docker test changes:
`a_row_rewritten_while_its_batch_waits_is_swept_by_the_next_lap` in
`framework_retention_pg.rs`. A concurrent update can move a row while its
batch waits. Before, that row stayed until the next run, and the pass
reported `truncated`. Now the short batch starts a new lap, and that lap
deletes the row in the same pass.
`a_pass_that_stops_at_the_batch_cap_reports_truncated` shows that a pass
that stops at the cap still reports `truncated`.

### Ledger catalog

The jobs and assignments batches have new profiles, from `catalog_record.py`
and `scripts/perf/ledger_catalog.py update`: `SELECT` `44635ac109c57b39` and
`64fff2acc01e5c23`, `DELETE` `1144050fbb49f382` and `a53fe4e8516656f1`. They
replace `0d1389f5360a67ac` and `7f68f4b8cfe82d9d`. The hooks and tracking
batches keep their profiles. Their site is now `run_postgres_batch`.
