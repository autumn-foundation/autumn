#!/usr/bin/env python3
"""Summarize the baseline-*/after-* runs of this harness as a markdown table."""
import pathlib
import re

HERE = pathlib.Path(__file__).parent


def parse(path):
    text = path.read_text().splitlines()
    out = {"wal_lsn": int(re.search(r"wal_bytes_lsn=(\d+)", "\n".join(text)).group(1))}
    for i, line in enumerate(text):
        if line.lstrip().startswith("calls"):
            cols = [c.strip() for c in line.split("|")]
            vals = [v.strip() for v in text[i + 2].split("|")]
            out.update(dict(zip(cols, vals)))
        if line.lstrip().startswith("n_tup_upd"):
            vals = [v.strip() for v in text[i + 2].split("|")]
            out["hot"] = vals[1]
        if line.lstrip().startswith("heap"):
            vals = [v.strip() for v in text[i + 2].split("|")]
            out["idx"], out["toast"] = vals[1], vals[2]
        if "_bytes=" in line or "_size=" in line:
            out["toast_bytes"] = re.search(r"toast_(?:bytes|size)=(\d+)", line).group(1)
    return out


def pct(a, b):
    return f"{100.0 * (int(b) - int(a)) / int(a):+.1f}%"


print("| fixture | workload | variant | buffers | GIN idx buffers | TOAST buffers | WAL bytes (pgss) | WAL records | HOT updates | TOAST relation bytes after |")
print("|:--|:--|:--|---:|---:|---:|---:|---:|---:|---:|")
for fixture in ("long", "short"):
    for work in ("reindex-unchanged", "reindex-changed20", "reindex-changed100", "backfill"):
        b = HERE / f"baseline-{fixture}-{work}.txt"
        a = HERE / f"after-{fixture}-{work}.txt"
        if not (b.exists() and a.exists()):
            continue
        rb, ra = parse(b), parse(a)
        for name, r in (("baseline", rb), ("keep", ra)):
            delta = name == "keep"
            buf = r["buffers"] + (f" ({pct(rb['buffers'], ra['buffers'])})" if delta else "")
            wal = r["wal_bytes"] + (f" ({pct(rb['wal_bytes'], ra['wal_bytes'])})" if delta else "")
            print(f"| {fixture} | {work} | {name} | {buf} | {r['idx']} | {r['toast']} | {wal} | {r['wal_records']} | {r['hot']} | {r['toast_bytes']} |")
