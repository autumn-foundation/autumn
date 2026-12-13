#!/usr/bin/env bash
# Same-commit rerun protocol: run a test filter N times, report failures/N.
# usage: scripts/rerun-protocol.sh <N> <threads> <package> <filter>...
#
# RERUN_TARGET picks the test target (default `--lib`), for example
# `--test sqlite_commit_hook_worker`. RERUN_FEATURES is passed to
# `--features`. The target is built once, before the first run.
set -u
n=$1; threads=$2; pkg=$3; shift 3
read -r -a target <<<"${RERUN_TARGET:---lib}"
features=()
if [ -n "${RERUN_FEATURES:-}" ]; then
  features=(--features "$RERUN_FEATURES")
fi
cargo test -q -p "$pkg" "${features[@]}" "${target[@]}" --no-run || exit 2
fail=0
for i in $(seq "$n"); do
  cargo test -q -p "$pkg" "${features[@]}" "${target[@]}" -- --test-threads="$threads" "$@" >/tmp/rerun.$$ 2>&1 || { fail=$((fail+1)); grep -m2 -E "panicked|left:|right:|Error" /tmp/rerun.$$; }
done
rm -f /tmp/rerun.$$
echo "failures: $fail/$n"
[ "$fail" -eq 0 ]
