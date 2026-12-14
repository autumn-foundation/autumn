#!/bin/sh
# Replays per-record search reindexes against a clone of a fixture database and
# prints pg_stat_statements / pg_statio / WAL counters for the document upsert.
# Usage: run.sh <fixture db> <baseline|keep> <changed %> <reindexes>
set -e
T=$1; V=$2; C=$3; K=$4; DB=sr_run
HERE=$(dirname "$0")
dropdb --if-exists $DB; createdb -T "$T" $DB
psql -d $DB -q -f "$HERE/workload.sql"
psql -d $DB -q -c "CHECKPOINT" -c "SELECT pg_stat_statements_reset()" -c "SELECT pg_stat_reset()" >/dev/null
L0=$(psql -d $DB -Atc "SELECT pg_current_wal_lsn()")
psql -d $DB -q -c "SELECT run_reindex('$V', $K, $C)" >/dev/null
L1=$(psql -d $DB -Atc "SELECT pg_current_wal_lsn()")
sleep 1
echo "reindex fixture=$T variant=$V changed=$C% reindexes=$K"
psql -d $DB -Atc "SELECT 'wal_bytes_lsn='||pg_wal_lsn_diff('$L1','$L0')"
psql -d $DB -c "SELECT calls, shared_blks_hit+shared_blks_read AS buffers, shared_blks_read AS disk, shared_blks_dirtied AS dirtied, temp_blks_written AS temp, wal_records, wal_fpi, wal_bytes FROM pg_stat_statements WHERE query LIKE 'WITH upserted%'"
psql -d $DB -c "SELECT n_tup_upd, n_tup_hot_upd, n_dead_tup FROM pg_stat_user_tables WHERE relname='autumn_search_documents'"
psql -d $DB -c "SELECT heap_blks_read+heap_blks_hit AS heap, idx_blks_read+idx_blks_hit AS idx, toast_blks_read+toast_blks_hit AS toast, tidx_blks_read+tidx_blks_hit AS toast_idx FROM pg_statio_user_tables WHERE relname='autumn_search_documents'"
psql -d $DB -Atc "SELECT 'toast_bytes='||pg_relation_size(reltoastrelid)||' gin_bytes='||pg_relation_size('autumn_search_documents_vector_idx') FROM pg_class WHERE relname='autumn_search_documents'"
