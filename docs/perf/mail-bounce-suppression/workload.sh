#!/usr/bin/env bash
# One Mailer::send's bounce-suppression check, replayed through the statements
# in statements.sql. MODE=before: one is_suppressed per recipient, in `to`
# order. MODE=after: is_suppressed_many over the distinct canonical addresses,
# in chunks of CHUNK (50,000, the store's chunk size).
#
# Usage: MODE=before|after workload.sh   (psql connection from PG* env)
# Prints the rows each statement returned, so equivalence.sh can compare them.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
chunk="${CHUNK:-50000}"
script="$(mktemp)"
trap 'rm -f "$script"' EXIT
cat "$here/statements.sql" > "$script"
case "${MODE:?set MODE=before or after}" in
  before)
    psql -XAtq -c "SELECT format('EXECUTE is_suppressed(%L);', canonical) FROM recipients ORDER BY ord" >> "$script" ;;
  after)
    psql -XAtq -c "
      WITH d AS (SELECT canonical, min(ord) AS first FROM recipients GROUP BY canonical),
           n AS (SELECT canonical, first, (row_number() OVER (ORDER BY first) - 1) / $chunk AS c FROM d)
      SELECT format('EXECUTE is_suppressed_many(%L);', array_agg(canonical ORDER BY first))
      FROM n GROUP BY c ORDER BY c" >> "$script" ;;
  *) echo "MODE must be before or after" >&2; exit 2 ;;
esac
psql -XAtq -v ON_ERROR_STOP=1 -f "$script"
