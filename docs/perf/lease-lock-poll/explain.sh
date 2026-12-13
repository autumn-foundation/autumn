#!/usr/bin/env bash
# Lease lock poll harness: EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) of
# one ACQUIRE against a held lease and one against a free lease, on the
# fixture.sql table, each in a rolled-back transaction. Also prints whether
# the poll of the held lease assigned a transaction id.
#
# Usage: explain.sh   (PG* env names the server). LEASE_RS picks the source
# to read the SQL from (default: the working tree).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$here/../../.."
src="${LEASE_RS:-$root/crates/autumn-web/src/lock/lease.rs}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
python3 "$here/extract_sql.py" "$src" "$work" >/dev/null
acquire="$(sed -e "s/\\\$1/'@NAME@'::text/g; s/\\\$2/'waiter:4242#7'::text/g; s/\\\$3/30000::int8/g" "$work/acquire.sql" | tr -d '\n')"
psql -X -q -v ON_ERROR_STOP=1 -v migration="$root/crates/autumn-web/migrations/20261005143012_create_lease_locks/up.sql" -f "$here/fixture.sql" 2>/dev/null
echo "source: $src"
for name in reports.nightly lock.40; do
  stmt="${acquire//@NAME@/$name}"
  echo "== ACQUIRE of $name ($(psql -X -At -c "SELECT CASE WHEN owner IS NOT NULL AND expires_at > now() THEN 'held' ELSE 'free' END FROM autumn_lease_locks WHERE name = '$name'"))"
  psql -X -At <<SQL
BEGIN;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, COSTS OFF, TIMING OFF) $stmt;
SELECT 'transaction id assigned by the poll: ' || coalesce(txid_current_if_assigned()::text, 'none');
ROLLBACK;
SQL
done
