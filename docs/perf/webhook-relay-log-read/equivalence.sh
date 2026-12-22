#!/usr/bin/env bash
# Result equivalence of the relay's log reads: for every event of the
# <shape> <N> workload, the batched read (`= ANY($1)`) returns the same rows
# as one read by id per delivery id. Runs on a copy of the run.sh template
# (which must exist) where the first half of each event's delivery ids
# already hold a log with a mixed outcome (pending, 2xx, 5xx, DLQ, error
# only), plus edge lists: stored history logs of every outcome, a repeated
# id, a missing id, case and space variants of a stored id, and a
# 10,050-id list (the store sends at most 10,000 per statement; the Docker
# test covers that split). Both texts come from sql_store.rs and run through
# EXECUTE ... USING, so they are planned as the app's binds.
# Usage: equivalence.sh <platform|tenant> <N>.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
SHAPE="$1"; N="$2"
DB="ledger_wrl_eq_${SHAPE}_${N}"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
python3 "$HERE/extract_sql.py" > "$WORK/sql.json"
python3 "$HERE/gen.py" "$SHAPE" "$N" "$WORK/sql.json" "$WORK" 2>/dev/null
field() { python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))[sys.argv[2]])' "$WORK/sql.json" "$1"; }
psql -X -q -d postgres -c "DROP DATABASE IF EXISTS $DB" -c "CREATE DATABASE $DB TEMPLATE ledger_wrl_${SHAPE}_${N}_template"
export PGDATABASE="$DB"
psql -X -q -v ON_ERROR_STOP=1 <<SQL
CREATE TEMP TABLE lists (n serial, ids text[]);
\\copy lists (ids) FROM PROGRAM 'sed "s/^/{/; s/\$/}/" $WORK/relay_ids_all.txt'
-- The first half of each event's ids hold a log, with a mixed outcome.
INSERT INTO autumn_webhook_deliveries
SELECT id, 'sub_x', 'eq.topic', '{}', '{}',
       CASE k % 5 WHEN 1 THEN 200 WHEN 2 THEN 500 WHEN 3 THEN 503 ELSE NULL END,
       CASE k % 5 WHEN 1 THEN 'ok' ELSE NULL END, k, 1 + k % 3, 5, k % 5 = 3,
       CASE WHEN k % 5 IN (2, 3, 4) THEN 'server returned status: 500' ELSE NULL END, 1766102400000 + k
  FROM (SELECT DISTINCT ON (id) id, row_number() OVER () AS k
          FROM lists, unnest(ids[1:cardinality(ids) / 2]) id) x
ON CONFLICT (id) DO NOTHING;
-- Edge lists.
INSERT INTO lists (ids)
SELECT array_agg(id) FROM (
  (SELECT id FROM autumn_webhook_deliveries WHERE response_status = 200 LIMIT 3)
  UNION ALL (SELECT id FROM autumn_webhook_deliveries WHERE response_status = 500 LIMIT 3)
  UNION ALL (SELECT id FROM autumn_webhook_deliveries WHERE is_dlq LIMIT 3)
  UNION ALL (SELECT id FROM autumn_webhook_deliveries WHERE response_status IS NULL AND last_error IS NULL LIMIT 3)
  UNION ALL (SELECT 'no-such-delivery')) x;
INSERT INTO lists (ids)
SELECT ARRAY[id, id, upper(id), id || ' ', ' ' || id, 'no-such-delivery', id]
  FROM (SELECT id FROM autumn_webhook_deliveries ORDER BY logged_at LIMIT 1) x;
INSERT INTO lists (ids)
SELECT array_agg(id ORDER BY g) FROM (
  SELECT g, CASE WHEN g % 997 = 0 THEN (SELECT id FROM autumn_webhook_deliveries ORDER BY logged_at OFFSET g LIMIT 1)
                 ELSE 'absent-' || g END AS id
    FROM generate_series(1, 10050) g) x;
DELETE FROM lists WHERE cardinality(ids) IS NULL;

CREATE FUNCTION pg_temp.single(ids text[]) RETURNS SETOF autumn_webhook_deliveries LANGUAGE plpgsql AS \$f\$
DECLARE id text;
BEGIN
  FOREACH id IN ARRAY ids LOOP
    RETURN QUERY EXECUTE \$q\$$(field log_by_id)\$q\$ USING id;
  END LOOP;
END \$f\$;
CREATE FUNCTION pg_temp.batched(ids text[]) RETURNS SETOF autumn_webhook_deliveries LANGUAGE plpgsql AS \$f\$
BEGIN
  RETURN QUERY EXECUTE \$q\$$(field logs_by_ids)\$q\$ USING ids;
END \$f\$;

-- The app keys the single reads by id (a repeated id is one entry), so the
-- single side is DISTINCT; the batched side must come back without
-- duplicates on its own.
CREATE TEMP TABLE result AS
SELECT n, cardinality(ids) AS ids,
       (SELECT count(*) FROM (SELECT DISTINCT * FROM pg_temp.single(ids)) s) AS single_rows,
       (SELECT count(*) FROM pg_temp.batched(ids)) AS batched_rows,
       NOT EXISTS ((SELECT DISTINCT * FROM pg_temp.single(ids) EXCEPT ALL SELECT * FROM pg_temp.batched(ids))
                   UNION ALL
                   (SELECT * FROM pg_temp.batched(ids) EXCEPT ALL SELECT DISTINCT * FROM pg_temp.single(ids))) AS identical
  FROM lists;
\\echo 'shape=$SHAPE N=$N'
SELECT count(*) AS lists, sum(ids) AS ids, sum(single_rows) AS single_rows,
       sum(batched_rows) AS batched_rows, count(*) FILTER (WHERE identical) AS identical
  FROM result;
SQL
psql -X -q -d postgres -c "DROP DATABASE $DB"
