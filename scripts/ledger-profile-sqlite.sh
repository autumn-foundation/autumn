#!/usr/bin/env bash
# Ledger capture of the autumn-web SQLite suites, then the per-query catalog.
#
#     scripts/ledger-profile-sqlite.sh            add a profile for each new statement
#     scripts/ledger-profile-sqlite.sh --refresh  rewrite every captured profile
#     scripts/ledger-profile-sqlite.sh --check    write no profile; only run the gate (CI)
#     scripts/ledger-profile-sqlite.sh -- <libtest filters>   capture part of the suites
#
# The Docker sweep of scripts/ledger-profile.sh reaches only Postgres. This
# script runs every `sqlite_*` test target of autumn-web with `sqlite` and
# `ledger-capture`, and AUTUMN_LEDGER_CAPTURE_DIR set (see
# crates/autumn-web/src/ledger_capture.rs). Each statement is planned with
# `EXPLAIN QUERY PLAN`. Needs no Docker. The capture stays in
# LEDGER_CAPTURE_DIR (default: a new temp directory) for
# `scripts/perf/ledger_catalog.py report`.
#
# Tests run one at a time. The capture holds one lock while it resolves a
# stack or plans a statement, and a test with a tight timeout can trip on the
# wait.
#
# A failing test does not stop the profile: its statements up to the failure
# are still captured. The script exits non-zero if a suite failed, if the
# capture is empty, or if the gate still finds a statement with no profile.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

mode=update
refresh=()
case "${1:-}" in
  --refresh) refresh=(--refresh); shift ;;
  --check) mode=check; shift ;;
esac
if [ "${1:-}" = "--" ]; then
  shift
fi

capture="${LEDGER_CAPTURE_DIR:-$(mktemp -d -t ledger-capture-sqlite.XXXXXX)}"
mkdir -p "$capture"
features="sqlite,test-support,storage,ledger-capture"

# Every `sqlite_*` test target, from cargo, so a new suite is captured with no
# edit here.
mapfile -t targets < <(
  cargo metadata --no-deps --format-version 1 | python3 -c '
import json, sys
for p in json.load(sys.stdin)["packages"]:
    if p["name"] == "autumn-web":
        for t in p["targets"]:
            if "test" in t["kind"] and t["name"].startswith("sqlite_"):
                print(t["name"])
' | sort -u
)
if [ "${#targets[@]}" -eq 0 ]; then
  echo "ledger-profile-sqlite: cargo metadata lists no sqlite_* test target" >&2
  exit 1
fi
test_args=()
for t in "${targets[@]}"; do
  test_args+=(--test "$t")
done

echo "== ledger capture of ${#targets[@]} SQLite suites into ${capture}"
sweep=0
AUTUMN_LEDGER_CAPTURE_DIR="$capture" cargo test -p autumn-web --features "$features" \
  --no-fail-fast "${test_args[@]}" -- --test-threads=1 "$@" || sweep=$?

if [ -z "$(ls "$capture"/capture-*.jsonl 2>/dev/null)" ]; then
  echo "ledger-profile-sqlite: the suites wrote no capture; is ledger-capture still in the feature list?" >&2
  exit 1
fi
if [ "$mode" = update ]; then
  python3 scripts/perf/ledger_catalog.py update "$capture" "${refresh[@]}"
fi
gate=0
python3 scripts/check-perf-profiles.py ledger "$capture" || gate=$?
echo "== capture kept in ${capture}"
if [ "$sweep" -ne 0 ]; then
  echo "ledger-profile-sqlite: a suite failed (exit ${sweep}); the catalog covers the statements it reached" >&2
  exit "$sweep"
fi
exit "$gate"
