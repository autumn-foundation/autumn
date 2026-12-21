# ⛏️ Prospect: does `strip = "symbols"` in an app's release profile keep panic sites readable? (kill: 0 of 6 panic sites vs 6 of 6 line)

Date: 2026-12-21. Tree: trunk-dev `97b9734`, rustc 1.97.0, Linux x86_64
(4 vCPU container). Apparatus: `docs/reports/2026-12-21-prospect-scaffold-strip-symbols/`.

## 🎯 Question

Should `autumn new` write `strip = "symbols"` into the release profile of the
web, `--api` and `--daemon` scaffolds, as the Tauri scaffolds already do? The
size win was known from #4029 (the symbol table is about a quarter of hello's
binary). The open risk was panic triage: Autumn's reporting layer logs a
`std::backtrace::Backtrace` with each handler panic when `RUST_BACKTRACE` is
set, and `autumn logs triage` / `canary verdict --log-families` name each
panic family by the first frame past the panic machinery (#3969). A release
build has no DWARF, so that frame's name can only come from the symbol table.

Decider: Mark.

## ⚖️ Pre-registration

`docs/reports/assay-prereg/2026-12-21-scaffold-strip-symbols-prereg.md`,
commit `33568de` (2026-12-21 09:10 UTC), pushed before the first build
(09:10–09:18 UTC) and the first measurement (09:19 UTC).

- Pursue: all 3 runs of B name a `hello` panic site for both routes, the sites
  differ, 2 panic families; and B's as-built file ≤ 0.80 × A's.
- Kill: in any run of B where A names both sites, either site is missing or
  outside `hello`, or the two routes fold into one family.
- Undetermined: A itself fails to name both sites, or B keeps the sites but
  the cut is under 20%.

## 🔍 Prior art

- #4029 measured the symbol table at about 25% of hello's binary and named
  this assay, with the panic frames as its risk.
- Cargo book: `strip = "symbols"` removes the symbol table and debuginfo;
  the release default since 1.77 is `"debuginfo"` when `debug` is off.
- std symbolizes from DWARF, else the ELF symbol table. Reading predicted
  `<unknown>` frames; the assay was to check whether anything left in the
  binary still lets triage tell two sites apart.
- No issue or PR assays `strip = true` in the Tauri scaffolds.

## 🧪 Apparatus

- `hello-panic-routes.patch`: two scratch routes on `examples/hello`,
  `GET /boom/index/{n}` (index out of bounds) and `GET /boom/parse`
  (`expect` on a failed parse). Never committed to the example.
- `run-arm.sh <hello> <autumn> <out> <run>`: starts the release binary
  (`prod` profile, JSON logs, `RUST_BACKTRACE=1`), panics each route 3 times,
  stops it, runs `autumn logs triage --log`.
- Arm A: `cargo build --release -p hello`. Arm B: the same with
  `CARGO_PROFILE_RELEASE_STRIP=symbols`, which is what a scaffold's
  `[profile.release] strip = "symbols"` sets. Same tree, same toolchain, same
  `autumn` binary for triage.

Stubs list (what the measurement does not cover):

- One app (hello), two panic shapes, async handlers only. No panics in jobs,
  scheduled tasks or plugin code.
- Throwaway config: a fixed signing secret and a `trusted_hosts` entry so
  the `prod` profile boots; no database.
- Linux only. Windows (`.pdb`) and macOS (`dsymutil`) symbolize differently
  and were not measured.
- `split-debuginfo` / shipping symbols beside the binary was not tried.

## 📊 Assay (all runs)

| Arm | Run | `hello` size (as built) | HTTP | Panic families | Site, `/boom/index/{n}` | Site, `/boom/parse` |
| --- | --- | --- | --- | --- | --- | --- |
| A | 1 | 63,049,344 B | 6 × 500 | 2 | `<hello::boom_index as axum::handler::Handler<…>>::call::{closure#0}` | `<hello::boom_parse as axum::handler::Handler<…>>::call::{closure#0}` |
| A | 2 | same file | 6 × 500 | 2 | same | same |
| A | 3 | same file | 6 × 500 | 2 | same | same |
| B | 1 | 34,121,328 B | 6 × 500 | 2 | none | none |
| B | 2 | same file | 6 × 500 | 2 | none | none |
| B | 3 | same file | 6 × 500 | 2 | none | none |

Size: B is 0.541 × A (−45.9%). Every frame of every B backtrace prints as
`<unknown>` (B/run1.log: 56 frames, 1,541 bytes per backtrace field). The
two panic families stay apart in B only because these two panics have
different messages; triage reads no site for either.

## 🏁 Verdict

**Kill.** B named 0 of 6 panic sites in the app's crate (A named 6 of 6), so
the pre-set kill line holds in every run. The size cut (−45.9%, line ≤ −20%)
cannot rescue it: the riskiest assumption failed first.

What this means for the decision: a scaffold that writes
`strip = "symbols"` ships apps whose release panics carry no frame names.
`logs triage` and `canary verdict --log-families` then group panics by
message only, the case #3968 / #3969 were built to get past. The web,
`--api` and `--daemon` scaffolds should keep cargo's default. Nobody digs
this pit again unless something changes how release backtraces are
symbolized (for example a scaffold that ships symbols separately with
`split-debuginfo` and a symbolizer for triage), which would be a new assay.

Not measured, no verdict: the Tauri scaffolds' `strip = true` has the same
effect on their release panics. Desktop apps report panics differently, so
whether that matters there is a separate question.

## Side observation (no verdict)

With `RUST_BACKTRACE=1`, each handler panic in arm A wrote about 1.9 MB of
log: the reporting event's `backtrace` field held about 963 KB (6 events,
5,777,832 bytes of JSON lines), and the default panic hook printed about as
much again to stderr (5,771,898 bytes outside the JSON lines). The frame
names are long because each async handler frame spells out the full
`Handler<…>` and tower future types. A panic loop in production with
backtraces on would cost log volume on that scale. Candidate question for a
later run: does a capped or demangled-short backtrace keep `panic_site`
intact at a fraction of the bytes?

## 🔬 Reproduce

```sh
git apply docs/reports/2026-12-21-prospect-scaffold-strip-symbols/hello-panic-routes.patch
cargo build --release -p hello -p autumn-cli --bin hello --bin autumn
cp target/release/hello /tmp/hello-A
CARGO_PROFILE_RELEASE_STRIP=symbols cargo build --release -p hello --bin hello
cp target/release/hello /tmp/hello-B
D=docs/reports/2026-12-21-prospect-scaffold-strip-symbols
for r in 1 2 3; do
  "$D/run-arm.sh" /tmp/hello-A target/release/autumn /tmp/assay/A "$r"
  "$D/run-arm.sh" /tmp/hello-B target/release/autumn /tmp/assay/B "$r"
done
grep -h '^     at ' /tmp/assay/*/run*.triage.txt
git checkout examples/hello/src/main.rs
```

The committed `A/` and `B/` directories hold every run's triage output and
B's first raw log. A's raw logs (11.6 MB each) are not committed.
