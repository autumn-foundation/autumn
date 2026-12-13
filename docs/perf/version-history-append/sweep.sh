#!/usr/bin/env bash
# usage: sweep.sh   Runs every variant at three fixture sizes into <variant>-<rows>.txt (newest 10% unvacuumed)
# and <variant>-<rows>-frozen.txt (all vacuumed, as #3803's fixture).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
for n in 300000 1000000 3000000; do
  for v in all tenant covering covering_stats; do
    VM_LAG=0.1 "$here/run.sh" "$v" "$n" > "$here/$v-$n.txt"
    VM_LAG=0 "$here/run.sh" "$v" "$n" > "$here/$v-$n-frozen.txt"
  done
done
