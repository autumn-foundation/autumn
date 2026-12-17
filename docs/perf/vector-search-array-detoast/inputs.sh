#!/bin/sh
# Dumps the workload's seeded inputs from a fixture database: 100 seed records
# (their stored embedding as the app re-sends it, f32 text) and 100 free-text
# query vectors (a topic centroid plus noise, unit length; 2 of them all-zero,
# as an empty query embeds). Usage: inputs.sh <fixture db> <out dir>
set -e
DB=$1; OUT=$2
psql -d "$DB" -Atq -F '	' -c "SELECT record_id, tenant_id, embedding::real[]::text FROM autumn_search_documents
      WHERE index_name = 'articles' ORDER BY md5(record_id::text || 'seed') LIMIT 100" > "$OUT/seeds.tsv"
psql -d "$DB" -Atq -F '	' -c "
  SELECT 't' || lpad(GREATEST(1, LEAST(40, floor(exp(((q * 7919) % 1000) / 1000.0 * ln(41)))::int))::text, 2, '0'),
         CASE WHEN q IN (17, 71) THEN array_fill(0::real, ARRAY[array_length(c.v, 1)])::text
              ELSE unit(ARRAY(SELECT c.v[k] + 0.5 * (((q * 31 + k * 17) % 997) / 997.0 - 0.5)
                              FROM generate_series(1, array_length(c.v, 1)) k))::real[]::text END
  FROM generate_series(1, 100) q JOIN centroids c ON c.id = 1 + (q * 37) % 200 ORDER BY q" > "$OUT/queries.tsv"
wc -l "$OUT/seeds.tsv" "$OUT/queries.tsv"
