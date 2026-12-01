# Counter cache: fold a tenant-scoped `save_many` per (parent, tenant)

Harness: `gen_workload.py` writes the SQL a tenant-scoped `save_many` sends,
for a plain counter cache on `comments.post_id -> posts.comment_count` with
`counter_cache_tenant = "tenant_id"`: per batch one transaction, the
multi-row `INSERT … RETURNING`, then the counter `UPDATE`s in the order
`fold_and_order` emits them. The `UPDATE` texts are the ones
`crates/autumn-web/src/counter_cache.rs` formats. `run.sh <mode> <batch>
[total_rows]` rebuilds the fixture, inserts 100,000 comments in batches of
`<batch>`, and prints `report.sql`. `explain.sh` plans one `UPDATE` of each
form. `per-row` is the shipped behaviour this baseline records; `folded` is
the change.

Fixture (`fixture.sql`, seeded): 200 tenants owning 20,000 posts, tenant size
zipf-skewed (tenant k ∝ 1/k^1.1, the largest owns 4,256 posts), 1,000,000
comments skewed over posts (max 36,134 on one post, median 27), counters
exact. Workload: each batch belongs to one tenant (zipf over tenants); each
row's post is drawn with the fixture's skew from that tenant's posts, and
0.2% of rows name another tenant's post (a cross-tenant foreign key, which
must move nothing).

Reproduce: Postgres 16 with `pg_stat_statements` preloaded and autovacuum
off, `PGHOST`/`PGUSER` set, then `run.sh per-row 100` (and 10, 1000).
