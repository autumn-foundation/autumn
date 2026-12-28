"""Prospect apparatus (non-production): judge the backtrace-cap runs.

Usage: judge.py <run-dir> <autumn-binary>
Compares each capped arm's triage families with arm A's in the same run,
against the lines in the pre-registration.
"""
import json, re, subprocess, sys
from pathlib import Path

runs, autumn = Path(sys.argv[1]), sys.argv[2]
KEYS = ["index/", "parse", "twin/first", "twin/second", "mid/x", "mid/y", "deep"]


def triage(log, *extra):
    p = subprocess.run([autumn, "logs", "triage", "--log", log, "--top", "50", *extra],
                       capture_output=True, text=True)
    return p.stdout + p.stderr


def families(text):
    """(route, count, site, marked NEW) of each panic family triage printed."""
    out = []
    for block in re.split(r"\n\n", text):
        if "handler panic captured" not in block:
            continue
        head = block.splitlines()
        first = next(l for l in head if re.match(r"\s+\d+\. ", l))
        site = next((l.strip()[3:] for l in head if l.strip().startswith("at ")), None)
        out.append((re.search(r"route=(\S+)", block)[1], int(re.search(r"x(\d+)", first)[1]),
                    site, "NEW" in first))
    return sorted(out, key=str)


for arm in "ASMH":
    for run in (1, 2, 3):
        log = runs / f"{arm}-run{run}.out"
        sizes = [len(l.encode()) for l in log.open() if "handler panic captured" in l]
        text = triage(log)
        (runs / f"{arm}-run{run}.triage.txt").write_text(text)
        fam = families(text)
        base = families((runs / f"A-run{run}.triage.txt").read_text())
        same = sorted((r, n) for r, n, *_ in fam) == sorted((r, n) for r, n, *_ in base)
        sites = all(f[2] for f in fam)
        ok = same and sites and max(sizes) <= 65536
        http = [l.split() for l in (runs / f"{arm}-run{run}.http").read_text().splitlines()]
        ms = sorted(float(h[2]) * 1000 for h in http)
        new = sum(f[3] for f in families(triage(log, "--baseline", runs / f"A-run{run}.out")))
        err = (runs / f"{arm}-run{run}.err").stat().st_size
        print(f"{arm} run{run}: events {len(sizes)} http500 {sum(h[1] == '500' for h in http)} "
              f"event bytes min {min(sizes)} max {max(sizes)} | families {len(fam)} "
              f"counts {[f[1] for f in fam]} sites {sum(bool(f[2]) for f in fam)} "
              f"distinct {len({f[2] for f in fam})} | pass {ok} | "
              f"stderr/panic {err // 21} median ms {ms[len(ms) // 2]:.1f} | NEW vs A {new}")
