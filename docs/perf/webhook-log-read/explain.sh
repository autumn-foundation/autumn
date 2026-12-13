#!/usr/bin/env bash
# EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) of the stored-log read that
# log_with_outcome runs before each write, for a missing id (a new log: the
# dispatch write) and an existing one (a later write of the same log).
# Run after run.sh, on the database it left. Needs PG* env.
set -euo pipefail
DB="${DB:-ledger_webhook_log_read}"
COLS="id, subscription_id, topic, payload, request_headers, response_status, response_body, elapsed_ms, attempt, max_attempts, is_dlq, last_error, logged_at"
for id in "'5000000000'" "'d500000'"; do
  echo "== log by id = $id"
  psql -X -d "$DB" -c "EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, COSTS OFF, TIMING OFF, SUMMARY OFF) SELECT $COLS FROM autumn_webhook_deliveries WHERE id = $id"
done
