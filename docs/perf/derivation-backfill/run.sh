#!/usr/bin/env bash
# Derivation backfill workload: run_backfill over two derivations adopted on a
# populated table, with the repair UPDATE in its shipped (`twice`) or changed
# (`once`) shape. Prints the pg_stat_statements profile and WAL.
# Usage: run.sh <twice|once> [posts] [batch]. Needs PG* env pointing at a
# Postgres 16 server that preloads pg_stat_statements, autovacuum off.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
MODE="$1"; POSTS="${2:-200000}"; BATCH="${3:-1000}"
DB="${DB:-ledger_derivation_backfill_$POSTS}"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

# The fixture is built once per size and cloned per run, so both modes
# start from byte-identical heaps.
TEMPLATE="${DB}_template"
if ! psql -X -At -d postgres -c "SELECT 1 FROM pg_database WHERE datname = '$TEMPLATE'" | grep -q 1; then
    psql -X -q -d postgres -c "CREATE DATABASE $TEMPLATE"
    psql -X -q -v ON_ERROR_STOP=1 -d "$TEMPLATE" -v posts="$POSTS" -f "$HERE/fixture.sql" >/dev/null
    psql -X -q -d "$TEMPLATE" -c 'ANALYZE' -c 'CHECKPOINT'
fi
psql -X -q -d postgres -c "DROP DATABASE IF EXISTS $DB" -c "CREATE DATABASE $DB TEMPLATE $TEMPLATE"
export PGDATABASE="$DB"
psql -X -q -c 'CREATE EXTENSION IF NOT EXISTS pg_stat_statements'
psql -X -At -c 'SELECT id FROM posts ORDER BY id' > "$WORK/ids"
python3 -I "$HERE/gen_workload.py" "$MODE" "$BATCH" "$WORK/ids" "$WORK/workload.sql"
# Phase 1 adopts the derivations (the columns hold their migration defaults,
# so most parents drift). Phase 2 re-sweeps the now-healthy table, which is
# what `derivation::resweep` and every later definition-preserving sweep do.
for PHASE in adopt resweep; do
    psql -X -q -c 'CHECKPOINT' -c 'SELECT pg_stat_statements_reset()' -c 'SELECT pg_stat_reset()' >/dev/null
    LSN0="$(psql -X -At -c 'SELECT pg_current_wal_lsn()')"
    psql -X -q -v ON_ERROR_STOP=1 -v workload="$WORK/workload.sql" -f "$HERE/workload_wrapper.sql" >/dev/null
    psql -X -q -c 'SELECT pg_stat_force_next_flush()' >/dev/null
    echo "== mode=$MODE posts=$POSTS batch=$BATCH phase=$PHASE"
    psql -X -v lsn0="$LSN0" -f "$HERE/report.sql"
done
# Result of the sweep, for the equivalence check: every parent's two values.
psql -X -At -c 'SELECT id, published_comment_count, visible_score FROM posts ORDER BY id' \
    | md5sum | sed "s/^/== result md5 mode=$MODE posts=$POSTS: /"
