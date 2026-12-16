#!/usr/bin/env python3
"""Writes five minutes of PgJobTrackingStore traffic as a psql script.

Usage: workload.py <jobs> [progress_steps] [polls_per_job] > workload.sql

Every statement is the text PgJobTrackingStore (crates/autumn-web/src/job_tracking.rs)
and pg_cleanup_expired_tracking_rows (src/job/pg_worker.rs) send, through
PREPARE/EXECUTE. Jobs run 50 at a time, their steps interleaved, as on a worker
pool: create (enqueue), mark_running, N set_progress, complete, and the
browser's status polls in between. Each update_record is the store's
SELECT then UPDATE. Seeded: the same arguments write the same file.
"""
import json
import random
import sys

jobs = int(sys.argv[1])
steps = int(sys.argv[2]) if len(sys.argv) > 2 else 10
polls = int(sys.argv[3]) if len(sys.argv) > 3 else 10
rng = random.Random(7)
import os
MODE = os.environ.get("JT_MODE", "baseline")
TTL = 86400

def q(s):
    return "'" + s.replace("'", "''") + "'"

print("\\set QUIET on")
print("""PREPARE create_rec(text, text, timestamptz, bigint) AS INSERT INTO autumn_job_tracking (key, record, updated_at, expires_at) VALUES ($1, $2::JSONB, $3, NOW() + make_interval(secs => $4::FLOAT8)) ON CONFLICT (key) DO UPDATE SET record = EXCLUDED.record, updated_at = EXCLUDED.updated_at, expires_at = EXCLUDED.expires_at, version = autumn_job_tracking.version + 1;""")
print("""PREPARE read_rec(text) AS SELECT record::TEXT AS record, version FROM autumn_job_tracking WHERE key = $1 AND expires_at > NOW();""")
print("""PREPARE write_rec(text, text, timestamptz, bigint) AS UPDATE autumn_job_tracking SET record = $2::JSONB, updated_at = $3, expires_at = NOW() + make_interval(secs => $4::FLOAT8), version = version + 1 WHERE key = $1 AND expires_at > NOW();""")
# The after text: an intermediate write (record not terminal) keeps updated_at and
# expires_at when they were refreshed less than $5 seconds ago, so the update is HOT.
print("""PREPARE step_rec(text, text, timestamptz, bigint, float8) AS UPDATE autumn_job_tracking SET record = $2::JSONB, updated_at = CASE WHEN expires_at < NOW() + make_interval(secs => $4::FLOAT8 - $5::FLOAT8) THEN $3 ELSE updated_at END, expires_at = CASE WHEN expires_at < NOW() + make_interval(secs => $4::FLOAT8 - $5::FLOAT8) THEN NOW() + make_interval(secs => $4::FLOAT8) ELSE expires_at END, version = version + 1 WHERE key = $1 AND expires_at > NOW();""")
print("""PREPARE poll_rec(text) AS SELECT record::TEXT AS record, version FROM autumn_job_tracking WHERE key = $1 AND expires_at > NOW();""")

def rec(owner, status, pct, msg, result, error):
    return json.dumps({"status": status, "progress_pct": pct, "progress_message": msg,
                       "result": result, "error": error, "owner": owner,
                       "updated_at": "2026-12-16T12:00:00.000000Z"}, separators=(",", ":"))

BATCH = 50
for b in range(0, jobs, BATCH):
    batch = []
    for j in range(b, min(jobs, b + BATCH)):
        key = f"{rng.getrandbits(256):064x}"
        owner = {"User": f"user_{rng.randrange(50000)}"}
        batch.append((key, owner))
    # Each job's timeline: create, running, progress 1..steps, complete.
    timeline = ["create", "running"] + [f"p{i}" for i in range(1, steps + 1)] + ["done"]
    for step in timeline:
        for key, owner in batch:
            if step == "create":
                print(f"EXECUTE create_rec({q(key)}, {q(rec(owner, 'pending', None, None, None, None))}, now(), {TTL});")
                continue
            if step == "running":
                r = rec(owner, "running", None, None, None, None)
            elif step == "done":
                r = rec(owner, "succeeded", steps * 10, f"Processed {steps} of {steps} chunks",
                        {"rows": rng.randrange(10000), "url": f"/exports/{key[:32]}.csv"}, None)
            else:
                i = int(step[1:])
                r = rec(owner, "running", i * 100 // steps, f"Processed {i} of {steps} chunks", None, None)
            print(f"EXECUTE read_rec({q(key)});")
            if MODE == "after" and step != "done":
                print(f"EXECUTE step_rec({q(key)}, {q(r)}, now(), {TTL}, {min(60.0, TTL / 100)});")
            else:
                print(f"EXECUTE write_rec({q(key)}, {q(r)}, now(), {TTL});")
            # The browser polls the status endpoint between writes.
            for _ in range(polls * 1 // len(timeline) + (1 if rng.random() < (polls % len(timeline)) / len(timeline) else 0)):
                print(f"EXECUTE poll_rec({q(key)});")
