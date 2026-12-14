#!/usr/bin/env bash
# usage: equivalence.sh > equivalence-<rows>.txt
# Runs every workload search plus edge cases through the shipped statements
# (statements.sql: COUNT + page) and the change (statements-after.sql: page
# carrying COUNT(*) OVER (), 0 for an empty first page, else the COUNT
# fallback), printing `label => total|id,id,...` per search for each, and
# diffs the two. Needs PG env vars (PGDATABASE = a fixture database).
set -euo pipefail
d=$(dirname "$0")
p() { psql -X -v ON_ERROR_STOP=1 "$@"; }
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
p -qAtF $'\t' -c "SELECT rank, word FROM vocab ORDER BY rank" > "$work/vocab.txt"
# Edge cases: the most frequent word (largest match set, deep page and a
# 50-row-sized offset), a word with no match, a word whose only matches are
# soft-deleted, a tenant with no rows, the last partial page and pages past
# the end, and a two-word query (websearch AND) and an OR query.
top=$(p -qAtc "SELECT word FROM vocab ORDER BY rank LIMIT 1")
deleted_only=$(p -qAtc "
  SELECT v.word FROM vocab v
   WHERE v.rank BETWEEN 3000 AND 20000
     AND EXISTS (SELECT 1 FROM posts WHERE deleted_at IS NOT NULL
                   AND search_vector @@ websearch_to_tsquery('english', v.word))
     AND NOT EXISTS (SELECT 1 FROM posts WHERE deleted_at IS NULL
                   AND search_vector @@ websearch_to_tsquery('english', v.word))
   ORDER BY v.rank LIMIT 1")
mid=$(p -qAtc "SELECT word FROM vocab WHERE rank >= 400 ORDER BY rank LIMIT 1")
mid_matches=$(p -qAtc "SELECT count(*) FROM posts WHERE deleted_at IS NULL AND search_vector @@ websearch_to_tsquery('english', '$mid')")
last=$(( (mid_matches - 1) / 20 * 20 ))
t1_matches=$(p -qAtc "SELECT count(*) FROM posts WHERE deleted_at IS NULL AND tenant_id = 't01' AND search_vector @@ websearch_to_tsquery('english', '$mid')")
t1_last=$(( (t1_matches - 1) / 20 * 20 ))
second=$(p -qAtc "SELECT word FROM vocab WHERE rank >= 2 ORDER BY rank LIMIT 1")
{
  printf '\t%s\t0\n\t%s\t1000\n\t%s\t%s\n' "$top" "$top" "$top" 4000
  printf '\tzzqqxxnomatch\t0\n\tzzqqxxnomatch\t40\n'
  [ -n "$deleted_only" ] && printf '\t%s\t0\n\t%s\t20\nt01\t%s\t0\n' "$deleted_only" "$deleted_only" "$deleted_only"
  printf 't99\t%s\t0\nt99\t%s\t20\n' "$mid" "$mid"
  printf '\t%s\t%s\n\t%s\t%s\n\t%s\t%s\n\t%s\t1000000\n' "$mid" "$last" "$mid" "$((last + 20))" "$mid" "$((last + 40))" "$mid"
  printf 't01\t%s\t%s\nt01\t%s\t%s\n' "$mid" "$t1_last" "$mid" "$((t1_last + 20))"
  printf '\t%s %s\t0\n\t%s or %s\t20\n' "$top" "$mid" "$mid" "$second"
} > "$work/edges.tsv"
for v in before after; do
  stmts="$d/statements.sql"; [ "$v" = after ] && stmts="$d/statements-after.sql"
  { cat "$stmts"; python3 -I "$d/workload.py" "$work/vocab.txt" "equiv-$v" "$work/edges.tsv"; } \
    | p -qAt > "$work/$v.txt"
done
echo "edge words: top=$top mid=$mid ($mid_matches live matches, t01 $t1_matches) deleted_only=${deleted_only:-none}"
echo "searches: $(wc -l < "$work/before.txt") before, $(wc -l < "$work/after.txt") after"
echo "empty pages: $(grep -c '|$' "$work/before.txt")"
if diff "$work/before.txt" "$work/after.txt" > "$work/diff.txt"; then
  echo "IDENTICAL md5=$(md5sum < "$work/before.txt" | cut -d' ' -f1)"
else
  echo "DIFFERENT"; cat "$work/diff.txt"
fi
echo "--- edge cases (after)"
tail -n "$(wc -l < "$work/edges.tsv")" "$work/after.txt" | cut -c1-160
