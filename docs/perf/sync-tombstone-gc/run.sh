#!/usr/bin/env bash
# usage: run.sh <variant: baseline|partial> <rows> [up_to: retention|all]
# Postgres settings used: shared_preload_libraries=pg_stat_statements, pg_stat_statements.track=all,
# autovacuum=off, max_wal_size=16GB, checkpoint_timeout=1h (no checkpoint lands mid-phase).
# (PGHOST/PGPORT/PGDATABASE from env; pg_stat_statements preloaded, track=all.)
# Seeds the fixture, then measures one PgSyncBackend::gc_tombstones sweep
# (the DELETE the push advisory lock is held across), a day of pushes and
# pulls around it, the write cost of the variant's index, and the
# result-equivalence fingerprint. Counters only: buffers, rows, WAL.
set -euo pipefail
variant=${1:-baseline}; n=${2:-1000000}; upto=${3:-retention}
case $variant in
  baseline) ddl='' ;;
  partial) ddl='CREATE INDEX autumn_sync_rows_tombstone_version_idx ON autumn_sync_rows (version) WHERE deleted;' ;;
  *) echo "unknown variant $variant" >&2; exit 2 ;;
esac
case $upto in
  retention) up_to=$(( 2 * n / 31 )) ;;   # oldest day of a 31-day version range
  all) up_to=9223372036854775807 ;;         # the guide's "everything so far"
  *) echo "unknown up_to $upto" >&2; exit 2 ;;
esac
dir=$(dirname "$0")
out=$(mktemp -d)
psql -X -q -v ON_ERROR_STOP=1 -v n="$n" -v "variant_ddl=$ddl" -f "$dir/fixture.sql" >/dev/null
psql -X -q -v ON_ERROR_STOP=1 -v variant="$variant" -v n="$n" -v up_to="$up_to" \
  -v dropped_file="$out/dropped.txt" -f "$dir/measure.sql"
echo "dropped_rows $(wc -l < "$out/dropped.txt") dropped_md5 $(sort "$out/dropped.txt" | md5sum | cut -c1-32)"
psql -X -qAt -c "SELECT scope || '|' || collection || '|' || pk || '|' || version FROM autumn_sync_rows" \
  | sort | md5sum | sed 's/ .*//; s/^/survivors_md5 /'
rm -rf "$out"
