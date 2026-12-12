#!/usr/bin/env bash
# EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) of the roster poll's
# last_seen_at UPDATE, the heartbeat UPDATE and the reaper's participant
# sweep, on the tables run.sh left behind. Each runs in a transaction that is
# rolled back. Prints whether the UPDATE was a HOT update.
#
# Usage: LEDGER_PG_URL=postgres://... explain.sh   (after run.sh)
set -euo pipefail
: "${LEDGER_PG_URL:?set LEDGER_PG_URL}"
psql "$LEDGER_PG_URL" -X -v ON_ERROR_STOP=1 <<'SQL'
\pset pager off
SELECT namespace, room_id, participant_id FROM media_room_participants
WHERE participant_id LIKE '%-member-2' ORDER BY namespace, room_id LIMIT 1 \gset
\echo '== roster poll: UPDATE last_seen_at (one member) =='
BEGIN;
SELECT n_tup_hot_upd AS hot0 FROM pg_stat_user_tables WHERE relname = 'media_room_participants' \gset
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS)
UPDATE "media_room_participants" SET "last_seen_at" = localtimestamp
WHERE ((("media_room_participants"."namespace" = :'namespace')
  AND ("media_room_participants"."room_id" = :'room_id'))
  AND ("media_room_participants"."participant_id" = :'participant_id'));
SELECT pg_stat_get_xact_tuples_hot_updated('media_room_participants'::regclass) AS hot_updates_in_this_tx;
ROLLBACK;
\echo '== heartbeat: UPDATE last_seen_at, token_expires_at (one member) =='
BEGIN;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS)
UPDATE "media_room_participants"
SET "last_seen_at" = localtimestamp, "token_expires_at" = localtimestamp + interval '5 minutes'
WHERE ((("media_room_participants"."namespace" = :'namespace')
  AND ("media_room_participants"."room_id" = :'room_id'))
  AND ("media_room_participants"."participant_id" = :'participant_id'));
SELECT pg_stat_get_xact_tuples_hot_updated('media_room_participants'::regclass) AS hot_updates_in_this_tx;
ROLLBACK;
\echo '== reaper phase 1: DELETE idle participants (15 min cutoff) =='
BEGIN;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS)
DELETE FROM "media_room_participants"
WHERE ("media_room_participants"."last_seen_at" < localtimestamp - interval '15 minutes');
ROLLBACK;
SQL
