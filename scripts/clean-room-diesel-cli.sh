#!/usr/bin/env bash
# Clean-room run of the Diesel CLI prerequisite on the README scaffold path.
#
# README.md's quickstart points at docs/guide/generators.md ("Five commands to
# a working CRUD app") for the scaffold path. That section names the one-time
# prerequisite for `autumn migrate`: install the Diesel CLI. Its `postgres`
# feature links the system libpq, and a machine with Rust and a Postgres
# server in Docker (getting-started's route) has no libpq headers. Every other
# job runs on a GitHub runner image that ships libpq-dev, so none of them can
# see that machine.
#
# This script starts a fresh Ubuntu container, installs Rust the way the
# getting-started prerequisites say (rustup, plus the curl and C toolchain
# rustup needs), then runs the prerequisite commands of that section as
# written: every inline-code command in the section's prose before its first
# fence that starts with `cargo install`, `apt-get install` or
# `sudo apt-get install` (`sudo` is dropped: the container runs as root).
# Then it checks `diesel --version`. The docs win: when the run fails, fix the
# docs, never this script.
#
# Usage:  scripts/clean-room-diesel-cli.sh
# Env:    CLEAN_ROOM_IMAGE        base image (default ubuntu:24.04)
#         CLEAN_ROOM_RUST         toolchain rustup installs (default 1.97.0,
#                                 the documented minimum)
#         CLEAN_ROOM_DOCKER_ARGS  extra `docker run` arguments, word-split
#                                 (for example a proxy and CA bundle)
#         CLEAN_ROOM_LOG          full log path (default: a temp file)
# Output: one `step  status  seconds  command` row per documented command,
#         then `RESULT pass|fail steps=<passed>/<total> seconds=<n>` and, on
#         failure, the first error line of the failing step.
# Exit:   0 when every documented command and `diesel --version` pass, 1 at
#         the first failure, 2 when the section names no Diesel CLI install.
set -uo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
doc="docs/guide/generators.md"
heading="## Five commands to a working CRUD app"
image="${CLEAN_ROOM_IMAGE:-ubuntu:24.04}"
rust="${CLEAN_ROOM_RUST:-1.97.0}"
log="${CLEAN_ROOM_LOG:-$(mktemp "${TMPDIR:-/tmp}/clean-room-diesel-cli.XXXXXX.log")}"

# The section's prose before its first fence, joined into one line so an
# inline-code span that wraps across lines is still one span.
section_prose() {
  awk -v h="$heading" '
    $0 == h { on = 1; next }
    on && /^```/ { exit }
    on && /^## / { exit }
    on { printf "%s ", $0 }
  ' "$repo_root/$doc"
}

documented_commands() {
  section_prose | grep -o -E '`[^`]+`' | tr -d '`' |
    grep -E '^(sudo )?(cargo install|apt-get install) ' |
    sed -E 's/^sudo //'
}

mapfile -t commands < <(documented_commands)
if ! printf '%s\n' "${commands[@]}" | grep -q 'cargo install diesel_cli'; then
  echo "error: $doc \"${heading#\#\# }\" names no \`cargo install diesel_cli\` command" >&2
  exit 2
fi

echo "doc:   $doc (${heading#\#\# })"
echo "image: $image, rust $rust"
echo "log:   $log"

# The container gets the commands on stdin, one per line, after the setup.
# Each documented step prints a STEP marker the host turns into a table row.
inner='
set -u
export DEBIAN_FRONTEND=noninteractive
step() { # step <label> <command...>
  label="$1"; shift
  start=$(date +%s)
  echo "+ $*"
  bash -c "$*"
  rc=$?
  echo "STEP	$label	$rc	$(( $(date +%s) - start ))	$*"
  return $rc
}
setup_start=$(date +%s)
# rustup-init straight from static.rust-lang.org: the binary the
# sh.rustup.rs script downloads, without the script.
{
  apt-get update -qq &&
  apt-get install -y -qq curl ca-certificates build-essential &&
  curl --proto "=https" --tlsv1.2 -sSf -o /tmp/rustup-init \
    "https://static.rust-lang.org/rustup/dist/$(uname -m)-unknown-linux-gnu/rustup-init" &&
  chmod +x /tmp/rustup-init &&
  /tmp/rustup-init -y --profile minimal --default-toolchain "$RUST" &&
  . "$HOME/.cargo/env" && rustc --version
} >/tmp/setup.log 2>&1 || { tail -5 /tmp/setup.log; echo "SETUP	1	$(( $(date +%s) - setup_start ))"; exit 3; }
. "$HOME/.cargo/env"
echo "SETUP	0	$(( $(date +%s) - setup_start ))	$(rustc --version)"
dpkg -s libpq-dev >/dev/null 2>&1 && echo "NOTE	libpq-dev preinstalled" || echo "NOTE	no libpq-dev"
n=0
while IFS= read -r cmd; do
  n=$((n + 1))
  case "$cmd" in apt-get\ install*) step "doc$n" "apt-get update -qq && $cmd" ;; *) step "doc$n" "$cmd" ;; esac || exit 1
done
step check "diesel --version" || exit 1
'

start=$(date +%s)
# shellcheck disable=SC2086 # CLEAN_ROOM_DOCKER_ARGS is word-split on purpose.
printf '%s\n' "${commands[@]}" |
  docker run --rm -i -e RUST="$rust" ${CLEAN_ROOM_DOCKER_ARGS:-} "$image" \
    bash -c "$inner" >"$log" 2>&1
rc=$?
total=$(( $(date +%s) - start ))

setup=$(grep -m1 '^SETUP' "$log" || true)
if [ -z "$setup" ] || [ "$(cut -f2 <<<"$setup")" != 0 ]; then
  echo "RESULT harness-error: machine setup (apt/rustup) failed, see $log"
  exit 3
fi
echo "setup: $(cut -f4 <<<"$setup") in $(cut -f3 <<<"$setup")s (not counted)"
grep -m1 '^NOTE' "$log" | cut -f2 | sed 's/^/note:  /'

printf '%-6s %-6s %7s  %s\n' step status seconds command
passed=0
steps=0
journey=0
while IFS=$'\t' read -r _ label code secs cmd; do
  steps=$((steps + 1))
  journey=$((journey + secs))
  status=fail
  if [ "$code" = 0 ]; then status=ok; passed=$((passed + 1)); fi
  printf '%-6s %-6s %7s  %s\n' "$label" "$status" "$secs" "$cmd"
done < <(grep '^STEP' "$log")

documented=$(( ${#commands[@]} + 1 ))
if [ "$rc" = 0 ] && [ "$passed" = "$documented" ]; then
  echo "RESULT pass steps=$passed/$documented seconds=$journey (wall ${total}s)"
  exit 0
fi
echo "RESULT fail steps=$passed/$documented seconds=$journey (wall ${total}s)"
# A link failure's cause sits under its generic "linking with `cc` failed".
first_error=$(grep -m1 -E 'unable to find library|cannot find -l' "$log" ||
  grep -m1 -E 'error(\[E[0-9]+\])?:' "$log")
first_error=$(sed 's/^[[:space:]]*//' <<<"$first_error")
echo "first error: ${first_error:-see $log}"
exit 1
