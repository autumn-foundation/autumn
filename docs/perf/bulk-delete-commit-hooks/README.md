# `delete_many` with commit hooks: one enqueue for a batch, not for a row

`delete_many` on a repository with `commit_hooks = true` queues an
`after_delete_commit` hook for each deleted row. It sent one `INSERT` for each
hook, inside the delete transaction. It now sends one `INSERT ... SELECT FROM
UNNEST(...)` for each 1,000 rows, as `save_many` and `update_many` do.

## Workload and fixture

* Harness: `crates/autumn-web/tests/integration/bulk_delete_commit_hooks_profile.rs`.
  It drives the generated repository, not copied SQL.
* `fixture.sql`: a comment table with 400k / 1M / 3M rows. 10% are flagged and
  spread over the heap. Posts are skewed, 40% of the e-mail addresses are NULL,
  bodies are 32 to about 1,000 bytes, 5% dead tuples. The hook queue holds a
  week of finished hooks (a fifth of the comments).
* 600 actions: 45% post a comment, 30% edit one, 25% clear a batch of the
  moderation queue with `delete_many`. Batches are 5 to 50 rows (75%), 51 to
  250 (20%) and 1,000 to 2,000 (5%). 27,550 rows are deleted in 146 calls.
  Every queued hook runs after each action, as an app's hook worker does.

Postgres 16, `pg_stat_statements.track = all`, autovacuum off. Buffers are
`shared_blks_hit + shared_blks_read`. The harness leaves its own statements out.

## Profile before (`baseline.txt`)

1M comments. The other sizes give the same shares to within a point.

| statement | calls | % of calls | buffers | % of buffers |
|:--|--:|--:|--:|--:|
| worker: claim a hook | 29,154 | 32.8% | 800,919 | 45.3% |
| worker: finish a hook | 28,002 | 31.5% | 321,356 | 18.2% |
| **`delete_many`: queue one hook** | **27,550** | **31.0%** | **340,432** | **19.2%** |
| `delete_many`: load the rows | 159 | 0.2% | 125,447 | 7.1% |
| `delete_many`: delete the rows | 159 | 0.2% | 123,351 | 7.0% |
| everything else | 3,934 | 4.4% | 58,289 | 3.3% |

The worker's statements run in the background. The enqueue runs in the request,
while the transaction holds the row locks of the whole batch. It is 97% of the
statements that `delete_many` sends.

## Results

One `delete_many`, without the worker's statements (1M comments):

| rows | statements | buffers | WAL records |
|--:|--:|--:|--:|
| 1 | 7 → 7 | 22 → 22 | 8 → 8 |
| 10 | 15 → 6 | 261 → 260 | 75 → 75 |
| 100 | 105 → 6 | 2,334 → 2,346 | 734 → 734 |
| 1,000 | 1,005 → 6 | 23,004 → 23,099 | 7,337 → 7,344 |
| 5,000 | 5,015 → 18 | 114,854 → 114,909 | 36,937 → 36,911 |

The 1-row call counts one statement more than its own six, in both forms. The
400k and 3M fixtures give the same statement counts.

The whole workload, hook worker included:

| comments | statements | buffers | WAL records |
|--:|--:|--:|--:|
| 400k | 88,946 → 61,555 (−30.8%) | 1,799,784 → 1,805,008 (+0.3%) | 441,316 → 441,415 |
| 1M | 88,958 → 61,567 (−30.8%) | 1,769,794 → 1,770,928 (+0.1%) | 441,075 → 440,728 |
| 3M | 88,958 → 61,567 (−30.8%) | 1,762,988 → 1,765,148 (+0.1%) | 440,649 → 441,152 |

The enqueue itself goes from 27,550 calls to 159. The gain is statements and
round trips only: a queued row costs the same 12.4 buffers and 5.1 WAL records
in both forms. Temp blocks are 0 in all runs. `explain-before.txt` and
`explain-after.txt` hold the plans: a `Result` that inserts 1 row, and a
`Function Scan` that inserts 1,000.

## Equivalence

* The harness hashes the comments left and every hook that ran, with the hook's
  record. All hashes in `baseline.txt` and `after.txt` are the same: 34,111
  hooks at 400k, 34,113 at 1M and at 3M.
* The id of an idempotent hook has the same inputs in the same order, so a
  retried request still queues each hook once
  (`batch_enqueue_keeps_the_ids_of_the_single_row_enqueue`).
* The rows are queued in the same transaction, after the `before_delete` hooks
  of their batch and before the hooks of cascaded children. A veto rolls back
  the whole delete, as before.
* `run_at` and `enqueued_at` are the transaction time in both forms, so the
  claim order is the same.
* The enqueue keeps its prepared statement, as the single-row one does. It has
  one plan: a function scan and a primary-key conflict check.

SQLite has no array binds, so it still sends one `INSERT` for each row.

## What is left

* `save_many` and `update_many` stage their hooks in one statement, but then
  send two `UPDATE`s for each row after its `after_create` or `after_update`
  hook. That records each hook's outcome before the next one runs, so to batch
  it changes what a crash loses.
* A `dependent(..., on_delete = destroy)` child with commit hooks still queues
  one row at a time. That cascade also reloads and deletes each child alone.
* The worker takes one hook at a time and at most 32 for each 250 ms tick, so a
  2,000-row delete takes some 15 s to run its hooks in one process.

## Reproduce

```bash
export BULK_DELETE_PROFILE_DATABASE_URL=postgres://…   # Postgres 16, pg_stat_statements preloaded
cargo test -p autumn-web --features test-support --test integration_tests \
  bulk_delete_commit_hooks_profile -- --ignored --nocapture
psql "$BULK_DELETE_PROFILE_DATABASE_URL" -f docs/perf/bulk-delete-commit-hooks/explain-after.sql
```

For the baseline, run the same on the first commit of this change.
