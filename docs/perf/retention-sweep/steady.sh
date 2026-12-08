#!/usr/bin/env bash
# One steady-state tick of the retention sweep: the pass after the backlog is gone.
# Loads the fixture, sweeps it at a 30-day window, and VACUUMs, as autovacuum
# would. Then it moves the cutoff one hour later and prints the buffers of
# that pass, from pg_stat_statements. batch-loop.sh runs each loop.
#
#   steady.sh <rows> [data_retention.rs]     (PG* env set; PGDATABASE default `ledger`)
set -euo pipefail
n=${1:?rows}; src=${2:-}
here=$(cd "$(dirname "$0")" && pwd)
export PGDATABASE=${PGDATABASE:-ledger}
export PGOPTIONS="${PGOPTIONS:-} -c client_min_messages=warning"
eval "$(python3 "$here/extract_sql.py" ${src:+"$src"})"
psql -q -X -v ON_ERROR_STOP=1 -v n="$n" -f "$here/fixture.sql" >/dev/null

drain() { # cutoff-expression batch-sql [select-sql]
  {
    echo "SELECT $1 AS cutoff \\gset"
    bash "$here/batch-loop.sh" ":'cutoff'" "$2" "${3:-}"
  } | psql -X -At >/dev/null
}
sweep() { # cutoff-expression
  drain "$1" "$JOBS_BATCH" "${JOBS_SELECT:-}"
  drain "$1" "$TRACK_BATCH" "${TRACK_SELECT:-}"
  drain "$1" "$HOOKS_BATCH" "${HOOKS_SELECT:-}"
  drain "$1" "$EXP_BATCH" "${EXP_SELECT:-}"
}
sweep "NOW() - interval '30 days'"
psql -q -X -c "VACUUM ANALYZE" >/dev/null
psql -q -X -c "SELECT pg_stat_statements_reset()" >/dev/null
sweep "NOW() - interval '30 days' + interval '1 hour'"
echo "== steady tick (rows=$n)"
# A heap-order table has two statements per batch. Their buffers add up.
psql -X -P pager=off -c "
  SELECT coalesce(substring(query from 'DELETE FROM (\\w+)'),
                  substring(query from 'SELECT ctid::TEXT AS tid FROM (\\w+)')) AS tbl,
         max(calls) AS calls, sum(rows) FILTER (WHERE query NOT LIKE 'SELECT%') AS rows,
         sum(shared_blks_hit + shared_blks_read) AS buffers
  FROM pg_stat_statements
  WHERE query LIKE 'PREPARE batch%' OR query LIKE 'DELETE FROM%' OR query LIKE 'SELECT ctid%'
  GROUP BY 1 ORDER BY 1"
