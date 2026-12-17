#!/usr/bin/env bash
# Builds the <n_rows> fixture, replays five minutes of tracked-job traffic
# and prints the pg_stat_statements / table / index / WAL report.
# Usage: [JT_MODE=baseline|after] run.sh <n_rows>
set -euo pipefail
n=$1
# JT_MODE=baseline|after picks the update text (workload.py).
export JT_MODE=${JT_MODE:-baseline}
here=$(cd "$(dirname "$0")" && pwd)
db=jt_run
jobs=$(( n / 288 ))
# The fixture is rebuilt for every run: its timestamps are relative to now(), so
# the five-minute expiry cleanup always finds the same slice (seeded, so the
# same rows).
psql -qd postgres -c "DROP DATABASE IF EXISTS $db" -c "CREATE DATABASE $db"
psql -qd $db -c "CREATE EXTENSION IF NOT EXISTS pg_stat_statements" >/dev/null 2>&1
psql -qd $db -v n="$n" -f "$here/fixture.sql" >/dev/null 2>&1
python3 "$here/workload.py" "$jobs" 10 10 > /tmp/jt_workload.sql
psql -qd $db -c "CHECKPOINT" -c "SELECT pg_stat_statements_reset()" -c "SELECT pg_stat_reset()" >/dev/null
lsn0=$(psql -Atd $db -c "SELECT pg_current_wal_lsn()")
psql -qd $db -v ON_ERROR_STOP=1 -f /tmp/jt_workload.sql >/dev/null
# The 5-minute expiry cleanup the Postgres worker runs.
psql -qd $db -c "DELETE FROM autumn_job_tracking WHERE expires_at <= NOW()"
lsn1=$(psql -Atd $db -c "SELECT pg_current_wal_lsn()")
sleep 1
echo "== rows=$n jobs=$jobs mode=$JT_MODE"
psql -d $db -P pager=off -f "$here/report.sql" -v lsn0="'$lsn0'" -v lsn1="'$lsn1'"
