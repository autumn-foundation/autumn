#!/usr/bin/env python3
"""SQLite sweep batches: `id IN (sub-select)` against `rowid IN (sub-select)`.

Builds an `autumn_jobs` table with a text primary key and <rows> rows, half
of them stale. Deletes the stale rows in batches of 500 until a batch
deletes nothing. Prints the median time of three passes for each form and
the plan. Add `analyze` to run ANALYZE after the load.

    sqlite-rowid-bench.py <work_dir> <rows> [analyze]
"""
import sqlite3, time, os, hashlib, sys, statistics
D=sys.argv[1]; N=int(sys.argv[2]); ANALYZE=sys.argv[3:] == ["analyze"]
PRED="status IN ('completed','failed','discarded') AND finished_at IS NOT NULL AND finished_at < ?1 AND NOT (unique_key IS NOT NULL AND unique_window = 'ttl')"
def build(path):
    if os.path.exists(path): os.remove(path)
    c=sqlite3.connect(path); c.execute("PRAGMA journal_mode=WAL")
    c.execute("CREATE TABLE autumn_jobs (id TEXT PRIMARY KEY NOT NULL, name TEXT, payload TEXT, status TEXT, finished_at BIGINT, unique_key TEXT, unique_window TEXT)")
    c.execute("CREATE INDEX idx_autumn_jobs_status_finished ON autumn_jobs (status, finished_at)")
    c.executemany("INSERT INTO autumn_jobs VALUES (?,?,?,?,?,?,?)",
        ((hashlib.md5(str(g).encode()).hexdigest(),'send_email','x'*150,'completed',g,None,None) for g in range(N)))
    c.commit()
    if ANALYZE:
        c.execute("ANALYZE")
    c.close()
def run(path, form):
    c=sqlite3.connect(path); c.execute("PRAGMA journal_mode=WAL")
    sql={"id":f"DELETE FROM autumn_jobs WHERE {PRED} AND id IN (SELECT id FROM autumn_jobs WHERE {PRED} LIMIT ?2)",
         "rowid":f"DELETE FROM autumn_jobs WHERE {PRED} AND rowid IN (SELECT rowid FROM autumn_jobs WHERE {PRED} LIMIT ?2)"}[form]
    plan=[r[3] for r in c.execute("EXPLAIN QUERY PLAN "+sql,(N//2,500))]
    t=time.perf_counter(); n=0
    while True:
        cur=c.execute(sql,(N//2,500)); c.commit()
        if cur.rowcount==0: break
        n+=cur.rowcount
    dt=time.perf_counter()-t; c.close(); return dt,n,plan
res = {"id": [], "rowid": []}
last = {}
for i in range(3):
    for form in ("id", "rowid"):
        p = f"{D}/{form}.db"
        build(p)
        dt, n, plan = run(p, form)
        res[form].append(dt)
        last[form] = (n, plan)
for form in res:
    n, plan = last[form]
    print(form, f"median {statistics.median(res[form]):.3f}s", "deleted", n, plan)
