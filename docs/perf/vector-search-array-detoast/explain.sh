#!/bin/sh
# EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) of each array-mode k-NN shape,
# on the first seed and the first free-text query of the inputs. The query
# vector is elided from the output as {vec}.
# Usage: explain.sh <fixture db> <statements file> <inputs dir>
set -e
DB=$1; S=$2; IN=$3
V=$(sed -n 1p "$IN/queries.tsv" | cut -f2); T=$(sed -n 1p "$IN/queries.tsv" | cut -f1)
R=$(sed -n 1p "$IN/seeds.tsv" | cut -f1); ST=$(sed -n 1p "$IN/seeds.tsv" | cut -f2); SV=$(sed -n 1p "$IN/seeds.tsv" | cut -f3)
E="EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, TIMING OFF)"
psql -d "$DB" -qAt -c '\i '"$S" \
  -c "$E EXECUTE knn_open('articles', '$V', 768, 10)" \
  -c "$E EXECUTE knn_open_min('articles', '$V', 768, 0.5, 10)" \
  -c "$E EXECUTE knn_t('articles', '$V', '$T', 768, 10)" \
  -c "$E EXECUTE knn_x('articles', '$SV', '{$R}', 768, 10)" \
  -c "$E EXECUTE knn_tx('articles', '$SV', '$ST', '{$R}', 768, 10)" \
  | sed -E 's/\{[-0-9.,e]{200,}\}/{vec}/g'
