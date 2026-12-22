# Pre-registration: does `strip = "symbols"` in an app's release profile keep panic sites readable?

Written 2026-12-21, before any apparatus build or measurement, on trunk-dev
`97b9734`, rustc 1.97.0, Linux x86_64. No build of any arm below has been run.

## Question

The default `autumn new` web scaffold writes no `[profile.release]`, so an
app ships with cargo's release default (`strip = "debuginfo"`): the symbol
table stays in the binary. The 2026-12-14 assay (#4029) saw that table be
about 25% of hello's as-built release binary (45.6 MB as built, 34.0 MB after
`strip --strip-all`). The Tauri scaffolds already write `strip = true`.

The open risk is not size. Autumn names a panic from its backtrace: the
reporting layer captures `std::backtrace::Backtrace` when `RUST_BACKTRACE` is
set, and `autumn logs triage` (and `canary verdict --log-families`) groups
panics by the first frame past the panic machinery (`logs_triage::site`,
#3969). A release build has no DWARF, so that frame's name comes from the
symbol table.

On `examples/hello` with two scratch routes that panic at different places,
built `--release` with JSON logs and `RUST_BACKTRACE=1`:

- Arm **A** (control): the app as the scaffold builds it today (no
  `[profile.release]` override).
- Arm **B**: the same app with `[profile.release] strip = "symbols"`.

Does arm B still give `autumn logs triage` a panic site in the app's own
crate for each route, and keep the two routes' panics in two families, as A
does?

## Decision fed

Decider: Mark. Whether `autumn new` should write `strip = "symbols"` (or
`strip = true`) into the web, `--api` and `--daemon` scaffolds' release
profile, as the Tauri scaffolds do.

- Yes (pursue): a scaffold PR is worth writing; the size win costs nothing
  the framework's own triage tools read.
- No (kill): stripping blinds panic triage; the scaffold keeps the symbol
  table, and any size work goes through features (#4029) or a split-debuginfo
  recipe in the deployment guide instead.

## Prior art read before writing this

- #4029 (`docs/reports/2026-12-14-prospect-scaffold-feature-trim-binary-size.md`):
  symbol table ≈ 25% of hello's as-built binary; named this assay as the next
  candidate and the panic frames as its risk.
- Cargo book, profiles: `strip = "symbols"` strips symbols *and* debuginfo;
  release default since Rust 1.77 is `"debuginfo"` when `debug` is off.
- std backtraces symbolize with the `backtrace`/`gimli` path: DWARF first,
  else the ELF symbol table. General knowledge, not evidence for this app:
  with both gone, frames print as `<unknown>`. Whether anything else in the
  binary (`.dynsym`, the panic message's `location`) still lets triage tell
  two sites apart is the part that is unproven.
- `crates/autumn-cli/src/generate/tauri.rs` writes `strip = true`; no issue or
  PR in the repo assays it (searched issues and PRs for "strip symbols").

## Riskiest assumption, attacked first

That release panic frames survive the strip. The apparatus measures that
before size: if B fails the site test, size is reported but cannot rescue it.

## Lines (fixed now, do not move)

Per arm and run: start the release binary, hit route P1 three times and
route P2 three times, stop it, run `autumn logs triage --log <log>`
(release `autumn` from this tree) and record each panic family's site and
the number of panic families.

- **Pursue:** in all 3 runs of B, both routes' panic families carry a site
  whose crate is `hello`, the two sites differ, and the panic families number
  2; **and** B's as-built file is ≤ 0.80 × A's (cut ≥ 20%).
- **Kill:** in any run of B where A (same run index) names both sites, either
  route's site is missing or outside `hello`, or B folds the two routes into
  one family.
- **Undetermined:** A itself fails to name both sites in any run (then the
  control does not show what B would lose, and the report says what A
  shows); or B keeps the sites but the cut is under 20%.

Conditions: debug off (cargo release default), same toolchain, same tree,
same machine, `RUST_BACKTRACE=1`, JSON log output, nothing else changed
between arms. Sizes are the as-built `target/release/hello` file, no extra
`strip`.

## Control

Arm A, same harness, same requests, same triage binary.

## Time box and budget

This run (one session, about three hours). No spend. Containment: the
panicking routes and the profile change are scratch edits to a copy of
`examples/hello`, never committed; only this pre-registration, the report and
the apparatus scripts under `docs/reports/` are committed.
