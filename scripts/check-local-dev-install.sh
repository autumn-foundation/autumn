#!/usr/bin/env bash
# Clean-room run of the documented from-source CLI install.
#
# README.md ("Quickstart", and "Prefer building from source?"),
# docs/guide/getting-started.md ("Local development") and
# docs/guide/tutorial/01-project-setup.md tell a contributor to install the CLI from a checkout with `cargo install --path <dir>`. No other
# job runs that command: quickstart-gate.yml installs the published CLI, and
# its local-dev-quickstart job builds the CLI through `cargo test`. So when the
# crates moved into crates/ (#3828), the documented command broke and every
# check stayed green.
#
# This script reads each `cargo install --path ...` line out of those docs and
# runs it as written, from the checkout root, with a pristine CARGO_HOME. Then
# it runs `autumn new my-app` with the binary it installed. The docs win: when
# a phase fails, fix the docs, never this script.
#
# Usage:  scripts/check-local-dev-install.sh [phase ...]
#   paths    each documented --path names a directory whose Cargo.toml is the
#            autumn-cli package (seconds; no build)
#   install  run each distinct documented command verbatim (a release build)
#   new      `autumn new my-app` with the installed binary
#   (default phases: paths install new)
# Output: one `phase  status  seconds` row per phase, then a summary line.
# Exit:   0 if every phase passed, 1 at the first failing phase.
set -uo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
docs=(README.md docs/guide/getting-started.md docs/guide/tutorial/01-project-setup.md)

work="${LOCAL_DEV_INSTALL_WORK_DIR:-$(mktemp -d "${TMPDIR:-/tmp}/autumn-local-dev-install.XXXXXX")}"
mkdir -p "$work"
export CARGO_HOME="$work/cargo-home"
export PATH="$CARGO_HOME/bin:$PATH"

# Every documented from-source install command, as `file:line<TAB>command`.
# A command may sit in a fence, behind a `# ` comment, or in inline code. A
# line that ends in `--path` is joined to the next one: the directory of a
# wrapped command is still the documented directory.
documented_commands() {
  local doc
  for doc in "${docs[@]}"; do
    awk '/cargo install --path$/ { held = $0; next }
         { print (held == "" ? $0 : held " " $0); if (held != "") print ""; held = "" }' \
      "$repo_root/$doc" |
      grep -n -o -E 'cargo install --path [^`[:space:]]+([[:space:]]+--[a-z-]+)*' |
      sed "s|^\([0-9]*\):|$doc:\1\t|"
  done
}

phase_paths() {
  local found=0 bad=0 loc cmd dir name
  while IFS=$'\t' read -r loc cmd; do
    found=$((found + 1))
    dir="$(sed -E 's/^cargo install --path ([^[:space:]]+).*/\1/' <<<"$cmd")"
    if [[ ! -f "$repo_root/$dir/Cargo.toml" ]]; then
      echo "::error file=${loc%%:*},line=${loc##*:}::'$cmd' names '$dir', which has no Cargo.toml in the checkout"
      bad=$((bad + 1))
      continue
    fi
    name="$(sed -n 's/^name *= *"\(.*\)"/\1/p' "$repo_root/$dir/Cargo.toml" | head -n 1)"
    if [[ "$name" != "autumn-cli" ]]; then
      echo "::error file=${loc%%:*},line=${loc##*:}::'$cmd' installs package '$name', not autumn-cli"
      bad=$((bad + 1))
      continue
    fi
    echo "ok  $loc  $cmd"
  done < <(documented_commands)
  if [[ $found -eq 0 ]]; then
    echo "::error::no 'cargo install --path' line found in ${docs[*]}; update this script's pattern"
    return 1
  fi
  echo "$found documented command(s), $bad broken"
  [[ $bad -eq 0 ]]
}

phase_install() {
  local cmd
  while IFS= read -r cmd; do
    echo "+ (cd $repo_root && $cmd)"
    # Word splitting is intended: the command is the documented text.
    # shellcheck disable=SC2086
    if ! (cd "$repo_root" && $cmd); then
      echo "::error::documented command failed: $cmd"
      return 1
    fi
  done < <(documented_commands | cut -f2 | sort -u)
  command -v autumn >/dev/null || { echo "::error::no autumn binary on PATH after install"; return 1; }
  autumn --version
}

phase_new() {
  rm -rf "$work/app" && mkdir -p "$work/app"
  (cd "$work/app" && autumn new my-app) || { echo "::error::'autumn new my-app' failed"; return 1; }
  [[ -f "$work/app/my-app/Cargo.toml" ]] || { echo "::error::autumn new wrote no my-app/Cargo.toml"; return 1; }
}

phases=("$@")
[[ ${#phases[@]} -gt 0 ]] || phases=(paths install new)

echo "local-dev install: $(rustc --version) | work dir $work"
total=0 ran=0
for phase in "${phases[@]}"; do
  case "$phase" in
    paths | install | new) ;;
    *) echo "unknown phase: $phase" >&2; exit 2 ;;
  esac
  start=$SECONDS
  "phase_$phase" >"$work/$phase.log" 2>&1
  rc=$?
  took=$((SECONDS - start)); total=$((total + took)); ran=$((ran + 1))
  if [[ $rc -eq 0 ]]; then
    printf '%-8s PASS  %4ss\n' "$phase" "$took"
  else
    printf '%-8s FAIL  %4ss  (log: %s)\n' "$phase" "$took" "$work/$phase.log"
    grep -E '::error|^error' "$work/$phase.log" | head -n 8 | sed 's/^/    | /'
    echo "local-dev install: FAILED at step ${ran}/${#phases[@]} after ${total}s"
    exit 1
  fi
done
echo "local-dev install: PASSED ${ran}/${#phases[@]} steps in ${total}s"
