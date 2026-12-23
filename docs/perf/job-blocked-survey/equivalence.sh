#!/usr/bin/env bash
# Compare the survey before (survey_before.sql) and after (extracted from the
# source): the claim harness's edge-case fixture, then 2,000 random job tables.
# Then the trade-off: few waiting rows and a large running set.
# Needs a Postgres server; PG* env selects it.
set -euo pipefail
cd "$(dirname "$0")"
DB=ledger_blocked_eq
WORK=$(mktemp -d); trap 'rm -rf "$WORK"' EXIT
python3 extract_sql.py "$WORK"
BEFORE=$(cat survey_before.sql); AFTER=$(cat "$WORK/survey.sql")
dropdb --if-exists "$DB" 2>/dev/null; createdb "$DB"
P="psql -qX -v ON_ERROR_STOP=1 -d $DB"
$P -f schema.sql >/dev/null 2>&1
echo "server: $($P -At -c 'SHOW server_version')"
echo "--- edge-case fixture"
$P -f ../job-claim-concurrency/equivalence_fixture.sql >/dev/null
for v in BEFORE AFTER; do echo "$v: $($P -At -c "SELECT string_agg(name || '=' || count, ' ' ORDER BY name) FROM (${!v}) s")"; done
echo "--- random job tables"
$P <<SQL
CREATE FUNCTION compare(cases int) RETURNS text LANGUAGE plpgsql AS \$fn\$
DECLARE bad int := 0; nonempty int := 0; b text; a text;
BEGIN
  PERFORM setseed(0.3742);
  FOR i IN 1..cases LOOP
    DELETE FROM autumn_jobs;
    INSERT INTO autumn_jobs (id, name, status, run_at, queue, concurrency_key, concurrency_limit)
    SELECT 'j' || g, (ARRAY['a', 'b', E'we"ird\\\\n', '["a", null]'])[1 + floor(random() * 4)::int],
           (ARRAY['enqueued', 'enqueued', 'enqueued', 'running', 'running', 'completed', 'failed'])[1 + floor(random() * 7)::int],
           now() + (floor(random() * 4) - 2) * interval '1 microsecond',
           (ARRAY['default', 'other'])[1 + floor(random() * 2)::int],
           (ARRAY[NULL, '', 'null', 'k', E'k"\\\\'])[1 + floor(random() * 5)::int],
           (ARRAY[NULL, -1, 0, 1, 2, 3])[1 + floor(random() * 6)::int]
    FROM generate_series(1, floor(random() * 80)::int) g;
    SELECT string_agg(name || '=' || count, ' ' ORDER BY name) INTO b FROM ($BEFORE) s;
    SELECT string_agg(name || '=' || count, ' ' ORDER BY name) INTO a FROM ($AFTER) s;
    bad := bad + (a IS DISTINCT FROM b)::int;
    nonempty := nonempty + (b IS NOT NULL)::int;
  END LOOP;
  RETURN format('%s tables, %s with blocked jobs, %s different', cases, nonempty, bad);
END \$fn\$;
SQL
$P -At -c 'SELECT compare(2000)'
echo "--- trade-off: 10 waiting rows of one group, R running jobs of another name, one per heap page"
for R in 50 500 2000; do
  $P >/dev/null <<SQL
TRUNCATE autumn_jobs;
ALTER TABLE autumn_jobs SET (fillfactor = 80);  -- an updated row stays on its page
INSERT INTO autumn_jobs (id, name, status, run_at, queue)
SELECT 'r' || g, CASE WHEN g % 50 = 0 THEN 'report.build' ELSE 'old.done' END,
       CASE WHEN g % 50 = 0 THEN 'enqueued' ELSE 'completed' END, now() - interval '1 hour', 'default'
FROM generate_series(1, $R * 50) g;
INSERT INTO autumn_jobs (id, name, status, run_at, queue, concurrency_key, concurrency_limit)
SELECT 'm' || g, 'mail.deliver', CASE WHEN g <= 2 THEN 'running' ELSE 'enqueued' END,
       now() - interval '1 minute', 'default', 'smtp', 2 FROM generate_series(1, 12) g;
UPDATE autumn_jobs SET status = 'running' WHERE name = 'report.build';
ANALYZE autumn_jobs;
SQL
  $P -c "$BEFORE" -c "$AFTER" >/dev/null  # mark the dead index entries
  for v in BEFORE AFTER; do
    echo "R=$R $v: $($P -At -c "EXPLAIN (ANALYZE, BUFFERS) ${!v}" | grep -m1 -o 'shared hit.*')"
  done
done
dropdb "$DB"
