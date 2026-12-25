# `cursor_page`: start at the cursor

`#[repository(cursor_key = ..., cursor_key_type = ...)]` generates
`cursor_page`, the keyset page read behind feeds and cursor-mode REST lists.
Its filter was `key < $1 OR (key = $2 AND id < $3)`. Postgres cannot make an
index range of an `OR`, so it walked the index from its first entry and
filtered out every row before the cursor. The filter is now the equal row
comparison `(key, id) < ($1, $2)`, which is an index range.

## Workload and fixture

* Harness: `crates/autumn-web/tests/integration/cursor_page_profile.rs`. It
  drives the generated repositories, not copied SQL.
* `fixture.sql`: the posts of a social app at 50k / 200k / 800k rows, with an
  index for each of two feeds, `(created_at, id)` and `(like_count, id)`. 52%
  of the posts have no like, so that key is one long tie. A tenth of the rows
  are imports of 500 rows with one old timestamp. 4% are soft-deleted, 5% dead
  tuples, 12% of the bodies NULL.
* 460 readers: three quarters scroll the newest feed, one quarter the
  most-liked feed, 20 posts a page. Each page leads to the next one 70% of the
  time, and one reader in ten scrolls 50 pages. They open posts and write
  posts. Then one API client pulls the latest 20,000 posts, 100 at a time.

Postgres 16, `pg_stat_statements`, autovacuum off. Buffers are
`shared_blks_hit + shared_blks_read`.

## Profile before (`baseline.txt`)

The two statements that carry a cursor are the top two entries by buffers:

| posts | newest feed | most-liked feed | both | calls |
|--:|--:|--:|--:|--:|
| 50k | 65.7% | 33.4% | 99.1% | 24% |
| 200k | 66.5% | 32.5% | 99.0% | 24% |
| 800k | 66.1% | 32.9% | 99.0% | 24% |

The rest of the calls are the pool's `SELECT 1` and `SET statement_timeout`
(67%), first pages, posts opened and posts written.

## Results

| posts | | before | after | |
|--:|:--|--:|--:|--:|
| 50k | readers | 582,364 | 65,651 | −88.7% |
| | readers and API client | 1,056,373 | 77,502 | −92.7% |
| 200k | readers | 576,722 | 71,126 | −87.7% |
| | readers and API client | 1,075,707 | 83,489 | −92.2% |
| 800k | readers | 572,618 | 74,544 | −87.0% |
| | readers and API client | 1,056,816 | 89,172 | −91.6% |

Statement counts, disk reads and temp blocks (0) are unchanged. No index is
added and no write changes.

One page of 20, by the number of rows before it (warm):

| posts | rows before | newest feed | most-liked feed |
|--:|--:|--:|--:|
| 50k | 500 | 126 → 18 | 560 → 26 |
| | 5,000 | 1,167 → 15 | 5,217 → 34 |
| | 25,000 | 5,827 → 9 | 21,204 → 7 |
| 200k | 2,000 | 484 → 16 | 2,112 → 28 |
| | 20,000 | 4,912 → 18 | 20,729 → 37 |
| | 100,000 | 24,355 → 13 | 84,802 → 22 |
| 800k | 8,000 | 1,903 → 23 | 8,362 → 28 |
| | 80,000 | 19,202 → 14 | 82,942 → 37 |
| | 400,000 | 96,300 → 16 | 337,769 → 21 |

The old cost grows with the depth. The new one does not. In
`explain-before.txt`, the page 400,000 rows down removes 416,683 rows by
filter. In `explain-after.txt`, the same page has an `Index Cond` on both
columns and reads 21 rows.

## Why the row comparison, not a bound on the key

`key <= $1 AND (key < $1 OR id < $2)` gives an index range on the key too. It
starts at the first row of a tie, though, so it still walks the rows before the
cursor that share its key. In the most-liked feed that is up to half of the
table: on a 300,000-row probe, a page inside the tie read 10,031 buffers with
the bound and 5 with the row comparison.

## Other indexes (`other-indexes.txt`)

At three depths of both feeds, with an index on the key alone and with no
index, the new filter reads the same buffers as the old one or fewer (within
0.2%). With an index on the key alone, the page 10,000 rows down the newest
feed goes from 2,386 to 18. With no index both read the whole table.

## Not changed: the `id`-only cursor

Without `cursor_key_type` the cursor holds only the `id`, so the read cannot
start at the key. It walks index entries, not rows: 1,613 buffers at 400,000
rows down. `docs/guide/pagination.md` says so now.

## Equivalence

* The harness hashes the ids and the `has_next` flag of all 3,697 pages. The
  hash is the same in both arms at each size.
* `repository_cursor_page.rs` compares pages with pages computed in Rust, for
  a timestamp, an integer and a text key over rows that mostly tie, with
  soft-deleted rows and two tenants. The cursors name rows, missing rows, and
  keys and ids past both ends. It passes on the old filter and the new one.
* A NULL key matched neither filter: both compare to NULL.
* `sqlite_crud_basic.rs` walks a feed with ties on SQLite.

## Reproduce

```bash
export CURSOR_PROFILE_DATABASE_URL=postgres://…   # Postgres 16, pg_stat_statements preloaded
cargo test -p autumn-web --features test-support --test integration_tests \
  cursor_page_profile -- --ignored --nocapture
docs/perf/cursor-page/explain.sh after            # PG* env on the same database
docs/perf/cursor-page/other-indexes.sh
```

For the baseline, run it on the commit that adds this directory.
