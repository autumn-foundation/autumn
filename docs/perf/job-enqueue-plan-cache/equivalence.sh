#!/usr/bin/env bash
# Result equivalence of the per-window enqueue texts against the single
# CASE text they replace. Runs equivalence_cases.sql on an empty autumn_jobs
# (../job-unique-enqueue/schema.sql) with the SQL of BEFORE_RS (default: the
# parent commit's postgres.rs) and of the working tree, each under
# force_custom_plan and auto (generic after the warm-up). Then compares the
# run.sh end state at each size given in SIZES.
# Usage: [BEFORE_RS=<file>] [SIZES="100000 1000000"] equivalence.sh
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
BASE="$HERE/../job-unique-enqueue"
ROOT="$(cd "$HERE/../../.." && pwd)"
WORK="$(mktemp -d)"
BEFORE_RS="${BEFORE_RS:-$WORK/before.rs}"
[ -f "$BEFORE_RS" ] || git -C "$ROOT" show HEAD~1:crates/autumn-web/src/job/postgres.rs > "$BEFORE_RS"
mkdir -p "$WORK/before" "$WORK/after"
python3 "$BASE/extract_sql.py" "$WORK/before" "$BEFORE_RS"
python3 "$BASE/extract_sql.py" "$WORK/after"
cases() {
  local side="$1" mode="$2" ttl="$WORK/$1/insert.sql"
  [ -f "$WORK/$side/insert_ttl.sql" ] && ttl="$WORK/$side/insert_ttl.sql"
  dropdb --if-exists ledger_jobenqueue_pc_cases; createdb ledger_jobenqueue_pc_cases
  (cd "$BASE" && psql -qX -v ON_ERROR_STOP=1 -d ledger_jobenqueue_pc_cases -f schema.sql >/dev/null)
  PGOPTIONS="-c plan_cache_mode=$mode" psql -qX -v ON_ERROR_STOP=1 -d ledger_jobenqueue_pc_cases \
    -v insert="$(cat "$WORK/$side/insert.sql")" -v insert_ttl="$(cat "$ttl")" \
    -f "$HERE/equivalence_cases.sql"
}
for side in before after; do
  for mode in force_custom_plan auto; do
    cases "$side" "$mode" > "$WORK/$side-$mode.txt"
    echo "--- edge cases, $side, plan_cache_mode=$mode"; cat "$WORK/$side-$mode.txt"
  done
done
outcome() { cut -s -d'|' -f1,2 "$1"; grep '^ *rows after' "$1" || true; }
ref="$WORK/before-force_custom_plan.txt"
for f in before-auto after-force_custom_plan after-auto; do
  echo "--- (case, inserted) and rows after, $f vs before-force_custom_plan identical: $(diff <(outcome "$ref") <(outcome "$WORK/$f.txt") >/dev/null && echo yes || echo NO)"
done
for n in ${SIZES:-}; do
  echo "--- run.sh workload at $n rows: end-state md5, before (cached) vs after (cached)"
  JOB_RS="$BEFORE_RS" "$HERE/run.sh" 2000 "$n" 2>&1 | grep -E 'end-state md5|inserted by'
  "$HERE/run.sh" 2000 "$n" 2>&1 | grep -E 'end-state md5|inserted by'
done
dropdb --if-exists ledger_jobenqueue_pc_cases
rm -rf "$WORK"
