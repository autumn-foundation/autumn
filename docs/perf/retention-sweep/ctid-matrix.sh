#!/usr/bin/env bash
# Runs run.sh for each variant of ctid-variants.py at 100k, 400k and 1M rows, on
# two servers: one with shared_buffers = 128MB and one with 2GB. Each server
# needs pg_stat_statements preloaded, autovacuum off, and the migrations of
# crates/autumn-web/migrations in the database `ledger`.
#
#   ctid-matrix.sh <variants_dir> <out_dir> <port_128mb> <port_2gb>
set -euo pipefail
vars=${1:?variants dir}; out=${2:?out dir}; p128=${3:?port}; p2g=${4:?port}
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$out"
sweep() { # port tag
  for n in 100000 400000 1000000; do
    for v in ${VARIANTS:-A B C D E R}; do
      PGPORT=$1 bash "$here/run.sh" "$n" 30 "$vars/$v.rs" > "$out/$2-$v-$n.txt"
    done
  done
}
sweep "$p128" sb128 & a=$!
sweep "$p2g" sb2g & b=$!
wait "$a"
wait "$b"
