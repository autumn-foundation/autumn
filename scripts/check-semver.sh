#!/usr/bin/env bash
# Report SemVer compatibility of the public API surface for every publishable
# crate against the most recently published version on crates.io.
#
# Uses `cargo-semver-checks` (https://github.com/obi1kenobi/cargo-semver-checks).
# The tool is installed automatically if not already present.
#
# Patch and minor releases fail if any public API break is detected.
# Intentional breaking releases (major bumps, or pre-1.0 minor bumps) pass
# the gate automatically when a migration guide exists at
# docs/migrations/<version>.md — the presence of the guide is proof that the
# break is documented and acknowledged.
#
# Called from the `publish-gate` workflow. Run locally with:
#
#     ./scripts/check-semver.sh

set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

die() {
  echo "error: $*" >&2
  exit 1
}

workspace_package_value() {
  local key="$1"
  awk -v key="$key" '
    /^\[workspace\.package\]/ { in_block = 1; next }
    /^\[/ && in_block         { in_block = 0 }
    in_block && $0 ~ "^[[:space:]]*" key "[[:space:]]*=" {
      match($0, /"[^"]+"/)
      print substr($0, RSTART + 1, RLENGTH - 2)
      exit
    }
  ' Cargo.toml
}

install_cargo_semver_checks() {
  echo "cargo-semver-checks not found — installing..."
  # This installs a local CI/helper tool, not a shipped artifact. Avoid the
  # release-profile LTO/codegen-units=1 hotspot that has produced rustc access
  # violations on Windows while compiling cargo-semver-checks itself.
  CARGO_PROFILE_RELEASE_LTO="${CARGO_PROFILE_RELEASE_LTO:-false}" \
  CARGO_PROFILE_RELEASE_CODEGEN_UNITS="${CARGO_PROFILE_RELEASE_CODEGEN_UNITS:-16}" \
    cargo install cargo-semver-checks --locked
}

# Install cargo-semver-checks if it is not on PATH.
if ! command -v cargo-semver-checks &>/dev/null; then
  install_cargo_semver_checks
fi

# Workspace version — used to locate the migration guide for intentional breaks.
workspace_version="$(workspace_package_value "version")"
[[ -n "$workspace_version" ]] || die "could not parse workspace version from Cargo.toml"
migration_guide="docs/migrations/${workspace_version}.md"

# Pinned, not latest stable: rustdoc JSON changes between releases, and rustc
# 1.96.0 had an internal compiler error (ICE) in that path for the Diesel and
# diesel-async graph. The pin is
# the MSRV. Cargo does not build a crate on a toolchain below its
# `rust-version`, and `scripts/check-msrv.sh` fails if this is below the MSRV.
# Keep in sync with the dtolnay/rust-toolchain pin in the semver job of
# .github/workflows/publish-gate.yml.
semver_toolchain="${AUTUMN_SEMVER_RUST_VERSION:-1.97.0}"

command -v rustup &>/dev/null || die "rustup is required to run SemVer checks with Rust $semver_toolchain"
if ! rustup toolchain list | grep -Fq "${semver_toolchain}-"; then
  die "Rust $semver_toolchain toolchain is required for SemVer checks; run: rustup toolchain install $semver_toolchain"
fi
SEMVER_CARGO=(rustup run "$semver_toolchain" cargo)
echo "semver rust toolchain = $semver_toolchain"

# Parse version components (strip any pre-release suffix, e.g. -alpha.1).
_ver="${workspace_version%%-*}"
IFS='.' read -r _vmaj _vmin _vpatch <<< "$_ver"

# Returns 0 if the version bump type allows breaking API changes per release policy:
#   post-1.0 major bump  →  X.0.0  (major >= 1, minor == 0, patch == 0)
#   pre-1.0 minor bump   →  0.Y.0  (major == 0, patch == 0)
# All other version shapes (patch releases, post-1.0 minor releases) must not
# contain breaking changes regardless of whether a migration guide exists.
is_breaking_release_type() {
  if [[ "$_vmaj" -ge 1 && "$_vmin" -eq 0 && "$_vpatch" -eq 0 ]]; then
    return 0  # post-1.0 major bump
  elif [[ "$_vmaj" -eq 0 && "$_vpatch" -eq 0 ]]; then
    return 0  # pre-1.0 minor bump
  else
    return 1  # patch or post-1.0 minor — no breaks allowed
  fi
}

# Publishable crates.
CRATES=(
  autumn-macros
  autumn-macros-support
  autumn-macros-model
  autumn-macros-repository
  autumn-rich-text
  autumn-constela
  autumn-web
  autumn-cli
  autumn-admin-plugin
  autumn-storage-s3
  autumn-cache-redis
  autumn-search
)

breaking_failures=0
tool_failures=0

# Classify ONE cargo-semver-checks invocation and record its verdict.
#
# autumn-web runs two independent passes (Postgres and SQLite surfaces), and
# each must be classified on its OWN output. Concatenating them and running this
# chain once lets a skip-worthy signal from one pass mask a real break in the
# other — e.g. the SQLite pass hitting the handled upstream `time` E0119 while
# the Postgres pass reports "checks failed" would match the E0119 SKIP branch
# first and wave the break through. The branches below are ordered by
# specificity, not severity, so that precedence bug is structural: the fix is to
# never hand this function more than one pass's output.
#
# Args: $1 crate, $2 pass label (empty for single-pass crates), $3 exit code,
# $4 captured output. Increments the global `breaking_failures` /
# `tool_failures` counters.
classify_semver_pass() {
  local crate="$1" pass_label="$2" pass_exit_code="$3" pass_output="$4"
  echo "$pass_output"

  if [[ $pass_exit_code -eq 0 ]]; then
    echo "  PASS: $crate$pass_label API is semver-compatible with crates.io baseline"
  elif echo "$pass_output" | grep -q "no crates with library targets selected"; then
    # Proc-macro or binary-only crate — no public API surface to semver-check.
    echo "  SKIP: $crate$pass_label has no library targets (proc-macro or binary)"
  elif echo "$pass_output" | grep -q "not found in registry"; then
    # Crate has never been published on crates.io; nothing to compare against.
    echo "  SKIP: $crate$pass_label not yet published on crates.io"
  elif echo "$pass_output" | grep -qE "error\[E0282\]" && echo "$pass_output" | grep -q "aws-runtime"; then
    # aws-runtime has a type-inference regression (E0282) on Rust 1.92.x that
    # affects every published version of the crate.  This is an upstream bug
    # unrelated to our public API surface; skip rather than hard-fail so the
    # gate remains actionable for real semver breaks.
    echo "  SKIP: $crate$pass_label — aws-runtime E0282 upstream regression on Rust $semver_toolchain (not a semver issue)"
  elif echo "$pass_output" | grep -qE "error\[E0119\]" && echo "$pass_output" | grep -qE 'HourBase|conflicting implementation in crate `time`'; then
    # time 0.3.48 added a blanket From<HourBase> impl that breaks trait
    # coherence (E0119) in downstream crates with their own blanket From
    # impls — bollard 0.20.x, aws-smithy-types 1.4.x, and ratatui-widgets
    # are all affected. The isolated workspace used by cargo-semver-checks
    # resolves time fresh, so it picks up the broken release even though
    # the workspace pins time below it (<0.3.48). Upstream breakage, not a
    # semver issue; remove once time yanks/fixes 0.3.48 or the affected
    # crates ship releases compatible with it.
    echo "  SKIP: $crate$pass_label — time 0.3.48 coherence regression (E0119) breaking downstream crates (not a semver issue)"
  elif echo "$pass_output" | grep -qE "checks failed|semver requires"; then
    # Exit 1 with semver-violation output → actual breaking API changes found.
    # Allow them through only when BOTH conditions hold:
    #   1. A migration guide exists (explicit acknowledgement).
    #   2. The version bump type permits breaking changes per release policy
    #      (post-1.0 major bump X.0.0, or pre-1.0 minor bump 0.Y.0).
    # A patch release or a post-1.0 minor release must never break even if a
    # migration stub is present, to prevent an accidental regression slipping
    # through because an old migration document was lying around.
    if [[ -f "$migration_guide" ]] && is_breaking_release_type; then
      echo "  ADVISORY: $crate$pass_label has breaking API changes; intentional — migration guide found at $migration_guide"
    elif [[ -f "$migration_guide" ]]; then
      echo "  FAIL: $crate$pass_label has breaking API changes but $workspace_version is a patch/minor release." >&2
      echo "        Breaking changes require a major bump (X.0.0, X≥1) or a pre-1.0 minor bump (0.Y.0)." >&2
      breaking_failures=$((breaking_failures + 1))
    else
      echo "  FAIL: $crate$pass_label has unacknowledged breaking API changes." >&2
      echo "        Add a migration guide at $migration_guide to acknowledge an intentional break," >&2
      echo "        or fix the API regression before releasing." >&2
      breaking_failures=$((breaking_failures + 1))
    fi
  else
    # Exit 1 with unrecognised output → tool/invocation error (compilation
    # failure, registry timeout, unsupported flag, etc.).  Hard-fail so the
    # error is investigated rather than silently skipped.
    echo "  FAIL: $crate$pass_label — cargo-semver-checks failed with an unexpected error (exit $pass_exit_code)." >&2
    tool_failures=$((tool_failures + 1))
  fi
}

for crate in "${CRATES[@]}"; do
  echo ""
  echo "==> semver-checks: $crate"
  # Capture output so we can parse it; cargo-semver-checks always exits 0
  # (compatible) or 1 (any other outcome: breaking changes, no library target,
  # crate not published, compilation error, registry failure, etc.).
  # We distinguish these cases by parsing the output rather than relying on
  # exit codes alone.
  set +e
  if [[ "$crate" == "autumn-web" ]]; then
    # autumn-web special case: run TWO explicit-feature passes — one over the
    # crate's documented Postgres public-API surface and one over the SQLite
    # backend — with cargo-semver-checks' "enable (almost) all features"
    # heuristic disabled. The two DB backends are mutually exclusive at the
    # type level (see below), so neither pass alone covers the whole surface
    # and they cannot be merged into one.
    #
    # Why: as of 0.6.0 autumn-web gained the mutually-incompatible feature pair
    # `sqlite` × `managed-pg`/`managed-pg-bundled`. `sqlite` flips the
    # `db::RuntimeConnection` type alias to a SQLite connection, while
    # `managed_pg.rs` hard-codes `AsyncPgConnection` against the Postgres
    # `RuntimeConnection` — so co-enabling them is a TYPE-LEVEL incompatibility
    # that fails rustdoc with E0308/E0271. Left unconstrained, the tool's
    # all-features heuristic co-enables exactly that pair, the rustdoc build
    # cargo-semver-checks needs fails to compile, and the tool exits 1 with
    # compile-error output — tripping this script's catch-all tool-failure
    # branch and hard-blocking a tag-push release, even though the semver API
    # check itself is clean.
    #
    # `--only-explicit-features --features <list>` pins the feature set to a
    # fully deterministic, compilable posture so the heuristic can never
    # co-enable `sqlite`+`managed-pg-bundled`. `--only-explicit-features`
    # disables the "enable (almost) all features" heuristic, so ONLY the
    # `--features` list is enabled (the crate's default feature set is a subset
    # of that list and contains neither `sqlite` nor `managed-pg`, so the
    # incompatible pair can never be co-enabled):
    #   1. The list is the crate's own documented API posture (Postgres `db`),
    #      and EXCLUDES `sqlite`/`managed-pg`/`managed-pg-bundled`, so rustdoc
    #      compiles.
    #   2. It is baseline-safe: every feature in the list already exists in the
    #      published 0.5.x crates.io baseline, so the symmetric enable on both
    #      baseline and current builds cleanly.
    #
    # The list = the STABILITY.md stable public-API feature surface INTERSECTED
    # with the published baseline's `[features]` keys — i.e. the MAXIMAL
    # baseline-safe coverage. Recomputed for the 0.7.0 release: 0.6.0 is now
    # the crates.io baseline, so `tls`, `acme`, `offline-sync` and
    # `embed-assets` — 0.6.0-only when this list was last computed, and
    # therefore excluded then — are intersection-eligible and have been ADDED. This deliberately supersedes the earlier
    # docs.rs-only list, which silently DROPPED feature-gated public modules that
    # already exist in the 0.5.0 baseline (e.g. `presence`, `webauthn`,
    # `inbound-mail`/`inbound-mailgun`/`inbound-ses`, `telemetry-otlp`) — so a
    # breaking change behind any of those would have passed the tag gate
    # unnoticed. STABILITY.md ("Feature flags") makes every non-`unstable-*`
    # feature part of the public API, so all of them are restored here.
    #
    # It cannot equal either set alone: cargo-semver-checks enables `--features`
    # symmetrically on the 0.6.0 baseline build too, so any feature the baseline
    # lacks would error there.
    #   - Recomputed for the 0.8.0 release: 0.7.0 is now the crates.io baseline,
    #     so `sim-testing`, `pdf` and `edge` — new in 0.7.0, and excluded for
    #     that reason while 0.6.0 was the baseline — are intersection-eligible
    #     and have been ADDED.
    #   - Recomputed for the 0.9.0 release: 0.8.0 is now the crates.io baseline,
    #     so `collab`, `sla`, `constela` and `plugin-sandbox` — new in 0.8.0,
    #     and excluded for that reason while 0.7.0 was the baseline — are
    #     intersection-eligible and have been ADDED. `acme-pebble`, also new in
    #     0.8.0, stays OUT: it implies `test-support` (excluded below) and only
    #     the dedicated Pebble CI step enables it.
    #   - Recomputed for the 0.10.0 release: 0.9.0 is now the crates.io
    #     baseline, so `ledger-profile`, `repl` and `webmcp` — new in 0.9.0, and
    #     excluded for that reason while 0.8.0 was the baseline — are
    #     intersection-eligible and have been ADDED.
    #   - Recomputed for the 0.11.0 release: 0.10.0 is now the crates.io
    #     baseline, so the 16 module features of #2795 (`alerts` … `wizard`),
    #     the four widget families of #3408, `jwt` and `push` — new in 0.10.0,
    #     and named for the current build only while 0.9.0 was the baseline —
    #     are intersection-eligible and have been ADDED to the shared list.
    #     `ledger-capture`, also new in 0.10.0, is a contributor-only
    #     diagnostic and is not in either list.
    #   - Recomputed for the 0.12.0 release: 0.11.0 is now the crates.io
    #     baseline, so `cluster`, `plugin-conformance`, `runtime-config`,
    #     `axum-ws` and `error-reporting` — new in 0.11.0, and named for the
    #     current build only while 0.10.0 was the baseline — are
    #     intersection-eligible and have been ADDED to the shared list.
    #   - EXCLUDES the 0.12.0-only features `http3`, `iroh`, `repository-api`,
    #     `repository-retention` and `repository-position`. All are NEW in
    #     0.12.0 and absent from the 0.11.0 baseline, so the symmetric enable
    #     would fail the baseline build ("v0.11.0 does not have feature ...").
    #     `http3` and `iroh` gate only items that are new in 0.12.0, and the
    #     `repository-*` features only forward to `autumn-macros-repository`,
    #     so none of them hides an item the baseline had: no feature is named
    #     for the current build only.
    #   - EXCLUDES `sqlite`, which IS baseline-present in 0.6.0, because it
    #     flips `db::RuntimeConnection` to a SQLite connection and is therefore
    #     type-incompatible with the Postgres surface this pass covers. It is
    #     no longer dropped silently: the dedicated sqlite-vs-sqlite pass below
    #     covers it symmetrically.
    #   - EXCLUDES `managed-pg`/`managed-pg-bundled`, also baseline-present,
    #     for the same STABILITY.md "Unsupported feature combinations (CI
    #     excluded)" reason as `system-tests`/`test-support` below (they
    #     download or embed Postgres binaries). Keeping them out ALSO keeps the
    #     DB-backend type-incompatible pair `sqlite` × `managed-pg` from ever
    #     being co-enabled — the E0271 rustdoc failure this special-case
    #     originally fixed — now that the intersection no longer drops them
    #     automatically.
    #   - EXCLUDES `system-tests` and `test-support` even though both ARE in the
    #     0.5.0 baseline: STABILITY.md's "Unsupported feature combinations (CI
    #     excluded)" table names both (alongside `managed-pg`/`managed-pg-bundled`)
    #     as "not checked in CI because their build requirements make them
    #     cost-prohibitive or unsuitable for standard runners" (`system-tests`
    #     pulls a headless-Chromium `chromiumoxide`; `test-support` is dev-only
    #     and pulls Docker-dependent `testcontainers`). The semver gate is itself
    #     a CI feature-combination check on a standard runner, so aligning its
    #     excluded set with that table is a defensible, STABILITY.md-grounded
    #     carve-out — and it keeps the release gate from building chromiumoxide
    #     twice (current + baseline). `telemetry-otlp`, by contrast, is in
    #     STABILITY.md's CHECKED representative-combinations table, so it stays IN.
    #
    # Maintenance: this list is PINNED to `SEMVER_ALLOWLIST_TARGET_VERSION`
    # (below) — the autumn-web version it was hand-computed for. Expand it as the
    # published baseline advances: a feature that is 0.6.0-only today becomes
    # intersection-eligible the moment a baseline release (0.6.x) carries it. The
    # version tripwire immediately below the maintenance note `die`s for any
    # autumn-web version other than the pinned target, so a version bump can never
    # silently ship this static list against a newer baseline that already carries
    # tls/acme/sqlite/managed-pg/embed-assets/offline-sync (a breaking change
    # behind those would otherwise pass the tag gate unnoticed) — the maintainer
    # is forced to recompute the intersection (and add the deferred
    # sqlite-vs-sqlite pass, see below) before the target is bumped.
    #
    # The sqlite-vs-sqlite pass, deferred at 0.6.0, is now ADDED (see
    # `autumn_web_semver_sqlite_features` below). It was deferred because the
    # 0.5.x baseline had no `sqlite` feature, so a symmetric enable would
    # hard-error on the baseline, while a sqlite-vs-Postgres comparison yields
    # false-positive breaks because `sqlite` flips `RuntimeConnection`'s type.
    # 0.6.0 carries `sqlite`, so an apples-to-apples symmetric enable is finally
    # possible and the SQLite public surface is no longer unchecked.
    #
    # NOTE: `telemetry-otlp` pulls prost/tonic, which need `protoc` at build
    # time. The SemVer job in .github/workflows/publish-gate.yml installs
    # protoc for this reason — keep them in sync.
    #
    # TRIPWIRE (baseline-drift guard): the allowlist above is a static, hand-
    # computed intersection valid ONLY while cargo-semver-checks compares the
    # current build against the 0.5.x crates.io baseline. It is pinned to the
    # autumn-web version it was computed for. Fail LOUDLY for any other version
    # so a future release cannot silently under-cover features that are present
    # in a newer (0.6.x+) baseline but still omitted here. autumn-web inherits
    # the `[workspace.package]` version, so its "current" version for
    # cargo-semver-checks is exactly `workspace_package_value "version"` — parsed
    # with the SAME method used for `workspace_version` above; if it cannot be
    # parsed at all, FAIL CLOSED (a release gate must be conservative).
    SEMVER_ALLOWLIST_TARGET_VERSION="0.12.0"
    autumn_web_current_version="$(workspace_package_value "version")"
    [[ -n "$autumn_web_current_version" ]] || \
      die "could not determine autumn-web version for the SemVer allowlist guard"
    if [[ "$autumn_web_current_version" != "$SEMVER_ALLOWLIST_TARGET_VERSION" ]]; then
      die "autumn-web is now v${autumn_web_current_version} but the SemVer feature allowlist is pinned to ${SEMVER_ALLOWLIST_TARGET_VERSION} (computed as the 0.11.0-baseline ∩ 0.12.0 feature set). cargo-semver-checks now compares against a newer baseline, which may already carry features this list still omits (currently http3, iroh, repository-api, repository-retention and repository-position) — recompute both allowlists as (new-baseline ∩ current) features before releasing. See the comment above this block."
    fi

    # The 0.12.0-only features are deliberately ABSENT: this list is the
    # 0.11.0-baseline ∩ 0.12.0 intersection and is passed to BOTH builds, so
    # naming a feature the published baseline does not have fails that
    # invocation outright ("does not have feature") and turns the gate into a
    # tool error instead of a check. Each joins the list when a baseline
    # carries it, as the 0.11.0 module features did for this release.
    autumn_web_semver_features="maud,htmx,tailwind,db,postgres,cache-moka,ws,flash,multipart,http-client,oauth2,openapi,mcp,redis,i18n,storage,variants,mail,seed,system-info,markdown,csv,reporting,presence,webauthn,inbound-mail,inbound-mailgun,inbound-ses,telemetry-otlp,offline-sync,embed-assets,tls,acme,sim-testing,pdf,edge,collab,sla,constela,plugin-sandbox,ledger-profile,repl,webmcp,widgets-search,widgets-social,widgets-workflow,widgets-charts,alerts,custom-domains,data-retention,experiments,feature-flags,gdpr,graph,idempotency,job-tracking,ledger,money,nested-form,slo,upgrade,version-history,wizard,jwt,push,cluster,plugin-conformance,runtime-config,axum-ws,error-reporting"
    # The SQLite backend surface: the SAME list plus `sqlite`.
    #
    # It was `sqlite` alone at first, on the theory that a minimal set is the
    # safe one. That left a hole: an item gated on `sqlite` AND another stable
    # feature was compiled by NEITHER pass, so a break in it would sail through
    # this gate. `repository_commit_hooks.rs` is the concrete case — four
    # `start_repository_commit_hook_worker` variants across the ws x sqlite
    # matrix, of which `cfg(all(feature = "ws", feature = "sqlite"))` was
    # invisible: the Postgres pass has `ws` but no `sqlite`, the minimal SQLite
    # pass had `sqlite` but no `ws`.
    #
    # Reusing the Postgres list is safe precisely because that list already
    # excludes `managed-pg`/`managed-pg-bundled` — the features that hard-code
    # `AsyncPgConnection` and are therefore the ones `sqlite` cannot co-exist
    # with. Verified by compiling it before wiring it in:
    #   cargo check -p autumn-web --no-default-features \
    #     --features "<this list>,sqlite"      # Finished, exit 0
    # Keep the two lists in step: a feature added to the Postgres list belongs
    # here too, against the same demonstrated compile.
    autumn_web_semver_sqlite_features="${autumn_web_semver_features},sqlite"
    # `db` alone does not compile (#2605): `postgres` holds the Postgres
    # client. The 0.11.0 baseline has `postgres`, so both builds name it in the
    # shared list. Use this for a feature only the current build has that gates
    # an item the baseline compiled with no feature of its own; without it
    # here, that item looks removed. 0.12.0 has none.
    autumn_web_semver_current_only=""

    echo "  pass 1/2: Postgres surface (--features $autumn_web_semver_features)"
    pg_output="$("${SEMVER_CARGO[@]}" semver-checks check-release --package "$crate" \
      --only-explicit-features \
      --features "$autumn_web_semver_features" \
      ${autumn_web_semver_current_only:+--current-features "$autumn_web_semver_current_only"} 2>&1)"
    pg_exit_code=$?

    # Run the SQLite pass regardless of pass 1's outcome, so one report names
    # every break rather than the maintainer fixing Postgres and rediscovering
    # SQLite on the next push.
    echo "  pass 2/2: SQLite surface (--features $autumn_web_semver_sqlite_features)"
    sqlite_output="$("${SEMVER_CARGO[@]}" semver-checks check-release --package "$crate" \
      --only-explicit-features \
      --features "$autumn_web_semver_sqlite_features" \
      ${autumn_web_semver_current_only:+--current-features "$autumn_web_semver_current_only"} 2>&1)"
    sqlite_exit_code=$?
    set -e

    # Classify each pass on its OWN output — never concatenated. See the
    # comment on classify_semver_pass for why merging them is unsafe.
    classify_semver_pass "$crate" " (Postgres surface)" "$pg_exit_code" "$pg_output"
    classify_semver_pass "$crate" " (SQLite surface)" "$sqlite_exit_code" "$sqlite_output"
    continue
  fi

  crate_output="$("${SEMVER_CARGO[@]}" semver-checks check-release --package "$crate" 2>&1)"
  exit_code=$?
  set -e

  classify_semver_pass "$crate" "" "$exit_code" "$crate_output"
done

echo ""
if [[ "$tool_failures" -gt 0 ]]; then
  die "SemVer check had $tool_failures tool/invocation failure(s)."
fi

if [[ "$breaking_failures" -gt 0 ]]; then
  # On pull requests the SemVer gate is informational: surface the findings so
  # reviewers can see them, but exit 0 so the check run shows green and does not
  # block merging.  The gate is a hard blocker only on tag-push releases, where
  # `continue-on-error` cannot be used because branch-protection rules evaluate
  # the individual check-run conclusion (which stays "failure" even when
  # continue-on-error is set at the job level).
  if [[ "${GITHUB_EVENT_NAME:-}" == "pull_request" ]]; then
    echo "NOTE: $breaking_failures crate(s) have breaking API changes."
    echo "      These findings are informational on pull requests."
    echo "      They will block a tag-push release unless a migration guide"
    echo "      exists at $migration_guide."
    exit 0
  fi
  die "$breaking_failures crate(s) have unacknowledged breaking public API changes."
fi

echo "SemVer check OK — no unacknowledged breaking API changes."
