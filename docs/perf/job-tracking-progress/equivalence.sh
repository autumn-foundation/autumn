#!/usr/bin/env bash
# Result equivalence: replays the same workload in both modes on the same
# seeded fixture and compares what the store and the cleanup leave behind.
# Usage: equivalence.sh <n_rows>
set -euo pipefail
n=$1
here=$(cd "$(dirname "$0")" && pwd)
jobs=$(( n / 288 ))
for mode in baseline after; do
  db=jt_eq_$mode
  psql -qd postgres -c "DROP DATABASE IF EXISTS $db" -c "CREATE DATABASE $db"
  psql -qd $db -v n="$n" -f "$here/fixture.sql" >/dev/null 2>&1
  JT_MODE=$mode python3 "$here/workload.py" "$jobs" 10 10 > /tmp/jt_eq_$mode.sql
  # -qAt -o: every read's rows (the status endpoint's and update_record's), in order.
  psql -qAtd $db -v ON_ERROR_STOP=1 -o /tmp/jt_eq_reads_$mode.txt -f /tmp/jt_eq_$mode.sql
  psql -qd $db -c "DELETE FROM autumn_job_tracking WHERE expires_at <= NOW()"
  # Workload rows: record and token. Fixture rows: which survived the cleanup.
  psql -Atd $db -c "SELECT key, record::text, version FROM autumn_job_tracking
                    WHERE record->>'updated_at' = '2026-12-16T12:00:00.000000Z' ORDER BY key" > /tmp/jt_eq_rows_$mode.txt
  psql -Atd $db -c "SELECT key, version FROM autumn_job_tracking
                    WHERE record->>'updated_at' <> '2026-12-16T12:00:00.000000Z' ORDER BY key" > /tmp/jt_eq_fixture_$mode.txt
done
for f in reads rows fixture; do
  printf '%-8s baseline %8s lines  after %8s lines  ' "$f" "$(wc -l < /tmp/jt_eq_${f}_baseline.txt)" "$(wc -l < /tmp/jt_eq_${f}_after.txt)"
  cmp -s /tmp/jt_eq_${f}_baseline.txt /tmp/jt_eq_${f}_after.txt && echo identical || echo DIFFERENT
done
