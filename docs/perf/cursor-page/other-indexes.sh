#!/usr/bin/env bash
# Buffers of one page of 20 for each predicate, with other index choices than
# the one the feed needs, on the database that cursor_page_profile left.
# Usage: other-indexes.sh. Needs PG* env. It leaves cp_posts as it was.
set -euo pipefail
page() { # key, type, depth
  local k id
  IFS='|' read -r k id < <(psql -X -At -c "SELECT $1, id FROM cp_posts
    WHERE deleted_at IS NULL ORDER BY $1 DESC, id DESC OFFSET $3 LIMIT 1")
  for where in "(($1 < \$1) OR (($1 = \$1) AND (id < \$2)))" "($1, id) < (\$1, \$2)"; do
    psql -X -At -v ON_ERROR_STOP=1 \
      -c "PREPARE page($2, bigint, bigint) AS SELECT * FROM cp_posts
          WHERE $where AND deleted_at IS NULL ORDER BY $1 DESC, id DESC LIMIT \$3" \
      -c "EXPLAIN (ANALYZE, BUFFERS, TIMING OFF) EXECUTE page('$k', $id, 21)" |
      awk -v head="$4, $1, $3 rows down, $where" '
        /Buffers/ && !buffers { gsub(/^ *Buffers: shared /, ""); buffers = $0 }
        /Scan|Sort  / { sub(/ on .*| +\(cost.*/, ""); sub(/^ *(-> *)?/, ""); plan = plan (plan ? " < " : "") $0 }
        END { print head ": " buffers " | " plan }'
  done
}
run() { # label, DDL
  psql -X -q -v ON_ERROR_STOP=1 -c "$2" -c 'ANALYZE cp_posts'
  for depth in 100 10000 400000; do
    page created_at timestamptz "$depth" "$1"
    page like_count int "$depth" "$1"
  done
}
restore() {
  psql -X -q -c 'DROP INDEX IF EXISTS cp_key_newest, cp_key_top' \
    -c 'CREATE INDEX IF NOT EXISTS idx_cp_posts_created_at_id ON cp_posts (created_at DESC, id DESC)' \
    -c 'CREATE INDEX IF NOT EXISTS idx_cp_posts_like_count_id ON cp_posts (like_count DESC, id DESC)'
}
trap restore EXIT
run 'index on the key alone' 'DROP INDEX idx_cp_posts_created_at_id, idx_cp_posts_like_count_id;
  CREATE INDEX cp_key_newest ON cp_posts (created_at); CREATE INDEX cp_key_top ON cp_posts (like_count)'
run 'no index' 'DROP INDEX cp_key_newest, cp_key_top'
