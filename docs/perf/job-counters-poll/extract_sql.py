#!/usr/bin/env python3
"""Write the SQL of one jobs-dashboard counter poll, in order.

Usage: extract_sql.py OUT_DIR [REPO_ROOT]
Writes OUT_DIR/poll.txt: one line per statement, "<psql bind arguments>|<SQL>".
Reads what the `jobs_counters` route of crates/autumn-admin-plugin calls: the
whole `snapshot`, or only `counts`. The SQL comes from
crates/autumn-web/src/job/pg_admin.rs. The worker's statements come from
../job-blocked-survey/extract_sql.py, one file each.
"""
import re
import subprocess
import sys
from pathlib import Path

here = Path(__file__).resolve().parent
out = Path(sys.argv[1])
root = Path(sys.argv[2]).resolve() if len(sys.argv) > 2 else here.parents[2]
job = root / "crates/autumn-web/src/job"
subprocess.run([sys.executable, here.parent / "job-blocked-survey/extract_sql.py", out, root], check=True)


def unescape(text: str) -> str:
    return re.sub(r"\\\n\s*", "", text)


cols = unescape(re.search(
    r'const PG_JOB_SELECT_COLS: &str = "(.*?)";', (job / "postgres.rs").read_text(), re.S).group(1))
src = (job / "pg_admin.rs").read_text()
texts = [unescape(t).replace("{PG_JOB_SELECT_COLS}", cols)
         for t in re.findall(r'"(SELECT(?:(?!").)*?FROM autumn_jobs(?:(?!").)*)"', src, re.S)]


def pick(*needles: str) -> str:
    """The one statement that has all `needles` (a leading `!` means: has not)."""
    found = [t for t in texts if all((n[1:] not in t) if n[0] == "!" else (n in t) for n in needles)]
    assert len(found) == 1, (needles, found)
    return found[0]


queue = pick("scheduled_count")
count = pick("COUNT(*)", "!{sort_col}")
since_count = pick("COUNT(*)", "{sort_col}").replace("{sort_col}", "finished_at")
page = pick("LIMIT", "{sort_col}", "!>= $2").replace("{sort_col}", "started_at")
since_page = pick("LIMIT", "{sort_col}", ">= $2").replace("{sort_col}", "finished_at")
counts = [
    ("", queue),
    ("running", count),
    ("completed :'day'", since_count),
    ("failed :'week'", since_count),
]
snapshot = [
    counts[0],
    ("25 0", pick("LIMIT", "run_at <= NOW()")),
    ("25 0", pick("LIMIT", "run_at > NOW()")),
    counts[1],
    ("running 25 0", page),
    counts[2],
    ("completed :'day' 25 0", since_page),
    counts[3],
    ("failed :'week' 25 0", since_page),
]
routes = (root / "crates/autumn-admin-plugin/src/routes.rs").read_text()
handler = routes[routes.index("async fn jobs_counters("):]
handler = handler[: handler.index("\n}\n")]
poll = counts if ".counts()" in handler else snapshot
assert poll is counts or ".snapshot(" in handler
(out / "poll.txt").write_text("".join(f"{args}|{sql}\n" for args, sql in poll))
