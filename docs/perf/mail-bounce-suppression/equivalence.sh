#!/usr/bin/env bash
# Result equivalence on the seeded fixture: the set of suppressed canonical
# addresses that one is_suppressed per recipient finds (count > 0) against the
# rows is_suppressed_many returns. Run after fixture.sql (any size).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
psql -XAtq -c "SELECT canonical FROM recipients ORDER BY ord" > "$tmp/recipients"
MODE=before "$here/workload.sh" > "$tmp/counts"
MODE=after "$here/workload.sh" | tr -d '{}' > "$tmp/after_raw"
paste -d' ' "$tmp/counts" "$tmp/recipients" | awk '$1 > 0 {print $2}' | sort -u > "$tmp/before"
sort -u "$tmp/after_raw" > "$tmp/after"
echo "recipients: $(wc -l < "$tmp/recipients")  distinct: $(sort -u "$tmp/recipients" | wc -l)"
echo "suppressed before: $(wc -l < "$tmp/before")  after: $(wc -l < "$tmp/after")"
if diff "$tmp/before" "$tmp/after" >/dev/null; then echo "IDENTICAL"; else echo "DIFFERENT"; diff "$tmp/before" "$tmp/after" | head; exit 1; fi
