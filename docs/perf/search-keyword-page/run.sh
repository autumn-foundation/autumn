#!/usr/bin/env bash
# usage: run.sh <before|after> > <variant>.txt
# Drives PostgresSearchStore::keyword_search's SQL for the seeded 300-search
# workload (workload.py) against the fixture (fixture.sql) and prints
# pg_stat_statements totals plus heap/TOAST/index block counts.
# `before` is the shipped SQL (statements.sql: count, then page), `after` the
# change (statements-after.sql). Needs PG env vars and a server that
# preloads pg_stat_statements.
set -euo pipefail
variant="${1:?usage: run.sh <before|after>}"
d=$(dirname "$0")
case "$variant" in
  before) stmts="$d/statements.sql" ;;
  after) stmts="$d/statements-after.sql" ;;
  *) echo "unknown variant $variant" >&2; exit 2 ;;
esac
p() { psql -X -v ON_ERROR_STOP=1 "$@"; }
p -qAtc "CREATE EXTENSION IF NOT EXISTS pg_stat_statements" >/dev/null
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
p -qAtF $'\t' -c "SELECT rank, word FROM vocab ORDER BY rank" > "$work/vocab.txt"
python3 -I "$d/workload.py" "$work/vocab.txt" "$variant" > "$work/exec.sql"
{
  cat "$stmts"
  # Warm catalog caches and the relation once, outside the measured window.
  head -n 2 "$work/exec.sql"
  echo "SET pg_stat_statements.track_utility = off;"
  echo "SELECT pg_stat_statements_reset();"
  echo "SELECT pg_stat_reset();"
  # pg_stat_reset is asynchronous for the statio views; give it a beat.
  echo "SELECT pg_sleep(1);"
  echo "SELECT pg_stat_clear_snapshot();"
  cat "$work/exec.sql"
  echo "SELECT pg_stat_force_next_flush();"
} > "$work/run.sql"
p -q -f "$work/run.sql" >/dev/null
sleep 1

echo "variant=$variant"
p -qAtc "SELECT version()"
p -qAtc "SELECT 'fixture rows=' || count(*) || ' (' || string_agg(DISTINCT index_name, ',') || ')' FROM autumn_search_documents"
echo "searches=$(grep -c '^EXECUTE page_' "$work/exec.sql")"
echo "--- pg_stat_statements by statement (ranked by buffers)"
p -qAtF ' | ' -c "
  WITH s AS (SELECT substring(query from 'PREPARE ([a-z_]+)') AS stmt, calls, rows,
                    shared_blks_hit + shared_blks_read AS buffers, shared_blks_hit, shared_blks_read,
                    temp_blks_read, temp_blks_written
               FROM pg_stat_statements
              WHERE dbid = (SELECT oid FROM pg_database WHERE datname = current_database())
                AND query LIKE 'PREPARE %')
  SELECT stmt, 'calls=' || sum(calls), 'rows=' || sum(rows), 'buffers=' || sum(buffers),
         'hit=' || sum(shared_blks_hit), 'read=' || sum(shared_blks_read),
         'temp_r=' || sum(temp_blks_read), 'temp_w=' || sum(temp_blks_written),
         'buffers%=' || round(100.0 * sum(buffers) / sum(sum(buffers)) OVER (), 1),
         'calls%=' || round(100.0 * sum(calls) / sum(sum(calls)) OVER (), 1)
    FROM s GROUP BY stmt ORDER BY sum(buffers) DESC"
echo "--- workload totals"
p -qAtF ' | ' -c "
  SELECT 'statements=' || sum(calls), 'buffers=' || sum(shared_blks_hit + shared_blks_read),
         'temp_written=' || sum(temp_blks_written)
    FROM pg_stat_statements
   WHERE dbid = (SELECT oid FROM pg_database WHERE datname = current_database())
     AND query LIKE 'PREPARE %'"
echo "--- pg_statio_user_tables / indexes (blocks touched, hit+read)"
p -qAtF ' | ' -c "
  SELECT relname, 'heap=' || (heap_blks_hit + heap_blks_read), 'idx=' || (idx_blks_hit + idx_blks_read),
         'toast=' || (coalesce(toast_blks_hit, 0) + coalesce(toast_blks_read, 0))
    FROM pg_statio_user_tables WHERE relname = 'autumn_search_documents'"
p -qAtF ' | ' -c "
  SELECT indexrelname, 'idx_scan=' || idx_scan, 'idx_tup_read=' || idx_tup_read
    FROM pg_stat_user_indexes WHERE relname = 'autumn_search_documents' ORDER BY 1"
