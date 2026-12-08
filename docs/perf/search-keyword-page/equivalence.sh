#!/usr/bin/env bash
# usage: equivalence.sh > equivalence.txt
# Result-set identity, before vs after, for all 300 workload searches plus
# edge cases: no match, a page past the end, the last partial page, a tenant
# filter on the tenant-less `users` index, a tenant with no rows, two-term
# queries, and score ties (broken by record_id). Each search prints
# `total|record_id:score,...`; before takes total from count_*, after from
# the window column (or, when the page is empty, from count_*: the code's
# fallback). The two listings must be byte-identical.
set -euo pipefail
d=$(dirname "$0")
p() { psql -X -v ON_ERROR_STOP=1 "$@"; }
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
p -qAtF $'\t' -c "SELECT rank, word FROM vocab ORDER BY rank" > "$work/vocab.txt"
w1=$(p -qAt -c "SELECT word FROM vocab WHERE rank >= 25 ORDER BY rank LIMIT 1")
w2=$(p -qAt -c "SELECT word FROM vocab WHERE rank >= 2000 ORDER BY rank LIMIT 1")
n2=$(p -qAt -c "SELECT count(*) FROM autumn_search_documents WHERE index_name = 'articles' AND search_vector @@ plainto_tsquery('english', '$w2')")
last=$(( (n2 + 19) / 20 ))
{
  python3 -I "$d/workload.py" "$work/vocab.txt" after
  cat <<SQL
EXECUTE page_plain('articles', 'english', 'zzzqqqnotaword', 20, 0);
EXECUTE page_plain('articles', 'english', '$w2', 20, $(( (last - 1) * 20 )));
EXECUTE page_plain('articles', 'english', '$w2', 20, $(( last * 20 )));
EXECUTE page_plain('articles', 'english', '$w2', 20, 100000);
EXECUTE page_tenant('users', 'english', '$w1', 't01', 20, 0);
EXECUTE page_tenant('articles', 'english', '$w1', 'no-such-tenant', 20, 0);
EXECUTE page_plain('users', 'english', '$w1', 20, 0);
EXECUTE page_plain('products', 'english', '$w1 $w2', 20, 0);
EXECUTE page_plain('articles', 'english', '$w1', 50, 1000);
SQL
} > "$work/searches.sql"
grep -c '' "$work/searches.sql" | sed 's/^/searches=/'

# One psql per variant; each search emits one line.
emit() { # variant
  local stmts; [ "$1" = before ] && stmts="$d/statements.sql" || stmts="$d/statements-after.sql"
  {
    cat "$stmts"
    while IFS= read -r line; do
      args=$(sed -E 's/^EXECUTE page_(plain|tenant)\((.*)\);$/\2/' <<<"$line")
      kind=$(sed -E 's/^EXECUTE page_(plain|tenant).*/\1/' <<<"$line")
      head=$(python3 -Ic 'import sys; a=sys.argv[1].rsplit(",", 2)[0]; print(a)' "$args")
      if [ "$1" = before ]; then
        echo "\\echo ---"
        echo "EXECUTE count_$kind($head);"
        echo "EXECUTE page_$kind($args);"
      else
        echo "\\echo ---"
        echo "EXECUTE page_$kind($args);"
        echo "EXECUTE count_$kind($head);"
      fi
    done < "$work/searches.sql"
  } | p -qAtF ':' | python3 -Ic '
import sys
variant = sys.argv[1]
blocks = sys.stdin.read().split("---\n")[1:]
for b in blocks:
    lines = [l for l in b.splitlines() if l]
    if variant == "before":
        total, rows = lines[0], lines[1:]
    else:
        # page rows carry record_id:score:total; the trailing line is the
        # fallback count, used only when the page is empty.
        rows3, fallback = lines[:-1], lines[-1]
        total = rows3[0].split(":")[2] if rows3 else fallback
        rows = [":".join(r.split(":")[:2]) for r in rows3]
    print(total + "|" + ",".join(rows))
' "$1"
}
emit before > "$work/before.out"
emit after > "$work/after.out"
echo "before lines=$(wc -l < "$work/before.out") after lines=$(wc -l < "$work/after.out")"
echo "before md5=$(md5sum < "$work/before.out" | cut -c1-32)"
echo "after  md5=$(md5sum < "$work/after.out" | cut -c1-32)"
echo "empty pages (fallback count used)=$(grep -c '|$' "$work/before.out")"
echo "searches whose page has a score tie=$(python3 -Ic '
import sys
n = 0
for line in open(sys.argv[1]):
    rows = line.rstrip("\n").split("|", 1)[1]
    scores = [r.split(":")[1] for r in rows.split(",") if r]
    n += len(scores) != len(set(scores))
print(n)' "$work/before.out")"
if cmp -s "$work/before.out" "$work/after.out"; then echo "IDENTICAL"; else echo "DIFFERENT"; diff "$work/before.out" "$work/after.out" | head; exit 1; fi
