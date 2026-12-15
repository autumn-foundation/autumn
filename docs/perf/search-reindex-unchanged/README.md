# autumn-search: a reindex keeps unchanged large columns

Ledger run on the document upsert in `crates/autumn-search/src/postgres.rs`
(`write_documents`, behind both `SearchBackend::index` and
`index_unless_newer`).

`SearchSyncHooks` enqueues a reindex after **every** committed create and
update of a searchable model, whatever columns changed, and `autumn search
reindex` rewrites every document. Most of those writes carry text the index
already holds: a wiki page whose `status` or `lock_version` moved, a post
whose score changed, a backfill run over a current index.

The upsert set every column from `EXCLUDED`. The large columns (`fields`,
`content`, `search_vector`, the embeddings) are usually TOASTed. A fresh
datum is TOASTed again, so each such write stored new TOAST chunks for all
of them, and because the new `search_vector` datum is not the stored one,
Postgres never made the update HOT: the GIN index took every lexeme of the
document again. At 100,000 long documents that is ~156 KB of WAL and ~318
buffers for a reindex that changes nothing, 81% of it in the GIN index.

**Change:** `fields`, `content`, `search_vector`, `embedding` and
`embedding_vec` are assigned `CASE WHEN stored IS DISTINCT FROM EXCLUDED
THEN EXCLUDED ELSE stored END`. An equal column keeps its stored datum and
TOAST pointer. Every other part of the statement is unchanged: the row still
gets a new version, `updated_at = NOW()` (the backfill watermark compares
against it), the watermark guard, the tombstone clear. No schema change, no
new index, no new statement.

## Workload and fixture

`fixture.sql` (seeded): `autumn_search_documents` with the schema from
`SCHEMA_STATEMENTS`, 100,000 documents of a two-field index (title A, body B,
`english`), a 20k-word vocabulary with skewed frequency.

* **long**: body median ~2,700 chars (mean content 3,652), TOAST 1.43 GB.
* **short**: mean content 442 chars, TOAST 65 MB (only the longest rows).

Workloads, each the production statement text through `EXECUTE ... USING`:

* **reindex-unchanged**: 2,000 per-record reindexes (`index()`, the
  `WITH upserted ...` statement) of Zipf-skewed records, text unchanged.
* **reindex-changed20 / changed100**: the same, 20% / 100% with an edited
  title (every large column changes).
* **backfill**: a backfill re-run (`index_unless_newer()`, 500-row
  watermarked `UNION ALL` batches) over 20,000 unchanged documents.

Postgres 16.15, `pg_stat_statements.track = all`, autovacuum off,
`max_wal_size = 16GB`, `CHECKPOINT` before each run, a fresh clone of the
fixture per run.

## Profile

The upsert is the only statement of the reindex itself. Per reindex job the
queue adds ~36 buffers (enqueue, claim, complete; `docs/perf/bolt/autumn-web/job_pg_drain/ledger.txt`)
and the source read a few more, against 318 buffers for an unchanged long
document's upsert: the upsert is ~85% of a reindex's buffers and nearly all
of its WAL.

## Measurement (pg_stat_statements for the upsert; pg_statio_user_tables; pg_stat_user_tables)

| fixture | workload | variant | buffers | GIN idx buffers | TOAST buffers | WAL bytes (pgss) | WAL records | HOT updates | TOAST relation bytes after |
|:--|:--|:--|---:|---:|---:|---:|---:|---:|---:|
| long | reindex-unchanged | baseline | 635324 | 517225 | 56830 | 312199669 | 203727 | 0 | 1534222336 |
| long | reindex-unchanged | keep | 284325 (-55.2%) | 242482 | 9807 | 140431313 (-55.0%) | 69436 | 626 | 1502846976 |
| long | reindex-changed20 | baseline | 636410 | 518275 | 56875 | 312368339 | 204093 | 0 | 1534263296 |
| long | reindex-changed20 | keep | 400842 (-37.0%) | 340862 | 20078 | 198623044 (-36.4%) | 110584 | 501 | 1508851712 |
| long | reindex-changed100 | baseline | 641043 | 522814 | 56939 | 312586778 | 205685 | 0 | 1534279680 |
| long | reindex-changed100 | keep | 658347 (+2.7%) | 522814 | 62768 | 312586808 (+0.0%) | 205686 | 0 | 1534279680 |
| long | backfill | baseline | 6265068 | 5158530 | 528843 | 1765067139 | 1931442 | 0 | 1803042816 |
| long | backfill | keep | 4370436 (-30.2%) | 3961978 | 102069 | 962353554 (-45.5%) | 1079456 | 2960 | 1502846976 |
| short | reindex-unchanged | baseline | 45819 | 22001 | 3874 | 29155323 | 15313 | 4 | 69689344 |
| short | reindex-unchanged | keep | 41022 (-10.5%) | 21900 | 1464 | 22754641 (-22.0%) | 12383 | 12 | 68247552 |
| short | reindex-changed100 | baseline | 46110 | 22074 | 3929 | 29315865 | 15403 | 0 | 69730304 |
| short | reindex-changed100 | keep | 48502 (+5.2%) | 22074 | 4743 | 29315865 (+0.0%) | 15403 | 0 | 69730304 |
| short | backfill | baseline | 837145 | 637364 | 33250 | 236276077 | 287836 | 22 | 81985536 |
| short | backfill | keep | 793814 (-5.2%) | 635290 | 14401 | 207327457 (-12.3%) | 258384 | 87 | 68247552 |

Floor: write-path WAL −55.0% (unchanged reindex, long), −45.5% (backfill
re-run, long), −22.0% / −12.3% (short); upsert buffers −55.2% / −30.2%. The
TOAST relation no longer grows on an unchanged write (backfill re-run: +300
MB before, 0 after). Statement count is unchanged (1 per write), no temp
blocks anywhere.

Cost: when every large column changes, the comparison reads the stored TOAST
values first: buffers +2.7% (long) / +5.2% (short), WAL identical.

Only 626 of the 2,000 unchanged long reindexes became HOT: the fixture's heap
pages are full (fillfactor 100), so most new row versions land on another page
and still insert into every index. The GIN buffers that remain are that.

## Plan

`baseline-long-explain.txt` / `after-long-explain.txt`: `EXPLAIN (ANALYZE,
BUFFERS, VERBOSE, SETTINGS)` of one unchanged reindex. The plan shape is the
same (Insert, conflict UPDATE on `autumn_search_documents_pkey`, the
tombstone CTE never executed); the difference is in the buffers and WAL above.

## Equivalence

`equivalence.sh` runs the 20%-edited reindex mix, the backfill re-run and the
edge cases of `equivalence.sql` in both variants on two clones and compares
every document (`equivalence-long.txt`):

* All 100,001 documents (index_name, record_id, tenant_id, language, fields,
  content, search_vector, embedding) are identical except one edge case
  below; the same 21,105 rows had `updated_at` moved; 0 tombstones left.
* Edge cases: embedding NULL → value → NULL, tenant NULL → value → NULL, a
  language change (same content, new tsvector), a body emptied and restored,
  a brand-new record (insert arm), an unchanged reindex of a tombstoned record
  (tombstone cleared in both).
* The one difference: an embedding `{0,1}` re-sent as `{-0,1}`. `=` treats
  `-0.0` and `0.0` as equal, so the stored `{0,1}` is kept. No distance or
  score can tell them apart. pgvector's `vector` has the same `=`.

New Docker test `postgres_backend::reindexing_an_unchanged_document_keeps_its_stored_toast_and_bumps_updated_at`
fails on the old code (the TOAST chunk ids change) and passes now.

## Reproduce

```sh
# Postgres 16 with pg_stat_statements preloaded, autovacuum off, max_wal_size=16GB
createdb -T template0 sr_100000 && psql -d sr_100000 -v n=100000 -v med=380 -f fixture.sql
createdb -T template0 sr_short  && psql -d sr_short  -v n=100000 -v med=40  -f fixture.sql
for db in sr_100000 sr_short; do psql -d $db -c 'create extension pg_stat_statements'; done
for v in baseline keep; do
  ./run.sh sr_100000 $v 0 2000; ./run.sh sr_100000 $v 20 2000; ./run.sh sr_100000 $v 100 2000
  ./run_backfill.sh sr_100000 $v 20000
done   # and the same for sr_short
./equivalence.sh sr_100000
python3 summarize.py
```

`baseline-*` were committed before the change.
