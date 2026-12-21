#!/usr/bin/env python3
"""Seeded fixture and workload for the outbound webhook dispatch harness.

  gen.py <platform|tenant> <N> <sql.json> <outdir>

Writes <outdir>/subs.tsv (the subscription rows, for \\copy) and
<outdir>/workload.sql (PREPARE once, then EXECUTE in the order the store
issues the statements).

Shapes:
* platform: 60 platform-wide topics. Each subscription picks 1 to ~8 of
  them, zipf(1.0) by topic popularity. Events are zipf(1.0) over the same
  topics, so a popular event fans out to many subscriptions.
* tenant: topics carry the tenant ("t42.order.created"), the only way to
  scope a dispatch with this API. N/2 tenants, ~2 subscriptions each, each
  on 1 to ~6 of 12 event types. Events pick a tenant zipf(0.8) and an event
  type zipf(1.0), so a dispatch matches 0 to a few subscriptions.

Status mix in both: 95% active, 3% failed (50 failures), 2% disabled; 2% of
active ones carry 1 to 4 failures. Ids are random (uuid4), as an app's
"sub_<random>" ids are, so id order is not heap order.

Per matched active subscription the workload issues what dispatch and the
delivery job issue: the pending log (BEGIN, upsert, COMMIT), then the job's
log read and subscription read, the 2xx log with REACTIVATE_SQL in one
transaction, and REACTIVATE_SQL again (reset_subscription_after_success).
The job queue's own statements are not replayed.
"""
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
    # The same event sequence at every size; fewer at the larger sizes, whose
    # fan-out is wider, so the replay stays a few million statements.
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


PAYLOAD = q('{"id":"evt_7f3a","total_minor":129900,"currency":"USD","items":[{"sku":"A-100","qty":2}],"note":"' + "x" * 700 + '"}')
HEADERS = q('{"content-type":"application/json","webhook-id":"wh","webhook-timestamp":"1762880000","webhook-signature":"v1,' + "s" * 44 + '"}')
dispatch_takes_topic = "$1" in sql["dispatch"]

lines = [
    f"PREPARE dispatch{'(text)' if dispatch_takes_topic else ''} AS {sql['dispatch']};",
    "PREPARE upsert(text, text, text, text, text, integer, text, bigint, integer, integer, boolean, text, bigint) AS "
    + sql["upsert"] + ";",
    f"PREPARE reactivate(text) AS {sql['reactivate']};",
    f"PREPARE log_by_id(text) AS {sql['log_by_id']};",
    f"PREPARE sub_by_id(text) AS {sql['sub_by_id']};",
    "\\o /dev/null",
]
deliveries = 0
ts = 1766102400000
for e, topic in enumerate(events):
    lines.append(f"EXECUTE dispatch({q(topic)});" if dispatch_takes_topic else "EXECUTE dispatch;")
    sent = []
    for sid in subscribers.get(topic, []):
        deliveries += 1
        lid = q(f"log_{e:05d}_{deliveries:08d}")
        ts += 7
        sent.append((lid, sid))
        lines += ["BEGIN;",
                  f"EXECUTE upsert({lid}, {q(sid)}, {q(topic)}, {PAYLOAD}, '{{}}', NULL, NULL, 0, 1, 5, false, NULL, {ts});",
                  "COMMIT;"]
    for lid, sid in sent:
        lines += [f"EXECUTE log_by_id({lid});", f"EXECUTE sub_by_id({q(sid)});", "BEGIN;",
                  f"EXECUTE upsert({lid}, {q(sid)}, {q(topic)}, {PAYLOAD}, {HEADERS}, 200, 'ok', 120, 1, 5, false, NULL, {ts + 5});",
                  f"EXECUTE reactivate({q(sid)});", "COMMIT;", f"EXECUTE reactivate({q(sid)});"]
lines.append("\\o")
(outdir / "workload.sql").write_text("\n".join(lines) + "\n")
print(f"shape={shape} subscriptions={n} active={active} events={len(events)} deliveries={deliveries}", file=sys.stderr)
