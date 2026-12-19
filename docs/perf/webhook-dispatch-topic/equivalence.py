#!/usr/bin/env python3
"""Result equivalence for the dispatch read of the subscriptions.

  equivalence.py <old sql.json> <new sql.json>

PGDATABASE names a database that run.sh built. The script adds edge-case
subscriptions in a transaction it rolls back, then for every topic in the
table plus edge topics compares what `get_subscriptions` returns:

* old: the old statement's rows (run once when it binds no topic), then the Rust filter (event_topics parsed as
  a JSON array of strings, kept when it holds the topic exactly), in the
  statement's order;
* new: the new statement's rows (topic bound as $1 when it takes one), then
  the same Rust filter.

The two lists of full rows must be identical, in order.
"""
import json
import random
import subprocess
import sys

old = json.load(open(sys.argv[1]))["dispatch"]
new = json.load(open(sys.argv[2]))["dispatch"]
FS, RS = "\x1f", "\x1e"

EDGE_ROWS = [
    # (id, event_topics text, status)
    ("sub_edge_nul", json.dumps(["order.created", "x\u0000y"], separators=(",", ":")), "active"),
    ("sub_edge_nul_only", json.dumps(["x\u0000y"], separators=(",", ":")), "active"),
    ("sub_edge_ascii_escaped", json.dumps(["commande.créée", "order.paid"]), "active"),
    ("sub_edge_raw_utf8", json.dumps(["commande.créée"], ensure_ascii=False), "active"),
    ("sub_edge_spaces", '[ "order.created" ,\t "order.paid" ]', "active"),
    ("sub_edge_dupes", '["order.created","order.created"]', "active"),
    ("sub_edge_empty", "[]", "active"),
    ("sub_edge_case", '["Order.Created"]', "active"),
    ("sub_edge_trailing_space", '["order.created "]', "active"),
    ("sub_edge_quotes", json.dumps(['say "hi"', "back\\slash", "50% off_now"]), "active"),
    ("sub_edge_escaped_slash", '["order\\/created"]', "active"),
    ("sub_edge_escaped_letter", '["\\u006frder.created"]', "active"),
    ("sub_edge_backslash_u0000", json.dumps(["a\\u0000b"]), "active"),
    ("sub_edge_long", json.dumps(["t" * 300, "order.created"]), "active"),
    ("sub_edge_failed", '["order.created"]', "failed"),
    ("sub_edge_disabled", '["order.created"]', "disabled"),
    ("sub_edge_upper_status", '["order.created"]', "ACTIVE"),
    # Ids that sort differently byte-wise and under the collation.
    ("sub-edge-b", '["order.created"]', "active"),
    ("sub_edge_a", '["order.created"]', "active"),
    ("SUB_EDGE_Z", '["order.created"]', "active"),
]
EDGE_TOPICS = ["order.created", "order.paid", "commande.créée", "Order.Created", "order.created ",
               'say "hi"', "back\\slash", "50% off_now", "order/created", "t" * 300, "a\\u0000b",
               "", "no.such.topic", "order.%", "order._reated", "%"]


def lit(s):
    return "'" + s.replace("'", "''") + "'"


def rows_for(stmt, topic):
    sql = stmt.replace("$1", lit(topic) + "::text") if "$1" in stmt else stmt
    return sql


def rust_filter(rows, topic):
    out = []
    for r in rows:
        topics = json.loads(r[2])
        if not (isinstance(topics, list) and all(isinstance(t, str) for t in topics)):
            raise SystemExit(f"row {r[0]} is not a JSON array of strings")
        if topic in topics:
            out.append(r)
    return out


setup = ["BEGIN;"]
for sid, topics, status in EDGE_ROWS:
    setup.append("INSERT INTO autumn_webhook_subscriptions VALUES "
                 f"({lit(sid)}, 'https://edge.example.com/h', {lit(topics)}, 'whsec_edge', {lit(status)}, 0);")
script_topics = None
# Every topic in the table, plus the edge ones.
listing = subprocess.run(
    ["psql", "-X", "-At", "-c",
     "SELECT DISTINCT t FROM autumn_webhook_subscriptions, jsonb_array_elements_text(event_topics::jsonb) t ORDER BY t"],
    check=True, capture_output=True, text=True).stdout.split("\n")
# Every topic up to 300; past that a seeded sample of 300 (the tenant shape
# has one topic per tenant and event type).
listing = [t for t in listing if t]
if len(listing) > 300:
    listing = sorted(random.Random(11).sample(listing, 300))
topics = listing + EDGE_TOPICS
# A statement without $1 returns the same rows for every topic: run it once.
queries = [rows_for(old, "")] if "$1" not in old else [rows_for(old, t) for t in topics]
queries += [rows_for(new, t) for t in topics]
script = "\n".join(setup) + "\n" + "\n".join(
    f"\\echo {RS}Q{i}\n" + q + ";" for i, q in enumerate(queries)) + "\nROLLBACK;\n"
res = subprocess.run(["psql", "-X", "-q", "-At", "-F", FS, "-v", "ON_ERROR_STOP=1"],
                     input=script, check=True, capture_output=True, text=True).stdout
chunks = res.split(RS + "Q")[1:]
results = {}
for c in chunks:
    head, _, body = c.partition("\n")
    results[int(head)] = [line.split(FS) for line in body.split("\n") if line]

same = differ = matched_rows = 0
raw_old = raw_new = 0
for i, t in enumerate(topics):
    o = results[0] if "$1" not in old else results[i]
    n = results[(1 if "$1" not in old else len(topics)) + i]
    raw_old += len(o)
    raw_new += len(n)
    fo, fn = rust_filter(o, t), rust_filter(n, t)
    if fo == fn:
        same += 1
        matched_rows += len(fo)
    else:
        differ += 1
        print(f"DIFF topic={t!r}: old {len(fo)} rows, new {len(fn)} rows")
print(f"topics={len(topics)} identical={same} different={differ} "
      f"delivered_rows={matched_rows} statement_rows_old={raw_old} statement_rows_new={raw_new}")
sys.exit(1 if differ else 0)
