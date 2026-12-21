#!/usr/bin/env python3
"""Write the SQL that crates/autumn-web/src/webhook_outbound/sql_store.rs ships
for one outbound webhook dispatch and its deliveries, as JSON the workload
generator reads: the schema, the dispatch read of the subscriptions (Postgres
arm), the delivery-log upsert with its skip guard, the log and subscription
reads by id, and REACTIVATE_SQL.

Run: python3 extract_sql.py > sql.json
Reads the file SQL_STORE_RS names, else the working tree's sql_store.rs.
"""
import json
import os
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parents[3]
SRC = pathlib.Path(os.environ.get(
    "SQL_STORE_RS", ROOT / "crates/autumn-web/src/webhook_outbound/sql_store.rs")).read_text()


def unrust(body):
    """A Rust string body with backslash-newline continuations folded."""
    return re.sub(r'\\\n\s*', '', body).replace('\\"', '"').replace('\\\\', '\\')


def rust_const(name):
    m = re.search(r'const ' + name + r': &str =\s*"((?:[^"\\]|\\.)*)"', SRC, re.S)
    if not m:
        sys.exit(f"{name} not found in sql_store.rs")
    return unrust(m.group(1))


SUB_COLUMNS = rust_const("SUBSCRIPTION_COLUMNS")
LOG_COLUMNS = rust_const("LOG_COLUMNS")


def dispatch_select():
    """The Postgres text `get_subscriptions` sends, constants substituted."""
    body = SRC[SRC.index("fn get_subscriptions(&self, topic: &str)"):]
    body = body[:body.index("fn log_delivery(")]
    # The format! literals in the function; the one that binds the topic
    # when there is one (the Postgres arm), else the only one.
    lits = [unrust(m.group(1)) for m in re.finditer(r'format!\(\s*"((?:[^"\\]|\\.)*)"', body, re.S)]
    if not lits:
        sys.exit("no format! literal in get_subscriptions")
    text = next((t for t in lits if "$1" in t), lits[0])
    return text.replace("{SUBSCRIPTION_COLUMNS}", SUB_COLUMNS).replace("{LOG_COLUMNS}", LOG_COLUMNS)


out = {
    "schema": rust_const("WEBHOOK_SCHEMA_SQL"),
    "dispatch": dispatch_select(),
    "upsert": rust_const("UPSERT_LOG_SQL") + rust_const("SKIP_IGNORED_SQL"),
    "reactivate": rust_const("REACTIVATE_SQL"),
    "log_by_id": f"SELECT {LOG_COLUMNS} FROM autumn_webhook_deliveries WHERE id = $1",
    "sub_by_id": f"SELECT {SUB_COLUMNS} FROM autumn_webhook_subscriptions WHERE id = $1",
}
json.dump(out, sys.stdout, indent=1)
