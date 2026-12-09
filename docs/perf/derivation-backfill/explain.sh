#!/usr/bin/env bash
# EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) of one repair UPDATE of the
# derivation backfill, on a drifted page (fresh fixture) and on a healthy one
# (after the sweep), each inside a rolled-back transaction.
# Usage: explain.sh <twice|once> [posts]. Needs the template run.sh builds.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
MODE="$1"; POSTS="${2:-200000}"
DB="ledger_derivation_backfill_${POSTS}_explain"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
psql -X -q -d postgres -c "DROP DATABASE IF EXISTS $DB" \
    -c "CREATE DATABASE $DB TEMPLATE ledger_derivation_backfill_${POSTS}_template"
export PGDATABASE="$DB"
# The page a mid-table batch locks: the 1,000 parents after the median id.
psql -X -At -c "SELECT id FROM posts WHERE id > $((POSTS / 2)) ORDER BY id LIMIT 1000" > "$WORK/ids"
python3 -I "$HERE/gen_workload.py" "$MODE" 1000 "$WORK/ids" "$WORK/workload.sql"
UPDATE_SQL="$(grep -m1 '^UPDATE "posts" SET "published_comment_count"' "$WORK/workload.sql")"
explain() {
    echo "== mode=$MODE posts=$POSTS page=$1"
    psql -X -q -c 'BEGIN' -c "EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) ${UPDATE_SQL%;}" -c 'ROLLBACK' \
        | sed -E 's/ +$//'
}
explain drifted
psql -X -q -v ON_ERROR_STOP=1 -v workload="$WORK/workload.sql" -f "$HERE/workload_wrapper.sql" >/dev/null
explain healthy
