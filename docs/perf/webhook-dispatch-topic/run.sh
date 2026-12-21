#!/usr/bin/env bash
# Outbound webhook dispatch workload on Postgres: events through the shipped
# SqlOutboundWebhookStore SQL (dispatch read, pending log, delivery job), on a
# seeded fixture. Prints the pg_stat_statements profile, WAL and table
# counters. Usage: run.sh <platform|tenant> <N>. Needs PG* env pointing at a
# Postgres 16 server that preloads pg_stat_statements (track = all).
# SQL_STORE_RS=<file> runs another version of sql_store.rs (the baseline).
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
SHAPE="$1"; N="$2"
DB="ledger_whd_${SHAPE}_${N}"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
python3 "$HERE/extract_sql.py" > "$WORK/sql.json"
python3 "$HERE/gen.py" "$SHAPE" "$N" "$WORK/sql.json" "$WORK"

psql -X -q -d postgres -c "DROP DATABASE IF EXISTS $DB" -c "CREATE DATABASE $DB"
export PGDATABASE="$DB"
python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["schema"])' "$WORK/sql.json" > "$WORK/schema.sql"
psql -X -q -v ON_ERROR_STOP=1 -c 'CREATE EXTENSION IF NOT EXISTS pg_stat_statements' -f "$WORK/schema.sql"
psql -X -q -v ON_ERROR_STOP=1 -c "\\copy autumn_webhook_subscriptions FROM '$WORK/subs.tsv'"
psql -X -q -v ON_ERROR_STOP=1 -v n="$N" -f "$HERE/fixture.sql"
psql -X -q -c 'ANALYZE' -c 'CHECKPOINT'
psql -X -q -c 'SELECT pg_stat_statements_reset()' -c 'SELECT pg_stat_reset()' >/dev/null
LSN0="$(psql -X -At -c 'SELECT pg_current_wal_lsn()')"
psql -X -q -v ON_ERROR_STOP=1 -f "$WORK/workload.sql"
psql -X -q -c 'SELECT pg_stat_force_next_flush()' >/dev/null
echo "dispatch statement: $(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["dispatch"])' "$WORK/sql.json")"
psql -X -v lsn0="$LSN0" -f "$HERE/report.sql"
