#!/usr/bin/env bash
# Result equivalence for dropping media_room_participants_last_seen_idx: runs
# the reaper's idle-participant DELETE (the only statement that read the
# index) with and without the index on copies of the same rows, and diffs the
# rows each deletes and the rows each leaves. The rows cover the
# boundaries (last_seen_at is NOT NULL): exactly on the cutoff, 1 us either side, far past, future
# (clock ahead), duplicate participant ids across rooms and namespaces.
#
# Usage: LEDGER_PG_URL=postgres://... equivalence.sh
set -euo pipefail
: "${LEDGER_PG_URL:?set LEDGER_PG_URL}"
here="$(cd "$(dirname "$0")" && pwd)"
mig="$here/../../../crates/autumn-media-plugin/migrations"
run() { # $1 = label, $2 = extra migration to apply (or empty)
  psql "$LEDGER_PG_URL" -X -q -v ON_ERROR_STOP=1 <<SQL
DROP TABLE IF EXISTS media_room_participants; DROP TABLE IF EXISTS media_rooms;
\i $mig/20260720000000_media_rooms/up.sql
$2
INSERT INTO media_rooms
SELECT 'ns-' || (r % 7), 'room-' || r, 6, TIMESTAMP '2026-12-10 12:00:00' - make_interval(mins => r % 50)
FROM generate_series(1, 3000) r;
INSERT INTO media_room_participants
SELECT 'ns-' || (r % 7), 'room-' || r, 'p' || s, CASE WHEN s % 3 = 0 THEN NULL ELSE 'n' END, md5(r || ':' || s),
       TIMESTAMP '2026-12-10 11:00:00',
       TIMESTAMP '2026-12-10 12:05:00',
       TIMESTAMP '2026-12-10 11:45:00' + CASE (r + s) % 6
         WHEN 0 THEN interval '0'              -- exactly on the cutoff (kept: strict <)
         WHEN 1 THEN interval '-1 microsecond' -- just before (reaped)
         WHEN 2 THEN interval '1 microsecond'  -- just after (kept)
         WHEN 3 THEN interval '-3 hours'       -- far past
         WHEN 4 THEN interval '20 minutes'     -- fresh
         ELSE interval '2 days' END            -- clock ahead
FROM generate_series(1, 3000) r, generate_series(1, 1 + r % 6) s;
ANALYZE media_room_participants;
\o /tmp/equiv-$1-deleted.txt
EXPLAIN (COSTS OFF) DELETE FROM "media_room_participants" WHERE ("media_room_participants"."last_seen_at" < TIMESTAMP '2026-12-10 11:45:00');
WITH d AS (DELETE FROM "media_room_participants" WHERE ("media_room_participants"."last_seen_at" < TIMESTAMP '2026-12-10 11:45:00') RETURNING *)
SELECT * FROM d ORDER BY namespace, room_id, participant_id;
\o /tmp/equiv-$1-left.txt
SELECT * FROM media_room_participants ORDER BY namespace, room_id, participant_id;
\o
SQL
}
run with ""
run without "\\i $mig/20261210000000_media_room_participants_drop_last_seen_idx/up.sql"
for part in deleted left; do
  rows_with=$(grep -c '|' "/tmp/equiv-with-$part.txt" || true)
  if diff <(grep '|' "/tmp/equiv-with-$part.txt") <(grep '|' "/tmp/equiv-without-$part.txt") >/dev/null; then
    echo "$part: identical ($((rows_with - 1)) rows)"
  else
    echo "$part: DIFFERENT"; exit 1
  fi
done
echo "plan with the index:    $(grep -m1 -E 'Scan' /tmp/equiv-with-deleted.txt | sed 's/^ *//')"
echo "plan without the index: $(grep -m1 -E 'Scan' /tmp/equiv-without-deleted.txt | sed 's/^ *//')"
