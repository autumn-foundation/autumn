#!/bin/sh
# Runs the same reindex mix, a backfill re-run and the edge cases in both
# variants on two clones of a fixture and compares the resulting documents.
# Usage: equivalence.sh <fixture db>
set -e
T=$1; HERE=$(dirname "$0")
[ -n "$SKIP_RUN" ] || for v in baseline keep; do
  dropdb --if-exists eq_$v; createdb -T "$T" eq_$v
  psql -d eq_$v -q -f "$HERE/workload.sql" -f "$HERE/backfill.sql" -f "$HERE/equivalence.sql"
  psql -d eq_$v -q -c "CREATE TABLE before_ts AS SELECT record_id, updated_at FROM autumn_search_documents" \
    -c "SELECT run_reindex('$v', 2000, 20)" -c "SELECT run_backfill('$v', 20000, 500)" -c "SELECT run_edges('$v')" >/dev/null
done
for v in baseline keep; do
  printf '%s: ' $v
  psql -d eq_$v -Atc "SELECT count(*) || ' docs, content md5 ' || md5(string_agg(md5(concat_ws('|', index_name, record_id, tenant_id, language, fields::text, content, search_vector::text, embedding::text)), '' ORDER BY index_name, record_id)) || ', touched ' || (SELECT count(*) FROM autumn_search_documents d LEFT JOIN before_ts b USING (record_id) WHERE b.updated_at IS DISTINCT FROM d.updated_at) || ', tombstones ' || (SELECT count(*) FROM autumn_search_deletes) FROM autumn_search_documents"
done
echo "edge rows (record_id, tenant, language, embedding, tsvector md5):"
for v in baseline keep; do
  echo "  $v:"
  psql -d eq_$v -Atc "SELECT '    '||record_id||' '||coalesce(tenant_id,'NULL')||' '||language||' '||coalesce(embedding::text,'NULL')||' '||md5(search_vector::text) FROM autumn_search_documents WHERE record_id IN (1,2,3,4,5,6,200001) ORDER BY record_id"
done
