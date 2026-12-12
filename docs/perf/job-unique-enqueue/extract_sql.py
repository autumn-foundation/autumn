#!/usr/bin/env python3
"""Write the enqueue SQL that crates/autumn-web/src/job/postgres.rs ships (pg_insert_job without
telemetry-otlp, and pg_evict_expired_unique_key) as pgbench-ready SQL files.

Usage: extract_sql.py OUT_DIR [JOB_RS]
Writes OUT_DIR/insert.sql and OUT_DIR/evict.sql, with the $n placeholders
the store binds, unchanged. A source that ships one INSERT text per window
(DEDUP_GUARD_INFLIGHT, DEDUP_GUARD_TTL) gives insert.sql the plain and
in-flight-window text and insert_ttl.sql the TTL-window one; an older
source (one DEDUP_GUARD with a CASE on $8) writes insert.sql only.
"""
import re
import sys
from pathlib import Path

out = Path(sys.argv[1])
src_path = Path(sys.argv[2]) if len(sys.argv) > 2 else Path(__file__).resolve().parents[3] / "crates/autumn-web/src/job/postgres.rs"
src = src_path.read_text()


def rust_str(body: str) -> str:
    # A Rust string literal body: `\` + newline skips the newline and the
    # leading whitespace of the next line; `\"` is a quote.
    body = re.sub(r"\\\n\s*", "", body)
    return body.replace('\\"', '"')


def literal_after(text: str, marker: str) -> str:
    i = text.index(marker) + len(marker)
    j = i
    while True:
        j = text.index('"', j)
        if text[j - 1] != "\\":
            break
        j += 1
    return rust_str(text[i:j])


fn = src[src.index("async fn pg_insert_job("):]
fn = fn[: fn.index("\n}\n")]
conflict = literal_after(fn, 'const UNIQUE_CONFLICT: &str = "')
tmpl = literal_after(fn, '#[cfg(not(feature = "telemetry-otlp"))]\n    let query = diesel::sql_query(format!(\n        "')
inserts = {}
if "const DEDUP_GUARD_TTL" in fn:
    for out_name, const in (("insert.sql", "DEDUP_GUARD_INFLIGHT"), ("insert_ttl.sql", "DEDUP_GUARD_TTL")):
        guard = literal_after(fn, f'const {const}: &str = "')
        inserts[out_name] = tmpl.replace("{dedup_guard}", guard).replace("{UNIQUE_CONFLICT}", conflict)
else:
    guard = literal_after(fn, 'const DEDUP_GUARD: &str = "')
    inserts["insert.sql"] = tmpl.replace("{DEDUP_GUARD}", guard).replace("{UNIQUE_CONFLICT}", conflict)
for text in inserts.values():
    assert "{" not in text, text

ev = src[src.index("async fn pg_evict_expired_unique_key("):]
evict = literal_after(ev, 'diesel::sql_query(\n        "')

out.mkdir(parents=True, exist_ok=True)
for out_name, text in inserts.items():
    (out / out_name).write_text(text + "\n")
(out / "evict.sql").write_text(evict + "\n")
