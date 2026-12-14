#!/bin/bash
# Prospect apparatus (non-production): build one arm of the 2026-12-14 binary-size assay and record sizes.
# Arm dir /tmp/assay/<arm>: Cargo.toml = arm-<arm>.Cargo.toml with an absolute path dep, src/main.rs = examples/hello, Cargo.lock = repo copy.
# usage: build.sh arm label
cd /tmp/assay/$1
export CARGO_TARGET_DIR=/tmp/assay/target CARGO_BUILD_JOBS=4
s=$(date +%s)
cargo build --release > /tmp/assay/$2.log 2>&1; rc=$?
e=$(date +%s)
if [ $rc -ne 0 ]; then
  echo "$2 rc=$rc wall=$((e-s))s FAILED at=$(date -u +%FT%TZ)" >> /tmp/assay/results.txt
  exit $rc
fi
f=/tmp/assay/target/release/hello
cp $f /tmp/assay/$2.bin
strip --strip-all -o /tmp/assay/$2.stripped $f
echo "$2 rc=$rc wall=$((e-s))s unstripped=$(stat -c%s $f) stripped=$(stat -c%s /tmp/assay/$2.stripped) sha=$(sha256sum /tmp/assay/$2.stripped|cut -c1-16) at=$(date -u +%FT%TZ)" >> /tmp/assay/results.txt
