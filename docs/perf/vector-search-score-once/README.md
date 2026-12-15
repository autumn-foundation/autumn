# pgvector k-NN: score each row once

`PostgresSearchStore::vector_search` in pgvector mode
(`crates/autumn-search/src/postgres.rs`, `pgvector_knn_sql`).

## Workload

`fixture.sql` builds `autumn_search_documents` as `ensure_index` and
`try_enable_pgvector` do (768-dim `embedding_vec vector(768)`, ivfflat
`lists = 100`), with two indexes sharing the table:

- `articles`: N rows, embedded, 40 tenants with a Zipf skew, 1% of rows with
  empty embed text, which the embedder turns into an all-zero vector;
- `products`: N/4 rows, keyword only.

Embeddings cluster around 200 topic centroids and are unit length. At 768
dimensions `embedding_vec` is 3 KB and is stored in the TOAST table (80k
docs: 205 MB heap, 1.26 GB TOAST).

`workload.py` replays 200 requests, limit 10, an even mix of `similar_to`
(seed read, then k-NN excluding the seed), `similar_to` under a tenant,
`similar_for` under a tenant, and unfiltered `similar`. `statements-before.sql`
and `statements-after.sql` hold the statements byte for byte as the code
emits them, prepared with `plan_cache_mode = force_custom_plan` (diesel sends
each one unnamed, so every execution gets a custom plan).

## Profile (80k docs, before)

| statement | calls | buffers | share |
| --- | ---: | ---: | ---: |
| unfiltered k-NN | 50 | 49,358,800 | 56.2% |
| k-NN excluding the seed | 50 | 33,346,500 | 38.0% |
| k-NN, tenant + seed | 50 | 2,652,938 | 3.0% |
| k-NN, tenant | 50 | 2,436,954 | 2.8% |
| seed reads | 100 | 882 | 0.0% |

Block reads by relation: heap 3.07M, TOAST 21.2M, TOAST index 63.5M.

## Mechanism

Every evaluation of `embedding_vec <=> $2` detoasts the vector again (TOAST
index descent plus its chunks). The old statements named the distance up to
three times per row:

- in the `WHERE` guard `(d) = (d)` meant to drop NaN (the planner folds it to
  `d IS NOT NULL`, still evaluating `d`);
- in the select list `1 - d`;
- in the unfiltered `ORDER BY d`, which is not the select-list expression.

The guard also did not work. pgvector returns NaN for a zero-norm vector and
Postgres treats NaN as equal to itself, so the guard kept those rows. NaN
sorts above every number, so under the filtered form's `DESC` they took the
first `LIMIT` slots, and the Rust-side `is_finite` filter then dropped them
(#2313). On this fixture, 139 of 209 requests returned no hits at 80k docs.

## Change

- Filtered: an `OFFSET 0` subquery computes the score once; the outer query
  drops `score <> 'NaN'` before `ORDER BY score DESC, record_id ASC LIMIT`.
  Ordering the subquery's output still keeps ivfflat out of filtered queries.
- Unfiltered: the inner query selects the distance and orders by it (the
  ivfflat-servable form), the outer query turns the kept rows into
  similarities. NaN sorts after every real distance under `ASC`, so no guard
  is needed.

No schema change, no index change.

## Measurement

Total buffers for the 200-request workload (`pg_stat_statements`,
`shared_blks_hit + shared_blks_read`). No temp blocks in either run.

| docs | before | after | delta |
| ---: | ---: | ---: | ---: |
| 5,000 | 4,139,842 | 1,789,628 | −56.8% |
| 20,000 | 21,763,655 | 9,255,192 | −57.5% |
| 80,000 | 87,796,074 | 37,427,698 | −57.4% |

Per statement at 80k: unfiltered −64.9% (49.4M → 17.3M), excluding the seed
−48.0% (33.3M → 17.3M), tenant −45.6%, tenant + seed −45.7%. TOAST blocks
21.2M → 8.6M, TOAST index blocks 63.5M → 25.7M, heap unchanged (3.07M).
Statement count unchanged (300). Plans: `explain-*.txt`.

## Equivalence

`equivalence.sh` runs every request through the old, the new and a reference
statement (zero-norm rows and queries dropped up front with `vector_norm`),
plus edge cases: an all-zero query under each shape, an unknown tenant, an
exclusion list of every seed, limits 1 and 500. At all three sizes:

- the new statements' finite rows equal the reference's, ids and scores;
- the old statements' finite rows are a prefix of the new rows (the new
  statement only refills slots that NaN rows took);
- unfiltered: old and new rows are identical, NaN tail included.

| docs | requests | finite hits old | finite hits new | requests empty before, not now |
| ---: | ---: | ---: | ---: | ---: |
| 5,000 | 209 | 2,177 | 3,012 | 71 |
| 20,000 | 209 | 1,799 | 2,992 | 91 |
| 80,000 | 209 | 1,406 | 2,992 | 139 |

## Not changed

- The unfiltered statement never uses the ivfflat index: the `record_id`
  tiebreaker in its `ORDER BY` is not something an ivfflat scan can supply,
  so the planner seq-scans and sorts at every size measured (`idx_scan` on
  `autumn_search_documents_embedding_vec_idx` stays 0). Using the index
  trades exact results for recall; that needs a decision, not this change.
- `try_enable_pgvector` creates the ivfflat index at boot, usually on an
  empty table, where pgvector warns it "will cause low recall".

## Reproduce

```sh
createdb vs_80000 && psql -d vs_80000 -c 'CREATE EXTENSION pg_stat_statements'
psql -d vs_80000 -v n=80000 -v dims=768 -f fixture.sql
mkdir -p /tmp/vs && ./inputs.sh vs_80000 /tmp/vs
./run.sh vs_80000 "$PWD/statements-before.sql" /tmp/vs
./run.sh vs_80000 "$PWD/statements-after.sql" /tmp/vs
./explain.sh vs_run "$PWD/statements-after.sql" /tmp/vs
dropdb vs_run; createdb -T vs_80000 vs_run; ./equivalence.sh vs_run /tmp/vs
```

Needs Postgres 16 with `pg_stat_statements` preloaded and the `vector`
extension (pgvector 0.6). Autovacuum off for stable counts.
