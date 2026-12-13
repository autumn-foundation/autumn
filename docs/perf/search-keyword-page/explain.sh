#!/usr/bin/env bash
# usage: explain.sh <before|after> > explain-<variant>.txt
# EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) of every statement one
# keyword search issues, for three match-set sizes in `articles` (the terms
# at vocabulary ranks 25, 200 and 2,000: about 75k, 19k and 2k matches) and
# one tenant-filtered search. Page 1, size 20.
set -euo pipefail
variant="${1:?usage: explain.sh <before|after>}"
d=$(dirname "$0")
case "$variant" in
  before) stmts="$d/statements.sql" ;;
  after) stmts="$d/statements-after.sql" ;;
  *) echo "unknown variant $variant" >&2; exit 2 ;;
esac
p() { psql -X -v ON_ERROR_STOP=1 "$@"; }
word() { p -qAt -c "SELECT word FROM vocab WHERE rank >= $1 ORDER BY rank LIMIT 1"; }
e="EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS)"
{
  cat "$stmts"
  for r in 25 200 2000; do
    w=$(word "$r")
    echo "\\echo ==== articles, term rank $r ('$w'), no filter"
    [ "$variant" = before ] && echo "$e EXECUTE count_plain('articles', 'english', '$w');"
    echo "$e EXECUTE page_plain('articles', 'english', '$w', 20, 0);"
  done
  w=$(word 25)
  echo "\\echo ==== articles, term rank 25 ('$w'), tenant t01"
  [ "$variant" = before ] && echo "$e EXECUTE count_tenant('articles', 'english', '$w', 't01');"
  echo "$e EXECUTE page_tenant('articles', 'english', '$w', 't01', 20, 0);"
} | p -q
