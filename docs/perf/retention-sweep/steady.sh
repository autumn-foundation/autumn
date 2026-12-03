#!/usr/bin/env bash
# One steady-state tick of the retention sweep: the pass after the backlog is gone.
# Loads the fixture, sweeps it at a 30-day window, and VACUUMs, as autovacuum
# would. Then it moves the cutoff one hour later and prints the buffers of
# that pass, from pg_stat_statements.
#
#   steady.sh <rows> [data_retention.rs]     (PG* env set; PGDATABASE default `ledger`)
set -euo pipefail
n=${1:?rows}; src=${2:-}
here=$(cd "$(dirname "$0")" && pwd)
export PGDATABASE=${PGDATABASE:-ledger}
export PGOPTIONS="${PGOPTIONS:-} -c client_min_messages=warning"
eval "$(python3 "$here/extract_sql.py" ${src:+"$src"})"
psql -q -X -v ON_ERROR_STOP=1 -v n="$n" -f "$here/fixture.sql" >/dev/null

drain() { # batch-sql cutoff-expression
  {
    echo "\\set QUIET on"
    echo "\\set ON_ERROR_STOP on"
    echo "SET plan_cache_mode = force_custom_plan;"
    echo "SELECT $2 AS cutoff \\gset"
    echo "PREPARE batch(timestamptz, bigint) AS $1;"
    for _ in $(seq 1 1000); do
      echo "EXECUTE batch(:'cutoff', 500);"
      echo "SELECT :ROW_COUNT = 0 AS done \\gset"
      echo "\\if :done \\else"
    done
    for _ in $(seq 1 1000); do echo "\\endif"; done
  } | psql -X -At >/dev/null
}
for batch in "$JOBS_BATCH" "$TRACK_BATCH" "$HOOKS_BATCH" "$EXP_BATCH"; do
  drain "$batch" "NOW() - interval '30 days'"
done
psql -q -X -c "VACUUM ANALYZE" >/dev/null
psql -q -X -c "SELECT pg_stat_statements_reset()" >/dev/null
for batch in "$JOBS_BATCH" "$TRACK_BATCH" "$HOOKS_BATCH" "$EXP_BATCH"; do
  drain "$batch" "NOW() - interval '30 days' + interval '1 hour'"
done
echo "== steady tick (rows=$n)"
psql -X -P pager=off -c "
  SELECT substring(query from 'DELETE FROM (\\w+)') AS tbl, calls, rows,
         shared_blks_hit + shared_blks_read AS buffers
  FROM pg_stat_statements WHERE query LIKE 'PREPARE batch%' ORDER BY 1"
