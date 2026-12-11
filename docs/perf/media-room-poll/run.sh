#!/usr/bin/env bash
# Media room poll workload: drives DbRoomStore's roster poll, heartbeat,
# create, join, leave and reaper sweep through the real RoomStore methods
# (crates/autumn-media-plugin/tests/room_poll_profile.rs) on a 2,000-room,
# 5,800-seat fixture, then prints the pg_stat_statements profile, table and
# index counters and WAL.
#
# Usage: LEDGER_PG_URL=postgres://... run.sh [ROUNDS] [ROOMS]
# The server must preload pg_stat_statements; psql reads the same server from
# LEDGER_PG_URL. Nothing else may write to the server during a run: WAL
# counters are server-wide.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$here/../../.."
: "${LEDGER_PG_URL:?set LEDGER_PG_URL}"
export LEDGER_ROUNDS="${1:-10}"
export LEDGER_ROOMS="${2:-2000}"
out="$(cd "$root" && cargo test -q -p autumn-media-plugin --test room_poll_profile -- \
  --ignored --nocapture --test-threads=1 2>&1 | grep '^LEDGER')"
echo "$out"
lsn0="$(sed -n 's/.*lsn_start=\([^ ]*\).*/\1/p' <<<"$out")"
lsn1="$(sed -n 's/.*lsn_end=\([^ ]*\).*/\1/p' <<<"$out")"
echo "WAL bytes during the run (LSN delta, whole server): $(psql "$LEDGER_PG_URL" -X -At -c "SELECT pg_wal_lsn_diff('$lsn1', '$lsn0')")"
psql "$LEDGER_PG_URL" -X -f "$here/report.sql"
