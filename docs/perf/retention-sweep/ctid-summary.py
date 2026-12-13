#!/usr/bin/env python3
"""Print the buffers of each batch DELETE pass that ctid-matrix.sh measured.

Each cell is the pass's shared buffers and the change against variant A.
WAL is in MB. It moves with where checkpoints fall, so it is not compared.

    ctid-summary.py <out_dir>
"""
import glob
import os
import re
import sys

rows = {}
for path in sorted(glob.glob(os.path.join(sys.argv[1], "sb*-*-*.txt"))):
    tag, variant, n = os.path.basename(path)[:-4].split("-")
    table = None
    for line in open(path):
        m = re.match(r"== (\w+)", line)
        if m:
            table = m.group(1)
        if line.strip().startswith("delete batch"):
            cells = [c.strip() for c in line.split("|")]
            rows[(tag, int(n), table, variant)] = (int(cells[3]), int(cells[7]))

TABLES = ["autumn_jobs", "autumn_job_tracking", "autumn_repository_commit_hooks",
          "autumn_experiment_assignments"]
for tag in ("sb128", "sb2g"):
    for table in TABLES:
        print(f"\n{tag} {table}: buffers (against A) [WAL MB]")
        for n in (100000, 400000, 1000000):
            base = rows.get((tag, n, table, "A"))
            if not base:
                continue
            cells = [f"{n:>8}"]
            for v in "ABCDER":
                r = rows.get((tag, n, table, v))
                if r:
                    delta = (r[0] - base[0]) * 100 / base[0]
                    cells.append(f"{v}={r[0]:>10,} ({delta:+4.0f}%) [{r[1] / 1e6:.0f}]")
            print("  ".join(cells))
