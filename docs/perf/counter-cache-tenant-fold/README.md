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
Artifacts: `baseline-<batch>.txt`, `explain.txt` (committed before the
change); `after-<batch>.txt`.

## Mechanism

`counter_cache_after_insert_many` folds a chunk into one `+ n` per parent,
except on a tenant-scoped leg. There every delta was scoped by
`TenantScope::SameTenantAsChild(child_id)`, an `EXISTS` probe of that one
child row's tenant, so no two deltas shared a predicate and `fold_and_order`
issued one `UPDATE` per inserted child. Each paid for a `comments_pkey`
probe (4 buffers, `explain.txt`) on top of the `posts_pkey` scan, and wrote
a new version of the parent row: a parent named by 30 children in a chunk
was rewritten 30 times.

The child model already carries the tenant as a field (`tenant_of`, used
since the tenant-change path of `update`). The change scopes each delta by
the tenant the record carries (`TenantScope::Captured`, `CAST(parent.tenant
AS TEXT) IS NOT DISTINCT FROM $3`), and `fold_and_order` folds deltas with
the same `(leg, parent, tenant)`. The same applies to `save`, `update`,
`update_many` and `upsert_many`, which build their deltas the same way. A
leg whose child has no readable tenant field keeps the probe and is not
folded. Lock order is unchanged: deltas still go out sorted by
`(parent table, parent id)`.

## Profile (baseline)

| batch | statement | calls | % calls | buffers | % buffers |
| ---: | --- | ---: | ---: | ---: | ---: |
| 10 | **counter `UPDATE`** | **100,000** | **47.6** | **1,012,581** | **41.8** |
| 10 | `INSERT … RETURNING` | 10,000 | 4.8 | 1,008,463 | 41.6 |
| 10 | FK check (`FOR KEY SHARE`) | 100,000 | 47.6 | 400,736 | 16.5 |
| 100 | **counter `UPDATE`** | **100,000** | **49.8** | **1,043,071** | **42.4** |
| 1000 | **counter `UPDATE`** | **100,000** | **50.0** | **1,100,753** | **42.6** |

The insert and the per-row foreign-key check are inherent.

## Measurement (pg_stat_statements, same fixture, same session)

Counter `UPDATE` only:

| batch | calls before → after | buffers before → after | WAL bytes before → after |
| ---: | ---: | ---: | ---: |
| 10 | 100,000 → 87,592 (−12.4%) | 1,012,581 → 537,489 (**−46.9%**) | 7,872,322 → 6,975,898 (−11.4%) |
| 100 | 100,000 → 64,712 (−35.3%) | 1,043,071 → 413,740 (**−60.3%**) | 8,668,065 → 5,782,865 (−33.3%) |
| 1000 | 100,000 → 33,425 (−66.6%) | 1,100,753 → 252,989 (**−77.0%**) | 8,967,343 → 4,431,529 (−50.6%) |

Whole workload (every statement but `BEGIN`/`COMMIT`):

| batch | statements | buffers | WAL bytes | `posts` dead tuples |
| ---: | ---: | ---: | ---: | ---: |
| 10 | 210,000 → 197,592 (−5.9%) | 2,421,780 → 1,946,583 (−19.6%) | −1.6% | 2,879 → 2,660 |
| 100 | 201,000 → 165,712 (−17.6%) | 2,461,970 → 1,832,395 (−25.6%) | −4.5% | 10,783 → 6,563 |
| 1000 | 200,100 → 133,525 (−33.3%) | 2,584,643 → 1,735,015 (−32.9%) | −8.3% | 48,798 → 14,020 |

Counter statements per chunk go from one per row to one per distinct
`(parent, tenant)` in the chunk: 8.8 of 10, 64.7 of 100, 334 of 1,000 rows
here, and 1 for a chunk that all lands on one parent (a thread import). The
probe's `comments` index scans drop from 100,000 to 0 (`idx_scan`). No
temp blocks either way.

## Equivalence

* End state: the ordered md5 of every `(id, tenant, comment_count)` of
  `posts` is identical before and after at every batch size
  (`10529cdea2…`, `f7f76da78f…`, `b17eb7f37b…`), and every counter equals
  `count(*)` of comments in the parent's own tenant (0 drifted posts), so the
  0.2% cross-tenant children counted nowhere in both runs.
* The predicate: `EXISTS (child.id = N AND parent.tenant IS NOT DISTINCT
  FROM child.tenant)` and `CAST(parent.tenant AS TEXT) IS NOT DISTINCT FROM
  '<record tenant>'` agree whenever the record is the row as written, which
  is what every caller passes (the `RETURNING` row of the insert, update or
  upsert). `tenant_of` exists only for integer and `String` tenant fields,
  whose text form is the database's `CAST(… AS TEXT)`; a NULL tenant binds
  NULL and matches a NULL parent tenant, as before.
* Unit tests pin the fold: one tenant folds, different tenants (and NULL)
  never fold together, a probe-scoped delta never folds, and a folded total
  past `i64` still goes out in same-sign pieces. Docker test
  `a_tenant_scoped_save_many_folds_per_parent_without_crossing_tenants`
  checks a mixed batch end to end.
