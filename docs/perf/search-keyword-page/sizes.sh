#!/usr/bin/env bash
# usage: sizes.sh > sizes.txt
# Per-search shared buffers and temp blocks, before (count + page) and after
# (one statement), across match-set sizes in `articles`: the terms at
# vocabulary ranks 1, 3, 10, 25, 200 and 2,000. Page 1, size 20. Shows where
# the window's tuplestore spills past work_mem, and what that costs against
# the COUNT it replaces.
set -euo pipefail
d=$(dirname "$0")
p() { psql -X -v ON_ERROR_STOP=1 "$@"; }
echo "work_mem=$(p -qAt -c 'SHOW work_mem')"
printf '%-5s %-9s %7s %10s %10s %10s %9s\n' rank term matches count_buf page_buf after_buf after_temp
for r in 1 3 10 25 200 2000; do
  w=$(p -qAt -c "SELECT word FROM vocab WHERE rank >= $r ORDER BY rank LIMIT 1")
  n=$(p -qAt -c "SELECT count(*) FROM autumn_search_documents WHERE index_name = 'articles' AND search_vector @@ plainto_tsquery('english', '$w')")
  j() { { cat "$1"; echo "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) $2;"; } | p -qAt |
        python3 -Ic 'import json,sys; t=json.load(sys.stdin)[0]["Plan"]; print(t["Shared Hit Blocks"]+t["Shared Read Blocks"], t["Temp Written Blocks"])'; }
  read -r cb _ < <(j "$d/statements.sql" "EXECUTE count_plain('articles', 'english', '$w')")
  read -r pb _ < <(j "$d/statements.sql" "EXECUTE page_plain('articles', 'english', '$w', 20, 0)")
  read -r ab at < <(j "$d/statements-after.sql" "EXECUTE page_plain('articles', 'english', '$w', 20, 0)")
  printf '%-5s %-9s %7s %10s %10s %10s %9s\n' "$r" "$w" "$n" "$cb" "$pb" "$ab" "$at"
done
