# Postgres keyword search: read the page and its total in one statement

Harness: `fixture.sql` (seeded), `statements.sql` (the shipped SQL),
`statements-after.sql` (the change), `workload.py` (the seeded search mix),
`run.sh <before|after>`, `explain.sh <before|after>`, `sizes.sh`,
`equivalence.sh`.
Artifacts: `before.txt`, `explain-before.txt` (the baseline commit);
`after.txt`, `explain-after.txt`, `sizes.txt`, `equivalence.txt`.

Reproduce: Postgres 16 with `pg_stat_statements` preloaded, autovacuum off,
default `work_mem` (4MB), PG* env set. `psql -f fixture.sql` once (about 14
minutes on 4 vCPUs), then `./run.sh before > before.txt`,
`./run.sh after > after.txt`, `./explain.sh before > explain-before.txt`,
`./explain.sh after > explain-after.txt`, `./sizes.sh > sizes.txt`,
`./equivalence.sh > equivalence.txt`.

## Workload

`SearchClient::search` / `search_filtered` on the Postgres store, which calls
`PostgresSearchStore::keyword_search` (`crates/autumn-search/src/postgres.rs`).
The shipped code issues two statements per search: a `COUNT(*)` over the
match set for `Page::total_elements`, then the ranked page
(`ts_rank_cd … ORDER BY score DESC, record_id LIMIT/OFFSET`).

`workload.py` emits 300 searches: 70% `articles`, 20% `products`, 10%
`users`; half of the article and product searches carry a tenant filter
(tenant drawn Zipf over 40); one term (60%) or two (40%), each a vocabulary
rank drawn log-uniform from 20 to 5,000; page 1 (80%), page 2 (15%), pages
3-5 (5%); page size 20. Statements are `PREPARE`d with the exact text the
store formats, so `pg_stat_statements` sees what the framework's binds give.

## Fixture

`autumn_search_documents` and its indexes exactly as `SCHEMA_STATEMENTS`
creates them (GIN on `search_vector`, btree on `(index_name, tenant_id)`).
Three indexes share the table, as in an app with several searchable models:

* `articles`: 120,000 rows, title (A) + body (B), 40 tenants (Zipf). Bodies
  run 55 to 1,100 words, log-uniform, so long documents' `search_vector`s
  are TOASTed.
* `products`: 30,000 rows, name (A) + description (B), 40 tenants.
* `users`: 10,000 rows, name (A) + bio (C, empty for 40%), `tenant_id` NULL.

Words come from a 17,589-word synthetic vocabulary with Zipf frequency.
Rows go in shuffled across indexes. After `VACUUM ANALYZE`, 8% of rows are
re-indexed with no vacuum: 11,907 dead tuples. Heap 192 MB, TOAST 784 MB,
GIN 111 MB.

## Result

`run.sh`, the 300-search workload (`pg_stat_statements`, shared
hit + read; `pg_statio_user_tables` for the table's own blocks):

| | before | after | delta |
|:--|--:|--:|--:|
| statements | 600 | 300 | −50% |
| total buffers | 20,248,949 | 18,430,563 | −9.0% |
| `count_*` buffers | 1,818,296 (9.0%) | 0 | −100% |
| `page_*` buffers | 18,430,653 | 18,430,563 | 0 |
| heap blocks (statio) | 3,623,033 | 1,846,454 | −49.0% |
| GIN + btree index blocks | 98,309 | 49,376 | −49.8% |
| TOAST blocks | 5,245,016 | 5,245,689 | 0 |
| temp blocks written | 0 | 0 | |

Per search (`sizes.sh`, page 1 of `articles`):

| term rank | matches | count | page | after | saved | after temp |
|--:|--:|--:|--:|--:|--:|--:|
| 1 | 119,913 | 494,004 | 962,833 | 962,809 | −34% | 382 |
| 3 | 117,303 | 24,787 | 488,185 | 488,161 | −4.8% | 373 |
| 10 | 100,248 | 24,705 | 434,478 | 434,454 | −5.4% | 319 |
| 25 | 75,116 | 24,121 | 340,363 | 340,339 | −6.6% | 0 |
| 200 | 18,890 | 13,699 | 96,506 | 96,482 | −12.5% | 0 |
| 2,000 | 2,263 | 2,491 | 12,418 | 12,418 | −16.7% | 0 |

The page statement's own cost does not move: its scan, its detoast of every
matching `search_vector` for `ts_rank_cd`, and its top-N heapsort are the
same. What goes is the `COUNT`, which re-ran the page's bitmap heap scan
over every matching heap page. For the commonest term the planner skips the
GIN index and filters on the heap, so the `COUNT` also detoasted every
`search_vector`: 494,004 buffers.

`COUNT(*) OVER ()` buffers the whole match set in a tuplestore. With the
subquery fenced by `OFFSET 0`, the tuplestore holds only
`(record_id, score)`. Past about 100,000 matches it outgrows 4MB `work_mem`
and spills: up to 382 temp blocks (3 MB), against the 24,000 to 494,000
buffers the `COUNT` it replaces read. None of the 300 workload searches
spilled.

## Equivalence

`equivalence.sh` runs all 300 workload searches plus nine edge cases (no
match, the last partial page, a page past the end, a far page past the end,
a tenant filter on the tenant-less `users` index, an unknown tenant, two
terms, a 50-row page at offset 1,000) through both variants. Each prints
`total|record_id:score,…`. The 309 listings are byte-identical (md5
`66c76d15…`); 253 of the pages hold score ties, broken by `record_id` the
same way in both. A page past the end returns no rows, so the code falls
back to the `COUNT` statement, and an empty first page means a total of 0.

## Leads not taken

* The page statement is the cost: 91% of the workload's buffers after this
  change, 60% of it TOAST (`ts_rank_cd` detoasts every match's
  `search_vector`, not only the page's). Ranking every match is what
  "order by relevance" asks for. Cutting it means a different ranking
  contract (rank a capped candidate set) or a narrower stored vector, both
  design decisions.
* For a term in nearly every document, the planner filters `@@` on the heap
  rather than using the GIN index, so the page detoasts each `search_vector`
  twice (filter and rank): 962,833 buffers for rank 1 against 488,185 for
  rank 3 with almost the same match count.
