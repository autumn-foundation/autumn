#!/bin/sh
# EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS) of each k-NN shape, on the
# first seed and the first free-text query of the inputs. The query vector is
# elided from the output as [vec].
# Usage: explain.sh <fixture db> <statements file> <inputs dir>
set -e
DB=$1; S=$2; IN=$3
V=$(sed -n 1p "$IN/queries.tsv" | cut -f2); T=$(sed -n 1p "$IN/queries.tsv" | cut -f1)
R=$(sed -n 1p "$IN/seeds.tsv" | cut -f1); ST=$(sed -n 1p "$IN/seeds.tsv" | cut -f2); SV=$(sed -n 1p "$IN/seeds.tsv" | cut -f3)
E="EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, TIMING OFF)"
psql -d "$DB" -q -c '\i '"$S" \
  -c "$E EXECUTE knn_open('articles', '$V', 10)" \
  -c "$E EXECUTE knn_t('articles', '$V', '$T', 10)" \
  -c "$E EXECUTE knn_x('articles', '$SV', '{$R}', 10)" \
  -c "$E EXECUTE knn_tx('articles', '$SV', '$ST', '{$R}', 10)" \
  | sed -E 's/\[[-0-9.,e]{200,}\]/[vec]/g'
