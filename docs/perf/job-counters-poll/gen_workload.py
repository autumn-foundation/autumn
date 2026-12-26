#!/usr/bin/env python3
"""Write one minute of a Postgres job queue with one jobs dashboard open.

Usage: gen_workload.py WORK_DIR JOBS_PER_MINUTE
The dashboard's counter fragment polls every 2 s, so 30 polls. Each poll runs the
statements in poll.txt, planned on each run as diesel's `sql_query` does (`\\bind`
= the unnamed extended statement).
One worker process runs stale-claim recovery and the queue-depth survey every
5 s, and enqueues, claims and acks the minute's jobs on prepared statements.
"""
import sys
from pathlib import Path

work, jobs = Path(sys.argv[1]), int(sys.argv[2])
sql = {p.stem: p.read_text().strip() for p in work.glob("*.sql")}
recover = sql["recover"].replace("$1", "30000").replace("$2", "3600000")
poll = "\n".join(
    f"{text} \\bind {args} \\g"
    for args, text in (line.split("|", 1) for line in (work / "poll.txt").read_text().splitlines())
)
out = [
    "SELECT now() - interval '24 hours' AS day, now() - interval '168 hours' AS week \\gset",
    "PREPARE ins(text, text, text, integer, bigint, text, text, bigint, text, integer, timestamptz, text, bigint) AS " + sql["insert"] + ";",
    "PREPARE claim(text, text, text[]) AS " + sql["claim"] + ";",
    "PREPARE ack(text, text) AS " + sql["ack"] + ";",
]
done = 0
for second in range(0, 60, 2):
    out.append(poll)
    if second % 10 in (0, 4):
        out += [recover + ";", sql["depth"] + ";"]
    while done < jobs * (second + 2) // 60:
        done += 1
        out += [
            f"EXECUTE ins('e{done}', 'webhook.send', '{{}}', 5, 250, NULL, NULL, NULL, NULL, NULL, NULL, 'default', NULL);",
            "EXECUTE claim('worker-1', 'default', '{}') \\gset c_",
            "EXECUTE ack(:'c_id', 'worker-1');",
        ]
(work / "workload.psql").write_text("\n".join(out) + "\n")
