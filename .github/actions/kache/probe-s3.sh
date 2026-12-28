#!/usr/bin/env bash
# Checks that the kache S3 remote accepts this job's key before the build
# starts, and writes a warning annotation and a job summary line when it does
# not.
#
# kache treats a rejected key like a cold store: every download and upload
# fails, the build compiles from scratch, and the job still passes with no
# annotation. From 2026-12-17 every CI job ran that way for days, and the
# slower builds read as test growth. This puts a rejected or expired key on
# the run's summary page.
#
# The probe is one signed ListObjectsV2 with max-keys=1. It never fails the
# job: a cache outage is not a reason to stop a build.
#
# Inputs (environment):
#   BUCKET, ENDPOINT, REGION   the S3 remote; ENDPOINT empty means AWS
#   PROBE_KEY, PROBE_SECRET    the key kache will use in this job
#   GITHUB_STEP_SUMMARY        optional; where the summary line goes
# Exit status: always 0. Prints
# `kache-s3-probe=<ok|rejected|error|unreachable>`.

set -uo pipefail

region=${REGION:-auto}
if [ -n "${ENDPOINT:-}" ]; then
  base=${ENDPOINT%/}
else
  [ "$region" = auto ] && region=us-east-1
  base="https://s3.${region}.amazonaws.com"
fi

body=$(mktemp)
trap 'rm -f "$body"' EXIT

code=$(curl -sS -o "$body" -w '%{http_code}' --max-time 20 \
  --aws-sigv4 "aws:amz:${region}:s3" \
  --user "${PROBE_KEY}:${PROBE_SECRET}" \
  "${base}/${BUCKET}?list-type=2&max-keys=1" 2>/dev/null) || code=000

# The S3 error document names the reason, for example InvalidAccessKeyId or
# SignatureDoesNotMatch. Only the <Code> element is read; the body can carry
# the key id and is never printed.
reason=$(sed -n 's:.*<Code>\([A-Za-z]*\)</Code>.*:\1:p' "$body" | head -n1)

summary() {
  if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    printf '%s\n' "$1" >> "$GITHUB_STEP_SUMMARY"
  fi
}

case "$code" in
  2??)
    echo "kache-s3-probe=ok"
    ;;
  000)
    echo "::warning title=kache S3 remote unreachable::The S3 remote did not answer in 20 s. This job's build may run without the shared cache."
    summary "⚠️ kache S3 remote unreachable: this job may build without the shared cache."
    echo "kache-s3-probe=unreachable"
    ;;
  5??)
    # The store failed, not the key: no advice to rotate it.
    echo "::warning title=kache S3 remote error::The S3 remote answered HTTP ${code}${reason:+ (${reason})}. The key may be fine. This job's build may run without the shared cache."
    summary "⚠️ kache S3 remote error: HTTP ${code}${reason:+ ${reason}}. This job may build without the shared cache."
    echo "kache-s3-probe=error"
    ;;
  *)
    echo "::warning title=kache S3 key rejected::The S3 remote answered HTTP ${code}${reason:+ (${reason})} to this job's key. kache will download and upload nothing, so the build compiles from scratch. Rotate AUTUMN_KACHE_S3_READ_* / AUTUMN_KACHE_S3_WRITE_* in the repository secrets."
    summary "⚠️ kache S3 key rejected: HTTP ${code}${reason:+ ${reason}}. This job compiles without the shared cache; rotate the AUTUMN_KACHE_S3_* keys."
    echo "kache-s3-probe=rejected"
    ;;
esac
exit 0
