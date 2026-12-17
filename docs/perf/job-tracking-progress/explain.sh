#!/usr/bin/env bash
# EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) of one progress write on the
# 1M-row fixture, in both texts. Each write goes to its own fresh job
# (created, then marked running), as the third write of that job.
# Usage: explain.sh  (builds the fixture in database jt_explain)
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
db=jt_explain
psql -qd postgres -c "DROP DATABASE IF EXISTS $db" -c "CREATE DATABASE $db"
psql -qd $db -v n=1000000 -f "$here/fixture.sql" >/dev/null 2>&1
rec='{"status":"running","progress_pct":10,"progress_message":"Processed 1 of 10 chunks","result":null,"error":null,"owner":{"User":"user_1"},"updated_at":"2026-12-16T12:00:00.000000Z"}'
for mode in baseline after; do
  key="explain-$mode"
  psql -qd $db <<SQL
INSERT INTO autumn_job_tracking (key, record, updated_at, expires_at) VALUES ('$key', '{}'::JSONB, now(), NOW() + make_interval(secs => 86400::FLOAT8));
UPDATE autumn_job_tracking SET record = '$rec'::JSONB, updated_at = now(), expires_at = NOW() + make_interval(secs => 86400::FLOAT8), version = version + 1 WHERE key = '$key' AND expires_at > NOW();
SQL
  echo "== $mode"
  if [ $mode = baseline ]; then
    sql="UPDATE autumn_job_tracking SET record = \$2::JSONB, updated_at = \$3, expires_at = NOW() + make_interval(secs => \$4::FLOAT8), version = version + 1 WHERE key = \$1 AND expires_at > NOW()"
    args="'$key', '$rec', now(), 86400"; types="text, text, timestamptz, bigint"
  else
    sql="UPDATE autumn_job_tracking SET record = \$2::JSONB, updated_at = CASE WHEN expires_at < NOW() + make_interval(secs => \$4::FLOAT8 - \$5::FLOAT8) THEN \$3 ELSE updated_at END, expires_at = CASE WHEN expires_at < NOW() + make_interval(secs => \$4::FLOAT8 - \$5::FLOAT8) THEN NOW() + make_interval(secs => \$4::FLOAT8) ELSE expires_at END, version = version + 1 WHERE key = \$1 AND expires_at > NOW()"
    args="'$key', '$rec', now(), 86400, 60"; types="text, text, timestamptz, bigint, float8"
  fi
  psql -qd $db -P pager=off <<SQL
PREPARE w($types) AS $sql;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, WAL) EXECUTE w($args);
SELECT n_tup_upd, n_tup_hot_upd FROM pg_stat_xact_user_tables WHERE relname = 'autumn_job_tracking';
SQL
done
