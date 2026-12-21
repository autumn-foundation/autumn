#!/usr/bin/env python3
"""Write the SQL that crates/autumn-web/src/webhook_outbound/sql_store.rs ships
for an outbox-relayed webhook dispatch and its deliveries, as JSON gen.py
reads: the schema, the dispatch read of the subscriptions (Postgres arm), the
delivery-log upsert with its skip guard, the log read by id, the batched log
read by ids (when the store has one), the subscription read by id, and
REACTIVATE_SQL.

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


def literals(start, end):
    """The format! literals between `start` and `end`, constants substituted."""
    body = SRC[SRC.index(start):]
    body = body[:body.index(end)]
    lits = [unrust(m.group(1)) for m in re.finditer(r'format!\(\s*"((?:[^"\\]|\\.)*)"', body, re.S)]
    return [t.replace("{SUBSCRIPTION_COLUMNS}", SUB_COLUMNS).replace("{LOG_COLUMNS}", LOG_COLUMNS)
            for t in lits]


dispatch = next(t for t in literals("fn get_subscriptions(&self, topic: &str)", "fn log_delivery(")
                if "$1" in t)
log_by_id = literals("fn get_delivery_log(&self", "fn reset_subscription_failures(")[0]
logs_by_ids = None
if "fn get_delivery_logs_by_id<" in SRC:
    logs_by_ids = next(t for t in literals("fn get_delivery_logs_by_id<", "fn reset_subscription_failures(")
                       if "ANY($1)" in t)

out = {
    "schema": rust_const("WEBHOOK_SCHEMA_SQL"),
    "dispatch": dispatch,
    "upsert": rust_const("UPSERT_LOG_SQL") + rust_const("SKIP_IGNORED_SQL"),
    "reactivate": rust_const("REACTIVATE_SQL"),
    "log_by_id": log_by_id,
    "logs_by_ids": logs_by_ids,
    "sub_by_id": f"SELECT {SUB_COLUMNS} FROM autumn_webhook_subscriptions WHERE id = $1",
}
json.dump(out, sys.stdout, indent=1)
