#!/usr/bin/env python3
"""Summarize run.sh outputs (docs/perf/sync-tombstone-gc/*.txt) into the README table."""
import re, sys, glob, os
d = os.path.dirname(os.path.abspath(__file__))
def stmt(text, name):
    for line in text.splitlines():
        if f"PREPARE {name}(" in line and "|" in line:
            cols = [c.strip() for c in line.split("|")]
            return cols
    return None
print("| rows | up_to | variant | sweep buffers | sweep disk reads | sweep rows read at scan | push buffers (fetch+upsert) | upsert WAL bytes | pull buffers (horizon+pull) | sweep share of day |")
print("|---:|:--|:--|---:|---:|---:|---:|---:|---:|---:|")
for n in ("200000", "1000000", "3000000"):
    for u in ("retention", "all"):
        for v in ("baseline", "partial"):
            p = f"{d}/{v}-{n}-{u}.txt"
            if not os.path.exists(p): continue
            t = open(p).read()
            gc = stmt(t, "gc"); f = stmt(t, "fetch_rows"); up = stmt(t, "upsert_rows")
            h = stmt(t, "horizon"); pl = stmt(t, "pull")
            gcb = int(gc[2]); push = int(f[2]) + int(up[2]); pull = int(h[2]) + int(pl[2])
            m = re.search(r"Rows Removed by Filter: (\d+)", t)
            scanned = int(m.group(1)) + int(gc[1]) if m else None
            if scanned is None:
                m = re.search(r"Bitmap Index Scan.*?rows=(\d+) loops", t)
                scanned = int(m.group(1)) if m else "?"
            print(f"| {int(n):,} | {u} | {v} | {gcb:,} | {int(gc[4]):,} | {scanned:,} | {push:,} | {int(up[5]):,} | {pull:,} | {100*gcb/(gcb+push+pull):.1f}% |")
