#!/usr/bin/env bash
# Bounce-suppression check of one multi-recipient Mailer::send, before and
# after: seeds fixture.sql at each recipient count, then runs workload.sh in
# both modes with pg_stat_statements reset in between and prints report.sql.
#
# Usage: run.sh [TOTAL] [BATCH...]   (defaults: 500000 200 2000 20000)
# Needs pg_stat_statements preloaded and PG* env naming an empty database.
# Nothing else may run statements on the server during a run.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
total="${1:-500000}"; shift || true
batches=("$@")
[ ${#batches[@]} -eq 0 ] && batches=(200 2000 20000)
psql -Xq -c "CREATE EXTENSION IF NOT EXISTS pg_stat_statements"
psql -Xq -f "$here/schema.sql" 2>/dev/null
for batch in "${batches[@]}"; do
  echo "=== suppressions=$total recipients=$batch"
  psql -Xq -v total="$total" -v batch="$batch" -f "$here/fixture.sql" | sed -n '/suppressions\|recipients/,$p'
  for mode in before after; do
    psql -XAtq -c "CHECKPOINT" -c "SELECT pg_stat_reset()" -c "SELECT pg_stat_statements_reset()" >/dev/null
    sleep 1
    MODE=$mode "$here/workload.sh" >/dev/null
    sleep 1
    echo "--- $mode"
    psql -X -f "$here/report.sql"
  done
  echo "--- equivalence"
  "$here/equivalence.sh"
  echo "--- plans"
  "$here/explain.sh"
done
