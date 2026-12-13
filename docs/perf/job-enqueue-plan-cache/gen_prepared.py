#!/usr/bin/env python3
"""Write a psql workload that runs the shipped enqueue SQL as named prepared
statements on one connection, the way db::cached_sql runs them: prepared once,
executed N times, so the plan cache may switch to a generic plan after the
fifth run.

Usage: gen_prepared.py WORK_DIR N SEED
Reads WORK_DIR/insert.sql and evict.sql (../job-unique-enqueue/extract_sql.py),
and insert_ttl.sql if the source ships a separate TTL-window text. Writes
WORK_DIR/prepared.sql. Mix as ../job-unique-enqueue: 50% plain, 25%
running window (key user:<zipf 20,000>), 15% pending window (acct:<zipf
2,000>), 10% 1-hour TTL window (acct:<zipf 2,000>; the eviction UPDATE, then
the INSERT). Every $n gets the type diesel binds it with.
"""
import bisect, itertools, random, sys
from pathlib import Path
work, n, seed = Path(sys.argv[1]), int(sys.argv[2]), int(sys.argv[3])
split = (work / "insert_ttl.sql").exists()
ins = (work / "insert.sql").read_text().strip()
ev = (work / "evict.sql").read_text().strip()
rng = random.Random(seed)
def zipf(nmax, s):
    w = [1 / (k ** s) for k in range(1, nmax + 1)]
    c = list(itertools.accumulate(w)); t = c[-1]
    return lambda: bisect.bisect_left(c, rng.random() * t) + 1
uk, ak, rk = zipf(20000, 1.1), zipf(2000, 1.1), zipf(2000, 1.1)
out = [
  # diesel's bind types, in bind order ($1..$13)
  "PREPARE ins(text, text, text, integer, bigint, text, text, bigint, text, integer, timestamptz, text, bigint) AS " + ins + ";",
  ("PREPARE ins_ttl(text, text, text, integer, bigint, text, text, bigint, text, integer, timestamptz, text, bigint) AS " + (work / "insert_ttl.sql").read_text().strip() + ";") if split else "",
  "PREPARE ev(text, text, bigint) AS " + ev + ";",
]
def q(s): return "NULL" if s is None else "'" + s + "'"
for i in range(n):
    r = rng.random(); jid = f"e{seed}-{i}"
    if r < .50: name, key, tag, ttl = "webhook.send", None, None, None
    elif r < .75: name, key, tag, ttl = "digest.send", f"user:{uk()}", "running", None
    elif r < .90: name, key, tag, ttl = "sync.pull", f"acct:{ak()}", "pending", None
    else: name, key, tag, ttl = "report.build", f"acct:{rk()}", "ttl", "3600000"
    if ttl: out.append(f"EXECUTE ev({q(name)}, {q(key)}, {ttl});")
    stmt = "ins_ttl" if (split and ttl) else "ins"
    out.append(f"EXECUTE {stmt}({q(jid)}, {q(name)}, '{{\"n\": {i}}}', 5, 250, {q(key)}, {q(tag)}, {ttl or 'NULL'}, NULL, NULL, NULL, 'default', NULL);")
(work / "prepared.sql").write_text("\n".join(out) + "\n")
