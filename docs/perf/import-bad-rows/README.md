# CSV import with bad rows: split the rejected batch, do not resend each row

`save_many_skip_invalid` is the write of a generated CSV import. It sends up to
1,000 rows in one `INSERT`. When the database rejects one of them, it sent all
1,000 again, each in its own transaction. It now splits the rejected batch into
pieces of 20, a rejected piece into pieces of 5, and only a rejected piece of 5
into rows.

## Workload and fixture

* Harness: `crates/autumn-web/tests/integration/import_bad_rows_profile.rs`.
  It drives the generated repository, not copied SQL.
* `fixture.sql`: a contact table with 100k / 500k / 2M rows, a unique e-mail
  address, a foreign key to an account and a `CHECK` on the score. Accounts are
  skewed, some phone numbers are NULL, and the table has dead tuples.
* 400 actions: 60% add a contact, 30% edit one, 10% import a file of 50 to
  10,000 rows. A third of the files are clean. The others have rows that the
  database rejects: a taken or repeated address, an unknown account, a score
  below zero.
* Then one call with 1,000 rows for each of nine numbers of rejected rows, on a
  plain table, on one with a counter cache and on one with commit hooks.

Postgres 16, `pg_stat_statements.track = all`, autovacuum off. A statement that
fails is not in `pg_stat_statements`. So the lost work of a rejected batch is
read from `pg_statio_user_tables` (`table_buffers`), `pg_stat_wal` and the
transaction counters, which count it.

## Profile before (`baseline.txt`)

500k contacts. The other sizes send the same statements.

| statement | calls | % of calls | buffers | % of buffers |
|:--|--:|--:|--:|--:|
| `BEGIN` | 29,118 | 36.3% | 0 | 0.0% |
| `COMMIT` | 21,230 | 26.5% | 0 | 0.0% |
| `INSERT` of one contact (two forms) | 21,451 | 26.7% | 327,597 | 58.0% |
| `ROLLBACK` | 7,888 | 9.8% | 0 | 0.0% |
| batch `INSERT` | 28 | 0.0% | 236,685 | 41.9% |
| everything else | 511 | 0.6% | 864 | 0.2% |

The one-row `INSERT`s are almost all imports: only some 240 contacts are added
by hand. Each is a transaction, so each waits for its own WAL flush.

## Results

The whole workload:

| contacts | statements | WAL flushes | commits | table buffers | WAL bytes |
|--:|--:|--:|--:|--:|--:|
| 100k | 80,226 → 42,581 (−46.9%) | 21,645 → 8,017 (−63%) | 22,351 → 8,726 | 609,300 → 660,676 (+8.4%) | 26.7 → 28.2 MB (+5.4%) |
| 500k | 80,226 → 42,581 (−46.9%) | 21,646 → 8,030 (−63%) | 22,351 → 8,726 | 605,493 → 658,133 (+8.7%) | 50.3 → 51.8 MB (+2.9%) |
| 2M | 80,226 → 42,581 (−46.9%) | 21,659 → 8,031 (−63%) | 22,351 → 8,726 | 605,333 → 657,864 (+8.7%) | 123.8 → 125.4 MB (+1.3%) |

Rollbacks go from 7,888 to 9,500, and tuples written from 47,005 to 52,634.

One call with 1,000 rows, statements (2M contacts):

| rejected rows | plain | counter cache | commit hooks |
|--:|--:|--:|--:|
| 0 | 6 → 6 | 994 → 994 | 2,041 → 2,041 |
| 1 | 3,004 → 179 | 4,003 → 1,178 | 6,035 → 2,267 |
| 3 | 3,002 → 227 | 3,999 → 1,224 | 6,027 → 2,323 |
| 10 | 2,995 → 395 | 3,985 → 1,385 | 5,999 → 2,519 |
| 30 | 2,975 → 1,215 | 3,945 → 2,185 | 5,919 → 3,539 |
| 100 | 2,905 → 2,090 | 3,805 → 2,990 | 5,639 → 4,510 |
| 200 | 2,805 → 2,735 | 3,605 → 3,535 | 5,238 → 5,084 |
| 500 | 2,505 → 2,669 | 3,005 → 3,169 | 4,038 → 4,194 |
| 1,000 | 2,005 → 2,169 | 2,005 → 2,169 | 2,005 → 2,169 |

## What it costs

* A rejected piece first writes the rows before the bad one, and those are lost.
  This is the +8.7% of table buffers. For one call it is +0.5% with 1 bad row,
  +11% with 10, +28% with 30 and +14% with 500.
* When half of a file or more is bad, the call sends 4% to 8% more statements.
  After 40 failed batches in a chunk, a failed piece goes in row by row. That
  is the bound.
* A lost row also uses up its id. The old code lost those of the first batch,
  the new code loses those of the pieces too.

Halves were tried in a simulation and dropped. They write about twice as many
lost rows at 1% to 5% bad rows, because the large pieces fail more than once.

## Equivalence

* The harness hashes what each call returned (the rows, and each error with its
  index) and the end state of each table. All hashes in `baseline.txt` and
  `after.txt` are the same at each size, and no counter is wrong.
* The rows go in in the order of the input, so a later duplicate in one file is
  still the one that is rejected.
* `after_create` runs once for each saved row and in order, and each saved row
  queues one commit hook
  (`crates/autumn-web/tests/integration/repository_save_many_skip_invalid.rs`).
* An error that is not a constraint still ends the call when a whole chunk
  fails with it.
* Good rows of a rejected chunk were committed one by one. They are now
  committed 20, 5 or 1 at a time.

`SQLite` is unchanged. Its batch is a loop of one-row statements, so a split
would send more of them.

## What is left

* A counter cache sends one `UPDATE` for each parent, and a commit hook one
  `UPDATE` for each row. They are most of what those two columns still send.

## Reproduce

```bash
export IMPORT_PROFILE_DATABASE_URL=postgres://…   # Postgres 16, pg_stat_statements preloaded
cargo test -p autumn-web --features test-support --test integration_tests \
  import_bad_rows_profile -- --ignored --nocapture
psql "$IMPORT_PROFILE_DATABASE_URL" -f docs/perf/import-bad-rows/explain.sql
```

For the baseline, run the same on the first commit of this change.
