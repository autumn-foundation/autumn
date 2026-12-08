#!/usr/bin/env bash
# Prints the psql input for one batch loop of a retention pass. run.sh,
# steady.sh and equivalence.sh pipe it into psql.
#
#   batch-loop.sh <cutoff> <batch-sql> [select-sql]
#
# <cutoff> is SQL for the cutoff, such as :'cutoff' or '2026-09-01 00:00:00+00'.
# With no <select-sql>, the loop runs <batch-sql> ($1 cutoff, $2 batch size)
# until a batch deletes nothing or 1,000 batches ran. With <select-sql>, it
# runs the heap-order loop of sweep_postgres: <select-sql> ($1 cutoff, $2 batch
# size, $3 start tuple id) selects the batch, <batch-sql> ($1 cutoff, $2 tuple
# ids) deletes it, and `next_start` in
# crates/autumn-web/src/data_retention/heap_cursor.rs picks the next start
# block. The DO block commits each batch, and pg_stat_statements
# (track = all) records each statement by its text.
set -euo pipefail
cutoff=${1:?cutoff}; batch=${2:?batch sql}; select=${3:-}
echo "\\set QUIET on"
echo "\\set ON_ERROR_STOP on"
if [ -z "$select" ]; then
  # diesel-async prepares a raw sql_query as an unnamed statement on every call,
  # so every batch is a custom plan. A reused PREPARE would go generic after 5.
  echo "SET plan_cache_mode = force_custom_plan;"
  echo "PREPARE batch(timestamptz, bigint) AS $batch;"
  for _ in $(seq 1 1000); do
    echo "EXECUTE batch($cutoff, 500);"
    echo "SELECT :ROW_COUNT = 0 AS done \\gset"
    echo "\\if :done \\else"
  done
  for _ in $(seq 1 1000); do echo "\\endif"; done
  exit 0
fi
# A DO block plans each EXECUTE with its parameter values, as a custom plan.
cat <<SQL
SELECT set_config('sweep.cutoff', $cutoff, false);
DO \$do\$
DECLARE
  cutoff timestamptz := current_setting('sweep.cutoff')::timestamptz;
  start bigint := 0;
  tids text[];
  tid text;
  last bigint;
  deleted bigint;
BEGIN
  FOR i IN 1..1000 LOOP
    tids := '{}';
    last := NULL;
    FOR tid IN EXECUTE \$s\$$select\$s\$ USING cutoff, 500::bigint, format('(%s,0)', start) LOOP
      tids := tids || tid;
      last := greatest(last, (tid::point)[0]::bigint);
    END LOOP;
    deleted := 0;
    IF cardinality(tids) > 0 THEN
      EXECUTE \$d\$$batch\$d\$ USING cutoff, tids;
      GET DIAGNOSTICS deleted = ROW_COUNT;
    END IF;
    COMMIT;
    EXIT WHEN deleted = 0 AND start = 0;
    start := CASE WHEN cardinality(tids) >= 500 AND last >= start THEN last ELSE 0 END;
  END LOOP;
END
\$do\$;
SQL
