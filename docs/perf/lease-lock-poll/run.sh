#!/usr/bin/env bash
# Lease lock poll workload: W waiters poll a held LeaseLock at the default
# 250 ms poll interval while the holder renews it every ttl/3 (10 s), with
# the ACQUIRE and RENEW SQL copied out of lock/lease.rs. Prints the
# pg_stat_statements profile, xids assigned, WAL and wait-event samples.
#
# Usage: run.sh [SECONDS] [WAITERS]   (PG* env names the server; it must
# preload pg_stat_statements). LEASE_RS picks the source to read the SQL from
# (default: the working tree).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
secs="${1:-60}"
waiters="${2:-8}"
root="$here/../../.."
src="${LEASE_RS:-$root/crates/autumn-web/src/lock/lease.rs}"
work="$(mktemp -d)"
trap '[ -n "${KEEP:-}" ] || rm -rf "$work"' EXIT
python3 "$here/extract_sql.py" "$src" "$work" >/dev/null

# $1..$3 of the Rust binds (Text, Text, BigInt) -> pgbench variables, cast
# to the bind types: diesel sends typed parameters, pgbench untyped ones.
acquire="$(sed -e 's/\$1/:name::text/g; s/\$2/:owner::text/g; s/\$3/:ttl::int8/g' "$work/acquire.sql" | tr -d '\n')"
python3 - "$here/acquire.bench" "$work/acquire.bench" "$acquire" <<'PY'
import sys
s = open(sys.argv[1]).read().replace("@@ACQUIRE@@", sys.argv[3])
open(sys.argv[2], "w").write(s)
PY
renew="$(sed -e "s/\\\$1/'reports.nightly'/; s/\\\$2/812/; s/\\\$3/30000::int8/" "$work/renew.sql" | tr -d '\n')"

psql -X -q -v ON_ERROR_STOP=1 -v migration="$root/crates/autumn-web/migrations/20261005143012_create_lease_locks/up.sql" -f "$here/fixture.sql"
psql -X -q -c "CHECKPOINT" -c "SELECT pg_stat_statements_reset()" -c "SELECT pg_stat_reset()" -c "SELECT pg_stat_reset_shared('wal')" >/dev/null
xid0="$(psql -X -At -c 'SELECT txid_current()')"
lsn0="$(psql -X -At -c 'SELECT pg_current_wal_lsn()')"

# Holder: renews every ttl/3, as LeaseGuard's renew task does.
( end=$((SECONDS + secs)); while [ $SECONDS -lt $end ]; do
    psql -X -q -c "$renew" >/dev/null; sleep 10; done ) &
holder=$!

# Wait-event sampler: every 20 ms, every backend running a lease statement.
( end=$((SECONDS + secs)); while [ $SECONDS -lt $end ]; do
    psql -X -At -c "SELECT coalesce(wait_event_type, 'CPU') || ':' || coalesce(wait_event, '-') FROM pg_stat_activity WHERE query LIKE '%autumn_lease_locks%' AND state = 'active' AND pid <> pg_backend_pid()"
    sleep 0.02; done ) > "$work/waits.txt" 2>/dev/null &
sampler=$!

# Waiters: 4 polls per second each (DEFAULT_LOCK_POLL_INTERVAL = 250 ms).
pgbench -n -M prepared -f "$work/acquire.bench" -c "$waiters" -j "$(( waiters < 4 ? waiters : 4 ))" \
  -R "$(( waiters * 4 ))" -T "$secs" \
  -D name=reports.nightly -D owner=waiter:4242#7 -D ttl=30000 2>&1 \
  | grep -E '^(number of (transactions actually processed|failed)|latency average|tps)'
wait "$holder" "$sampler"

xid1="$(psql -X -At -c 'SELECT txid_current()')"
lsn1="$(psql -X -At -c 'SELECT pg_current_wal_lsn()')"
echo "source: $src"
echo "waiters=$waiters seconds=$secs"
echo "xids assigned during the run (excluding the two probes): $(( xid1 - xid0 - 1 ))"
echo "WAL bytes during the run (whole server): $(psql -X -At -c "SELECT pg_wal_lsn_diff('$lsn1', '$lsn0')")"
psql -X -f "$here/report.sql"
echo "wait-event samples of lease statements (type:event count):"
sort "$work/waits.txt" | uniq -c | sort -rn
