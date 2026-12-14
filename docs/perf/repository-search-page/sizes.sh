#!/usr/bin/env bash
# usage: sizes.sh > sizes-<rows>.txt
# Shared buffers (hit + read, root node of EXPLAIN (ANALYZE, BUFFERS)) of one
# page-1 search, across tenants, per vocabulary rank: COUNT + page as shipped,
# against the page that carries its total. Also temp blocks (a window spill).
# Needs PG env vars (PGDATABASE = a fixture database).
set -euo pipefail
d=$(dirname "$0")
p() { psql -X -v ON_ERROR_STOP=1 "$@"; }
bufs() { # sum shared hit+read on the first Buffers line (root node)
  awk '/Buffers:/ && !done { h=0; r=0; t=0
         if (match($0, /shared hit=[0-9]+/)) h=substr($0, RSTART+11, RLENGTH-11)
         if (match($0, /read=[0-9]+/)) r=substr($0, RSTART+5, RLENGTH-5)
         if (match($0, /temp [^,]*written=[0-9]+/)) { t=substr($0, RSTART, RLENGTH); sub(/.*written=/, "", t) }
         print h+r, t; done=1 }'
}
echo "rows=$(p -qAtc 'SELECT count(*) FROM posts')"
echo "rank | word | matches | count | page | count+page | after | saved | after_temp_written"
for rank in 1 3 10 30 100 300 1000 3000; do
  word=$(p -qAtc "SELECT word FROM vocab WHERE rank >= $rank ORDER BY rank LIMIT 1")
  matches=$(p -qAtc "SELECT count(*) FROM posts WHERE deleted_at IS NULL AND search_vector @@ websearch_to_tsquery('english', '$word')")
  ex() { { cat "$1"; echo "EXPLAIN (ANALYZE, BUFFERS) EXECUTE $2;"; } | p -qAt | bufs; }
  read -r c _ < <(ex "$d/statements.sql" "count_plain('english', '$word')")
  read -r pg _ < <(ex "$d/statements.sql" "page_plain('english', '$word', 20, 0)")
  read -r a at < <(ex "$d/statements-after.sql" "page_plain('english', '$word', 20, 0)")
  echo "$rank | $word | $matches | $c | $pg | $((c + pg)) | $a | $(awk -v b=$((c + pg)) -v a="$a" 'BEGIN { printf "%.1f%%", 100 * (a - b) / b }') | ${at:-0}"
done
