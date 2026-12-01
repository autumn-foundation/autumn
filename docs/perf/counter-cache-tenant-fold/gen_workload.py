#!/usr/bin/env python3
"""Write the save_many workload of a tenant-scoped counter cache as SQL.

Usage: gen_workload.py <mode> <batch_size> <total_rows> <out.sql>

mode is `per-row` (the statements `counter_cache_after_insert_many` issued
before the fold: one parent UPDATE per inserted child, scoped by an EXISTS
probe of that child's tenant) or `folded` (one UPDATE per distinct
(parent, child tenant), scoped by the tenant the record carries). The UPDATE
texts are the ones `crates/autumn-web/src/counter_cache.rs` formats for a plain
counter cache on `comments.post_id -> posts.comment_count` with
`counter_cache_tenant = "tenant_id"`, in the order `fold_and_order` emits them.

Every batch is one transaction: the multi-row INSERT a tenant-scoped
`save_many` chunk issues, then the counter UPDATEs. A batch belongs to one
tenant (drawn zipf over the 200 fixture tenants); each row's post is drawn
from that tenant's posts with the fixture's skew, and 0.2% of rows name a
post of another tenant (a cross-tenant foreign key, which must move nothing).
Seeded: both modes see the same rows.
"""
import random
import sys

FIRST_ID = 1_000_001
N_TENANTS = 200


def tenant_posts():
    # Mirrors fixture.sql: tenant k owns a contiguous id range sized ∝ 1/k^1.1.
    w = [1.0 / (k ** 1.1) for k in range(1, N_TENANTS + 1)]
    total = sum(w)
    out, next_id = [], 1
    for k in range(1, N_TENANTS + 1):
        n = max(1, round(20000 * w[k - 1] / total))
        out.append((f"t{k:03d}", list(range(next_id, next_id + n))))
        next_id += n
    return out, next_id - 1


def per_row_sql(parent, delta, child_id):
    return (
        f'UPDATE "posts" SET "comment_count" = "comment_count" + {delta} '
        f'WHERE "posts"."id" = {parent} AND EXISTS '
        f'(SELECT 1 FROM "comments" AS __autumn_cc_child_t '
        f'WHERE __autumn_cc_child_t."id" = {child_id} '
        f'AND "posts"."tenant_id" IS NOT DISTINCT FROM __autumn_cc_child_t."tenant_id");'
    )


def folded_sql(parent, delta, tenant):
    return (
        f'UPDATE "posts" SET "comment_count" = "comment_count" + {delta} '
        f'WHERE "posts"."id" = {parent} '
        f"AND CAST(\"posts\".\"tenant_id\" AS TEXT) IS NOT DISTINCT FROM '{tenant}';"
    )


def main():
    mode, batch, total, out_path = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4]
    assert mode in ("per-row", "folded")
    rng = random.Random(3742)
    tenants, max_post = tenant_posts()
    weights = [1.0 / (k ** 1.1) for k in range(1, N_TENANTS + 1)]
    next_id = FIRST_ID
    with open(out_path, "w") as out:
        for _ in range(total // batch):
            tenant, posts = rng.choices(tenants, weights)[0]
            rows = []
            for _ in range(batch):
                if rng.random() < 0.002:
                    post = rng.randint(1, max_post)  # may be another tenant's
                else:
                    post = posts[int(len(posts) * rng.random() ** 3)]
                rows.append((next_id, post))
                next_id += 1
            out.write("BEGIN;\n")
            values = ",".join(
                f"({cid},'{tenant}',{post},'{'y' * (40 + (cid % 160))}')" for cid, post in rows
            )
            out.write(
                f"INSERT INTO comments (id, tenant_id, post_id, body) VALUES {values} "
                "RETURNING id, tenant_id, post_id, body;\n"
            )
            # fold_and_order sorts by (parent_table, parent_id), stable.
            if mode == "per-row":
                for cid, post in sorted(rows, key=lambda r: r[1]):
                    out.write(per_row_sql(post, 1, cid) + "\n")
            else:
                totals = {}
                for _, post in rows:
                    totals[post] = totals.get(post, 0) + 1
                for post in sorted(totals):
                    out.write(folded_sql(post, totals[post], tenant) + "\n")
            out.write("COMMIT;\n")


if __name__ == "__main__":
    main()
