#!/usr/bin/env bash
# Prospect apparatus (non-production): one run of one arm of the backtrace-cap assay.
# Usage: run-arm.sh <hello-binary> <out-dir> <arm: A|S|M|H> <run-index> <port>
# Panics each scratch route three times. Writes <arm>-run<n>.out (stdout, the
# JSON events), .err (stderr, the standard hook) and .http (status, seconds).
set -eu
BIN=$(realpath "$1"); mkdir -p "$2"; OUT=$(realpath "$2"); ARM=$3; RUN=$4; PORT=$5
P="$OUT/$ARM-run$RUN"
cd "$(mktemp -d)"
printf '[security.trusted_hosts]\nhosts = ["assay.test"]\n' > autumn.toml
ASSAY_CAP=$ARM RUST_BACKTRACE=1 AUTUMN_LOG__FORMAT=Json \
  AUTUMN_SECURITY__SIGNING_SECRET=$(printf 'a%.0s' $(seq 64)) \
  AUTUMN_SERVER__PORT=$PORT AUTUMN_SERVER__HOST=127.0.0.1 \
  "$BIN" > "$P.out" 2> "$P.err" &
PID=$!
get() { curl -s -o /dev/null -w "$1 %{http_code} %{time_total}\n" -H 'Host: assay.test' "http://127.0.0.1:$PORT$1"; }
for _ in $(seq 100); do [ "$(get /hello | cut -d' ' -f2)" = 200 ] && break; sleep 0.1; done
: > "$P.http"
for i in 1 2 3; do
  for r in "/boom/index/$i" /boom/parse /boom/twin/first /boom/twin/second /boom/mid/x /boom/mid/y /boom/deep; do
    get "$r" >> "$P.http"
  done
done
kill -INT $PID; wait $PID || true
