#!/usr/bin/env bash
# Tenant-scoped counter cache, save_many workload: total rows inserted in batches of B, with the
# counter UPDATEs per-row (before) or folded per (parent, tenant) (after).
# Usage: run.sh <per-row|folded> <batch> [total_rows]. Needs PG* env pointing
# at a Postgres 16 server that preloads pg_stat_statements, autovacuum off.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
MODE="$1"; BATCH="$2"; TOTAL="${3:-100000}"
DB="${DB:-ledger_cc_tenant_fold}"
WORK="$(mktemp -d)"
python3 -I "$HERE/gen_workload.py" "$MODE" "$BATCH" "$TOTAL" "$WORK/workload.sql"

psql -X -q -d postgres -c "DROP DATABASE IF EXISTS $DB" -c "CREATE DATABASE $DB"
export PGDATABASE="$DB"
psql -X -q -v ON_ERROR_STOP=1 -c 'CREATE EXTENSION IF NOT EXISTS pg_stat_statements' \
    -f "$HERE/fixture.sql" >/dev/null
psql -X -q -c 'VACUUM ANALYZE' -c 'CHECKPOINT'
psql -X -q -c 'SELECT pg_stat_statements_reset()' -c 'SELECT pg_stat_reset()' >/dev/null
LSN0="$(psql -X -At -c 'SELECT pg_current_wal_lsn()')"
psql -X -q -v ON_ERROR_STOP=1 -f "$WORK/workload.sql" >/dev/null
psql -X -q -c 'SELECT pg_stat_force_next_flush()' >/dev/null
echo "== mode=$MODE batch=$BATCH total_rows=$TOTAL"
psql -X -v lsn0="$LSN0" -f "$HERE/report.sql"
rm -rf "$WORK"
