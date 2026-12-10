#!/usr/bin/env python3
"""Lease lock poll harness: copy ACQUIRE and RENEW out of lock/lease.rs.

Usage: extract_sql.py LEASE_RS OUTDIR. Writes OUTDIR/acquire.sql and
OUTDIR/renew.sql, the SQL text the Rust constants hold, byte for byte after
Rust's `\\<newline>` continuation rule.
"""
import re
import sys


def rust_const(src: str, name: str) -> str:
    m = re.search(r'const ' + name + r': &str = "(.*?)";', src, re.S)
    if not m:
        sys.exit(f"no const {name}")
    body = m.group(1)
    # A backslash at a line end drops the newline and the next line's indent.
    return re.sub(r"\\\n\s*", "", body)


src = open(sys.argv[1]).read()
for name in ("ACQUIRE", "RENEW"):
    sql = rust_const(src, name)
    open(f"{sys.argv[2]}/{name.lower()}.sql", "w").write(sql + "\n")
    print(f"{name}: {sql}")
