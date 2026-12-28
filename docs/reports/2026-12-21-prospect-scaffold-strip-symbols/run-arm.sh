#!/usr/bin/env bash
# Prospect apparatus (non-production): run one arm of the strip-symbols assay.
# Usage: run-arm.sh <hello-binary> <autumn-binary> <out-dir> <run-index>
# Starts the binary with JSON logs and RUST_BACKTRACE=1, panics each scratch
# route three times, stops it, and runs `autumn logs triage` on the log.
set -u
BIN=$(realpath "$1"); AUTUMN=$(realpath "$2"); RUN=$4
mkdir -p "$3"; OUT=$(realpath "$3")
PORT=$((18080 + RUN))
LOG="$OUT/run$RUN.log"
cd "$(mktemp -d)"
printf '[security.trusted_hosts]\nhosts = ["assay.test"]\n' > autumn.toml
AUTUMN_SECURITY__SIGNING_SECRET=$(printf "a%.0s" $(seq 64)) AUTUMN_LOG__FORMAT=Json RUST_BACKTRACE=1 AUTUMN_SERVER__PORT=$PORT AUTUMN_SERVER__HOST=127.0.0.1 \
  "$BIN" > "$LOG" 2>&1 &
PID=$!
for _ in $(seq 1 100); do curl -fs -H "Host: assay.test" "http://127.0.0.1:$PORT/hello" >/dev/null && break; sleep 0.2; done
for i in 1 2 3; do
  curl -s -o /dev/null -w "boom_index %{http_code}\n" -H "Host: assay.test" "http://127.0.0.1:$PORT/boom/index/$i"
  curl -s -o /dev/null -w "boom_parse %{http_code}\n" -H "Host: assay.test" "http://127.0.0.1:$PORT/boom/parse"
done
kill -INT $PID; wait $PID 2>/dev/null
"$AUTUMN" logs triage --log "$LOG" > "$OUT/run$RUN.triage.txt" 2>&1
echo "triage exit $?" >> "$OUT/run$RUN.triage.txt"
