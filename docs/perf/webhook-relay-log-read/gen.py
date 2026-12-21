#!/usr/bin/env python3
"""Seeded fixture and workload for the outbox-relayed webhook dispatch harness.

  gen.py <platform|tenant> <N> <sql.json> <outdir>

Writes <outdir>/subs.tsv (the subscription rows, for \\copy),
<outdir>/workload.sql (PREPARE once, then EXECUTE in the order the store
issues the statements) and <outdir>/relay_ids.txt (the delivery ids the
first relay reads, for explain.sh) and <outdir>/relay_ids_all.txt (each
event's ids, one event per line, for equivalence.sh).

Subscription shapes (the same seeds as docs/perf/webhook-dispatch-topic):
* platform: 60 platform-wide topics. Each subscription picks 1 to ~8 of
  them, zipf(1.0) by topic popularity. Events are zipf(1.0) over the same
  topics, so a popular event fans out to many subscriptions.
* tenant: topics carry the tenant ("t42.order.created"). N/2 tenants, ~2
  subscriptions each, on 1 to ~6 of 12 event types. Events pick a tenant
  zipf(0.8) and an event type zipf(1.0): 0 to a few subscriptions each.
Status mix: 95% active, 3% failed, 2% disabled. Ids are random.

Each event is one outbox message (`dispatch_in_tx`). The relay calls
`dispatch_for_message`: the dispatch read, then for each subscription the
read of the delivery log whose id comes from (message id, subscription id),
then the pending log (BEGIN, upsert, COMMIT) for each one with no log. The
store issues the log reads one per subscription (`get_delivery_log`), or one
per message (`get_delivery_logs_by_id`, `= ANY($1)`) when sql.json has it.
Then the delivery job of each log: log read, subscription read, the 2xx log
with REACTIVATE_SQL in one transaction, REACTIVATE_SQL again.

Relay re-sends: event e with e % 25 == 3 is relayed again after its
deliveries (every log has a result: the relay skips each one), and e % 50 ==
7 is relayed again before them (every log is pending: no write, the job is
enqueued again). The job queue's own statements are not replayed.
"""
import hashlib
import json
import pathlib
import random
import sys
import uuid

shape, n, sqlfile, outdir = sys.argv[1], int(sys.argv[2]), sys.argv[3], pathlib.Path(sys.argv[4])
sql = json.loads(pathlib.Path(sqlfile).read_text())
outdir.mkdir(parents=True, exist_ok=True)
rng = random.Random(4242 + n)

OBJECTS = ["order", "customer", "invoice", "payment", "refund", "subscription",
           "product", "shipment", "user", "account", "dispute", "payout"]
VERBS = ["created", "updated", "deleted", "paid", "failed"]
PLATFORM_TOPICS = [f"{o}.{v}" for o in OBJECTS for v in VERBS][:60]
EVENT_TYPES = PLATFORM_TOPICS[:12]
PLATFORM_EVENTS = {1000: 50, 10000: 20, 50000: 10}


def zipf_weights(k, s):
    return [1 / (i + 1) ** s for i in range(k)]


def pick_set(rng, k, weights, universe):
    chosen = set()
    while len(chosen) < k:
        chosen.add(rng.choices(range(len(universe)), weights=weights)[0])
    return [universe[c] for c in sorted(chosen)]


subs = []
if shape == "platform":
    w = zipf_weights(len(PLATFORM_TOPICS), 1.0)
    for _ in range(n):
        k = min(len(PLATFORM_TOPICS), int(rng.expovariate(1 / 2.2)) + 1)
        subs.append(pick_set(rng, k, w, PLATFORM_TOPICS))
    events = random.Random(7).choices(PLATFORM_TOPICS, weights=w, k=PLATFORM_EVENTS[n])
elif shape == "tenant":
    tenants = max(1, n // 2)
    w = zipf_weights(len(EVENT_TYPES), 1.0)
    for i in range(n):
        t = rng.randrange(tenants)
        k = min(len(EVENT_TYPES), int(rng.expovariate(1 / 1.8)) + 1)
        subs.append([f"t{t}.{e}" for e in pick_set(rng, k, w, EVENT_TYPES)])
    tw = zipf_weights(tenants, 0.8)
    order = list(range(tenants))
    rng.shuffle(order)
    picks = rng.choices(order, weights=tw, k=2000)
    events = [f"t{t}.{rng.choices(EVENT_TYPES, weights=w)[0]}" for t in picks]
else:
    sys.exit("shape must be platform or tenant")

rows = []
with open(outdir / "subs.tsv", "w") as f:
    for topics in subs:
        r = rng.random()
        status = "active" if r < .95 else ("failed" if r < .98 else "disabled")
        fails = 50 if status == "failed" else (rng.randint(1, 4) if rng.random() < .02 else 0)
        sid = "sub_" + uuid.UUID(int=rng.getrandbits(128), version=4).hex
        url = f"https://hooks.c{rng.randrange(10**6)}.example.com/autumn/webhooks/{rng.getrandbits(40):x}"
        secret = "whsec_" + "%064x" % rng.getrandbits(256)
        tl = json.dumps(topics, separators=(",", ":"))
        f.write("\t".join([sid, url, tl, secret, status, str(fails)]) + "\n")
        rows.append((sid, topics, status))

subscribers = {}
for sid, topics, status in sorted(rows):
    if status == "active":
        for t in topics:
            subscribers.setdefault(t, []).append(sid)
active = sum(1 for r in rows if r[2] == "active")


def q(s):
    return "'" + s.replace("'", "''") + "'"


def delivery_id(message_id, sub_id):
    """`delivery_id_for_message`: a v4 UUID from SHA-256 of the two ids."""
    d = hashlib.sha256(b"autumn.webhook.delivery\0" + message_id.encode() + b"\0" + sub_id.encode()).digest()
    return str(uuid.UUID(bytes=d[:16], version=4))


PAYLOAD = q('{"id":"evt_7f3a","total_minor":129900,"currency":"USD","items":[{"sku":"A-100","qty":2}],"note":"' + "x" * 700 + '"}')
HEADERS = q('{"content-type":"application/json","webhook-id":"wh","webhook-timestamp":"1762880000","webhook-signature":"v1,' + "s" * 44 + '"}')
batched = sql.get("logs_by_ids")
CHUNK = 10_000

lines = [
    f"PREPARE dispatch(text) AS {sql['dispatch']};",
    "PREPARE upsert(text, text, text, text, text, integer, text, bigint, integer, integer, boolean, text, bigint) AS "
    + sql["upsert"] + ";",
    f"PREPARE reactivate(text) AS {sql['reactivate']};",
    f"PREPARE log_by_id(text) AS {sql['log_by_id']};",
    f"PREPARE sub_by_id(text) AS {sql['sub_by_id']};",
]
if batched:
    lines.append(f"PREPARE logs_by_ids(text[]) AS {batched};")
lines.append("\\o /dev/null")
stats = {"deliveries": 0, "relays": 0, "log_reads": 0}
ts = 1766102400000


def relay(msg, topic, state):
    """One `dispatch_for_message`. `state` maps delivery id -> 'none' | 'pending' | 'done'."""
    global ts
    stats["relays"] += 1
    out = [f"EXECUTE dispatch({q(topic)});"]
    ids = [(delivery_id(msg, sid), sid) for sid in subscribers.get(topic, [])]
    stats["log_reads"] += len(ids)
    if batched:
        for i in range(0, len(ids), CHUNK):
            arr = "ARRAY[" + ",".join(q(lid) for lid, _ in ids[i:i + CHUNK]) + "]::text[]"
            out.append(f"EXECUTE logs_by_ids({arr});")
    for lid, sid in ids:
        if not batched:
            out.append(f"EXECUTE log_by_id({q(lid)});")
        if state.get(lid, "none") == "none":
            ts += 7
            out += ["BEGIN;",
                    f"EXECUTE upsert({q(lid)}, {q(sid)}, {q(topic)}, {PAYLOAD}, '{{}}', NULL, NULL, 0, 1, 5, false, NULL, {ts});",
                    "COMMIT;"]
            state[lid] = "pending"
    return out, ids


relay_lists = []
for e, topic in enumerate(events):
    msg = "msg_" + uuid.UUID(int=random.Random(e * 7919 + n).getrandbits(128), version=4).hex
    state = {}
    out, ids = relay(msg, topic, state)
    lines += out
    if e == 0:
        (outdir / "relay_ids.txt").write_text("".join(lid + "\n" for lid, _ in ids))
    relay_lists.append(",".join(lid for lid, _ in ids))
    if e % 50 == 7:
        lines += relay(msg, topic, state)[0]
    for lid, sid in ids:
        stats["deliveries"] += 1
        lines += [f"EXECUTE log_by_id({q(lid)});", f"EXECUTE sub_by_id({q(sid)});", "BEGIN;",
                  f"EXECUTE upsert({q(lid)}, {q(sid)}, {q(topic)}, {PAYLOAD}, {HEADERS}, 200, 'ok', 120, 1, 5, false, NULL, {ts + 5});",
                  f"EXECUTE reactivate({q(sid)});", "COMMIT;", f"EXECUTE reactivate({q(sid)});"]
        state[lid] = "done"
    if e % 25 == 3:
        lines += relay(msg, topic, state)[0]
lines.append("\\o")
(outdir / "workload.sql").write_text("\n".join(lines) + "\n")
(outdir / "relay_ids_all.txt").write_text("\n".join(relay_lists) + "\n")
print(f"shape={shape} subscriptions={n} active={active} events={len(events)} relays={stats['relays']} "
      f"relay_log_reads={stats['log_reads']} deliveries={stats['deliveries']} batched={bool(batched)}",
      file=sys.stderr)
