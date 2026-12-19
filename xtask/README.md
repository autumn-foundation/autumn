# xtask

The Autumn workspace's maintainer task runner. Run it with `cargo xtask`
(an alias in `.cargo/config.toml`) from anywhere in the tree. It is never
published. Why it exists: [ADR 0033](../docs/adr/0033-xtask-for-repo-tooling.md).

```bash
cargo xtask list                      # every lane, docs gate and script
cargo xtask pre-push                  # compile what CI compiles, before you push
cargo xtask ci lint                   # CI's `lint` job, the same commands
cargo xtask ci lint --shard gates     # one of the CI jobs it is split into
cargo xtask check docs-links          # a docs gate ported to Rust
cargo xtask check msrv                # scripts/check-msrv.sh
cargo xtask script update-changelog   # any script under scripts/
cargo xtask runner free-disk          # CI only: free the runner disk
cargo xtask nextest archive           # the test archives the CI shards run from
```

## Lanes

A lane is an ordered list of steps, defined in [`src/lanes.rs`](src/lanes.rs).

| Lane | Run with | Used by |
| --- | --- | --- |
| `lint` | `cargo xtask ci lint` | `ci.yml` `lint-shard` jobs (one per shard), `toolchain-drift.yml` |
| `pre-push` | `cargo xtask pre-push` | you, before pushing; `scripts/pre-push-check.sh` |

Options for both:

- `--list`: the step names, and each step's shard.
- `--only <step>` / `--skip <step>` (repeatable), `--from <step>`. An unknown
  step name is an error, never a silent no-op.
- `--shard <shard>`: the steps one CI job runs. CI runs the `lint` lane as a
  matrix of its shards, side by side. Every `lint` step names a shard, and a
  test checks that ci.yml's matrix lists every shard: the panic and determinism
  gates trust the lane's clippy commands only while it does. An unknown shard
  is an error.
- `--dry-run`: print the commands.
- `--keep-going` / `--fail-fast`: `lint` keeps going by default so one CI run
  reports every break; `pre-push` stops at the first.

Under GitHub Actions each step's log is a collapsible group, a failed step is
an error annotation, and a summary table goes to the job summary.

## CI host steps

A workflow step with logic is a command here, not a `run: |` script.

| Command | Source | Used by |
| --- | --- | --- |
| `cargo xtask runner free-disk [--light]` | [`src/host.rs`](src/host.rs) | every heavy job. Linux and macOS. It refuses to run outside CI. `--light` keeps the tool cache and the Docker images. |
| `cargo xtask nextest archive [--trybuild]` | [`src/host.rs`](src/host.rs) | `ci.yml` `test-build` and `test-archive` |
| `cargo xtask release package --target <triple>` | [`src/release.rs`](src/release.rs) | `cli-release.yml`: one archive and its checksum for each target |
| `cargo xtask runner pg-client-16` | [`src/host.rs`](src/host.rs) | `ci.yml` `test-docker`, `generator-conformance.yml` `scaffold-postgres`: put the `PostgreSQL` 16 client first on `PATH` |
| `cargo xtask runner disk-usage` | [`src/host.rs`](src/host.rs) | `generator-conformance.yml` `compile-and-serve`: the free disk and the size of the shared target dir |
| `cargo xtask runner client-tools [--postgres]` | [`src/host.rs`](src/host.rs) | `ci.yml`: install the ssh client, and with `--postgres` the `PostgreSQL` client tools, when they are not on `PATH` |
| `cargo xtask runner ledger-plan-server` | [`src/host.rs`](src/host.rs) | `ci.yml` `test-docker`: start the `ledger-plan` Postgres container on port 55432 and wait for it |
| `cargo xtask conformance run --test <target> <filter> -- --ignored --exact` | [`src/conformance.rs`](src/conformance.rs) | every gate of `generator-conformance.yml`. It fails when no test passed (#2538). |
| `cargo xtask conformance prefetch-totp` | [`src/conformance.rs`](src/conformance.rs) | `generator-conformance.yml` `app-variant-conformance`, the `totp` leg |
| `cargo xtask feature-lane <lane>` | [`src/feature_lanes.rs`](src/feature_lanes.rs) | `ci.yml` `test-features`: the suites of one leg. A suite with a pass-count check fails when its filter matches no test. |
| `cargo xtask docker-sweep` | [`src/docker_sweep.rs`](src/docker_sweep.rs) | `ci.yml` `test-docker`: every Docker and testcontainer suite, with the pass-count checks |
| `cargo xtask ledger-gate` | [`src/docker_sweep.rs`](src/docker_sweep.rs) | `ci.yml` `test-docker`: check that every captured query has a Ledger profile |
| `cargo xtask coverage <lane>` | [`src/coverage.rs`](src/coverage.rs) | `ci.yml` `coverage`: the instrumented legs of one lane, with the pass-count checks, then `lcov.info` |
| `cargo xtask journey <phase>` | [`src/journey/`](src/journey/mod.rs) | `ci.yml` `windows-tier1`: one step of the Windows Tier 1 journey, e.g. `daemon`. The phases run in order and share paths through `GITHUB_ENV`. |
| `cargo xtask sqlite <suite>` | [`src/sqlite_runtime.rs`](src/sqlite_runtime.rs) | `ci.yml` `sqlite-runtime` and `sqlite-fleet-windows`: one scripted step, with its pass-count checks. `sqlite-only` runs clippy on the `SQLITE_ONLY_FEATURES` graph and refuses a Postgres crate in its tree. |
| `cargo xtask edge <step>` | [`src/edge.rs`](src/edge.rs) | `ci.yml` `edge-conformance`: one step, e.g. `workerd`. It builds the capsule with `autumn build`, serves it with `autumn edge serve`, and runs `autumn edge bundle` in workerd through wrangler. Needs `openssl` and `npx`. |

A job that compiles nothing keeps its steps in YAML: the `test` and
`trybuild` shards run from an archive, and the gate jobs only read `needs`.
A `cargo xtask` call there would add a compile to each of them.

`release.yml` keeps its steps in YAML too. It runs from `workflow_run` with
`contents: write`, and it checks out no code by design.

## Docs gates

The `scripts/check-docs-*.sh` gates are being ported to
[`src/docs/`](src/docs/), onto one shared model of the markdown corpus:

- [`corpus.rs`](src/docs/corpus.rs): the tracked `*.md` files and how they
  are decoded.
- [`markdown.rs`](src/docs/markdown.rs): live prose (fences, comments and
  code spans removed), heading anchors and link destinations.
- One module per gate: [`links.rs`](src/docs/links.rs),
  [`guide_index.rs`](src/docs/guide_index.rs),
  [`aliases.rs`](src/docs/aliases.rs),
  [`routes.rs`](src/docs/routes.rs) and
  [`paths.rs`](src/docs/paths.rs),
  [`crate_imports.rs`](src/docs/crate_imports.rs) and
  [`dep_pins.rs`](src/docs/dep_pins.rs) (the last three new here, not
  ports). The guide-index gate reads
  links inside block quotes, list items and raw HTML, so it carries a finer,
  character-indexed model of its own in `src/docs/guide_index/`.

`cargo xtask check <name>` runs a ported gate first and falls back to
`scripts/check-<name>.sh`, so CI and docs call a gate the same way before and
after it is ported. `cargo xtask docs <name> --root <dir>` runs one over
another checkout. A gate that can say what it reads answers `--corpus` (the
pages, one per line, which `scripts/check-docs-scope.sh` compares across
gates) and `--list` (the truth set it checks against).

To port a gate:

1. Add `src/docs/<name>.rs` and an entry in `GATES` (`src/docs/mod.rs`),
   building on `corpus` and `markdown` rather than re-parsing.
2. Carry every case of the script's `--self-test` over as a `#[test]`.
3. Show the port and the script agree: the same report on the tree, and on
   mutated copies of the corpus, defect by defect.
4. In the same change, delete the script and point its CI step at
   `cargo xtask check <name>`. A test fails while both exist.

## Adding a check

- **A lint check:** add a step to `lint()` in `src/lanes.rs`, with a comment
  saying why. ci.yml does not change.
- **A CI clippy lane:** write the command as one string literal on one line,
  with `-p autumn-web`, a quoted `--features "…"` list and `-D warnings`.
  `scripts/check-panic-gate.sh` and `scripts/check-determinism-gate.sh` read
  those lines to prove each gated module is linted with its feature on. Do not
  write such a command anywhere else in that file; a test fails if you do.
- **A script:** put it in `scripts/` with a header comment. `cargo xtask
  list` picks it up and shows the header's first sentence.

## Dependencies

`anyhow`, `clap` and `regex` on default features, all already in the build
through other crates, and [`smop`](https://crates.io/crates/smop) with only its
`sh` and `fs` modules (`default-features = false`), which adds smop itself and
nothing else: `sh` has no dependencies and `fs` needs only `tempfile`.

- `smop::sh` runs every lane step and script: `sh::cargo()` is the cargo that
  launched xtask, and a failure names its exit code and command line.
- `smop::fs` writes the job summary and gives the tests their temp dirs.

xtask is a workspace member, so whatever features it enables are unified into
every `cargo build --workspace`. Never add autumn-web, diesel or sqlx.

## Windows

Lanes, `cargo` steps and the docs gates run natively (the docs gates need
`git` on `PATH`). Steps that call a `scripts/*.sh` need
`bash` on `PATH` (Git for Windows provides it); `*.py` scripts run under
`python`.
