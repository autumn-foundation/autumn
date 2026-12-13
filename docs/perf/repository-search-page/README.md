# Repository full-text `search_page` on Postgres

The workload is `search_page` from `#[repository(searchable)]`, as an app's
list view with a search box calls it, on Postgres. The codegen is
`crates/autumn-macros-repository/src/repository/read_surface.rs`.
`search_page_scoped` (the `owner =` variant) issues the same statements with
an owner filter added.

## Fixture

`fixture.sql` (seeded, `psql -v rows=<N>`). `posts` is a tenant-scoped,
soft-deleted, searchable model as the scaffold writes it. `search_vector` is
the STORED generated column `autumn generate … --searchable` adds: title at
weight A, body at weight B. It has a GIN index, and `tenant_id` has a btree.

- 40 tenants, with a Zipf share.
- Words come from a 20,000-word vocabulary with a Zipf frequency.
- Bodies run 55 to 1,100 words, so long vectors are TOASTed.
- 5% of rows are soft-deleted.
- 8% of rows are edited after the VACUUM, so the table has dead tuples.

| rows | heap | TOAST | GIN | dead tuples |
|--:|--:|--:|--:|--:|
| 20,000 | 21 MB | 98 MB | 22 MB | 1,640 |
| 80,000 | 86 MB | 390 MB | 72 MB | 6,594 |
| 320,000 | 345 MB | 1,553 MB | 293 MB | 25,716 |

## Workload

`workload.py` runs 300 searches. Half are scoped to one tenant and half run
across tenants. Each search has one term (60%) or two (40%). Each term is a
vocabulary rank drawn log-uniform from 20 to 5,000. The search asks for page
1 (80%), page 2 (15%) or pages 3 to 5 (5%), with 20 rows a page.

Each search runs the statements `search_page` issues, with the same text and
binds as `PREPARE`d statements (`statements.sql`):

1. a `COUNT(*)` for `Page::total_elements`;
2. the ranked id page;
3. the typed hydration query (`id = ANY($1)` plus the soft-delete and tenant
   filters).

`statements-after.sql` is the change: the id page carries the total as
`COUNT(*) OVER ()`, and the `COUNT` runs only for a page past the end.

## Reproduce

```sh
# a server that preloads pg_stat_statements, autovacuum off
createdb rsp_320000
psql -d rsp_320000 -v rows=320000 -f fixture.sql
export PGDATABASE=rsp_320000
./run.sh before > before-320000.txt
./run.sh after  > after-320000.txt
./sizes.sh       > sizes-320000.txt     # buffers of one search, by word rank
./equivalence.sh > equivalence-320000.txt
./explain.sh before > explain-before-320000.txt
./explain.sh after  > explain-after-320000.txt
```
