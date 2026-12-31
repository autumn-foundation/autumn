# A `destroy` cascade into a soft-delete child: one write for each 1,000 rows

`dependent(..., on_delete = destroy)` on a soft-delete child model read and wrote
each child alone: two statements for each comment of a deleted post. It now
writes 1,000 children in one statement when nothing needs the child's record.

## Workload and fixture

* Harness: `crates/autumn-web/tests/integration/soft_delete_cascade_profile.rs`.
  It drives the generated repositories, not copied SQL.
* `fixture.sql`: a forum with 10k / 40k / 160k posts and 331k / 1.3M / 5.3M
  comments. The comments for each post are skewed (40% of the posts have 0 to 3,
  1% have 201 to 2,000), 4% are already deleted, 30% have no author, and 5% are
  dead tuples.
* 4,000 actions: 70% open a post with its newest 20 comments, 23% write a
  comment, 3% publish a post, 2.5% remove one comment, 1.5% delete a post. The
  mix is an assumption.
* Then one delete of a post with 10, 100, 1,000 and 5,000 comments, with a parent
  that is soft-deleted and with one that is deleted for good.

Postgres 16, autovacuum off. Buffers are `shared_blks_hit + shared_blks_read`
from `pg_stat_statements`. The harness leaves its own statements out.

## Profile before (`baseline.txt`, 160k posts)

| statement | calls | % of calls | buffers | % of buffers |
|:--|--:|--:|--:|--:|
| newest comments of a post | 2,900 | 16.9% | 109,498 | 64.2% |
| **soft-delete one comment** | 1,907 | **11.1%** | 17,654 | **10.4%** |
| **read one comment `FOR UPDATE`** | 1,820 | **10.6%** | 9,189 | **5.4%** |
| find a post | 4,000 | 23.3% | 16,002 | 9.4% |
| write a comment | 929 | 5.4% | 12,364 | 7.3% |

65 deleted posts send 1,820 of the 1,907 writes and all 1,820 reads: 21.2% of the
statements come from 1.5% of the actions. The first row is the page itself.

## Results

The whole workload:

| posts | statements | buffers |
|--:|--:|--:|
| 10k | 16,312 → 13,596 (−16.7%) | 156,740 → 149,787 (−4.4%) |
| 40k | 16,886 → 13,602 (−19.4%) | 161,714 → 153,387 (−5.1%) |
| 160k | 17,178 → 13,597 (−20.8%) | 170,504 → 161,557 (−5.2%) |

One delete of a post, at 160k posts:

| comments | parent | statements | buffers | WAL records |
|--:|:--|--:|--:|--:|
| 10 | soft | 28 → 8 | 188 → 138 | 40 → 40 |
| 100 | soft | 206 → 7 | 1,703 → 1,233 | 378 → 369 |
| 1,000 | soft | 2,006 → 7 | 17,128 → 12,633 | 3,626 → 3,621 |
| 5,000 | soft | 10,007 → 11 | 81,083 → 57,991 | 16,767 → 16,662 |
| 1,000 | hard | 2,006 → 7 | 14,819 → 10,024 | 2,872 → 2,867 |
| 5,000 | hard | 10,008 → 11 | 68,846 → 45,053 | 13,709 → 13,722 |

The statements no longer follow the number of comments, except for one write for
each 1,000. The buffers saved are the reads: Postgres still finds each row by its
primary key, so the write itself costs about the same. WAL is the same within
0.1% for the workload. Temp blocks are 0 in all runs.

`explain-before.txt` and `explain-after.txt` hold the plans of one post with
about 1,000 comments. `id = ANY (…)` is one index scan with 1,000 rows, in place
of 1,000 scans with one row each.

## Equivalence

* The harness hashes both tables and every page read. All hashes in
  `baseline.txt` and `after.txt` are the same.
* `soft_delete_cascade_batch.rs` runs the same deletes with the batched cascade
  and with the per-row one, which a hook that does nothing keeps in use. It
  compares every row, `deleted_at` state and counter. The child has two foreign
  keys to the post, so one delete can reach a row twice, NULL keys, a counter
  cache on its user, one on its own table, and rows that were deleted before. It
  runs soft and hard parents, `delete_by_id` and `delete_many`, and 2,500
  comments on one post. On the old code it fails: 2,122 writes, not 3.
* `sqlite_dependent_destroy.rs` runs 2,500 comments on SQLite.
* Locks: the ids are read `FOR UPDATE` in id order, as before, and in the same
  transaction as the writes.
* One visible difference: the rows of one cascade now share one `deleted_at`.
  Before, each row had its own clock reading.

## When the cascade stays per row

A child with hooks, versioning, a ledger, broadcasts, `position(...)` or
dependents of its own needs each record, or one row at a time.

## Reproduce

```bash
export SOFT_CASCADE_PROFILE_DATABASE_URL=postgres://…   # Postgres 16, pg_stat_statements preloaded
cargo test -p autumn-web --features test-support --test integration_tests \
  soft_delete_cascade_profile -- --ignored --nocapture
psql "$SOFT_CASCADE_PROFILE_DATABASE_URL" -f docs/perf/soft-delete-cascade/explain-after.sql
```

For the baseline, run the same on the first commit of this change.
