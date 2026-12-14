#!/usr/bin/env bash
# usage: explain.sh <before|after> > explain-<variant>-<rows>.txt
# EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) of one page-1 search for a
# rank-30 word (a typical match set), across tenants and for tenant t01: the
# statements one search_page issues, as shipped or after the change.
set -euo pipefail
variant="${1:?usage: explain.sh <before|after>}"
d=$(dirname "$0")
p() { psql -X -v ON_ERROR_STOP=1 "$@"; }
word=$(p -qAtc "SELECT word FROM vocab WHERE rank >= 30 ORDER BY rank LIMIT 1")
stmts="$d/statements.sql"; [ "$variant" = after ] && stmts="$d/statements-after.sql"
echo "variant=$variant rows=$(p -qAtc 'SELECT count(*) FROM posts') word=$word"
{
  cat "$stmts"
  # warm once so both variants read from the same cache state
  echo "EXECUTE page_plain('english', '$word', 20, 0);"
  for q in "count_plain('english', '$word')" "page_plain('english', '$word', 20, 0)" \
           "count_tenant('english', '$word', 't01')" "page_tenant('english', '$word', 't01', 20, 0)"; do
    case "$variant:$q" in after:count_*) continue ;; esac
    echo "\\echo '--- EXECUTE $q'"
    echo "EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) EXECUTE $q;"
  done
} | p -qAt | grep -v '^[0-9]*$'
