#!/usr/bin/env bash
# Ledger harness: one minute of a Postgres job queue with one jobs dashboard open.
# Usage: run.sh <finished jobs per day> <ready rows> > out.txt
# Runs the SQL of the current checkout. Needs Postgres 16 with
# pg_stat_statements preloaded and autovacuum off; PG* env selects the server.
# Each fixture is built once and cloned per run (drop ledger_counters_* to rebuild).
# Row ages are relative to the build, so measure before and after back to back.
# BUILD_ONLY=1 only builds the fixture.
set -euo pipefail
cd "$(dirname "$0")"
N=${1:?finished jobs per day}; READY=${2:?ready rows}
TPL=ledger_counters_${N}_${READY}; DB=${TPL}_run
WORK=$(mktemp -d); chmod 755 "$WORK"; trap 'rm -rf "$WORK"' EXIT
if ! psql -qXAt -d postgres -c "SELECT 1 FROM pg_database WHERE datname = '$TPL'" | grep -q 1; then
  createdb "$TPL"
  psql -qX -d "$TPL" -v ON_ERROR_STOP=1 -c 'CREATE EXTENSION pg_stat_statements' -f schema.sql \
    -v perday="$N" -v ready="$READY" -f fixture.sql >/dev/null 2>&1
fi
if [ -n "${BUILD_ONLY:-}" ]; then exit; fi
python3 extract_sql.py "$WORK"
python3 gen_workload.py "$WORK" $((N / 1440))
dropdb --if-exists "$DB" 2>/dev/null; createdb -T "$TPL" "$DB"
echo "=== fixture: finished per day=$N ready=$READY"
psql -X -d "$DB" -c "SELECT status, count(*) FROM autumn_jobs GROUP BY 1 ORDER BY 1" \
  -c "SELECT pg_size_pretty(pg_relation_size('autumn_jobs')) AS heap, pg_size_pretty(pg_total_relation_size('autumn_jobs')) AS total"
echo "=== EXPLAIN one poll"
{ echo "SELECT now() - interval '24 hours' AS day, now() - interval '168 hours' AS week \gset"
  sed -E 's/^([^|]*)\|(.*)$/\\echo --- \2\nEXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) \2 \\bind \1 \\g/' "$WORK/poll.txt"
} > "$WORK/explain.psql"
psql -X -d "$DB" -f "$WORK/explain.psql"
echo "=== workload: 60 s, 30 polls, $((N / 1440)) jobs"
psql -qX -d "$DB" -c CHECKPOINT -c 'SELECT pg_stat_statements_reset()' -c 'SELECT pg_stat_reset()' >/dev/null
psql -qXAt -v ON_ERROR_STOP=1 -d "$DB" -f "$WORK/workload.psql" >/dev/null
psql -X -d "$DB" -f ../job-blocked-survey/report.sql
dropdb "$DB"
