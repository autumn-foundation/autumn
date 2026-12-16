#!/bin/sh
# Result-set equivalence of the old and new k-NN statements on a fixture.
# Usage: equivalence.sh <fixture db> <inputs dir>
# The app drops non-finite scores after LIMIT, so what a caller sees is the
# finite rows. Checks, per request:
#   new = reference, where reference is the exact top-k over finite scores
#         (the ordering the statements promise: score DESC, record_id ASC);
#   the finite rows the old statement returned are a prefix of the new rows
#         (the new statement only refills the slots NaN rows took);
#   unfiltered (knn_open, requests i % 4 = 3 and edge cases 200, 205, 207):
#         old and new return identical rows, NaN tail included.
set -e
DB=$1; IN=$2; HERE=$(cd "$(dirname "$0")" && pwd)
python3 -I "$HERE/equivalence.py" "$HERE/statements-before.sql" "$HERE/statements-after.sql" \
  "$IN/seeds.tsv" "$IN/queries.tsv" > "$IN/equivalence.sql"
psql -d "$DB" -q -o /dev/null -f "$IN/equivalence.sql"
psql -d "$DB" -c "
WITH o AS (SELECT req, array_agg(record_id ORDER BY pos) FILTER (WHERE score <> 'NaN') AS ids,
                  array_agg(score ORDER BY pos) FILTER (WHERE score <> 'NaN') AS scores,
                  count(*) FILTER (WHERE score = 'NaN') AS nan_rows, array_agg(record_id ORDER BY pos) AS all_ids
             FROM res WHERE variant = 'o' GROUP BY req),
     n AS (SELECT req, array_agg(record_id ORDER BY pos) AS ids, array_agg(score ORDER BY pos) AS scores,
                  count(*) FILTER (WHERE score = 'NaN') AS nan_rows
             FROM res WHERE variant = 'n' GROUP BY req),
     r AS (SELECT req, array_agg(record_id ORDER BY pos) AS ids, array_agg(score ORDER BY pos) AS scores
             FROM res WHERE variant = 'r' GROUP BY req),
     reqs AS (SELECT req, record_id IS NULL FROM res WHERE variant = 'k')
SELECT count(*) AS requests,
       count(*) FILTER (WHERE coalesce(cardinality(o.ids), 0) = 0 AND coalesce(cardinality(n.ids), 0) > 0) AS old_empty_new_not,
       sum(coalesce(cardinality(o.ids), 0)) AS finite_hits_old,
       sum(coalesce(cardinality(n.ids), 0) - coalesce(n.nan_rows, 0)) AS finite_hits_new,
       sum(coalesce(o.nan_rows, 0)) AS nan_rows_old,
       sum(coalesce(n.nan_rows, 0)) AS nan_rows_new_unfiltered_tail,
       count(*) FILTER (WHERE coalesce(o.ids, '{}') <> coalesce(n.ids[1:cardinality(o.ids)], '{}')
                           OR coalesce(o.scores, '{}') <> coalesce(n.scores[1:cardinality(o.scores)], '{}')) AS old_finite_not_prefix_of_new,
       count(*) FILTER (WHERE coalesce(n.ids[1:cardinality(n.ids) - n.nan_rows], '{}') <> coalesce(r.ids, '{}')
                           OR coalesce(n.scores[1:cardinality(n.scores) - n.nan_rows], '{}') <> coalesce(r.scores, '{}')) AS new_finite_not_reference
  FROM reqs LEFT JOIN o USING (req) LEFT JOIN n USING (req) LEFT JOIN r USING (req)"
psql -d "$DB" -c "
SELECT count(DISTINCT req) AS unfiltered_requests,
       count(DISTINCT req) FILTER (WHERE NOT same) AS old_new_differ
  FROM (SELECT req, (SELECT array_agg(record_id || ':' || score ORDER BY pos) FROM res x WHERE x.req = k.req AND variant = 'o')
               IS NOT DISTINCT FROM
               (SELECT array_agg(record_id || ':' || score ORDER BY pos) FROM res x WHERE x.req = k.req AND variant = 'n') AS same
          FROM res k WHERE variant = 'k' AND req IN (SELECT req FROM res WHERE variant = 'o')) s
 WHERE req % 4 = 3 OR req IN (200, 205, 207)"
