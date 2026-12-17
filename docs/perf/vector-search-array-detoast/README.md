# Array-mode k-NN: read each stored embedding once

`PostgresSearchStore::vector_search` in array mode, the path a Postgres
without the `vector` extension takes (`crates/autumn-search/src/postgres.rs`,
`array_knn_sql`).

## Workload

`fixture.sql` builds `autumn_search_documents` and `autumn_search_cosine()` as
`ensure_index` does without pgvector, with two indexes sharing the table:

- `articles`: N rows, embedded, 40 tenants with a Zipf skew, 1% of rows with
  empty embed text, which the embedder turns into an all-zero vector;
- `products`: N/4 rows, keyword only, `embedding` NULL.

Embeddings are 768 wide, cluster around 200 topic centroids, are unit length,
and are rounded to f32, as the store writes a `Vec<f32>`. The rounding leaves
the low bytes of every `double precision` zero, so pglz compresses an array
from 6 KB to about 3.9 KB. That is still above the TOAST threshold, so every
embedding lives in the TOAST table (80k docs: 107 MB heap, 713 MB TOAST).
The generator and seed are those of `docs/perf/vector-search-score-once`,
without the pgvector column.

`workload.py` replays 200 requests, limit 10, an even mix of `similar_to`
(seed read, then k-NN excluding the seed), `similar_to` under a tenant,
`similar_for` under a tenant, and unfiltered `similar` (every second one with
`min_score` 0.5). `statements-before.sql` and `statements-after.sql` hold the
statements byte for byte as the code emits them, prepared with the bind types
diesel sends and `plan_cache_mode = force_custom_plan` (diesel sends each one
unnamed, so every execution gets a custom plan).

## Profile (80k docs, before)

| statement | calls | buffers | share of buffers | share of calls |
| --- | ---: | ---: | ---: | ---: |
| k-NN excluding the seed | 50 | 35,054,037 | 46.4% | 16.7% |
| unfiltered k-NN, `min_score` | 25 | 17,543,617 | 23.2% | 8.3% |
| unfiltered k-NN | 25 | 17,527,225 | 23.2% | 8.3% |
| k-NN, tenant + seed | 50 | 2,816,148 | 3.7% | 16.7% |
| k-NN, tenant | 50 | 2,587,593 | 3.4% | 16.7% |
| seed reads | 100 | 852 | 0.0% | 33.3% |

Block accesses by relation: heap 1.76M, TOAST 22.8M, TOAST index 51.0M.

The k-NN statements are 100.0% of the workload's buffers and 66.7% of its
calls; the seed reads are the rest. Every k-NN request scores every embedded
row of its index or tenant: the search is exact, so the scan and the sort are
inherent. What is not inherent is how often each row's embedding is read.

## Mechanism

Every function that takes a TOASTed column fetches it again: the TOAST index
descent, its chunks, and the pglz decompression. The old statement named
`embedding` in two functions per row:

- the width guard `array_length(embedding, 1) = $n` (a stored embedding of
  another width would be mis-scored by `unnest(a, b)`, which pads with NULLs);
- the score `autumn_search_cosine(embedding, $2)` in the select list. The
  `ORDER BY` repeats the same expression and the planner matches it to the
  select list, so it adds no read.

With `min_score` the threshold names the score in the `WHERE` clause too, so a
row that passes is read three times.

## Change

The scan moves into an `OFFSET 0` subquery that selects `embedding[:]`, a
whole-array slice. A slice builds a new in-memory array, so the row's
embedding is fetched once, and the outer width guard, threshold and score all
read that copy. `OFFSET 0` keeps the planner from merging the subquery into
the outer query. The filter predicates (tenant, allowlist, exclusion) stay in
the subquery's scan, so index use does not change. No schema change, no index
change, no change to bind order.

## Measurement

Total buffers for the 200-request workload (`pg_stat_statements`,
`shared_blks_hit + shared_blks_read`). No temp blocks in either run.
Statement count unchanged (300).

| docs | before | after | delta |
| ---: | ---: | ---: | ---: |
| 5,000 | 3,638,026 | 1,873,214 | −48.5% |
| 20,000 | 14,484,838 | 7,455,250 | −48.5% |
| 80,000 | 75,529,472 | 38,650,679 | −48.8% |

Per statement at 80k: excluding the seed −49.0% (35.1M → 17.9M), unfiltered
−49.0%, unfiltered with `min_score` −49.1% (17.5M → 8.9M), tenant + seed
−46.3%, tenant −46.1%.

Physical reads (`shared_blks_read`) do not move: at 80k, 10,440,769 before and
10,433,698 after. The second fetch of a row's embedding always followed the
first at once, so it was a cache hit. What the change removes is the second
TOAST index descent, the second chunk walk and the second pglz decompression
of every row, in every request.

Block accesses by relation at 80k (`pg_statio_user_tables`): TOAST
22,752,550 → 11,370,094 (−50.0%), TOAST index 51,013,069 → 25,492,732
(−50.0%), heap 1,760,996 → 1,786,921 (+1.5%). The heap rise is the
`min_score` shape: the old threshold in the scan's `WHERE` made the planner
expect few rows and pick a bitmap scan; the subquery is estimated at its real
size and seq-scans the same rows. Plans: `explain-*.txt`.

## Equivalence

`equivalence.sh` clones the fixture, adds an `odd` index of stored arrays the
store never writes but a table can hold (lower bound 0, two dimensions, one
element short, one long, empty, a NULL element, a NaN element, all zero,
NULL), and runs all 200 workload requests plus 20 edge cases through both
statements: an all-zero query under each shape, a query one element short,
an unknown tenant, an exclusion list holding every seed, limits 1 and 500,
`min_score` 0.99, -1 and 0, and four requests on the `odd` index. Old and new
must return the same ids in the same order with the same score text.

| docs | requests | requests with no rows | rows old | rows new | requests that differ |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 5,000 | 220 | 4 | 4,064 | 4,064 | 0 |
| 20,000 | 220 | 4 | 4,088 | 4,088 | 0 |
| 80,000 | 220 | 4 | 4,148 | 4,148 | 0 |

Output: `equivalence-*.txt`.

On the `odd` index both statements return the lower-bound-0, NULL-element,
NaN-element and all-zero arrays at width 768, and the one-short array at width
767; both skip the two-dimensional, long, empty and NULL ones.

## Reproduce

```sh
createdb va_80000 && psql -d va_80000 -c 'CREATE EXTENSION pg_stat_statements'
psql -d va_80000 -v n=80000 -v dims=768 -f fixture.sql
mkdir -p /tmp/va && ./inputs.sh va_80000 /tmp/va
./run.sh va_80000 "$PWD/statements-before.sql" /tmp/va
./explain.sh va_run "$PWD/statements-before.sql" /tmp/va
./run.sh va_80000 "$PWD/statements-after.sql" /tmp/va
./explain.sh va_run "$PWD/statements-after.sql" /tmp/va
./equivalence.sh va_80000 /tmp/va
```

Needs Postgres 16 with `pg_stat_statements` preloaded (`track = all`),
autovacuum off for stable counts. Do not run anything else against the
cluster during `run.sh`: it resets `pg_stat_statements` cluster-wide.
