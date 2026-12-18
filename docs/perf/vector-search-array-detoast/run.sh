#!/bin/sh
# Replays the array-mode k-NN workload against a clone of a fixture database
# and prints pg_stat_statements per statement plus pg_statio heap/TOAST block
# counts. Usage: run.sh <fixture db> <statements file> <inputs dir>
set -e
T=$1; S=$2; IN=$3; DB=va_run
HERE=$(dirname "$0")
python3 -I "$HERE/workload.py" "$IN/seeds.tsv" "$IN/queries.tsv" > "$IN/workload.sql"
dropdb --if-exists $DB; createdb -T "$T" $DB
# Warm once so the hit/read split is comparable; buffers total is what we gate on.
psql -d $DB -q -c "SELECT count(*) FROM autumn_search_documents" >/dev/null
psql -d $DB -q -c "SELECT pg_stat_statements_reset()" -c "SELECT pg_stat_reset()" >/dev/null
sleep 1
psql -d $DB -q -o /dev/null -c '\i '"$S" -c '\i '"$IN/workload.sql"
sleep 1
echo "knn array mode fixture=$T statements=$(basename "$S") requests=200"
psql -d $DB -c "SELECT left(regexp_replace(query, '^PREPARE (\w+).*', '\1'), 12) AS stmt, calls, rows,
       shared_blks_hit + shared_blks_read AS buffers, shared_blks_read AS disk, temp_blks_written AS temp,
       round(100.0 * (shared_blks_hit + shared_blks_read) / sum(shared_blks_hit + shared_blks_read) OVER (), 1) AS pct_buffers,
       round(100.0 * calls / sum(calls) OVER (), 1) AS pct_calls
  FROM pg_stat_statements WHERE query LIKE 'PREPARE%' ORDER BY buffers DESC"
psql -d $DB -c "SELECT sum(calls) AS statements, sum(shared_blks_hit + shared_blks_read) AS total_buffers,
       sum(temp_blks_written) AS temp_written FROM pg_stat_statements WHERE query LIKE 'PREPARE%'"
psql -d $DB -c "SELECT seq_scan, seq_tup_read, idx_scan, idx_tup_fetch FROM pg_stat_user_tables WHERE relname = 'autumn_search_documents'"
psql -d $DB -c "SELECT heap_blks_read + heap_blks_hit AS heap, idx_blks_read + idx_blks_hit AS idx,
       toast_blks_read + toast_blks_hit AS toast, tidx_blks_read + tidx_blks_hit AS toast_idx
  FROM pg_statio_user_tables WHERE relname = 'autumn_search_documents'"
