# `position(...)` moves: lock the rows that move, not the list

`#[repository(position(...))]` generates `move_to`, `move_before`,
`move_after`, `move_up` and `move_down`. Each one locked every row of the list
(`SELECT id, rank ... WHERE scope = $1 ORDER BY id FOR UPDATE`) to change the
rows between the old and the new position. It now locks and updates only that
range.

## Workload and fixture

* Harness: `crates/autumn-web/tests/integration/position_move_profile.rs`. It
  drives the generated repository, not copied SQL.
* `fixture.sql`: a kanban app as `autumn generate scaffold` writes it, with the
  `(board_id, rank)` index and the position triggers. `CARDS` is 50k / 200k /
  800k, which gives 42.7k / 170.7k / 682.3k cards on 1,250 / 5,000 / 20,000
  boards. Board sizes are a power law: at 50k the median is 14, p90 51, p99 319
  and the largest 4,183. 30% of descriptions are NULL. 5% dead tuples. One
  board's cards are spread over the heap.
* 1,000 actions on boards drawn by the square root of their size: 30% one-step
  moves, 25% drags on the first page, 10% to the top or the bottom, 20% edits,
  10% inserts, 5% deletes. Each action reads the board page before and after.

Postgres 16, `pg_stat_statements.track = all`, autovacuum off. Buffers are
`shared_blks_hit + shared_blks_read`. Figures count top-level statements, so a
trigger's work is in the statement that fired it. A second run of both arms
gave the same buffers to within 0.001% and the same WAL bytes to within 0.02%.

## Profile before (`baseline.txt`)

The lock statement is the top entry by buffers and by WAL at each size:

| cards | % of buffers | % of WAL bytes | rows locked | rows a move changed |
|--:|--:|--:|--:|--:|
| 42.7k | 37.4% | 62.9% | 79,171 | 8,859 |
| 170.7k | 38.4% | 75.5% | 80,223 | 8,188 |
| 682.3k | 38.3% | 82.0% | 78,982 | 8,343 |

"Rows a move changed" is the row count of the new lock statement, the moved
row included. A row lock writes a WAL record and dirties the page. The first
one on a page after a checkpoint writes the full page.

The advisory lock on the scope, taken just before, already serializes movers
with each other and with the insert, delete, restore and rescope triggers. The
row locks outside the range protected nothing.

## Results

Whole workload:

| cards | | before | after | |
|--:|:--|--:|--:|--:|
| 42.7k | buffers | 354,881 | 292,745 | −17.5% |
| | WAL records | 146,784 | 76,498 | −47.9% |
| | WAL bytes | 25,357,608 | 21,511,191 | −15.2% |
| 170.7k | buffers | 397,072 | 332,010 | −16.4% |
| | WAL records | 146,273 | 74,265 | −49.2% |
| | WAL bytes | 68,880,167 | 52,479,772 | −23.8% |
| 682.3k | buffers | 420,485 | 356,620 | −15.2% |
| | WAL records | 144,101 | 73,487 | −49.0% |
| | WAL bytes | 209,191,028 | 97,770,554 | −53.3% |

The statement that read and locked the list, against the two that replace it
(the position read and the range lock): 132,769 → 71,644 buffers (−46.0%),
152,365 → 88,929 (−41.6%) and 161,242 → 99,074 (−38.6%). Statements are
unchanged (10,591 / 10,579 / 10,579): the shift and the set are one `UPDATE`
now. Temp blocks are 0 in both.

These figures are from before a move read its rows with `SKIP LOCKED`, which
keeps a concurrent delete from a deadlock. That read adds one `COUNT` of the
moved range to each move. It locks no more rows and writes no more WAL.

One move, by the size of the list (warm, autocommit, all statements):

| list | `move_down` buffers | WAL records | 10-place drag buffers | WAL records |
|--:|--:|--:|--:|--:|
| 20 | 90 → 51 | 31 → 13 | 231 → 212 | 79 → 70 |
| 200 | 526 → 53 | 210 → 12 | 670 → 225 | 256 → 67 |
| 2,000 | 4,733 → 65 | 2,010 → 12 | 4,867 → 224 | 2,055 → 66 |
| 20,000 | 41,457 → 88 | 20,011 → 13 | 41,626 → 288 | 20,062 → 73 |

The old cost grows with the list. The new one grows with the distance.

`explain-before.txt` and `explain-after.txt` hold the plans of one `move_down`
on boards of about 60, 500 and 5,000 cards, right after a checkpoint. On the
5,000-card board, the lock wrote 5,000 records and 33.4 MB of full pages to
swap two cards.

## What still grows with the list

The length read, which clamps the target to `[0, len-1]`, is a `COUNT(*)`. It
is an index-only scan: cheap after a vacuum (the table above), one buffer for
each row on pages changed since. It is 19 to 23% of the workload's buffers
after the change. `MAX(position) + 1` would make it one index probe, but gives
another answer for a list with gaps, so it is not part of this change.

## Equivalence

* The end state (each card's board, rank and title) has the same MD5 in both
  arms at all three sizes, and no board has a gap or a duplicate.
* `position_move_equivalence`: 7,200 random moves on 600 lists of 0 to 11
  rows. A third of the lists have gaps and a third have duplicates. Moves name
  missing rows, rows of another list and targets out of range (2,100 of them
  are refused). The state after every move and every error text hash to
  `5c33d227d8c5a08fd6b230bbf3dceb33` in both arms.
* Locks: the rows locked are a subset of the rows locked before, in the same
  `id` order, under the same advisory lock. No new lock wait is possible.
* `position_repository_integration.rs`: the existing tests are unchanged. New
  ones cover a row held by another transaction, a row deleted while the move
  waits, gaps and duplicates, and an unscoped soft-delete list.

## Reproduce

```bash
export POSITION_PROFILE_DATABASE_URL=postgres://…   # Postgres 16, pg_stat_statements preloaded
cargo test -p autumn-web --features test-support --test integration_tests \
  position_move_ -- --ignored --nocapture --test-threads=1
docs/perf/position-move/explain.sh after            # PG* env on the same database
```

For the baseline, take
`crates/autumn-macros-repository/src/repository/position.rs` from the commit
that adds this directory. The two tests share tables, so keep
`--test-threads=1`.
