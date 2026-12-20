#!/usr/bin/env bash
# EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) of both statements on the
# seeded fixture: is_suppressed for the first recipient (one of N such
# statements per send) and is_suppressed_many for the whole send.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
one="$(psql -XAtq -c "SELECT quote_literal(canonical) FROM recipients ORDER BY ord LIMIT 1")"
all="$(psql -XAtq -c "SELECT quote_literal(array_agg(DISTINCT canonical)) FROM recipients")"
psql -X <<SQL
\echo before: is_suppressed (one of N per send)
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, TIMING OFF)
  SELECT COUNT(*) FROM "mail_suppressions" WHERE ("mail_suppressions"."address" = $one);
\echo after: is_suppressed_many (one per send)
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, TIMING OFF)
  SELECT "mail_suppressions"."address" FROM "mail_suppressions" WHERE ("mail_suppressions"."address" = ANY($all::text[]));
SQL
