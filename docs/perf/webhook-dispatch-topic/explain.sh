#!/usr/bin/env bash
# EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) of the dispatch read, as the
# store runs it: a prepared statement, executed 6 times so the plan cache
# settles on its generic plan, then explained. Run after run.sh, on its
# database. Usage: explain.sh <platform|tenant> <N> <topic>...
# SQL_STORE_RS=<file> explains another version of sql_store.rs.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
SHAPE="$1"; N="$2"; shift 2
export PGDATABASE="ledger_whd_${SHAPE}_${N}"
SQL="$(python3 "$HERE/extract_sql.py" | python3 -c 'import json,sys; print(json.load(sys.stdin)["dispatch"])')"
for topic in "$@"; do
    if [[ "$SQL" == *'$1'* ]]; then
        prep="PREPARE d(text) AS $SQL;"; exe="EXECUTE d('${topic//\'/\'\'}')"
    else
        prep="PREPARE d AS $SQL;"; exe="EXECUTE d"
    fi
    echo "### topic: $topic"
    {
        echo "$prep"
        echo '\o /dev/null'
        for _ in 1 2 3 4 5 6; do echo "$exe;"; done
        echo '\o'
        echo "EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) $exe;"
    } | psql -X -q
done
