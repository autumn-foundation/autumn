#!/usr/bin/env bash
# usage: [VM_LAG=0.1] run.sh <variant: all|tenant|covering|covering_stats> <rows>   (PGHOST/PGPORT/PGUSER/PGDATABASE from env)
# Seeds the fixture, then measures the version_history() read path (index
# use, buffers) and the #[versioned] append path (buffers, WAL, FPIs, per-index
# block touches). Counters only. The server needs pg_stat_statements preloaded.
# Variants use the names of issue #3803:
#   all:      the shipped migration's four secondary indexes
#   tenant:   drops _time and _actor (idx_scan = 0)
#   covering: _record INCLUDE (tenant_id) as the only secondary index
#   covering_stats: covering, plus dependencies statistics on
#             (table_name, record_id, tenant_id) so the planner knows a record
#             has one tenant and keeps the ordered scan on hot chains
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
variant=${1:-all}; n=${2:-1000000}; lag=${VM_LAG:-0.1}
case $variant in
  all) ddl='' ;;
  tenant) ddl='DROP INDEX idx_autumn_version_history_time, idx_autumn_version_history_actor;' ;;
  covering) ddl='DROP INDEX idx_autumn_version_history_record, idx_autumn_version_history_tenant_record, idx_autumn_version_history_time, idx_autumn_version_history_actor; CREATE INDEX idx_autumn_version_history_record ON _autumn_version_history (table_name, record_id, recorded_at ASC) INCLUDE (tenant_id);' ;;
  covering_stats) ddl='DROP INDEX idx_autumn_version_history_record, idx_autumn_version_history_tenant_record, idx_autumn_version_history_time, idx_autumn_version_history_actor; CREATE INDEX idx_autumn_version_history_record ON _autumn_version_history (table_name, record_id, recorded_at ASC) INCLUDE (tenant_id); CREATE STATISTICS _autumn_version_history_record_tenant (dependencies) ON table_name, record_id, tenant_id FROM _autumn_version_history; ANALYZE _autumn_version_history;' ;;
  *) echo "unknown variant $variant" >&2; exit 2 ;;
esac
q() { PGOPTIONS="-c client_min_messages=warning" psql -X -q -v ON_ERROR_STOP=1 "$@"; }
q -c 'CREATE EXTENSION IF NOT EXISTS pg_stat_statements' >/dev/null
q -v n="$n" -v lag="$lag" -v "variant_ddl=$ddl" -f "$here/fixture.sql" >/dev/null
q -f "$here/ops.sql" >/dev/null
q -c 'VACUUM ANALYZE ledger_ops_read, ledger_ops_write' -c 'CHECKPOINT' >/dev/null

echo "=== variant $variant rows $n vm_lag $lag"
q -At -c "SELECT 'server ' || version()"
q -P pager=off -c "SELECT count(*) AS history_rows,
    count(*) FILTER (WHERE tenant_id IS NULL) AS null_tenant_rows,
    count(DISTINCT (table_name, record_id)) AS records,
    max(c) AS longest_history
  FROM _autumn_version_history, LATERAL (SELECT 0) z,
       (SELECT max(cnt) AS c FROM (SELECT count(*) cnt FROM _autumn_version_history GROUP BY table_name, record_id) x) m" \
  -c "SELECT indexrelid::regclass AS index, pg_relation_size(indexrelid)/8192 AS blocks
      FROM pg_index WHERE indrelid = '_autumn_version_history'::regclass ORDER BY 1" \
  -c "SELECT pg_relation_size('_autumn_version_history')/8192 AS heap_blocks,
             COALESCE(pg_relation_size(reltoastrelid),0)/8192 AS toast_blocks
      FROM pg_class WHERE relname = '_autumn_version_history'"

echo "=== read: 2,000 version_history() calls (COUNT + page)"
q -c 'SELECT pg_stat_statements_reset()' -c 'SELECT pg_stat_reset()' >/dev/null
sleep 1
q -At -f "$here/read.sql" > "/tmp/vh-read-$variant-$n.out"
echo "read_result_rows $(wc -l < /tmp/vh-read-$variant-$n.out) md5 $(md5sum < /tmp/vh-read-$variant-$n.out | cut -c1-32)"
sleep 1
q -P pager=off -c "SELECT calls, rows, shared_blks_hit + shared_blks_read AS total_buffers,
      round((shared_blks_hit + shared_blks_read)::numeric / calls, 2) AS buffers_per_call,
      temp_blks_written, substr(query, 9, strpos(query, '(') - 9) AS statement
   FROM pg_stat_statements WHERE query LIKE 'PREPARE vh_%' ORDER BY query" \
  -c "SELECT indexrelname, idx_scan, idx_tup_read FROM pg_stat_user_indexes
      WHERE relname = '_autumn_version_history' ORDER BY indexrelname" \
  -c "SELECT sum(heap_blks_hit + heap_blks_read) AS heap_blocks_touched,
             sum(idx_blks_hit + idx_blks_read) AS index_blocks_touched
      FROM pg_statio_user_tables WHERE relname = '_autumn_version_history'" \
  -c "SELECT seq_scan, seq_tup_read, idx_scan FROM pg_stat_user_tables WHERE relname = '_autumn_version_history'"

echo "=== EXPLAIN"
q -f "$here/explain.sql"

echo "=== append: 10,000 #[versioned] writes after a CHECKPOINT"
q -c 'CHECKPOINT' -c 'SELECT pg_stat_statements_reset()' -c 'SELECT pg_stat_reset()' -c 'SELECT pg_stat_reset_shared($$wal$$)' >/dev/null
sleep 1
lsn0=$(q -At -c 'SELECT pg_current_wal_lsn()')
q -At -f "$here/write.sql" >/dev/null
lsn1=$(q -At -c 'SELECT pg_current_wal_lsn()')
sleep 1
q -P pager=off -c "SELECT calls, rows, shared_blks_hit + shared_blks_read AS total_buffers,
      round((shared_blks_hit + shared_blks_read)::numeric / calls, 2) AS buffers_per_append,
      shared_blks_dirtied, wal_records, wal_fpi, wal_bytes, round(wal_bytes::numeric / calls) AS wal_bytes_per_append
   FROM pg_stat_statements WHERE query LIKE 'PREPARE vh_ins%'" \
  -c "SELECT pg_wal_lsn_diff('$lsn1', '$lsn0') AS lsn_delta_bytes" \
  -c "SELECT wal_records, wal_fpi, wal_bytes FROM pg_stat_wal" \
  -c "SELECT indexrelname, idx_blks_hit + idx_blks_read AS index_blocks_touched
      FROM pg_statio_user_indexes WHERE relname = '_autumn_version_history' ORDER BY indexrelname" \
  -c "SELECT heap_blks_hit + heap_blks_read AS heap_blocks_touched,
             COALESCE(toast_blks_hit,0) + COALESCE(toast_blks_read,0) AS toast_blocks_touched
      FROM pg_statio_user_tables WHERE relname = '_autumn_version_history'" \
  -c "SELECT count(*) AS rows_after,
       md5(string_agg(md5(concat_ws('|', id, table_name, tenant_id, record_id, op, actor, request_id, changes::text)), ',' ORDER BY id)) AS content_md5
     FROM _autumn_version_history"
