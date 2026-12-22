# Contributing to Autumn

## Before you push

Run the pre-push gate, which compiles the **same targets CI compiles** so a
cross-package break is caught locally instead of on the PR:

```sh
cargo xtask pre-push
```

(`./scripts/pre-push-check.sh` runs the same thing.) The steps are the
`pre-push` lane in `xtask/src/lanes.rs`; `cargo xtask pre-push --list` names
them, `--from <step>` resumes after a fix, and `--dry-run` prints the commands.
CI's `lint` job is the `lint` lane of the same file (`cargo xtask ci lint`,
run in CI as one job per shard: `--shard <shard>`), and
the two lanes share their clippy feature lists, so they cannot drift apart.
`cargo xtask list` shows every lane and every script under `scripts/`.

It mirrors CI's always-on `lint` + `test` jobs (`.github/workflows/ci.yml`) —
`./scripts/check-panic-gate.sh` (the [#1611][issue-1611] request-path panic
gate; first because it needs no toolchain and finishes in a couple of seconds),
`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D
warnings`, a `--lib` clippy run over the gated request-path features, a
**compile-only** `cargo test --workspace --no-run`, and a
`cargo test --workspace --doc` doctest leg. The compile-only step is the
important one: CI's blocking gate is `cargo test --workspace`, which links
**every** workspace test target including the autumn-web consolidated
`integration_tests` binary. A narrower loop like `cargo test -p autumn-cli`
never compiles that binary, so a cross-package compile break (e.g. the #1614
sqlite+mail `E0308`) passes locally and only shows up in CI, where it looks like
a flake.

`--no-run` compiles those targets without executing them, deliberately skipping
the trybuild suite (`crates/autumn-web/tests/integration/compile_fail.rs`) whose cases each
spawn a nested `cargo build` at test-**run** time — expanding scratch by ~17GB
and risking `ENOSPC`. So the gate stays disk-cheap.

The catch: `--no-run` does **not** build doctests — they only compile during the
`--doc` phase — so a doctest that stops compiling (e.g. #2107, where an `app.rs`
`no_run` example doctest broke after a struct gained a field) passes `--no-run`
locally yet fails CI's `cargo test --workspace`, which runs the doc target.
Cargo has no stable compile-only doctest mode (`cargo test --doc --no-run`
errors on the current toolchain), so the gate simply **runs** the doctests with
`cargo test --workspace --doc`. That stays cheap: doctests are overwhelmingly
`no_run`/`ignore` (which still compile — exactly the #2107 signal), so it needs
no Postgres/MediaMTX and never hangs, and because `--doc` selects only the doc
target it never triggers trybuild.

The gate does **not** cover the Docker/testcontainer, `sqlite`-backend, or
Chromium `system-tests` lanes (those run in dedicated CI jobs); `cargo test -p
<pkg>` remains fine for iterating on a single crate — just run
`cargo xtask pre-push` before you push.

In CI that blocking gate is **sharded across runners**, so a red PR points at
one of several jobs rather than a single `Test (<os>)`. Each OS builds the
workspace tests once with `cargo nextest archive --workspace` (`Build tests
(<os>)`). From that build, `test` runs the workspace suite as partitioned
slices plus a `sim` shard per OS, and `trybuild` runs `compile_fail::` in four
shards. `doctest` runs the doctests, which nextest does not.
`test-features` runs one job per non-default feature set, and `test-docker`
runs the Linux testcontainer sweep. `Test suite` (`test-gate`) is the
aggregate check that must be green. Nothing about how you *write* a test
changes — see CLAUDE.md "CI test sharding" for the two cases that do matter
(renaming a `compile_fail.rs` test function, and what branch protection should
require).

## Base branch

**Every PR targets `trunk-dev`.** Only the release PR, `trunk-dev` → `trunk`,
targets `trunk`. A feature branch merged into `trunk` lands there as one
squash commit that git cannot match to the `trunk-dev` commits it copies, so
the next release PR conflicts on every file both sides touched. The
`Base branch` workflow (`scripts/check-base-branch.sh`) fails such a PR; it
blocks the merge only while a ruleset on `trunk` requires that check. A real
hotfix into `trunk` carries the `trunk-hotfix` label and is ported to
`trunk-dev` too.

## Changelog notes

A release note does **not** go into `CHANGELOG.md`. It goes into its own file:

```
changelog.d/<slug>.md
```

Every PR used to write its note to the top of the `## [Unreleased]` section.
That is the same few lines every other open PR writes to, so every PR
conflicted with every other PR, and the conflict was never about the code. A
fragment is a file of its own, which two PRs never both edit.

A fragment holds the markdown the section holds — a `### <Kind>` heading and
its bullets:

```markdown
### Added

- **money:** typed `Money<C>` and an enforced double-entry ledger
  (issue #1837). `Money<Usd>` plus `Money<Eur>` does not compile.
```

Write one for a change a user of the framework can see. Skip it for an
internal refactor that changes nothing on the outside.

A breaking entry keeps the `**Breaking:**` marker and links its migration
guide, `docs/migrations/next.md`. The migration-guide gate reads the fragments
together with the changelog, so a break without a guide fails the PR that makes
it, not the release that ships it.

`./scripts/check-changelog-fragments.sh` gates the shape, and fails a PR that
edits `CHANGELOG.md`. `./scripts/update-changelog.sh` folds the fragments into
the changelog when a release is cut. See
[`changelog.d/README.md`](changelog.d/README.md).

## Widget browser gate

`.github/workflows/widgets-browser.yml` runs the widgets in headless Chromium
(issue #3398). It runs when a PR changes widget code: `crates/autumn-web/src/widgets/`,
`crates/autumn-web/src/ui/`, `crates/autumn-web/vendor/autumn-widgets*.js`, `crates/autumn-web/src/stories/`
and the other paths in its `paths:` filter. It also runs each week.

The job runs eight suites:

- `stories_browser` loads each `/_stories/{slug}` page. It injects axe-core
  and fails on a `serious` or `critical` violation. It checks each page in
  the light scheme and again in the dark scheme. It also fails on a browser
  console error. Each interactive story has a `keyboard_<slug>` test, which
  also checks open dialogs, menus and popups with axe.
- `widgets_keyboard_browser` checks the #3397 keyboard core on its own page.
- `widgets_toast_browser` checks the #3399 toast: hover and focus pause the
  timer, the close button removes the toast and moves focus, and toasts
  show above a modal.
- `widgets_popover_browser` checks the #3402 popover and dropdown menu: mouse
  and keyboard, the APG menu-button keys, focus return, anchor positioning
  and the no-JS fallback.
- `widgets_tooltip_browser` checks the #3404 tooltip in the CSS mode and the
  Chromium `interestfor` mode: focus shows it, Escape hides it, the hover
  bridge keeps it open, and axe passes.
- `widgets_drawer_browser` checks the #3403 drawer and modal: focus trap and
  focus return, Escape and backdrop dismissal, the close button, edges and
  sizes, the non-modal drawer, and the no-JS path.
- `widget_pack_browser` checks widget pack conformance (#3400): a good
  pack passes, three canary packs fail (axe, keyboard trap, console), and
  pack JS gets `autumn:init`.
- `the_swatch_pack_passes_widget_browser_conformance` runs the reference
  `swatch` pack (`autumn-plugin-reference`) through the same gate.

Two canary tests make sure that the gate can fail: a page with an unlabelled
input must fail axe, and tabs without `autumn-widgets.js` must fail the
keyboard check.

Run the suites locally (set `AUTUMN_CHROMIUM` if Chromium is not on `PATH`):

```sh
cargo test -p autumn-web --features system-tests \
  --test integration_tests stories_browser -- --include-ignored
cargo test -p autumn-web --features system-tests \
  --test integration_tests widgets_keyboard_browser -- --include-ignored
cargo test -p autumn-web --features system-tests \
  --test integration_tests widgets_toast_browser -- --include-ignored
cargo test -p autumn-web --features system-tests \
  --test integration_tests widgets_popover_browser -- --include-ignored
cargo test -p autumn-web --features system-tests \
  --test integration_tests widgets_drawer_browser -- --include-ignored
cargo test -p autumn-web --features system-tests \
  --test integration_tests widget_pack_browser -- --include-ignored
cargo test -p autumn-plugin-reference --features system-tests --lib \
  the_swatch_pack_passes_widget_browser_conformance -- --include-ignored
```

When you add a widget:

1. Add a story in `crates/autumn-web/src/stories/builtin.rs`. The default `test` lane
   fails when a public render fn in `widgets/`, `ui/pagination.rs`,
   `flash.rs` or `wizard.rs`, or an `a11y` primitive, has no story.
   A widget in an opt-in family (`widgets-search`, `widgets-social`,
   `widgets-workflow`, `widgets-charts`) goes in that family's module, and
   its story in that family's `*_stories()` fn (#3408).
2. If the story needs `autumn-widgets.js` or a CSS state, add
   `async fn keyboard_<slug>()` to
   `crates/autumn-web/tests/integration/stories_browser.rs` and the slug to
   `KEYBOARD_STORY_SLUGS` in `crates/autumn-web/tests/integration/stories.rs`. The
   `test` lane fails if you forget.
3. Fix each axe violation in the widget. Do not disable an axe rule.

axe-core is vendored at `crates/autumn-web/tests/fixtures/axe-core/`. See
`crates/autumn-web/vendor/README.md` to update it.

## Generator conformance gate

Autumn's headline DX promise is that `autumn new` and `autumn generate` emit
code that **compiles, boots, and serves**. The tests that prove this live in
`crates/autumn-cli/tests/`:

| Test | File | What it checks |
|------|------|----------------|
| `generated_project_compiles_runs_and_serves` | `e2e.rs` | `autumn new` → `cargo build` + HTTP responses |
| `generated_scaffold_cargo_checks` | `generate.rs` | `generate scaffold` → `cargo check --tests` |
| `generated_sqlite_scaffold_cargo_checks` | `generate.rs` | SQLite-configured scaffold (`Uuid`/`decimal`/`enum`/`DateTime`/`Attachment`/`json`) plus an `--id uuid` model → `cargo check` (#1924, #2555) |
| `generated_sqlite_scaffold_smoke_tests_pass` | `generate.rs` | SQLite-configured HTML and `--api` scaffolds → `cargo test --tests`. The generated smoke tests run on the SQLite `TestDb` (#2555) |
| `generated_scaffold_config_cargo_checks` | `generate.rs` | config-driven scaffold → `cargo check --tests` |
| `generated_scaffold_serves_posts_index_and_json_api` | `generate.rs` | scaffold + Postgres migrations + live HTTP |
| `getting_started_guide_reaches_the_first_query` | `generate.rs` | `docs/guide/getting-started.md` from "Add a database" to the first query, commands and fences pasted verbatim + Postgres + live HTTP |
| `generated_constrained_scaffold_enforces_validation_end_to_end` | `generate.rs` | scaffold DSL `{…}` constraints + Postgres + live HTTP: rendered HTML5 attributes, 422 + inline errors, nothing stored (#1388) |
| `console_bare_playground_target_compiles_untouched` | `integration/console.rs` | `autumn console` first-run scaffold → `cargo check --bin playground` |
| `console_playground_target_compiles_with_a_repository_round_trip` | `integration/console.rs` | playground + `repo.find_all()` → `cargo check --bin playground` |
| `console_run_exits_non_zero_when_the_database_is_unreachable` | `integration/console.rs` | `autumn console` propagates config/connection failures non-zero |
| `console_run_surfaces_a_compile_error_in_the_playground` | `integration/console.rs` | a broken playground edit surfaces cargo diagnostics, non-zero |
| `console_repl_runs_and_reports_errors_as_script_errors` | `integration/console.rs` | `autumn console --repl` builds with Rhai, answers piped lines, a failed read is a script error |
| `encrypted_scaffold_cargo_checks` | `integration/scaffold_encrypted.rs` | `{encrypted}` scaffold → `cargo check --tests` |
| `encrypted_api_scaffold_cargo_checks` | `integration/scaffold_encrypted.rs` | `{encrypted}` + `--api` → `cargo check --tests` |
| `encrypted_live_scaffold_cargo_checks` | `integration/scaffold_encrypted.rs` | `{encrypted}` + `--live` → `cargo check --tests` |
| `encrypted_nested_scaffold_cargo_checks` | `integration/scaffold_encrypted.rs` | `{encrypted}` + `--belongs-to` → `cargo check --tests` |
| `encrypted_admin_scaffold_cargo_checks` | `integration/scaffold_encrypted.rs` | `{encrypted}` + `generate admin` (wired in) → `cargo check --tests` |
| `constrained_scaffold_cargo_checks` | `integration/scaffold_validation.rs` | `{min,max}`/`{email}`/`{url}`/nullable-bound scaffold → `cargo check --tests` (#1388) |
| `plugin_add_first_party_scaffolds_cargo_check` | `generate.rs` | `autumn plugin add` for every first-party plugin into its own fresh scaffold → `cargo check --all-targets` (#1606) |
| `api_scaffold_cargo_checks` | `integration/api_scaffold.rs` | `--api` scaffold → `cargo check --tests` |
| `scaffolded_app_passes_routes_audit_gate` | `integration/cloud_native_scaffold.rs` | fresh `autumn new` app passes `autumn routes audit` unmodified (#2154) |
| `scaffolded_api_app_passes_routes_audit_gate` | `integration/cloud_native_scaffold.rs` | fresh `autumn new --api` app passes `autumn routes audit` unmodified (#2154) |
| `unscoped_position_generated_project_cargo_checks` | `integration/generate_position_scaffold.rs` | `{position}` scaffold → `cargo check --tests` |
| `scoped_position_generated_project_cargo_checks` | `integration/generate_position_scaffold.rs` | scoped `{position}` scaffold → `cargo check --tests` |
| `soft_delete_position_generated_project_cargo_checks` | `integration/generate_position_scaffold.rs` | `{position}` + soft-delete scaffold → `cargo check --tests` |
| `belongs_to_scaffold_cargo_checks` | `integration/scaffold_belongs_to.rs` | `--belongs-to` scaffold → `cargo check --tests` |
| `bulk_delete_generated_project_cargo_checks` | `integration/scaffold_bulk_delete.rs` | bulk-delete scaffold → `cargo check --tests` |
| `richtext_scaffold_cargo_checks` | `integration/scaffold_rich_text.rs` | `{rich_text}` scaffold → `cargo check --tests` |
| `searchable_scaffold_cargo_checks` | `integration/scaffold_search.rs` | `--searchable` scaffold → `cargo check --tests` |
| `teams_scaffold_cargo_tests` | `integration/scaffold_teams.rs` | `generate teams` → `cargo test teams::` (the generated unit tests) (#3595) |
| `trash_generated_project_cargo_checks` | `integration/scaffold_trash.rs` | soft-delete trash scaffold → `cargo check --tests` |
| `linked_seed_binary_cargo_checks` | `integration/seed_model_linking.rs` | scaffolded model linked into `src/bin/seed.rs` → `cargo check --tests` (#1718) |
| `serve_daemon_start_status_stop_over_unix_socket` | `integration/serve.rs` | fresh scaffold's `autumn serve --daemon` lifecycle over a Unix socket |
| `generated_form_for_scaffold_cargo_checks` | `integration/scaffold_form_for.rs` | `form_for` view scaffold → `cargo check --tests` |
| `generated_scaffold_with_missing_reference_target_cargo_checks` | `integration/scaffold_form_for.rs` | `{references}` with a missing target falls back to a number input → `cargo check --tests` |

The `console.rs`, `scaffold_encrypted.rs`, `scaffold_validation.rs`, and the 16
rows above compile into the consolidated `cli_tests` binary. `ci.yml`'s Docker
sweep explicitly `--skip`s each of their tests **by exact name** — never by
module prefix, which would also silently swallow any Docker test later added
to the same file — because they scaffold and cargo-check/build/run a fresh
project instead of touching Docker. They are therefore named **explicitly**
in `.github/workflows/generator-conformance.yml`; a new `#[ignore]`d,
non-Docker test in that binary needs BOTH a `--skip <exact name>` line in
`ci.yml`'s sweep AND its own step here, or it either runs in the wrong
(Docker) step or never runs at all (issue #1945).

### Why `#[ignore]`?

These tests carry `#[ignore]` annotations so that `cargo test --workspace`
(which runs in seconds) does not block on multi-minute compile cycles in
everyday development. **The `#[ignore]` label means "CI-gated, not
abandoned."**

The `.github/workflows/generator-conformance.yml` workflow runs each of these
tests explicitly via `-- --ignored --exact`. It fires on every PR or push
that touches:

- `crates/autumn-cli/src/generate/**` (generator logic)
- `crates/autumn-cli/src/plugin/**` (`autumn plugin add` catalog, mounts, install planning)
- `crates/autumn-cli/src/templates/**` (scaffold/model/auth templates)
- `crates/autumn-cli/src/new.rs` (project scaffolding)
- `crates/autumn-web/src/lib.rs` or `crates/autumn-web/src/prelude.rs` (public API surface)
- `crates/autumn-macros/**` (proc-macro API surface)
- `crates/autumn-admin-plugin/**`, `crates/autumn-cache-redis/**`, `crates/autumn-media-plugin/**`,
  `crates/autumn-search/**`, `crates/autumn-storage-s3/**` (the crates whose mount snippets
  the `plugin add` gate compiles)

A weekly scheduled run also catches breakage that arrives through transitive
dependency updates rather than direct file edits.

### Running them locally

```sh
# All ignored generator tests at once
cargo test -p autumn-cli -- --ignored

# Individual gates
cargo test -p autumn-cli --test e2e    generated_project_compiles_runs_and_serves    -- --ignored --exact
cargo test -p autumn-cli --test generate generated_scaffold_cargo_checks             -- --ignored --exact
cargo test -p autumn-cli --test generate generated_scaffold_config_cargo_checks      -- --ignored --exact
cargo test -p autumn-cli --test generate generated_scaffold_serves_posts_index_and_json_api -- --ignored --exact
cargo test -p autumn-cli --test generate getting_started_guide_reaches_the_first_query -- --ignored --exact
cargo test -p autumn-cli --test generate generated_constrained_scaffold_enforces_validation_end_to_end -- --ignored --exact
cargo test -p autumn-cli --test cli_tests integration::scaffold_validation::constrained_scaffold_cargo_checks -- --ignored --exact
```

The two `--test generate` Postgres gates require Docker (for the Postgres
testcontainer) and the `diesel` CLI on `PATH`.

### What triggers a failure?

Any change to the `autumn-web` public surface that the generated templates
depend on — a renamed macro argument, a moved prelude re-export, an
`AppBuilder` signature change — will cause the compiled output to fail
`cargo check`. The generator conformance gate catches this before it reaches
a user's first `autumn generate scaffold`.

The tests capture and print the full `cargo build` / `cargo check`
stdout+stderr on failure, so the breakage is diagnosable directly from the
CI summary.

## Request-path panic gate

Autumn enforces a [#1611][issue-1611] invariant: **request-path modules must not
panic on the production code path.** A request that reaches a runtime module
should never be able to bring the process down through an `unwrap`, `expect`,
`panic!`, out-of-bounds index, a `&s[a..b]` slice on a byte offset that is not a
char boundary, an integer or time overflow, or an unfinished
`todo!`/`unimplemented!`.

### What counts as "request path"

Per AC2, the gate covers modules that run **per request** or in
**framework-owned background loops** — extractors, form/body decoding (including
`nested_form`), session and idempotency stores, the scheduler and job queues,
channels, inbound-mail webhook parsing (`inbound_mail`, which turns unauthenticated
RFC 5322 / MIME bytes into typed values), the shared saturating-arithmetic helpers
those modules call (`time_math`), the per-request middleware stack, and the
failure-capsule capture path (`crates/autumn-web/src/capsule/capture.rs`, `wire.rs`,
`record_db.rs`: they tee a live request's body and its database connection, so
a panic there would take down the very request they exist to record), and the
sandboxed-plugin runtime (`crates/autumn-web/src/plugin_sandbox/host.rs`, `wire.rs`,
`plugin.rs`: they run an artifact the operator explicitly did not audit, and the
lane's whole promise is that nothing a hostile guest does can abort the host
process), and the generated-UI pipeline (`crates/autumn-constela/src/*`: it parses,
validates, evaluates and renders a document a language model wrote, so every
panic in it is reachable by whoever can shape that model's prompt — an
out-of-range index there is a 500 on demand, not an injection, but just as much
a vulnerability). These are the files listed in the `REQUEST_PATH_MODULES` array in
`scripts/check-panic-gate.sh`, each entry carrying the Cargo feature that gates
its `mod` declaration.

**Honest scoping — the manifest is the *enforced* subset, not the whole request
path.** The modules in that array are the files the gate enforces today, not a
claim that they are the *only* per-request code. (Stated without a count on
purpose: the manifest grows every time a batch is audited, and a number written
here goes stale the first time it does — `check-panic-gate.sh` prints the live
one on every run.) Other unambiguously per-request or
framework-owned modules are **not yet gated** and still contain production-path
panics — known examples include `router.rs`, `etag.rs`, `security/rate_limit.rs`,
`security/headers.rs`, `sse.rs`, and the `csrf` / `negotiate` / `range` /
`validation` / `auth` seams, plus the sibling plugin crates
(`autumn-media-plugin`, `autumn-storage-s3`, `autumn-cache-redis`,
`autumn-admin-plugin`). The manifest is deliberately **incremental**: it grows
monotonically and never shrinks (enforced by `MODULE_COUNT_FLOOR`), and the
invariant is being burned down toward full request-path coverage one audited
batch at a time. This staged rollout is the scoping [#1611][issue-1611] accepted
(its own "one-time audit / Tier-M" framing calls for an incremental manifest
rather than a big-bang flip); do not read a module's absence from the list as a
promise that it is panic-free. Adding one of the ungated modules above — after
auditing and fixing its panics — is exactly the expected follow-up.

Explicitly **exempt** surfaces (a panic there cannot take down a live request):

- `#[cfg(test)]` code, benches, and examples;
- build scripts;
- the `autumn-cli` crate (a short-lived operator tool);
- application-author code (your route handlers are yours to write);
- **proc-macro internals** in `autumn-macros`: they run at compile time, so a
  panic there fails a build rather than a request. Code a macro *generates* and
  expands into a user crate is likewise outside the gate — the deny header is
  per-module and does not follow an expansion across crates. So macro-emitted
  request-path logic must stay a thin shim that **delegates to a gated runtime
  function** in `autumn-web`; do not inline fallible parsing or arithmetic into
  the tokens a macro emits, where nothing will ever lint it.
- **`macro_rules!` expansions** are a blind spot the gate *cannot* close:
  clippy suppresses lints inside a macro expansion, so a `panic!`/`.unwrap()`
  written in a `macro_rules!` body — even one defined in an ungated module and
  *invoked from* a gated one — produces no diagnostic on the gated module. A
  request-path module therefore **must not invoke a local panic-expanding macro**
  on its production path; a macro that can expand to a panic must itself expand
  to a call into a gated runtime function that carries the invariant. There is no
  script check for this (the expansion is invisible at the source level), so it
  is a review responsibility — treat a `macro_rules!` that hides an `unwrap`,
  `expect`, `panic!`, or `unreachable!` used on the request path as a gate escape.

### What the gate checks

Each gated module carries a header that opts its **production** target into the
panic-class clippy denials. Copy the `#![cfg_attr(…)]` block verbatim — this is
the rustfmt-normalized form, and `scripts/check-panic-gate.sh` requires the
**complete** set of nine lints, not a subset. (The `// autumn-panic-gate:` marker
line's prose may read "request-path **crate**" for a crate-level header — e.g.
`crates/autumn-search/src/lib.rs` — versus "request-path **module**" for a module-level
one; the script only keys on the `autumn-panic-gate:` token, so either wording is
fine.)

```rust
// autumn-panic-gate: request-path module — production code path must be panic-free.
// See CONTRIBUTING.md "Request-path panic gate". Justify exceptions with
// #[allow(clippy::<lint>, reason = "…")] at the narrowest scope.
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented,
        clippy::indexing_slicing,
        clippy::string_slice,
        clippy::arithmetic_side_effects,
    )
)]
```

The `cfg_attr(not(test), …)` scope means the denials apply to the library build
but auto-exempt the module's own `#[cfg(test)] mod tests`. Enforcement happens
in the CI `lint` job (same workflow as `fmt`/`clippy`, no new services):

- `cargo clippy --workspace --all-targets -- -D warnings` fails on any un-justified
  panic-class site in a gated module built with default features;
- a second clippy run with the gated request-path features
  (`ws,mail,offline-sync,redis,markdown,inbound-mail,inbound-mailgun,inbound-ses,storage`)
  does the same for the feature-gated modules, whose deny blocks the
  default-feature run never even compiles; and
- `scripts/check-panic-gate.sh` verifies the manifest itself.

That last script is the gate on the gate. Because the header is only worth as
much as clippy's ability to *see* it, the script is built to close the ways a
production panic could ship while both it and `cargo clippy -- -D warnings` stay
green:

- every manifest module exists, carries the `autumn-panic-gate:` marker, and the
  marker is **immediately followed** by its `#![cfg_attr(…)]` header — a marker
  floating free in a doc comment or in test code proves nothing, and an unrelated
  `cfg_attr` earlier in the file cannot stand in for the gate;
- **structural header shape**: after stripping `//` comments and whitespace, the
  header must open *exactly* `#![cfg_attr(not(test), deny(` and list all nine
  lints. A widened predicate like `all(not(test), any())` (whose deny never
  compiles), a `not(test)` that lives only in a comment, or a lint named only in
  a comment are all rejected — a plain substring check would wave them through;
- **anti-spoof, tree-wide**: no inner attribute — `#![allow(…)]`, `#![expect(…)]`,
  or the `#![cfg_attr(…, allow(…))]` form — may re-permit a gated lint *or* a
  blanket lint group (`clippy::restriction`/`all`/`pedantic`/`nursery`) that
  contains one. This scan runs over **every** `*.rs` under the scan roots, not
  just manifest entries, so an unmarked submodule of a gated module (e.g. a
  `helpers.rs` with a module-level `#![allow(clippy::unwrap_used)]`) cannot slip a
  suppression past both the manifest and the reverse-manifest check. Inner allows
  inside a `#[cfg(test)]` scope are exempt (that is where a module's own tests
  legitimately allow them);
- every per-site **outer** `#[allow(<gated lint>…)]` carries a **non-empty**
  `reason = "…"` (`reason = ""` does not count);
- **reverse manifest**: every marker-carrying `*.rs` under the scan roots is listed
  in `REQUEST_PATH_MODULES` (a module gated in-file but missing from the manifest
  is unchecked — this is how `nested_form.rs` drifted out). The scan roots are
  the `src` of `autumn-web`, `autumn-search`, and the sibling framework crates
  `autumn-sketch`, `autumn-ui`, `autumn-devtools-core`, `autumn-admin-plugin`,
  `autumn-media-plugin`, `autumn-storage-s3`, `autumn-cache-redis`,
  `autumn-billing`, `autumn-view`, `autumn-constela` and `autumn-rich-text`
  (`SCAN_DIRS` in the script); `autumn-cli`
  and `autumn-macros` are exempt and not scanned;
- the manifest never shrinks below `MODULE_COUNT_FLOOR`;
- **feature reachability**: a module gated behind a non-default Cargo feature must
  have that feature enabled by an **enforcing** `ci.yml` clippy lane — one that is
  not commented out and carries both `-p autumn-web` and `-D warnings` — otherwise
  its deny block is never compiled and the gate is decorative there. A
  commented-out or non-deny lane does not count, so it cannot fake reachability.

The last one has exactly one exemption today, spelled out in the script's
`FEATURE_LINT_EXEMPT` array: `middleware/trace_context.rs` is
`#[cfg(feature = "telemetry-otlp")]`, and that feature pulls prost/tonic, whose
build scripts need `protoc` — which the `lint` runner does not install. So its
header is real but unenforced, and every run prints a `NOTE` line saying so.
Burning it down is a workflow change, not a code change (a `protoc` install step
plus the feature in the gated-features clippy step; the module already lints
clean with the feature on). Exemptions are validated, not merely tolerated: the
script rejects one whose module has left the manifest, and rejects one whose
feature has since become linted, so a temporary hole cannot quietly become
permanent. Adding a module to that array — rather than getting it linted — needs
the same scrutiny as deleting a lint.

Run it locally with `./scripts/check-panic-gate.sh` — the default invocation runs
its own `--self-test` (synthetic fixtures in a temp dir, asserting the checker
still *fails* on each spoof it claims to catch, including the widened-predicate,
inner-`expect`, group-allow, and unmarked-submodule bypasses) before checking the
real tree, and both legs together take a couple of seconds. `cargo xtask pre-push`
runs it as its first step, alongside the gated-features clippy run.

### Falsifying the gate (AC1)

A gate nobody has ever seen fail is a gate nobody should trust. To watch it go
red, add an unannotated panic-class site to any gated module — for example, in
`crates/autumn-web/src/idempotency.rs`:

```rust
let n: u64 = "1".parse().unwrap();   // clippy::unwrap_used
let m = n + 1;                       // clippy::arithmetic_side_effects
let s = &"hello"[1..];               // clippy::string_slice
```

then run the same command CI runs for that module's feature set:

```sh
cargo clippy -p autumn-web \
  --features "ws,mail,offline-sync,redis,markdown,inbound-mail,inbound-mailgun,inbound-ses,storage" \
  --all-targets -- -D warnings
```

Each line is reported as `error: …` and the build fails. Revert, re-run, green.
Note the site must be **outside** `#[cfg(test)]` — the header exempts the module's
own tests on purpose, so a `.unwrap()` added inside `mod tests` will *not* go red.
The complementary experiment for the manifest half — delete a lint from a header,
or add a marker to an unlisted file — is exactly what
`./scripts/check-panic-gate.sh --self-test` automates on fixtures.

### Justifying an exception

When a site is provably infallible or a misconfiguration you want surfaced
eagerly, annotate it at the **narrowest** scope with a `reason`:

```rust
#[allow(clippy::expect_used, reason = "infallible: HMAC accepts any key length")]
```

For lock poisoning, do **not** annotate — **recover** instead, so one panicking
lock holder can't poison shared state for every later request:

```rust
let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
```

This `unwrap_or_else(PoisonError::into_inner)` idiom is the established
lock-poisoning recovery contract (AC4); see `circuit_breaker.rs`.

### Arithmetic and slicing

Unchecked arithmetic and byte slicing are no longer deferred: the gate denies
`clippy::arithmetic_side_effects` and `clippy::string_slice` in every gated
module, so `a + b`, `a - b`, `a * b`, `now + ttl` and `&s[a..b]` are all errors
on the production path unless you use one of the sanctioned idioms below. The
lints exist because each of those operators panics on inputs that are routinely
*attacker- or config-supplied*: an overflowing counter, a TTL from a config file,
a byte offset from a parser mid-UTF-8.

Which idiom is correct depends on what the value *means*:

- **Counters, capacities, sizes → saturate.** `saturating_add` / `saturating_sub`
  (or `saturating_mul`). A request counter that pins at `u64::MAX` is a
  metrics blemish; a panicking one is an outage.
- **Deadlines and durations → `checked_*` with an explicit fallback,** or the
  crate-private helpers in `crates/autumn-web/src/time_math.rs` that wrap that pattern:
  `time_math::saturating_deadline` (`Instant + Duration`),
  `time_math::saturating_ts_add` (`Timestamp + SignedDuration`, which panics
  on overflow) and `time_math::saturating_duration_secs` (a `u64` second count
  as a `SignedDuration`, clamped to `SignedDuration::MAX`). For a sum you
  build yourself, use `Timestamp::checked_add(..)` and handle the `Err`, for
  example with `.unwrap_or(Timestamp::MAX)`. Clamping to a far-future
  horizon is the safe direction for an expiry: a pathological TTL yields an
  effectively non-expiring entry rather than a dead process.
- **Parser offsets and lengths → `checked_*` and early-reject.** Clamping is for
  time and capacity, *not* for parsers: a malformed MIME boundary or a length
  field that overflows must make the parse **fail**, not silently truncate to a
  clamped value and hand the caller a plausible-looking wrong answer. Prefer
  `get(a..b)` / `split_at_checked` / `char_indices` over `&s[a..b]` — that also
  answers `clippy::string_slice`, which fires because a byte range that lands
  mid-UTF-8 panics.

A per-site `#[allow(clippy::arithmetic_side_effects, reason = "…")]` is legal
when the invariant is genuinely local and you state it (`reason = "i < len,
checked above"`). It is never legal at module level: an inner
`#![allow(clippy::arithmetic_side_effects)]` re-permits the lint for the whole
file, and `scripts/check-panic-gate.sh` rejects it as a spoof of the gate.

### Toolchain caveat

`arithmetic_side_effects`, `string_slice` and `indexing_slicing` are clippy
**restriction** lints: their exact firing set can shift between clippy releases.
CI is pinned to one Rust version (see "Bumping the toolchain" below), so a Rust
release cannot turn an unrelated PR red in a gated module nobody touched; the
new findings surface on the scheduled drift run instead. When a bump does move
the firing set, do **not** delete a lint from the headers to get green. Fix or
`#[allow(..., reason = "...")]` the findings on purpose, in the bump PR. Losing
a lint is permanent.

## Bumping the toolchain

CI compiles with a pinned Rust version, not `stable`. A floating `stable` meant a
Rust release could turn every open PR red with no change in the repo (the 1.98
and 1.99 clippy rollovers, #2252 and #3082), and the trybuild goldens, which are
the compiler's diagnostic text verbatim, are only valid for one compiler.

- The pin is the single line in `.github/RUST_TOOLCHAIN`. Every
  `dtolnay/rust-toolchain@<version>` in `.github/workflows/` repeats it.
  `./scripts/check-toolchain-pin.sh` (run by the `MSRV` job) fails if any
  reference disagrees, or if something floats on `stable` again. A static
  `toolchain:` input must be the pin, the MSRV or `nightly`. Quotes and a
  trailing comment do not hide a wrong value.
- The matrix jobs keep `stable` as their *label*, so required-check names like
  `Compile-and-serve gates (stable)` do not change, and map it to the pin.
- `.github/workflows/toolchain-drift.yml` is the only workflow that floats on
  `stable`. It runs `cargo fmt` and clippy weekly (and on demand), so the next
  release's fallout is a dedicated, non-blocking signal. It is not a PR gate.
- The MSRV (`rust-version`, currently 1.97.0) is a separate floor and is checked by
  `scripts/check-msrv.sh`. Do not use an API newer than it because the pin has it:
  `cargo +<msrv> check -p autumn-web -p autumn-cli` catches that.
- `publish-gate.yml` pins its own older toolchain for `cargo-semver-checks`, for
  the reason written next to it. `check-toolchain-pin.sh` allows exactly that one.

To move to a newer Rust, in one PR targeting `trunk-dev`:

1. `rustup toolchain install <version> --profile minimal -c clippy -c rustfmt`.
2. Find what breaks on the new compiler before touching CI:
   `cargo +<version> fmt --all -- --check`,
   `cargo +<version> clippy --workspace --all-targets -- -D warnings`, and the
   feature lanes in `ci.yml`'s `lint` job (the gated-feature list,
   `plugin-sandbox`, and the `SQLite runtime` clippy steps). Fix what it finds;
   grandfather a lint in `[workspace.lints.clippy]` only with a written reason
   (the examples carry their own `[lints.clippy]` tables).
3. `./scripts/check-toolchain-pin.sh --bump <version>` moves the pin and every
   reference together and re-checks. It also rewrites a static
   `toolchain: "<pin>"` value and keeps its quotes and comment.
4. Re-bless any trybuild goldens whose wording changed:
   `TRYBUILD=overwrite cargo +<version> test --workspace --test integration_tests -- compile_fail::`
   (use `--workspace`; the cases depend on the unified feature set), and review
   the diff. It should be rustc's phrasing only, never a different error.

Run local checks with the pinned version (`rustup toolchain install $(cat
.github/RUST_TOOLCHAIN)`, then `cargo +<that>`) so they match CI.

## Determinism seam gate

Autumn's simulation testing (`#[sim_test]`, [#1797][issue-1797]) rests on one
promise: **a run is a pure function of its seed**. That holds only while the
framework reads time and mints identifiers through its *injected* seams. A single
`Instant::now()` on a code path a simulation touches makes the run depend on the
machine it ran on, and the failure mode is silent — the test still passes, it
just stops proving anything.

The gate makes that a compile error instead of a code-review hope.

### The seams, and what to reach for

| Instead of | Use | Reachable from |
|---|---|---|
| `jiff::Timestamp::now()` | `state.clock().now()` | anything holding an `AppState`; the `Clock` extractor in a handler |
| `jiff::ZonedDateTime::now()` | `state.clock().now().to_zoned_datetime(tz)` | same |
| `jiff::tz::TimeZone::system()` | a named zone: the request's `TimeZone`, the app's configured default, or `TimeZone::UTC` | same |
| `std::time::Instant::now()` (measuring elapsed) | `clock.monotonic()` for the start reading and `state.monotonic()` for the closing one, then `MonotonicInstant::saturating_duration_since`. The `Clock` extractor **snapshots** at request start, so calling `Clock::monotonic` twice returns the same value | same |
| `std::time::Instant::now()` (a deadline whose counterparty is `tokio::time::sleep`) | `tokio::time::Instant::now()` | anywhere — tokio's paused runtime already virtualizes it |
| `std::time::SystemTime::now()` | `time::clock_unix_secs(clock)` / `time::clock_unix_duration(clock)` | same |
| `uuid::Uuid::new_v4()` | `state.entropy().uuid_v4()`; the `Rng` extractor in a handler | same |
| `tokio::task::spawn_blocking` | `crate::time::spawn_blocking`, which carries the running `Sim`'s ambient clock into the blocking thread | framework code |

Two notes on the monotonic seam, because they are the parts that surprise people:

- **`tokio::time::pause()` does not virtualize `std::time::Instant`.** Only
  `tokio::time::Instant` moves with the paused timer wheel. That is precisely why
  a raw `Instant::now()` inside a `#[sim_test]` reads the real machine clock, and
  why `MonotonicInstant` exists.
- **`SystemClock` still reads a real `std::time::Instant`.** `MonotonicInstant`
  is an offset from its source's own origin, so a *virtual* clock can produce one
  at any point — but in production the origin is a process-global `Instant`, so an
  NTP step can never make an elapsed duration negative. The seam does not trade
  monotonicity for testability.

When no clock is reachable at all — a constructor that runs before one is
installed, a free function with no state argument — use the ambient clock:
`time::ambient_now()`, `ambient_monotonic()`, `ambient_instant()`,
`ambient_system_time()` or `time::AmbientClock` (issue #2967). A `Sim` installs
its virtual clock as its thread's ambient clock while it lives, so these follow
the simulation; with no `Sim` on the thread they read the system clock. Measure
an `ambient_instant()` with `ambient_instant().saturating_duration_since(start)`,
never `start.elapsed()`: `Instant::elapsed` reads the OS clock, and clippy does not
flag it. Prefer a real handle whenever one is in scope. `time::monotonic_now()`
stays real time and never follows a simulation.

### What the gate covers

`clippy.toml`'s `disallowed-methods` array bans these calls workspace-wide,
and each gated module re-denies `clippy::disallowed_methods` for its production
code path:

```rust
// autumn-determinism-gate: production code in this module must read time and
// mint identifiers through the framework's injected seams (ClockSource /
// Entropy), never `Instant::now()` / `Timestamp::now()` / `SystemTime::now()` /
// `Uuid::new_v4()` directly. See CONTRIBUTING.md "Determinism seam gate"
// (issue #1797). Justify exceptions with
// #[allow(clippy::disallowed_methods, reason = "…")] at the narrowest scope.
#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
```

**The polarity is inverted from the panic gate, deliberately.** The panic-class
lints are `restriction`-group and allow-by-default, so a module opts in simply by
denying them. `clippy::disallowed_methods` is *warn*-by-default, so populating the
config would arm it in all 24 workspace members at once — hundreds of
pre-existing sites in crates that are not part of the determinism story (the
`examples/*`, `autumn-cli`'s code generators). The workspace therefore
**grandfathers** the lint — `[workspace.lints.clippy] disallowed_methods =
"allow"` in the root `Cargo.toml`, plus a package-level `[lints.clippy]` table in
each crate that does not opt into the workspace table — and a module opts *in* by
carrying the header above.

**Honest scoping — the manifest is the *enforced* subset.** The modules listed in
`GATED_MODULES` in `scripts/check-determinism-gate.sh` are the ones enforced
today. Since issue #2967 almost every `crates/autumn-web/src` module with a production
clock read is on the seam and gated. The rest keep a raw read on purpose (real
browsers in `system_test.rs`, a real Postgres process in `managed_pg.rs`, the
`strict_wall_clock` guard in `sim.rs`), or still mint ids with `Uuid::new_v4()`
and so cannot take the header yet: `storage/local.rs`, `cache/read_through.rs`,
`repository_commit_hooks.rs`, `mail.rs`, `test.rs`, `sync/store.rs`, `hooks.rs`
and `channels.rs`. Their clock reads are migrated. The manifest grows
monotonically and never shrinks (`MODULE_COUNT_FLOOR`); do not read a module's
absence from it as a promise that it is on-seam.

Sites that cannot reach the app clock, named rather than hidden:

- **`db::run_instrumented`** is a published `pub` function taking no state. It
  times the query on `time::AmbientClock` (issue #2967), so a running `Sim`
  controls it with no API change.
- **`#[repository]`-generated writes** read `time::ambient_now()` (issue #2967).
  The generated repository holds only a pool, so it cannot reach the app's
  clock, but the ambient clock follows a running `Sim`.
- **`app.rs`'s TLS `now_unix`** reads real wall time on purpose. Certificate
  validity is a fact about the real world; a simulation clock pinned to the sim
  epoch must not be able to declare a live certificate expired.

**Grandfathered crates.** "In-scope crates" is `autumn` (published as
`autumn-web`) and nothing else today. Every other workspace member is
grandfathered by a package-level `[lints.clippy] disallowed_methods = "allow"`
(or by the workspace table, for members that opt into it), and several of them do
carry production off-seam sites: `autumn-media-plugin` (room/session ids and
timestamps), `autumn-admin-plugin`, `autumn-cache-redis`, and `autumn-cli`. That
is a scoping decision, not an audit result — the sim drives an `autumn` app, so
`autumn` is where determinism is load-bearing first. Gating a plugin crate means
migrating its sites, adding the header, and adding it to `GATED_MODULES`.

Exempt surfaces mirror the panic gate: `#[cfg(test)]` code (the
`cfg_attr(not(test), …)` scope handles it automatically), benches, examples,
`autumn-cli`, and application-author code.

### What the script checks

`scripts/check-determinism-gate.sh` is the gate on the gate, and it deliberately
**never greps for the banned calls** — clippy does the detection, because clippy
resolves `use jiff::Timestamp as T; T::now()` and proc-macro expansions that a grep
cannot, and, decisively, clippy does *not* see string literals. A grep gate would
flag the templated clock reads (such as `SystemTime::now()` or `Instant::now()`) inside
`autumn-cli`'s code generators and the `include_dir!`-embedded starter apps, which are generated-app
*text*, not compiled code; "fixing" those would corrupt the apps the CLI emits.

The script guards the things clippy cannot report on itself:

- every manifest module exists, carries the `autumn-determinism-gate:` marker,
  and the marker is **immediately followed** by the header;
- **structural header shape**: after stripping comments and whitespace it must
  open exactly `#![cfg_attr(not(test), deny(` and name every required lint, so a
  widened predicate like `all(not(test), any())` — whose deny never compiles — or
  a `not(test)` that lives only in a comment is rejected;
- **anti-spoof, tree-wide**: no inner `#![allow(…)]` / `#![expect(…)]` /
  `#![cfg_attr(…, allow(…))]` anywhere under `crates/autumn-web/src` may re-permit the lint
  or a blanket group containing it, outside a `#[cfg(test)]` scope;
- **per-site allow hygiene**: an `#[allow(clippy::disallowed_methods)]` in a gated
  module must carry a non-empty `reason = "…"` (an empty string fails);
- **reverse manifest**: a marker-carrying file that is not listed is an error;
- **config completeness**: `clippy.toml` still bans all four paths, each with a
  non-empty reason, and still pins `msrv`. Emptying the array would otherwise
  disarm every header at once while the whole tree stayed green;
- **no crate-local `clippy.toml`**: clippy reads the nearest ancestor config and
  stops, so a crate-local file *shadows* the root one entirely — silently
  removing both the ban and the MSRV pin;
- **workspace grandfather present**: without it the array arms every member, CI
  fails on hundreds of out-of-scope sites, and the pressure is to "fix" that by
  emptying the array;
- **feature reachability**: a gated module behind a non-default feature must have
  that feature enabled by an enforcing `ci.yml` clippy lane, or its deny block is
  never compiled.

Run it locally — it needs no toolchain and finishes in about a second:

```bash
./scripts/check-determinism-gate.sh              # self-test, then the real check
./scripts/check-determinism-gate.sh --self-test  # synthetic fixtures only
./scripts/check-determinism-gate.sh --check-only # real tree only
```

Like the panic gate, it self-tests first, so a refactor that quietly defangs the
checker fails immediately rather than years later on a real regression.

### Adding a module to the gate

1. Migrate its production call sites onto the seams (table above).
2. Add the header block verbatim, right after the module's `//!` docs.
3. Add `<path>:<feature>` to `GATED_MODULES` and bump `MODULE_COUNT_FLOOR`.
4. Run `./scripts/check-determinism-gate.sh` and
   `cargo clippy -p autumn-web --all-targets -- -D warnings`.

[issue-1797]: https://github.com/autumn-foundation/autumn/issues/1797

## Fuzzing

Autumn coverage-guides a set of [cargo-fuzz][cargo-fuzz] (libFuzzer) harnesses
over the untrusted request-parsing surface — the code paths that turn raw
bytes off the wire into typed values. The harnesses live in the `fuzz/` crate
at the workspace root and drive framework code through `#[cfg(fuzzing)]` seams
so the fuzzers exercise the real parsers, not stubs.

### Targets

There are six targets, one per parsing surface:

| Target | Surface under test |
|--------|--------------------|
| `idempotency` | idempotency-key header parsing + replay bookkeeping |
| `routing` | path/router matching and extraction |
| `headers` | request header parsing |
| `session` | session cookie decode/verify |
| `body` | request body decoding **and the inbound-mail parsers** |
| `dns` | DNS wire-format parsing for the ACME DNS-01 propagation probe |
| `sandbox` | the `.autumn-plugin` container, the manifest validator, and the NDJSON frames a sandboxed plugin writes |

Each target has a committed seed corpus at `fuzz/corpus/<target>/`.

`sandbox` splits its input on a NUL byte so one entry can carry a binary
container and a text frame; a single-field entry drives all three decoders. Every
byte it sees came out of an artifact the operator explicitly did not audit
(issue #1609), which is why the surface is fuzzed rather than merely
unit-tested — a length field in that container is chosen by the same person who
chose the module.

`body` multiplexes on its first input byte, so one target covers several
parsers: urlencoded form decoding plus `inbound_mail`'s SES/SNS JSON reader, the
RFC 5322 / MIME body parser (including nested `multipart/*`), the address-list
parser, and the Mailgun `multipart/form-data` webhook parser
(`__fuzz::parse_mailgun_form_data`, which drives the boundary splitter and the
quote-aware `Content-Disposition` reader). Adding a parser to `inbound_mail`
therefore means adding a seam in its "Fuzzing seams" block and a discriminant arm
in `fuzz/fuzz_targets/body.rs` — not a new target.

### Running locally

Fuzzing needs a nightly toolchain and `cargo-fuzz`:

```sh
rustup toolchain install nightly
cargo install cargo-fuzz          # once

# Run a single target (Ctrl-C to stop); it seeds from
# fuzz/corpus/<target>/ automatically and writes new coverage-increasing
# inputs back into that directory.
cargo +nightly fuzz run idempotency

# Bound the run the way CI does (per-PR gate = 30s, nightly long-run = 300s):
cargo +nightly fuzz run routing -- -max_total_time=30 -timeout=10

# List all targets
cargo +nightly fuzz list
```

CI runs these two ways (see `.github/workflows/`):

- **`fuzz.yml`** — per-PR crash gate. Every target runs a 30s burst seeded
  from the committed corpus on each push/PR to `trunk`/`trunk-dev`. A crash
  fails the check and uploads the minimized reproducer under
  `fuzz/artifacts/**`.
- **`fuzz-nightly.yml`** — a nightly (03:00 UTC) + on-demand 5-minute-per-target
  long-run whose corpus is persisted across runs (it only grows), so coverage
  compounds over time.

### Crash triage contract

When a fuzzer finds a crash — locally or in CI (download the `fuzz-artifacts-*`
reproducer from the failed run) — the fix is not complete until the crash is
turned into a permanent regression guard:

1. **Reproduce and minimize.** Replay the reproducer and shrink it to the
   smallest input that still triggers the crash:

   ```sh
   cargo +nightly fuzz run <target> fuzz/artifacts/<target>/<crash-file>
   cargo +nightly fuzz tmin <target> fuzz/artifacts/<target>/<crash-file>
   ```

2. **Fix the parser**, not the harness.

3. **Commit the minimized input into the seed corpus.** Add the minimized
   reproducer to `fuzz/corpus/<target>/` and re-minimize the whole corpus so
   the seed set stays lean:

   ```sh
   cargo +nightly fuzz cmin <target>
   ```

   The committed seed makes the per-PR gate replay this exact input forever, so
   the bug can never silently regress.

4. **Extend the [#1611][issue-1611] request-path lint gate for the crash's
   class.** If the crash represents a class of mistake the lint could catch
   (e.g. an un-bounded allocation from a length field, an un-validated
   percent-decode), add or extend the corresponding #1611 lint so the pattern
   is rejected at the source level, not just caught at runtime. If the class is
   already covered, note the existing lint in the PR.

### New request-path modules

Any new #1611 request-path module — anything that parses untrusted bytes into
typed values on the request hot path — must ship with either:

- a **fuzz target** in `fuzz/` covering its parser (add a `fuzz_targets/<name>.rs`
  binary, a `fuzz/corpus/<name>/` seed dir, and the target name to the matrices
  in `fuzz.yml` and `fuzz-nightly.yml` and to the table above), **or**
- a **documented exemption** in the PR explaining why the module is not on the
  untrusted-input path (e.g. it only ever sees framework-internal, already-typed
  values).

Reviewers should treat a new request-path parser with neither as incomplete.

[cargo-fuzz]: https://github.com/rust-fuzz/cargo-fuzz
[issue-1611]: https://github.com/autumn-foundation/autumn/issues/1611

## Supply chain (cargo-deny)

The `supply-chain` CI job (`.github/workflows/ci.yml`) checks the dependency
tree with a pinned cargo-deny (0.20.2) against two configs: the checked-in
`deny.toml` (the default + Postgres + additive CI feature graph) and
`deny-sqlite.toml` (the mutually-exclusive sqlite backend graph). The two
configs share the same advisories/licenses/sources policy — keep them in sync —
and differ only in their `[graph]` features. Licenses (allow-list, including
dev- and build-dependency licenses) and sources (crate registries) run directly;
all of it is **blocking**, so a PR that introduces a new advisory, an un-allowed
license, or an unknown source registry fails CI. The step-by-step for triaging a
failing advisory (prefer a minimal fix; document an ignore with a reason and a
review-by date only when no fix exists) lives in the header comment of
`deny.toml`.

Advisories go through `scripts/check-advisories.sh` (issue #1600), which the
**Publish Gate** runs too, so a release cannot be tagged while an unwaived
RustSec advisory sits in the tree being published. Run it locally exactly as CI
does:

```bash
./scripts/check-advisories.sh              # workspace, sqlite, generated apps, fuzz, island-flock graphs
./scripts/check-advisories.sh --self-test  # prove the gate still rejects a CVE
```

The third graph is every `autumn new` flavor. The gate generates each one and
audits it with its own shipped `deny.toml`
(`crates/autumn-cli/src/templates/deny.toml.tmpl`). An advisory that the waivers do
not cover fails here, not in a user's first CI run. The gate retries the
advisory-database fetch and **fails closed**. The audits then run `--offline`,
so a failure always names an advisory, not a network error. `--self-test` audits a throwaway crate with
a deliberately injected known-vulnerable dependency and requires the gate to
reject it, then to accept it once — and only once — that id is waived.

**Scope.** The gate covers the shipped root workspace — the default plus
additive Postgres feature graph (`deny.toml`) and the mutually-exclusive sqlite
backend graph (`deny-sqlite.toml`), including dev- and build-dependency
licenses — plus, for advisories only, every `autumn new` flavor, generated
and audited with its own shipped `deny.toml`. It also covers
the repository's separate *excluded* sub-workspaces — `fuzz/` and
`examples/island-flock`, which each declare their own `[workspace]` and are
excluded from the root `Cargo.toml` for their own build reasons (a
nightly/ASAN toolchain and a wasm32-only target, respectively), but are still
real, shipped CI surface: `fuzz` is compiled and run by every `fuzz.yml` job,
and `island-flock`'s compiled wasm/js bundle is committed and served by the
`flock` example. Each has its own narrower `deny.toml`
(`fuzz/deny.toml`, `examples/island-flock/deny.toml` — advisories + sources
only; licenses aren't gated on either yet, see each file's header) audited by
`audit_satellite_graphs` in `scripts/check-advisories.sh`. Triage a failing
satellite check against that satellite's own `deny.toml`, not the root one.
