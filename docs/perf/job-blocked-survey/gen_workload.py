#!/usr/bin/env python3
"""Write a psql script that does what one Postgres worker process does.

Usage: gen_workload.py WORK_DIR TICKS JOBS_PER_TICK KEYS SEED
One tick is PG_MAINTENANCE_INTERVAL (5 s): stale-claim recovery, the
blocked-on-concurrency survey, the queue-depth survey, then JOBS_PER_TICK
enqueue + claim + ack cycles. Half of the enqueued jobs carry the limit.
Claims take the advisory lock in a transaction, as a worker does when a job
declares a limit. Statements the worker keeps prepared (`cached_sql`) are
PREPAREd once here. The surveys and the recovery are planned on each run.
"""
import random
import sys
from pathlib import Path

work = Path(sys.argv[1])
ticks, jobs, keys, seed = map(int, sys.argv[2:6])
rng = random.Random(seed)
sql = {p.stem: p.read_text().strip() for p in work.glob("*.sql")}
recover = sql["recover"].replace("$1", "30000").replace("$2", "3600000")
out = [
    "PREPARE ins(text, text, text, integer, bigint, text, text, bigint, text, integer, timestamptz, text, bigint) AS " + sql["insert"] + ";",
    "PREPARE lock(bigint) AS SELECT pg_advisory_xact_lock($1);",
    "PREPARE claim(text, text, text[]) AS " + sql["claim"] + ";",
    "PREPARE ack(text, text) AS " + sql["ack"] + ";",
]
n = 0
for _ in range(ticks):
    out += [recover + ";", "\\o :out", sql["survey"] + ";", "\\o /dev/null", sql["depth"] + ";"]
    for _ in range(jobs):
        n += 1
        if n % 2:
            key = f"'tenant:{1 + int(rng.random() ** 3 * keys)}'" if keys else "NULL"
            args = f"'mail.deliver', '{{}}', 5, 250, NULL, NULL, NULL, {key}, 2"
        else:
            args = "'webhook.send', '{}', 5, 250, NULL, NULL, NULL, NULL, NULL"
        out += [
            f"EXECUTE ins('e{n}', {args}, NULL, 'default', NULL);",
            "BEGIN;", "EXECUTE lock(7022359056892685922);",
            "EXECUTE claim('worker-1', 'default', '{}') \\gset c_", "COMMIT;",
            "EXECUTE ack(:'c_id', 'worker-1');",
        ]
(work / "workload.psql").write_text("\n".join(out) + "\n")
