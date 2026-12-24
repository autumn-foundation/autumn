#!/usr/bin/env python3
"""Write the SQL that the Postgres job worker ships, one file per statement.

Usage: extract_sql.py OUT_DIR [REPO_ROOT]
Reads crates/autumn-web/src/job/{pg_worker,postgres}.rs. Applies Rust's
backslash-newline continuation, so each file holds the text byte for byte.
The enqueue comes from ../job-unique-enqueue/extract_sql.py (insert.sql).
"""
import re
import subprocess
import sys
from pathlib import Path

here = Path(__file__).resolve().parent
out = Path(sys.argv[1])
root = Path(sys.argv[2]) if len(sys.argv) > 2 else here.parents[2]
job = root / "crates/autumn-web/src/job"
worker, postgres = (job / "pg_worker.rs").read_text(), (job / "postgres.rs").read_text()


def literal(src: str, fn: str) -> str:
    """The first SQL string literal in the body of `fn`."""
    body = src[re.search(rf"\bfn {fn}\(", src).start():]
    body = body[: body.index("\n}\n")]
    call = r"sql_query\(\s*(?:format!\(\s*)?" if "sql_query(" in body else r"format!\(\s*"
    text = re.search(call + r'"(.*?)(?<!\\)"', body, re.S).group(1)
    return re.sub(r"\\\n\s*", "", text)


cols = re.search(r'const PG_JOB_SELECT_COLS: &str = "(.*?)";', postgres, re.S).group(1)
cols = re.sub(r"\\\n\s*", "", cols)  # the first const is the one without telemetry-otlp
sql = {
    "survey": literal(worker, "pg_update_concurrency_blocked_gauges"),
    "depth": literal(worker, "pg_update_queue_depth_gauges"),
    "recover": literal(worker, "pg_recover_stale_claims"),
    "ack": literal(worker, "pg_ack_success"),
    "claim": literal(postgres, "pg_claim_sql_single_queue"),
}
out.mkdir(parents=True, exist_ok=True)
for name, text in sql.items():
    # A shared SQL fragment is spliced in with `{CONST}`.
    for const in re.findall(r"\{([A-Z_]+)\}", text):
        value = cols if const == "PG_JOB_SELECT_COLS" else re.sub(
            r"\\\n\s*", "", re.search(rf'const {const}: &str =\s*"(.*?)(?<!\\)";', postgres, re.S).group(1))
        text = text.replace("{" + const + "}", value)
    assert "{" not in text, text
    (out / f"{name}.sql").write_text(text + "\n")
subprocess.run([sys.executable, here.parent / "job-unique-enqueue/extract_sql.py", out, job / "postgres.rs"], check=True)
