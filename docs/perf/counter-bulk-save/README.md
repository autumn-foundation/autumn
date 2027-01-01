# Bulk save with a counter cache: one statement, not one for each parent

`repo.save_many(&rows)` on a model with `#[belongs_to(.., counter_cache)]`
raises the counter of each parent that the batch names. The deltas were added up
for each parent, but each parent then got its own `UPDATE`. A file of 1,000
comments on 991 posts by 975 users sent 1,966 of them, in one transaction that
holds the locks of all these rows. Now one `UPDATE` for each counter writes all
the parents. `update_many`, `upsert_many` and the CSV import use the same code.

## Workload and fixture

* Harness: `crates/autumn-web/tests/integration/counter_bulk_save_profile.rs`.
  It drives the generated repositories, not copied SQL.
* The fixture is `../counter-bulk-delete/fixture.sql`: a forum with 4k / 16k /
  64k posts, 2k / 8k / 32k users and 147k / 523k / 2.1M comments, 40 tenants of
  skewed size, 5% dead tuples. A post and a user each count their comments.
* 2,000 actions: 75.5% open a post with its newest 20 comments, 22% write one
  comment, 1.5% import 10, 100 or 1,000 comments with `save_many`, 1% move 10 to
  100 comments to another post with `update_many`. The mix is an assumption.
  Imported comments are skewed to the low post ids.
* Then one `save_many` of 1, 10, 100 and 1,000 comments, without and with
  `counter_cache_tenant`. One row in 50 names a tenant that its post is not in.

Postgres 16, `pg_stat_statements.track = all`, autovacuum off. Buffers are
`shared_blks_hit + shared_blks_read`. The harness leaves its own statements out.

## Profile before (`baseline.txt`, 64k posts)

| statement | calls | % of calls | buffers | % of buffers |
|:--|--:|--:|--:|--:|
| **counter `UPDATE` of `cb_posts`** | 24,440 | **44.4%** | 201,369 | 22.1% |
| **counter `UPDATE` of `cb_users`** | 23,062 | **41.9%** | 152,454 | 16.8% |
| `INSERT` of 1,000 comments | 22 | 0.0% | 427,069 | 47.0% |
| newest comments of a post | 1,485 | 2.7% | 54,174 | 6.0% |
| everything else | 6,086 | 11.0% | 74,426 | 8.2% |

## Results

The whole workload:

| posts | statements | buffers | WAL records | WAL bytes |
|--:|--:|--:|--:|--:|
| 4k | 46,428 → 8,600 (**−81.5%**) | 774,096 → 831,571 (+7.4%) | +20.4% | +4.4% |
| 16k | 53,043 → 8,600 (**−83.8%**) | 867,393 → 1,032,777 (+19.1%) | +18.8% | +1.5% |
| 64k | 55,095 → 8,600 (**−84.4%**) | 909,492 → 1,086,907 (+19.5%) | +16.6% | +0.7% |

One `save_many` at 64k posts:

| rows | statements | buffers | statements, tenant | buffers, tenant |
|--:|--:|--:|--:|--:|
| 1 | 7 → 7 | 31 → 31 | 6 → 6 | 31 → 31 |
| 10 | 24 → 6 | 322 → 403 | 24 → 6 | 342 → 426 |
| 100 | 204 → 6 | 3,360 → 4,170 | 204 → 6 | 3,375 → 4,175 |
| 1,000 | 1,970 → 6 | 33,271 → 41,203 | 1,972 → 6 | 32,271 → 37,640 |

A single `save`, and a batch with one parent, send the same statement as before.
Temp blocks are 0 in all runs.

## The cost: more buffers

The new statement reads each parent twice. It first locks the parents in primary
key order, then the `UPDATE` finds them again. That is 4 to 5 more buffers, all
already in cache, and one more WAL record for each parent. In return each parent
saves a round trip while the transaction holds row locks.

The lock step must stay. Without it the join can visit the parents in any order,
and two imports with posts in common could deadlock. Joining the second time on
the row's `ctid` would save the index probe, but it is wrong: when another
transaction changed the row while the lock waited, the new `ctid` is not in the
statement's snapshot, and the increment is lost.

`explain.txt` has the plans at 32k users. The statement stays prepared, and its
plan for unknown values probes the primary key once for each parent and step, so
it does not depend on the size of the table.

## Equivalence

* The harness hashes the posts, the users and the comments at the end, and every
  page read on the way. All hashes in `baseline.txt` and `after.txt` are the
  same, and after the workload no counter differs from its real count. (The
  counters that differ at the very end are those of the rows with a wrong tenant.)
* `equivalence.sql` applies the same random deltas parent by parent and as one
  batch: 1,000 batches, with and without a tenant check, with parents that are
  not there, NULL tenants, NULL counters and parents named for two tenants. No
  row differs, and both write the same number of rows (`equivalence.txt`).
* Tests in `model_counter_cache.rs`: `a_bulk_save_moves_every_parent_in_one_statement`
  and `a_tenant_scoped_bulk_save_is_one_statement_too` fail on the old code (300
  and 400 statements). `concurrent_bulk_saves_with_common_parents_lose_nothing`
  saves 20 batches over the same 400 posts from five tasks, in opposite orders.
* Locks: the same parent rows, in the same mode (`NO KEY UPDATE`) and the same
  order. Two counters on one parent table still go out parent by parent.

## Not changed

* SQLite still sends one `UPDATE` for each parent. It has no round trip.
* A tenant field of another type than `String` or an integer, such as
  `TenantId`, still costs one `UPDATE` for each child, because the model macro
  does not read it as text: 2,004 statements for 1,000 rows.

## Reproduce

```bash
export COUNTER_SAVE_PROFILE_DATABASE_URL=postgres://…   # Postgres 16, pg_stat_statements preloaded
cargo test -p autumn-web --features test-support --test integration_tests \
  counter_bulk_save_profile -- --ignored --nocapture
psql "$COUNTER_SAVE_PROFILE_DATABASE_URL" -X -f docs/perf/counter-bulk-save/explain.sql
createdb eq && psql eq -X -f docs/perf/counter-bulk-save/equivalence.sql
```

For the baseline, run the same on the first commit of this change.
