#!/usr/bin/env python3
"""Before/after table from the run.sh reports: summarize.py <dir>."""
import re
import sys
from pathlib import Path

d = Path(sys.argv[1])

def parse(path):
    text = path.read_text()
    upd = {"buffers": 0, "wal_records": 0, "wal_bytes": 0, "wal_fpi": 0, "calls": 0}
    sel = tot = 0
    for line in text.splitlines():
        cols = [c.strip() for c in line.split("|")]
        if len(cols) == 12 and cols[1].isdigit():
            q, calls, buf = cols[0], int(cols[1]), int(cols[2])
            tot += buf
            if q.startswith("UPDATE autumn_job_tracking"):
                upd["calls"] += calls
                upd["buffers"] += buf
                upd["wal_records"] += int(cols[7])
                upd["wal_fpi"] += int(cols[8])
                upd["wal_bytes"] += int(cols[9])
            if q.startswith("SELECT record"):
                sel = buf
    t = re.search(r"n_tup_hot_upd.*\n-+.*\n\s*(\d+)\s*\|\s*(\d+)\s*\|\s*(\d+)", text)
    hot = int(t.group(3)) if t else 0
    return upd, sel, tot, hot

def pct(a, b):
    return f"{100.0 * (b - a) / a:+.1f}%"

print("| rows | UPDATE buffers | UPDATE WAL records | UPDATE WAL bytes (FPI) | HOT updates | SELECT buffers | all buffers |")
print("|---|---|---|---|---|---|---|")
for n in (200000, 1000000, 3000000):
    b, a = parse(d / f"baseline-{n}.txt"), parse(d / f"after-{n}.txt")
    print(f"| {n:,} | {b[0]['buffers']:,} → {a[0]['buffers']:,} ({pct(b[0]['buffers'], a[0]['buffers'])}) "
          f"| {b[0]['wal_records']:,} → {a[0]['wal_records']:,} ({pct(b[0]['wal_records'], a[0]['wal_records'])}) "
          f"| {b[0]['wal_bytes']:,} ({b[0]['wal_fpi']:,}) → {a[0]['wal_bytes']:,} ({a[0]['wal_fpi']:,}) ({pct(b[0]['wal_bytes'], a[0]['wal_bytes'])}) "
          f"| {b[3]:,} → {a[3]:,} of {b[0]['calls']:,} "
          f"| {b[1]:,} → {a[1]:,} ({pct(b[1], a[1])}) "
          f"| {b[2]:,} → {a[2]:,} ({pct(b[2], a[2])}) |")
