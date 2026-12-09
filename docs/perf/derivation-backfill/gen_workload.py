#!/usr/bin/env python3
"""Write the SQL `autumn_web::derivation::run_backfill` sends for this fixture.

Usage: gen_workload.py <mode> <batch> <ids_file> <out.sql>

`ids_file` holds the parent ids in ascending order (one per line), read from
the fixture before the run: the backfill pages them with
`parent_id_page`, so the page each batch locks is known in advance and the
replay sends the same id lists the Rust sweep would.

Every statement text is the one `crates/autumn-web/src/derivation.rs` and
`crates/autumn-web/src/counter_cache.rs` format, byte for byte. `mode`
picks the shape of the repair `UPDATE`: `twice` is the shipped statement,
`once` is the change.
"""
import sys

MODE, BATCH, IDS, OUT = sys.argv[1], int(sys.argv[2]), sys.argv[3], sys.argv[4]
STATE = "_autumn_derivations"

# (name, definition_hash, counter column, aggregate, filter)
DERIVATIONS = [
    (
        "comment_published_comment_count",
        "ledger-fixture-count",
        '"published_comment_count"',
        "COUNT(*)",
        ' AND (__autumn_cc_child."published" = TRUE)',
    ),
    (
        "comment_visible_score",
        "ledger-fixture-sum",
        '"visible_score"',
        'COALESCE(SUM(__autumn_cc_child."score"), 0)',
        ' AND (__autumn_cc_child."published" = TRUE) AND (__autumn_cc_child."score" > 0)',
    ),
]


def ground_truth(aggregate, flt, parent='"posts"'):
    return (
        f'(SELECT {aggregate} FROM "comments" AS __autumn_cc_child '
        f'WHERE __autumn_cc_child."post_id" = {parent}."id"{flt})'
    )


def repair_update(column, aggregate, flt, ids):
    if MODE == "twice":
        gt = ground_truth(aggregate, flt)
        return (
            f'UPDATE "posts" SET {column} = {gt} '
            f'WHERE "posts"."id" IN ({ids}) '
            f'AND "posts".{column} IS DISTINCT FROM {gt}'
        )
    if MODE == "once":
        gt = ground_truth(aggregate, flt, "__autumn_cc_truth")
        return (
            f'UPDATE "posts" SET {column} = __autumn_cc_truth.value '
            f'FROM (SELECT __autumn_cc_truth.id, {gt} AS value '
            f'FROM unnest(ARRAY[{ids}]::BIGINT[]) AS __autumn_cc_truth (id) OFFSET 0) '
            f'AS __autumn_cc_truth '
            f'WHERE "posts"."id" IN ({ids}) AND "posts"."id" = __autumn_cc_truth.id '
            f'AND "posts".{column} IS DISTINCT FROM __autumn_cc_truth.value'
        )
    raise SystemExit(f"unknown mode {MODE}")


def q(s):
    return "'" + s.replace("'", "''") + "'"


ids = [int(line) for line in open(IDS) if line.strip()]
pages = [ids[i : i + BATCH] for i in range(0, len(ids), BATCH)]

out = []
# ensure_derivations at boot: enqueue each changed definition.
for name, h, *_ in DERIVATIONS:
    out.append(
        f"INSERT INTO {STATE} (name, definition_hash, backfill_state, checkpoint, "
        f"backfilled_rows, updated_at) VALUES ({q(name)}, {q(h)}, 'pending', NULL, 0, "
        f"CURRENT_TIMESTAMP) ON CONFLICT (name) DO UPDATE SET "
        f"definition_hash = excluded.definition_hash, backfill_state = 'pending', "
        f"checkpoint = NULL, backfilled_rows = 0, updated_at = CURRENT_TIMESTAMP;"
    )
out.append(
    f"SELECT name, definition_hash, backfill_state, checkpoint, backfilled_rows, "
    f"CAST(updated_at AS TEXT) AS updated_at FROM {STATE} ORDER BY name;"
)
out.append(
    f"PREPARE lock_state(text) AS SELECT definition_hash, backfill_state, checkpoint "
    f"FROM {STATE} WHERE name = $1 FOR UPDATE;"
)
out.append('PREPARE first_page AS SELECT "id" AS id FROM "posts" ORDER BY "id" LIMIT %d;' % BATCH)
out.append(
    'PREPARE next_page(bigint) AS SELECT "id" AS id FROM "posts" WHERE "id" > $1 '
    'ORDER BY "id" LIMIT %d;' % BATCH
)
out.append(
    f"PREPARE complete(text, text) AS UPDATE {STATE} SET backfill_state = 'complete', "
    f"updated_at = CURRENT_TIMESTAMP WHERE name = $1 AND definition_hash = $2;"
)
for name, h, column, aggregate, flt in DERIVATIONS:
    checkpoint = None
    for page in pages + [[]]:
        out.append("BEGIN;")
        out.append(f"EXECUTE lock_state({q(name)});")
        if checkpoint is None:
            out.append("EXECUTE first_page;")
        else:
            out.append(f"EXECUTE next_page({checkpoint});")
        if not page:
            out.append(f"EXECUTE complete({q(name)}, {q(h)});")
            out.append("COMMIT;")
            break
        id_list = ",".join(str(i) for i in page)
        out.append(
            f'SELECT "id" AS id FROM "posts" WHERE "id" IN ({id_list}) '
            f'ORDER BY "id" FOR UPDATE;'
        )
        out.append(repair_update(column, aggregate, flt, id_list) + ";")
        out.append(
            f"UPDATE {STATE} SET checkpoint = {page[-1]}, "
            f"backfilled_rows = backfilled_rows + {len(page)}, backfill_state = 'running', "
            f"updated_at = CURRENT_TIMESTAMP WHERE name = {q(name)} AND definition_hash = {q(h)};"
        )
        out.append("COMMIT;")
        checkpoint = page[-1]

with open(OUT, "w") as f:
    f.write("\n".join(out) + "\n")
