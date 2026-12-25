#!/usr/bin/env bash
# Plans of one page of 20 at three depths of each feed, on the database that
# cursor_page_profile left (its last tier).
# Usage: explain.sh <before|after>. Needs PG* env.
set -euo pipefail
case "$1" in
  before) after='((%s < $1) OR ((%s = $1) AND (id < $2)))' ;;
  after) after='(%s, id) < ($1, $2)' ;;
  *) echo "usage: explain.sh <before|after>" >&2; exit 2 ;;
esac
for key in created_at like_count; do
  case "$key" in created_at) type=timestamptz ;; *) type=int ;; esac
  for depth in 100 10000 400000; do
    IFS='|' read -r k id < <(psql -X -At -c "SELECT $key, id FROM cp_posts
      WHERE deleted_at IS NULL ORDER BY $key DESC, id DESC OFFSET $depth LIMIT 1")
    echo "=== $key, $depth rows down"
    psql -X -At -v ON_ERROR_STOP=1 \
      -c "PREPARE page($type, bigint, bigint) AS SELECT * FROM cp_posts
          WHERE ${after//%s/$key} AND deleted_at IS NULL
          ORDER BY $key DESC, id DESC LIMIT \$3" \
      -c "EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, TIMING OFF) EXECUTE page('$k', $id, 21)" |
      grep -v '^PREPARE'
  done
done
