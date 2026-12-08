# Derivation backfill (baseline)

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

## Hypothesis

The repair `UPDATE` (`counter_cache::recompute_update_sql`) writes the
ground truth in `SET` and again in the `IS DISTINCT FROM` guard. Postgres
plans each as its own sub-plan (`explain-before-200000.txt`), so a parent
that needs a repair reads its children twice: 782,570 `comments` index
scans for 392,000 parent repairs at 200k. Computing it once per parent
should cut the repair `UPDATE`'s buffers by about a third on an adoption
sweep and leave a healthy re-sweep unchanged.

## Reproduce

Postgres 16 with `pg_stat_statements` preloaded and autovacuum off,
`PGHOST`/`PGUSER` set, then `run.sh twice 200000` (and 20000, 1000000) and
`explain.sh twice 200000`.
