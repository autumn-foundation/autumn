#!/usr/bin/env bash
# EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) of the relay's delivery-log
# reads on the run.sh fixture of <shape> <N> (its template database must
# exist): the read by id for one new delivery id (a miss) and one stored log
# (a hit), and the batched read for all the ids of the first event's relay
# when the store has one. Usage: explain.sh <platform|tenant> <N>.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
SHAPE="$1"; N="$2"
export PGDATABASE="ledger_wrl_${SHAPE}_${N}_template"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
python3 "$HERE/extract_sql.py" > "$WORK/sql.json"
python3 "$HERE/gen.py" "$SHAPE" "$N" "$WORK/sql.json" "$WORK" 2>/dev/null
field() { python3 -c 'import json,sys; v=json.load(open(sys.argv[1]))[sys.argv[2]]; print(v or "")' "$WORK/sql.json" "$1"; }
MISS="$(head -1 "$WORK/relay_ids.txt")"
HIT="$(psql -X -At -c "SELECT id FROM autumn_webhook_deliveries ORDER BY logged_at LIMIT 1 OFFSET 500000")"
COUNT="$(wc -l < "$WORK/relay_ids.txt")"
ARRAY="ARRAY[$(sed "s/.*/'&'/" "$WORK/relay_ids.txt" | paste -sd,)]::text[]"
{
  echo "-- read by id, a new delivery id (relay, first send)"
  echo "PREPARE log_by_id(text) AS $(field log_by_id);"
  echo "SET plan_cache_mode = force_generic_plan;"
  echo "EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) EXECUTE log_by_id('$MISS');"
  echo "-- read by id, a stored log (delivery job, relay re-send)"
  echo "EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) EXECUTE log_by_id('$HIT');"
  if [ -n "$(field logs_by_ids)" ]; then
    echo "-- batched read, the $COUNT ids of the first relay"
    echo "PREPARE logs_by_ids(text[]) AS $(field logs_by_ids);"
    echo "EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) EXECUTE logs_by_ids($ARRAY);"
  fi
} > "$WORK/explain.sql"
echo "shape=$SHAPE N=$N first relay ids=$COUNT"
psql -X -e -f "$WORK/explain.sql" | sed -E "s/ARRAY\[[^]]*\]/ARRAY[<$COUNT ids>]/g"
