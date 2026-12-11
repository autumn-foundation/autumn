#!/usr/bin/env bash
# Ledger harness: job enqueue as a cached prepared statement. Runs the shipped
# pg_insert_job SQL N times as named prepared statements on one connection
# (gen_prepared.py), the way db::cached_sql runs it, on the production-shaped
# autumn_jobs of ../job-unique-enqueue (schema.sql, fixture.sql). Prints the
# pg_stat_statements profile, table counters, WAL, the end-state md5, and
# EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) of each window's statement
# after the warm-up, i.e. the plan the plan cache settled on.
# Usage: [MODE=auto|force_custom_plan] [JOB_RS=<file>] run.sh [N] [hist]
# MODE is plan_cache_mode: auto is what a cached statement gets;
# force_custom_plan replans every run, as an uncached sql_query did.
# Needs PG* env pointing at a Postgres 16 server that preloads pg_stat_statements.
set -euo pipefail
export PGOPTIONS="${PGOPTIONS:-} -c synchronize_seqscans=off"
HERE="$(cd "$(dirname "$0")" && pwd)"
BASE="$HERE/../job-unique-enqueue"
N="${1:-2000}"
HIST="${2:-1000000}"
MODE="${MODE:-auto}"
TPL="ledger_jobenqueue_pc_$HIST"
DB="ledger_jobenqueue_pc"
WORK="$(mktemp -d)"
python3 "$BASE/extract_sql.py" "$WORK" ${JOB_RS:+"$JOB_RS"}
python3 "$HERE/gen_prepared.py" "$WORK" "$N" 3742

# The fixture takes minutes at 1M+ rows: build it once per size, clone per run.
if ! psql -XAt -d postgres -c "SELECT 1 FROM pg_database WHERE datname = '$TPL'" | grep -q 1; then
  createdb "$TPL"
  psql -qX -d "$TPL" -c 'CREATE EXTENSION IF NOT EXISTS pg_stat_statements' >/dev/null
  (cd "$BASE" && psql -qX -d "$TPL" -v ON_ERROR_STOP=1 -f schema.sql >/dev/null)
  psql -qX -d "$TPL" -v ON_ERROR_STOP=1 -v hist="$HIST" -f "$BASE/fixture.sql" >/dev/null
fi
dropdb --if-exists "$DB"; createdb -T "$TPL" "$DB"
export PGDATABASE="$DB"
echo "=== fixture: hist=$HIST, N=$N, plan_cache_mode=$MODE"
psql -XAt -c "SELECT 'rows ' || count(*) || ', heap blocks ' || pg_relation_size('autumn_jobs') / 8192 FROM autumn_jobs"
psql -qX -c 'CHECKPOINT' -c 'SELECT pg_stat_statements_reset()' -c 'SELECT pg_stat_reset()' >/dev/null
LSN0="$(psql -XAt -c 'SELECT pg_current_wal_lsn()')"
PGOPTIONS="$PGOPTIONS -c plan_cache_mode=$MODE" psql -qX -v ON_ERROR_STOP=1 -f "$WORK/prepared.sql" >/dev/null
psql -qX -c 'SELECT pg_stat_force_next_flush()' >/dev/null
echo "=== pg_stat_statements (workload)"
psql -X -c "SELECT calls, shared_blks_hit + shared_blks_read AS buffers, shared_blks_hit AS hit,
       shared_blks_read AS read, rows, temp_blks_written, wal_bytes,
       round(100.0 * (shared_blks_hit + shared_blks_read)
             / sum(shared_blks_hit + shared_blks_read) OVER (), 1) AS pct_buffers,
       round(100.0 * calls / sum(calls) OVER (), 1) AS pct_calls,
       CASE WHEN query LIKE '%UPDATE autumn_jobs%' THEN 'evict (ttl)'
            WHEN query LIKE 'PREPARE ins_ttl%' THEN 'insert, ttl text'
            WHEN query LIKE 'PREPARE ins%' THEN 'insert, shared text'
            ELSE left(query, 40) END AS stmt
FROM pg_stat_statements WHERE query NOT ILIKE '%pg_stat%' AND calls > 1
ORDER BY buffers DESC"
psql -X -v lsn0="$LSN0" -c "SELECT sum(calls) AS calls, sum(shared_blks_hit + shared_blks_read) AS buffers,
       sum(temp_blks_written) AS temp_blks_written, sum(wal_bytes) AS wal_bytes
FROM pg_stat_statements WHERE query NOT ILIKE '%pg_stat%' AND calls > 1" \
  -c "SELECT relname, seq_scan, seq_tup_read, idx_scan, idx_tup_fetch, n_tup_ins, n_tup_upd FROM pg_stat_user_tables" \
  -c "SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes ORDER BY indexrelname"
echo "=== end state"
psql -XAt -c "SELECT 'rows: ' || count(*) FROM autumn_jobs" \
  -c "SELECT 'inserted by the workload: ' || count(*) FROM autumn_jobs WHERE id LIKE 'e3742-%'" \
  -c "SELECT 'end-state md5 (id, name, queue, status, keys): ' || md5(string_agg(
      concat_ws('|', id, name, queue, status, unique_key, unique_window, pending_unique_key),
      E'\\n' ORDER BY id)) FROM autumn_jobs"
echo "=== plans after the warm-up (EXPLAIN EXECUTE of the session's statements, rolled back)"
TTL_STMT=ins; [ -f "$WORK/insert_ttl.sql" ] && TTL_STMT=ins_ttl
{
  grep "^PREPARE" "$WORK/prepared.sql"
  awk "/^EXECUTE/ && n++ < 200" "$WORK/prepared.sql"
  echo "BEGIN;"
  echo "\\echo '--- running window, key held in flight (user:1)'"
  echo "EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, COSTS OFF, TIMING OFF) EXECUTE ins('x1', 'digest.send', '{}', 5, 250, 'user:1', 'running', NULL, NULL, NULL, NULL, 'default', NULL);"
  echo "\\echo '--- running window, key with no in-flight row (user:19999)'"
  echo "EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, COSTS OFF, TIMING OFF) EXECUTE ins('x2', 'digest.send', '{}', 5, 250, 'user:19999', 'running', NULL, NULL, NULL, NULL, 'default', NULL);"
  echo "\\echo '--- ttl window, key held in the window (acct:1)'"
  echo "EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, COSTS OFF, TIMING OFF) EXECUTE $TTL_STMT('x3', 'report.build', '{}', 5, 250, 'acct:1', 'ttl', 3600000, NULL, NULL, NULL, 'default', NULL);"
  echo "ROLLBACK;"
} > "$WORK/explain.sql"
dropdb --if-exists "${DB}_x"; createdb -T "$TPL" "${DB}_x"
PGOPTIONS="$PGOPTIONS -c plan_cache_mode=$MODE" psql -qX -d "${DB}_x" -v ON_ERROR_STOP=1 -f "$WORK/explain.sql" \
  | grep -vE '^ *Query Identifier|^$'
dropdb "${DB}_x"
rm -rf "$WORK"
