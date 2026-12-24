#!/usr/bin/env bash
# Ledger harness: 15 seconds of one Postgres worker process with a
# concurrency-limited backlog.
# Usage: run.sh <blocked-rows> <keys> [hist] > out.txt
# Runs the SQL of the current checkout. Needs Postgres 16 with
# pg_stat_statements preloaded and autovacuum off; PG* env selects the server.
# Each fixture is built once and cloned per run (drop ledger_blocked_* to rebuild).
# BUILD_ONLY=1 only builds the fixture, so several can build side by side.
set -euo pipefail
cd "$(dirname "$0")"
N=${1:?blocked rows}; KEYS=${2:?keys}; HIST=${3:-1000000}
TPL=ledger_blocked_${N}_${KEYS}; DB=${TPL}_run
WORK=$(mktemp -d); chmod 755 "$WORK"; trap 'rm -rf "$WORK"' EXIT
if ! psql -qXAt -d postgres -c "SELECT 1 FROM pg_database WHERE datname = '$TPL'" | grep -q 1; then
  createdb "$TPL"
  psql -qX -d "$TPL" -v ON_ERROR_STOP=1 -c 'CREATE EXTENSION pg_stat_statements' -f schema.sql \
    -v hist="$HIST" -v blocked="$N" -v keys="$KEYS" -f fixture.sql >/dev/null 2>&1
fi
if [ -n "${BUILD_ONLY:-}" ]; then exit; fi
python3 extract_sql.py "$WORK"
python3 gen_workload.py "$WORK" 3 50 "$KEYS" 3742
dropdb --if-exists "$DB" 2>/dev/null; createdb -T "$TPL" "$DB"
echo "=== fixture: finished=$HIST blocked=$N keys=$KEYS"
psql -X -d "$DB" -c "SELECT status, count(*) FROM autumn_jobs GROUP BY 1 ORDER BY 1" \
  -c "SELECT pg_size_pretty(pg_relation_size('autumn_jobs')) AS heap"
echo "=== EXPLAIN survey"
{ echo -n "EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) "; cat "$WORK/survey.sql"; } | psql -X -d "$DB"
echo "=== workload: 3 ticks, 50 jobs each"
psql -qX -d "$DB" -c CHECKPOINT -c 'SELECT pg_stat_statements_reset()' -c 'SELECT pg_stat_reset()' >/dev/null
psql -qXAt -v ON_ERROR_STOP=1 -d "$DB" -v out="|cat >> $WORK/gauges" -f "$WORK/workload.psql" >/dev/null
echo "survey rows, per tick:"; cat "$WORK/gauges"
psql -X -d "$DB" -f report.sql
dropdb "$DB"
