# Retention sweep: delete each batch by `ctid`

This change goes on top of the index-order change in
[`../retention-sweep`](../retention-sweep/README.md). It uses the same
harness, the same fixture and the same server settings.

Artifacts: `baseline-<rows>.txt` and `explain-before-1000000.txt` (trunk-dev
at `1e9446f4`), `after-<rows>.txt`, `explain-after-1000000.txt` and
`equivalence.txt` (this change).

Reproduce: Postgres 16 with `pg_stat_statements` preloaded,
`shared_buffers = 2GB`, autovacuum off, and the `crates/autumn-web/migrations`
set applied. Run `run.sh` and `explain.sh` on each revision. Run
`equivalence.sh` once:

```
../retention-sweep/run.sh <rows>
../retention-sweep/explain.sh 1000000
../retention-sweep/equivalence.sh 1e9446f4 <change> 1000000
```

## Problem

Each batch was:

```
DELETE FROM t WHERE <pred> AND id IN (SELECT id FROM t WHERE <pred> ORDER BY … LIMIT 500)
```

The sub-select finds 500 rows. The delete then finds each of these rows again
through the primary key: an `Index Scan using <t>_pkey` with `loops=500`, at
about 4 buffers for each row. Batch 401 of the 1M `autumn_jobs` pass:

```
Delete on autumn_jobs                                  Buffers: shared hit=7560
  ->  Nested Loop
        ->  HashAggregate -> Limit
              ->  Index Scan Backward using idx_autumn_jobs_status_finished
        ->  Index Scan using autumn_jobs_pkey (loops=500)   Buffers: shared hit=2022
```

## Change

Changed later: `postgres_batch_sql` is now `postgres_batch`. Jobs and
experiment assignments batches are a `SELECT` and a `DELETE` (#3889). See
`../retention-sweep/README.md`, "Heap-order batches start at a block".

`postgres_batch_sql` in `crates/autumn-web/src/data_retention.rs`:

```
DELETE FROM t WHERE <pred> AND ctid = ANY(ARRAY(SELECT ctid FROM t WHERE <pred> ORDER BY … LIMIT 500))
```

The sub-select is now an `InitPlan` that gives an array of `ctid`s. The delete
reads each row from its heap page with one `Tid Scan`:

```
Delete on autumn_jobs                                  Buffers: shared hit=6016
  InitPlan 1
    ->  Limit
          ->  Index Scan Backward using idx_autumn_jobs_status_finished
  ->  Tid Scan on autumn_jobs (rows=500)
```

All four tables use a `Tid Scan` at 1M rows. Buffers of batch 401:

| table | before | after |
|:--|--:|--:|
| `autumn_jobs` | 7,560 | 6,016 |
| `autumn_job_tracking` | 3,734 | 1,686 |
| `autumn_repository_commit_hooks` | 3,248 | 1,686 |
| `autumn_experiment_assignments` | 4,780 | 3,280 |

SQLite keeps its key-based batch. SQLite has no `ctid`.

## Measurement

Batch `DELETE`, one full pass, `pg_stat_statements`
(`shared_blks_hit + shared_blks_read`). The number of batches is the same.
`temp_blks_written` is 0 in all runs.

| rows | table | before | after | delta |
|--:|:--|--:|--:|--:|
| 100,000 | `autumn_jobs` | 294,011 | 156,970 | -46.6% |
| 100,000 | `autumn_job_tracking` | 245,288 | 107,632 | -56.1% |
| 100,000 | `autumn_repository_commit_hooks` | 244,293 | 105,850 | -56.7% |
| 100,000 | `autumn_experiment_assignments` | 134,439 | 97,271 | -27.6% |
| 400,000 | `autumn_jobs` | 1,731,273 | 1,186,266 | -31.5% |
| 400,000 | `autumn_job_tracking` | 1,050,454 | 497,619 | -52.6% |
| 400,000 | `autumn_repository_commit_hooks` | 1,041,606 | 489,068 | -53.0% |
| 400,000 | `autumn_experiment_assignments` | 1,093,079 | 616,372 | -43.6% |
| 1,000,000 | `autumn_jobs` | 7,129,441 | 5,764,542 | -19.1% |
| 1,000,000 | `autumn_job_tracking` | 3,388,371 | 1,565,050 | -53.8% |
| 1,000,000 | `autumn_repository_commit_hooks` | 2,927,350 | 1,546,984 | -47.2% |
| 1,000,000 | `autumn_experiment_assignments` | 3,856,916 | 2,665,016 | -30.9% |

At 400,000 rows and more, the change removes about 1,500 to 2,000 buffers
from each batch. At 100,000 rows it removes about 500 from each
`autumn_experiment_assignments` batch. On `autumn_jobs` the sub-select is most
of the remaining cost. The index returns the `ttl` unique jobs. The filter
rejects them. They stay in the table, so each later batch reads them again
(see `../retention-sweep`).

The rows a pass deletes in `run.sh` can differ by a few between runs. The
fixture dates its rows from the time it loads, and the cutoff moves with the
time the earlier passes took. `equivalence.sh` uses one fixed time, so it is
the check for the rows.

WAL bytes change between runs. Most are full-page images. Their number changes
with the checkpoint times. This change makes no WAL claim.

## Equivalence

`equivalence.sh 1e9446f4 b56d73ad 1000000` (`equivalence.txt`): the two
revisions leave identical tables and keep the same edge-case rows.

* The predicate stays on the outer delete. Each deleted row is stale.
* The sub-select and the delete are one statement with one snapshot. On a
  table without partitions, no `ctid` in the array can point to a different
  row. The framework migrations do not partition these tables. On a
  partitioned table, a `ctid` is unique only in one partition. A batch can
  then delete more than 500 rows, but each of them is stale.
* One behaviour changes. When a different session updates a row between the
  sub-select and the delete, the row gets a new `ctid`. Before, the delete
  checked the new version and deleted it if it was still stale. Now this
  batch can keep it. A later batch or run deletes it. On Postgres 12 and
  older, and on some older minor releases of later versions, a Tid Scan does
  not check the `ctid` of the new version (`TidRecheck` in `nodeTidscan.c`).
  There the batch deletes the row as before. If a batch keeps all of its rows, it deletes 0
  rows and the pass stops. The closing count then reports `truncated`.

## Plan choice

The planner estimates an array parameter at 10 elements, so a `Tid Scan`
costs about 40. On an empty schema, the generic plans in the Ledger catalog
read the predicate index and filter each row on `ctid`. This is the less expensive
plan when there are few stale rows. When there are many stale rows, the
`Tid Scan` is less expensive, and the planner uses it.

## Ledger catalog

The four batch statements have new fingerprints: `cd4b4da6e2411405`
(`autumn_jobs`), `31c0025fb5d30833` (`autumn_job_tracking`),
`a7c1811e94633dcd` (`autumn_repository_commit_hooks`) and `7f68f4b8cfe82d9d`
(`autumn_experiment_assignments`). `../retention-sweep/catalog_record.py` and
`scripts/perf/ledger_catalog.py update` wrote them. The profiles of the
replaced statements are removed.

Later, `autumn_jobs` batches lost their index order. Profile
`0d1389f5360a67ac` replaced `cd4b4da6e2411405`. See
`../retention-sweep/README.md`, "Jobs in heap order, and SQLite batches by
rowid".

Later again, the jobs and assignments batches became a `SELECT` and a
`DELETE` (#3889). Profiles `44635ac109c57b39`, `64fff2acc01e5c23`,
`1144050fbb49f382` and `a53fe4e8516656f1` replaced `0d1389f5360a67ac` and
`7f68f4b8cfe82d9d`. See `../retention-sweep/README.md`, "Heap-order batches
start at a block".
