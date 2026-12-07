#!/usr/bin/env python3
"""Print the retention sweep's Postgres SQL from crates/autumn-web/src/data_retention.rs.

run.sh sources the output, so the harness measures the statements the source
at the checked-out commit issues: the table, the COUNT and the batched DELETE
of each dataset, with every `{placeholder}` of the format! strings filled in.
`$1` is the cutoff. In a DELETE with a sub-select, `$2` is the batch size. A
heap-order dataset also gets `<VAR>_SELECT` ($2 batch size, $3 start tuple
id), and its DELETE takes the selected tuple ids as `$2`.

    extract_sql.py [path/to/data_retention.rs]
"""
import re
import shlex
import sys
from pathlib import Path

SRC = Path(sys.argv[1]) if len(sys.argv) > 1 else (
    Path(__file__).resolve().parents[3] / "crates/autumn-web/src/data_retention.rs")
text = SRC.read_text()


def literals(chunk):
    """The Rust string literals in `chunk`, in order, with `//` comments skipped."""
    out, i = [], 0
    while i < len(chunk):
        if chunk.startswith("//", i):
            nl = chunk.find("\n", i)
            i = len(chunk) if nl < 0 else nl
        elif chunk[i] == '"':
            j, buf = i + 1, []
            while chunk[j] != '"':
                if chunk[j] == "\\" and chunk[j + 1] == "\n":
                    j += 2
                    while chunk[j] in " \t\n":
                        j += 1
                    continue
                buf.append(chunk[j])
                j += 1
            out.append("".join(buf))
            i = j + 1
        else:
            i += 1
    return out


def fn_body(name):
    start = text.index(f"fn {name}(")
    open_ = text.index("{", text.index(")", start))
    depth, i = 0, open_
    while True:
        depth += {"{": 1, "}": -1}.get(text[i], 0)
        if depth == 0:
            return text[open_:i]
        i += 1


def arm(fn, dataset):
    """The literals of `dataset`'s match arm in `fn`, up to the next arm."""
    body = fn_body(fn)
    m = re.search(rf"RetentionDataset::{dataset}\b[^=]*=>", body)
    if not m:
        return None
    rest = body[m.end():]
    nxt = re.search(r"\n\s*(?:\|\s*)?RetentionDataset::\w+|\n\s*_\s*=>", rest)
    return literals(rest[: nxt.start() if nxt else len(rest)])


def lookup(fn, dataset):
    got = arm(fn, dataset)
    if got:
        return got[0]
    return literals(fn_body(fn).split("_ =>", 1)[1])[0]


# The batch is in `postgres_batch`: a DELETE in index order, or a SELECT and a
# DELETE in heap order. Older revisions have one DELETE in `postgres_batch_sql`,
# `sweep_batch_sql` or `sweep_postgres`.
count = next(s for s in literals(fn_body("count_stale")) if s.startswith("SELECT COUNT"))
if "fn postgres_batch(" in text:
    found = literals(fn_body("postgres_batch"))
    index_delete = next(s for s in found if s.startswith("DELETE FROM") and "ORDER BY" in s)
    heap_select = next(s for s in found if s.startswith("SELECT ctid"))
    heap_delete = next(s for s in found if s.startswith("DELETE FROM") and "ORDER BY" not in s)
else:
    batch_fn = next(f for f in ("postgres_batch_sql", "sweep_batch_sql", "sweep_postgres")
                    if f"fn {f}(" in text)
    index_delete = next(s for s in literals(fn_body(batch_fn)) if s.startswith("DELETE FROM"))
    heap_select = heap_delete = None


def order(dataset):
    """`sweep_order` of `dataset`, or None where it leaves the order to the planner."""
    got = arm("sweep_order", dataset)
    if got is None:
        sys.exit(f"extract_sql.py: no `sweep_order` arm names {dataset}")
    return got[0] if got else None


# Per-dataset helpers the batch format! may name, besides the table and
# predicate. `key` is the primary key: equivalence.sh sorts the survivors by it.
# A one-DELETE revision formats `{order}` as " ORDER BY <order>", or "".
KEYS = {"JobTracking": "key"}


def fill(sql, values, dataset):
    for ph in set(re.findall(r"\{(\w+)\}", sql)) - set(values):
        if ph == "key":
            values[ph] = KEYS.get(dataset, "id")
        elif ph == "order":
            got = order(dataset)
            values[ph] = got if heap_select else (f" ORDER BY {got}" if got else "")
    return sql.format(**values)


for var, dataset in (("JOBS", "JobHistory"), ("TRACK", "JobTracking"),
                     ("HOOKS", "CommitHooks"), ("EXP", "ExperimentAssignments")):
    table, predicate = arm("stale_row_predicate", dataset)[:2]
    values = {"table": table, "predicate": predicate}
    print(f"{var}_TABLE={shlex.quote(table)}")
    print(f"{var}_COUNT={shlex.quote(count.format(**values))}")
    if heap_select and order(dataset) is None:
        print(f"{var}_SELECT={shlex.quote(fill(heap_select, values, dataset))}")
        print(f"{var}_BATCH={shlex.quote(fill(heap_delete, values, dataset))}")
    else:
        print(f"{var}_BATCH={shlex.quote(fill(index_delete, values, dataset))}")
