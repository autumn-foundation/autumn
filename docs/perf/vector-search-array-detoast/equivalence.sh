#!/bin/sh
# Result-set equivalence of the old and new array-mode k-NN statements.
# Usage: equivalence.sh <fixture db> <inputs dir>
# Clones the fixture, adds an 'odd' index of stored arrays the store never
# writes but a table can hold (lower bound 0, two dimensions, one element
# short, one long, empty, a NULL element, NaN, all zero), then runs every
# workload request and edge case through both statements. Old and new must
# return the same rows in the same order with bit-identical scores.
set -e
T=$1; IN=$2; DB=va_eq; HERE=$(cd "$(dirname "$0")" && pwd)
dropdb --if-exists $DB; createdb -T "$T" $DB
V=$(sed -n 1p "$IN/queries.tsv" | cut -f2)
psql -d $DB -q -v v="$V" <<'SQL'
INSERT INTO autumn_search_documents (index_name, record_id, tenant_id, embedding)
SELECT 'odd', 9000000 + n, 't01', e FROM (VALUES
  (1, :'v'::float8[]),
  (2, ('[0:767]=' || :'v')::float8[]),
  (3, ARRAY[(:'v'::float8[])[1:384], (:'v'::float8[])[385:768]]),
  (4, (:'v'::float8[])[1:767]),
  (5, :'v'::float8[] || 0.5::float8),
  (6, '{}'::float8[]),
  (7, array_fill(0::float8, ARRAY[768])),
  (8, (:'v'::float8[])[1:100] || NULL::float8 || (:'v'::float8[])[102:768]),
  (9, (:'v'::float8[])[1:767] || 'NaN'::float8),
  (10, NULL)) AS x(n, e);
SQL
python3 -I "$HERE/equivalence.py" "$HERE/statements-before.sql" "$HERE/statements-after.sql" \
  "$IN/seeds.tsv" "$IN/queries.tsv" > "$IN/equivalence.sql"
psql -d $DB -q -o /dev/null -f "$IN/equivalence.sql"
psql -d $DB -c "
WITH o AS (SELECT req, array_agg(record_id ORDER BY pos) AS ids, array_agg(score::text ORDER BY pos) AS scores
             FROM res WHERE variant = 'o' GROUP BY req),
     n AS (SELECT req, array_agg(record_id ORDER BY pos) AS ids, array_agg(score::text ORDER BY pos) AS scores
             FROM res WHERE variant = 'n' GROUP BY req),
     reqs AS (SELECT req FROM res WHERE variant = 'k')
SELECT count(*) AS requests,
       count(*) FILTER (WHERE o.ids IS NULL) AS empty_requests,
       sum(coalesce(cardinality(o.ids), 0)) AS rows_old,
       sum(coalesce(cardinality(n.ids), 0)) AS rows_new,
       count(*) FILTER (WHERE o.ids IS DISTINCT FROM n.ids OR o.scores IS DISTINCT FROM n.scores) AS differ
  FROM reqs LEFT JOIN o USING (req) LEFT JOIN n USING (req)"
psql -d $DB -c "SELECT req, variant, string_agg(record_id::text, ',' ORDER BY pos) AS odd_rows
  FROM res WHERE record_id >= 9000000 GROUP BY req, variant ORDER BY req, variant"
