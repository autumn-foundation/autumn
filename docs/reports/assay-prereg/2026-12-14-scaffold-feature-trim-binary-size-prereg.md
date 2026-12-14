# Pre-registration: does trimming unused default features shrink an Autumn app's release binary by ≥ 20%?

Written 2026-12-14, before any apparatus build or measurement. The only
number known when this was written is the one recorded in the project's
perf notes on 2026-12-08: the hello example's release binary is about 45 MB.
No build of any arm below has been run.

## Question

The default `autumn new` web scaffold depends on `autumn-web` with every
default feature on: 39 entries today (`maud` … `repository-position`),
including ADR 0027's sixteen compile-gate modules, four widget packs, `jwt`,
`push`, `cluster`, `axum-ws`, `custom-domains` (`psl`), `plugin-conformance`
and `runtime-config`. ADR 0027 gated those modules to cut build time; nobody
has measured what they cost in the binary an app ships.

On `examples/hello` (trunk-dev `a08fb95`), does building against
`autumn-web` with `default-features = false` and only the web stack the
scaffold wires (arm **B**: `maud`, `htmx`, `tailwind`, `db`, `postgres`,
`flash`, `error-reporting`) cut the **stripped release binary size** by at
least 20% against the same app with default features (arm **A**, control)?

A reference arm **C** (`autumn new --daemon` without bundled Postgres:
`maud`, `htmx`, `tailwind`, `error-reporting`, no `db`) is built to bound how
much of the binary is the database stack. C does not gate the verdict.

## Decision fed

Decider: Mark (standing rule: keep core lean, everything optional behind a
plugin, CLI or feature flag). The decision is whether the default web
scaffold should emit `default-features = false` with an explicit short list,
as `--api` and `--daemon` already do (`crates/autumn-cli/src/new.rs`
`API_FEATURES`, `DAEMON_NO_DB_FEATURES`), or whether `autumn-web`'s own
default list should shrink.

- Yes (pursue): a production PR to change the web scaffold's feature list
  (and a migration note telling apps how to opt back in) is worth writing;
  the size cost of "everything on by default" is real.
- No (kill): the linker already drops what hello never calls; feature
  trimming is a build-time question only (ADR 0027), not a shipped-size
  one, and nobody should open a scaffold PR on size grounds.

## Prior art read before writing this

- ADR 0027 (`docs/adr/0027-compile-gate-features.md`) measured build time
  and LLVM IR per module (`psl` = 12% of `autumn-web` IR), not binary size.
  "A default build does not change" is its stated consequence.
- No issue or PR in the repo measures binary size by feature (searched
  issues and PRs for "binary size"; the hits are unrelated).
- General Rust knowledge, not evidence for this app: `--gc-sections` drops
  unreferenced functions, so a gated module costs bytes only if something
  hello links reaches it. Autumn's `AppBuilder` wires many subsystems at boot
  (config sections, actuator, routes for jobs, flags, SLO), so reachability
  is plausible but unproven. That is the riskiest assumption below.

## Lines (fixed now, do not move)

Measured on the stripped binary (`strip --strip-all` of the cargo output).

- **Pursue:** size(B) ≤ 0.80 × size(A) (cut ≥ 20%).
- **Kill:** size(B) > 0.90 × size(A) (cut < 10%).
- **Undetermined:** cut from 10% to < 20%.
- Reported but not gating: the unstripped size cargo writes, the `.text`
  section size (`size -A`), and the wall time of each clean release build
  of `autumn-web` + hello (one run, not a build-time verdict).

## Riskiest assumption, tested first

That the default-on modules are reachable from a minimal app at all. If the
linker already discards them, B ≈ A and the idea dies. The first two builds
are A and B; C is built only after.

## Conditions

- Cloud box, 4 vCPU, 15 GB RAM, x86_64-unknown-linux-gnu, `rustc` 1.97.0.
- Cargo's default `release` profile (the scaffold sets no release profile,
  and neither does the workspace): opt-level 3, no LTO, 16 codegen units,
  debuginfo off.
- Each arm is its own scratch workspace outside the repo (so features never
  unify between arms), a copy of `examples/hello/src/main.rs`, a path dep on
  this checkout's `crates/autumn-web`, and a copy of the repo's
  `Cargo.lock` so every dependency resolves to the same version. One shared
  `CARGO_TARGET_DIR`.
- `cargo build --release`. Sizes are deterministic for a fixed toolchain and
  lockfile, so one build per arm; A is built a second time (after B) to
  check that its size repeats byte for byte. A mismatch is reported and
  voids the size comparison until explained.
- Every arm must also start and answer `GET /hello` with 200 (hello needs
  no database at runtime). A build that compiles but cannot serve is a
  failed arm, reported as such.

## Time box and budget

This run (one working session, about four hours). No spend. Containment:
scratch directories under `/tmp`, nothing in the shipped tree changes; the
only committed files are this pre-registration and the report.
