# Bulk delete with a counter cache: read the batch, not the parent table

`repo.delete_many(&ids)` on a model with `#[belongs_to(.., counter_cache)]`
lowers each parent's counter in one `UPDATE`. That statement ran a sub-select
for every row of the parent table, and each run read all the children of that
row. It now counts the batch first, then finds the parents by primary key.

## Workload and fixture

* Harness: `crates/autumn-web/tests/integration/counter_bulk_delete_profile.rs`.
  It drives the generated repositories, not copied SQL.
* `fixture.sql`: a forum with 4k / 16k / 64k posts, 2k / 8k / 32k users and
  147k / 523k / 2.1M comments. A post and a user each count their comments. The
  comments for each post and each user are skewed.
* 2,000 actions: 75% open a post with its newest 20 comments, 22% write a
  comment, 1.5% remove one, 1% remove 10 to 100 comments with `delete_many`, 0.5%
  delete a post, whose comments go with it. The mix is an assumption. The bulk
  removals are 29 to 31 of the 2,000 actions, and the cost was 99% theirs.
* Then one `delete_many` of 1, 10, 100 and 1,000 comments, without and with
  `counter_cache_tenant`.

Postgres 16, `pg_stat_statements.track = all`, autovacuum off. Buffers are
`shared_blks_hit + shared_blks_read`. The harness leaves its own statements out.

## Profile before (`baseline.txt`, 64k posts)

| statement | calls | buffers | % of buffers |
|:--|--:|--:|--:|
| **bulk decrement of `cb_posts`** | 29 | 273,334,763 | **69.8%** |
| **bulk decrement of `cb_users`** | 29 | 117,750,894 | **30.1%** |
| newest comments of a post | 1,515 | 59,273 | 0.0% |
| the same two, a batch of one comment | 2 | 395,185 | 0.1% |
| everything else | 7,074 | 37,709 | 0.0% |

`explain-before.txt` shows why. The `IN` list named the parent row
(`c.author_id = cb_users.id`), so Postgres could not run it once: `SubPlan 2` has
`loops=32000`, one for each user, and drops 65 comments in each loop.

## Results

The whole workload:

| posts | comments | buffers | the two decrements |
|--:|--:|--:|--:|
| 4k | 147k | 11,277,241 → 112,782 (−99.0%) | 11,192,057 → 27,601 |
| 16k | 523k | 61,368,577 → 124,324 (−99.8%) | 61,283,666 → 39,399 |
| 64k | 2.1M | 391,577,824 → 141,151 (−99.96%) | 391,480,842 → 44,165 |

One `delete_many`, buffers of the call:

| ids | 4k posts | 16k posts | 64k posts | 64k posts, tenant |
|--:|--:|--:|--:|--:|
| 1 | 18,699 → 34 | 98,784 → 45 | 395,178 → 42 | 395,178 → 48 |
| 10 | 180,769 → 342 | 962,929 → 388 | 3,851,353 → 427 | 3,851,366 → 509 |
| 100 | 333,075 → 2,743 | 1,196,308 → 3,712 | 4,742,787 → 4,261 | 4,759,552 → 4,875 |
| 1,000 | 376,011 → 22,773 | 1,303,356 → 34,671 | 4,988,176 → 38,109 | 4,958,509 → 45,106 |

The cost now follows the batch. Before, it followed the parent table.
The number of statements is the same. Temp blocks are 0 in all runs.

The row locks cost one WAL record for each parent: 609 → 778 records (+28%) and
550,128 → 560,606 bytes (+2%) for 100 ids at 64k posts. The WAL totals of the
workload are not comparable: the old full scan also pruned pages that other
statements prune now, and most of those bytes are full-page images.

## Equivalence

* The harness hashes the posts, the users and the comments left, and every page
  read on the way. All hashes in `baseline.txt` and `after.txt` are the same, and
  no counter differs from its real count.
* `equivalence.sql` runs both statements on the same random rows and compares
  every parent: 1,500 batches over five shapes (count, soft delete, filtered sum
  on NULL counters, tenant check with NULL tenants, a table that counts itself).
  The data has children with no parent, with a parent that is not there, and ids
  that name no row. No row differs, and both write the same number of rows
  (`equivalence.txt`).
* `a_bulk_decrement_reads_only_the_batch` (`model_counter_cache.rs`) fails on the
  old statement: 2,007 child rows read for 4 ids.
* Locks: the same parent rows are locked in the same mode (`NO KEY UPDATE`), now
  in primary key order. The old order was the order of the scan.
  `concurrent_bulk_deletes_with_common_parents_lose_nothing` runs five
  overlapping batches at once.

SQLite had the same shape. Its list of parents no longer names the parent row,
except for the tenant check, which runs on the parents that the list found. Its
plan goes from `SCAN sd_posts` to `SEARCH sd_posts USING INTEGER PRIMARY KEY`.

## Reproduce

```bash
export COUNTER_BULK_PROFILE_DATABASE_URL=postgres://…   # Postgres 16, pg_stat_statements preloaded
cargo test -p autumn-web --features test-support --test integration_tests \
  counter_bulk_delete_profile -- --ignored --nocapture
psql "$COUNTER_BULK_PROFILE_DATABASE_URL" -f docs/perf/counter-bulk-delete/explain-after.sql
createdb eq && psql eq -f docs/perf/counter-bulk-delete/equivalence.sql
```

For the baseline, run the same on the first commit of this change.
