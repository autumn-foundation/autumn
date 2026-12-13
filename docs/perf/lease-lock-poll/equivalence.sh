#!/usr/bin/env bash
# Lease lock poll harness: run ACQUIRE as BASE issues it and as the working
# tree issues it, one case per row state, and diff what each returns and the
# row it leaves. Each case runs in its own rolled-back transaction, so now()
# is one instant for the setup and the poll.
#
# Usage: equivalence.sh BASE   (a git revision; PG* env names the server;
# PGDATABASE should be a scratch database).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$here/../../.."
base="${1:?usage: equivalence.sh BASE}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
git -C "$root" show "$base:crates/autumn-web/src/lock/lease.rs" > "$work/base.rs"
mkdir -p "$work/base" "$work/tree"
python3 "$here/extract_sql.py" "$work/base.rs" "$work/base" >/dev/null
python3 "$here/extract_sql.py" "$root/crates/autumn-web/src/lock/lease.rs" "$work/tree" >/dev/null
psql -X -q -c "DROP TABLE IF EXISTS autumn_lease_locks" -f "$root/crates/autumn-web/migrations/20261005143012_create_lease_locks/up.sql"

# name | setup (run before the poll, same transaction)
cases=(
  "no row|SELECT 1"
  "released|INSERT INTO autumn_lease_locks VALUES ('k', NULL, 7, now() + interval '1 hour', now())"
  "released, expiry past|INSERT INTO autumn_lease_locks VALUES ('k', NULL, 7, now() - interval '1 hour', now())"
  "held, expired|INSERT INTO autumn_lease_locks VALUES ('k', 'a', 7, now() - interval '1 second', now())"
  "held, expires exactly now|INSERT INTO autumn_lease_locks VALUES ('k', 'a', 7, now(), now())"
  "held, live|INSERT INTO autumn_lease_locks VALUES ('k', 'a', 7, now() + interval '1 microsecond', now())"
  "held, live for 30 s|INSERT INTO autumn_lease_locks VALUES ('k', 'a', 7, now() + interval '30 seconds', now())"
  "other name held, k free|INSERT INTO autumn_lease_locks VALUES ('j', 'a', 3, now() + interval '30 seconds', now()), ('k', NULL, 7, now(), now())"
  "other name held, no k row|INSERT INTO autumn_lease_locks VALUES ('j', 'a', 3, now() + interval '30 seconds', now())"
  "generation at bigint max - 1, free|INSERT INTO autumn_lease_locks VALUES ('k', NULL, 9223372036854775806, now(), now())"
)
# A data-modifying statement cannot sit in a FROM, so capture RETURNING with \gset.
for side in base tree; do
  acquire="$(sed -e "s/\\\$1/'k'::text/g; s/\\\$2/'b'::text/g; s/\\\$3/30000::int8/g" "$work/$side/acquire.sql" | tr -d '\n')"
  for c in "${cases[@]}"; do
    name="${c%%|*}"; setup="${c#*|}"
    psql -X -q -At -F ' | ' <<SQL
BEGIN;
\o /dev/null
$setup;
\o
\set r_generation 'no row'
$acquire \gset r_
SELECT '$name' AS case_name, 'returned ' || coalesce(:'r_generation', 'no row'),
       (SELECT string_agg(format('%s owner=%s gen=%s live=%s expiry_moved=%s', name, coalesce(owner, 'NULL'), generation,
                                 owner IS NOT NULL AND expires_at > now(), expires_at = now() + interval '30 seconds'), '; ' ORDER BY name)
          FROM autumn_lease_locks);
ROLLBACK;
SQL
  done 2>&1 | grep -v '^\(BEGIN\|ROLLBACK\)$' > "$work/$side.txt"
done
echo "== base ($base)"; cat "$work/base.txt"
echo "== working tree"; cat "$work/tree.txt"
if diff -u "$work/base.txt" "$work/tree.txt"; then echo "IDENTICAL: ${#cases[@]} cases"; else echo "DIFFERENT"; exit 1; fi
