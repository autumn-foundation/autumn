# Derivation backfill: compute each parent's ground truth once

Harness: `gen_workload.py` writes the SQL `autumn_web::derivation::run_backfill`
sends, statement for statement: per batch one transaction that locks the
state row, pages 1,000 parent ids after the checkpoint, locks those parents,
runs the repair `UPDATE`, and advances the checkpoint. The statement texts
are the ones `crates/autumn-web/src/derivation.rs` and
`crates/autumn-web/src/counter_cache.rs` format. `run.sh <mode> [posts]`
clones a seeded fixture, sweeps two derivations, then re-sweeps them, and
prints `report.sql` after each phase plus an md5 of every parent's two
values. `explain.sh <mode> [posts]` plans one repair `UPDATE` on a drifted
page and on a healthy one. `twice` is the shipped statement, `once` is the
change.

The two derivations, as an app would declare them on `Comment`:

```rust
#[derivation(Post, column = "published_comment_count", filter = published)]
#[derivation(Post, column = "visible_score", transform = sum(score), filter = published && score > 0)]
```

## Fixture (`fixture.sql`, seeded)

`posts` parents with 10 comments each on average. `post_id = posts *
u^2.2`, so old posts collect most comments (1M posts: max 18,120 on one,
median 7, 0.3% have none). Comments are in creation order on
the heap, not clustered by post. 85% published, score in [-5, 20] skewed
low, body 32–192 bytes. Then 4% of comments and 2% of posts (with their
comments) are deleted, leaving dead tuples (comments: 595,867 dead to 9,399,844 live at 1M) and
id gaps. `comments(post_id)`
is indexed, as a `belongs_to` foreign key is. `ANALYZE` only, no `VACUUM`.

The columns hold what the migration that adopted the derivations left:
`published_comment_count BIGINT NOT NULL DEFAULT 0`, `visible_score BIGINT`
(NULL). So on the first sweep every parent with a published comment drifts
on the count, and every parent drifts on the sum.

Sizes: 20,000 / 200,000 / 1,000,000 posts before the deletes (19,600 / 196,000 / 980,000
parents left; 9.41M comments at 1M).

## Profile (baseline, 200,000 posts, adoption sweep)

| statement | calls | % calls | buffers | % buffers |
| --- | ---: | ---: | ---: | ---: |
| **repair `UPDATE`** (both derivations) | **392** | **14.2** | **14,536,814** | **87.6** |
| parent lock (`SELECT … FOR UPDATE`) | 392 | 14.2 | 1,676,147 | 10.1 |
| page (`WHERE id > $1 ORDER BY id LIMIT`) | 394 | 14.3 | 374,922 | 2.3 |
| state row lock, checkpoint, enqueue, complete | 1,581 | 57.3 | 1,995 | 0.0 |

No temp blocks at any size. The parent lock and the page are inherent.

## Mechanism

The repair `UPDATE` wrote the ground truth twice, once to assign and once
to skip a healthy parent:

```sql
UPDATE posts SET c = (SELECT agg FROM comments … = posts.id)
WHERE posts.id IN (…) AND posts.c IS DISTINCT FROM (SELECT agg FROM comments … = posts.id)
```

Postgres plans each as its own sub-plan (`explain-before-200000.txt`:
`SubPlan 1`, `SubPlan 2`). A healthy parent fails the `WHERE` and runs one.
A drifted parent runs both, so it reads its comments twice. On a derivation
adopted over existing rows almost every parent drifts.

The change computes the ground truth once per id, in a derived table over
`unnest(ARRAY[ids])`, and both the comparison and the assignment read that
value. `OFFSET 0` keeps the planner from pulling the derived table up,
which puts the aggregate back in both clauses (tried at 20k: comment `idx_scan`
unchanged without it). Two other shapes were measured at 200k and dropped:

| shape | adoption buffers | re-sweep buffers |
| --- | ---: | ---: |
| shipped (`twice`) | 16,589,878 | 8,290,700 |
| derived table over `posts` | 18,475,207 (+11.4%) | 11,121,755 (+34.1%) |
| derived table over `unnest`, no outer `IN` | 11,851,740 (−28.6%) | 8,660,364 (+4.5%) |
| derived table over `unnest`, outer `IN` (`once`) | 11,503,112 (−30.7%) | 8,290,680 (0.0%) |

Over `posts`, the planner hash-joins against a sequential scan of `posts`
per batch. Without the outer `IN`, each parent is a separate `posts_pkey`
probe instead of one index scan over the list.

Tenant-scoped views keep the inline form: their ground truth reads the
parent's tenant column, which an id list does not carry. SQLite keeps it
too (no `unnest`).

## Measurement (pg_stat_statements, same fixture, same session)

Adoption sweep (columns at their migration defaults):

| posts | repair `UPDATE` buffers before → after | Δ | all statements before → after | Δ |
| ---: | ---: | ---: | ---: | ---: |
| 20,000 | 1,295,889 → 826,684 | −36.2% | 1,462,652 → 993,447 | −32.1% |
| 200,000 | 14,536,814 → 9,450,048 | −35.0% | 16,589,878 → 11,503,112 | −30.7% |
| 1,000,000 | 73,830,069 → 47,824,023 | −35.2% | 84,096,446 → 58,090,400 | −30.9% |

Rows read at the child scan (`pg_stat_user_tables.comments`):

| posts | `idx_scan` before → after | `idx_tup_fetch` before → after |
| ---: | ---: | ---: |
| 20,000 | 78,277 → 39,200 | 751,774 → 375,940 (−50.0%) |
| 200,000 | 782,570 → 392,000 | 7,523,946 → 3,762,526 (−50.0%) |
| 1,000,000 | 3,912,831 → 1,960,000 | 37,621,464 → 18,813,484 (−50.0%) |

Re-sweep of the healthy table: repair `UPDATE` buffers 6,293,960 → 6,293,952
(200k) and 32,040,734 → 32,040,688 (1M), unchanged. Statement count is
unchanged (one `UPDATE` per batch). WAL from `pg_current_wal_lsn()`:
153,132,600 → 153,131,440 bytes (200k adoption), unchanged, since the same
rows are written. Temp blocks: 0 before and after.

One drifted page (`explain-*-200000.txt`, 1,000 parents after the median
id): 30,099 → 20,524 buffers. Healthy page: 15,528 → 15,528.

## Equivalence

Every run ends with an md5 of `SELECT id, published_comment_count,
visible_score FROM posts ORDER BY id`. Before and after match at all three
sizes (`2d19a2fa…`, `2ae24c9d…`, `00768e9d…`). The fixture covers parents
with no comments (count 0, sum NULL → 0), parents whose comments are all
filtered out, negative and zero scores, and deleted comments. The
statement still writes only rows that are `IS DISTINCT FROM` the ground
truth (`n_tup_upd` 390,570 before and after at 200k; 0 on the re-sweep).
Isolation is unchanged: the parents are locked by the preceding
`SELECT … FOR UPDATE` in the same transaction, and the ground truth reads
the `UPDATE`'s own snapshot, as before.

## Reproduce

Postgres 16 with `pg_stat_statements` preloaded and autovacuum off,
`PGHOST`/`PGUSER` set, then:

```sh
docs/perf/derivation-backfill/run.sh twice 200000   # baseline-200000.txt
docs/perf/derivation-backfill/run.sh once 200000    # after-200000.txt
docs/perf/derivation-backfill/explain.sh twice 200000
```

`run.sh` builds `ledger_derivation_backfill_<posts>_template` on first use
(about a minute at 200k, five at 1M) and clones it for every run.
