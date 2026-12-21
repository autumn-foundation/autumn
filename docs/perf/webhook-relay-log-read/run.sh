#!/usr/bin/env bash
# Outbox-relayed webhook dispatch workload on Postgres: outbox messages
# through the shipped SqlOutboundWebhookStore SQL (dispatch read, delivery-log
# reads, pending log, delivery job), on a seeded fixture. Prints the
# pg_stat_statements profile, WAL and table counters.
# Usage: run.sh <platform|tenant> <N>. Needs PG* env pointing at a Postgres 16
# server that preloads pg_stat_statements (track = all).
# SQL_STORE_RS=<file> runs another version of sql_store.rs (the baseline).
# KEEP=1 keeps the database (for explain.sh and equivalence.sh).
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
SHAPE="$1"; N="$2"
DB="ledger_wrl_${SHAPE}_${N}"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
python3 "$HERE/extract_sql.py" > "$WORK/sql.json"
python3 "$HERE/gen.py" "$SHAPE" "$N" "$WORK/sql.json" "$WORK"

if [ -z "$(psql -X -At -d postgres -c "SELECT 1 FROM pg_database WHERE datname = '${DB}_template'")" ]; then
  psql -X -q -d postgres -c "CREATE DATABASE ${DB}_template"
  python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["schema"])' "$WORK/sql.json" > "$WORK/schema.sql"
  psql -X -q -v ON_ERROR_STOP=1 -d "${DB}_template" -c 'CREATE EXTENSION IF NOT EXISTS pg_stat_statements' -f "$WORK/schema.sql"
  psql -X -q -v ON_ERROR_STOP=1 -d "${DB}_template" -c "\\copy autumn_webhook_subscriptions FROM '$WORK/subs.tsv'"
  psql -X -q -v ON_ERROR_STOP=1 -d "${DB}_template" -v n="$N" -f "$HERE/fixture.sql"
  psql -X -q -d "${DB}_template" -c 'ANALYZE'
fi
psql -X -q -d postgres -c "DROP DATABASE IF EXISTS $DB" -c "CREATE DATABASE $DB TEMPLATE ${DB}_template"
export PGDATABASE="$DB"
psql -X -q -c 'ANALYZE' -c 'CHECKPOINT'
psql -X -q -c 'SELECT pg_stat_statements_reset()' -c 'SELECT pg_stat_reset()' >/dev/null
LSN0="$(psql -X -At -c 'SELECT pg_current_wal_lsn()')"
psql -X -q -v ON_ERROR_STOP=1 -f "$WORK/workload.sql"
psql -X -q -c 'SELECT pg_stat_force_next_flush()' >/dev/null
psql -X -v lsn0="$LSN0" -f "$HERE/report.sql"
if [ -z "${KEEP:-}" ]; then psql -X -q -d postgres -c "DROP DATABASE $DB"; fi
