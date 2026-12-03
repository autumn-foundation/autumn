#!/usr/bin/env python3
"""Write the five sweep variants that ctid-matrix.sh measures.

Give it data_retention.rs from before the ctid change:
`git show 1e9446f:crates/autumn-web/src/data_retention.rs`. It writes A.rs to
E.rs and R.rs into <out_dir>:

  A  key IN (sub-select), index order for jobs, hooks and tracking (before)
  B  ctid, index order for jobs, hooks and tracking
  C  ctid, index order for hooks and tracking only (after)
  D  ctid, no index order
  E  key IN (sub-select), index order for hooks and tracking only
  R  key IN (sub-select), no index order (the last release)

    ctid-variants.py <data_retention.rs> <out_dir>
"""
import sys
from pathlib import Path

src = Path(sys.argv[1]).read_text()
out = Path(sys.argv[2])
out.mkdir(parents=True, exist_ok=True)

KEY_IN = ('"DELETE FROM {table} WHERE {predicate} AND {key} IN \\\n'
          '             (SELECT {key} FROM {table} WHERE {predicate}{order} LIMIT $2)"')
CTID = ('"DELETE FROM {table} WHERE {predicate} AND ctid = ANY(ARRAY(\\\n'
        '             SELECT ctid FROM {table} WHERE {predicate}{order} LIMIT $2))"')
JOBS = 'RetentionDataset::JobHistory => Some("status DESC, finished_at"),'
HOOKS = 'RetentionDataset::CommitHooks => Some("finished_at"),'
TRACK = 'RetentionDataset::JobTracking => Some("updated_at"),'
for needle in (KEY_IN, JOBS, HOOKS, TRACK):
    assert src.count(needle) == 1, needle


def no_order(text, arm):
    return text.replace(arm, arm.split(" =>")[0] + " => None,")


b = src.replace(KEY_IN, CTID)
c = no_order(b, JOBS)
variants = {
    "A": src,
    "B": b,
    "C": c,
    "D": no_order(no_order(c, HOOKS), TRACK),
    "E": no_order(src, JOBS),
    "R": no_order(no_order(no_order(src, JOBS), HOOKS), TRACK),
}
for name, text in variants.items():
    (out / f"{name}.rs").write_text(text)
