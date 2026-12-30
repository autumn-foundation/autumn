# Dev-Loop Latency Budget

Autumn's product promise is that the edit–refresh loop feels **boringly fast**.
This document defines the accepted latency budget for every change class that
`autumn dev` handles, explains how to measure it, and describes the gates that
prevent regressions from shipping undetected.

> **Quick comparison:** Rails and Phoenix developers expect saves to show up in
> under a second for non-code changes and within a few seconds for compiled
> code. Autumn can't hide Rust compile times, but it publishes budgets per
> change class so contributors can see exactly where the framework stands
> and contributors can tell immediately when a change makes things worse.

---

## Budget Matrix

All timings are **end-to-end wall-clock milliseconds** from the moment a file is
saved on disk to the moment a successful, observable result is confirmed in the
browser (refreshed stylesheet, updated route response, or successful HTTP reply
after a server restart). Process-restart log lines are not sufficient — the
budget covers what the user can actually see.

| Change class | p50 ms | p95 ms | max ms | Notes |
|---|---:|---:|---:|---|
| Initial dev boot to first route | 10 000 | 20 000 | 40 000 | The app is already built. The first clean compile has [its own budget](#cold-start-onboarding-budget) |
| Rust route edit — `examples/hello` (no DB) | 3 000 | **5 000** | 10 000 | Warm incremental compile |
| Rust route edit — database-backed example | 5 000 | **10 000** | 20 000 | Warm incremental compile + Diesel |
| CSS/Tailwind edit to refreshed stylesheet | 500 | **1 000** | 2 000 | Tailwind rebuild only, no Rust compile |
| Static asset edit to browser reload | 300 | **1 000** | 2 000 | File-copy + SSE push, no compile |
| Config edit (`autumn.toml`) to restarted server | 3 000 | 8 000 | 15 000 | Process restart; no Rust recompile |
| Custom `dev.watch_dirs` edit to restarted server | 3 000 | 8 000 | 15 000 | Same as config edit |
| Markup edit in a UI crate to reloaded preview | 1 500 | **3 000** | 6 000 | `autumn dev --ui`: builds the UI crate only (autumn-ui and maud). See [UI Preview](ui-preview.md) |

**Bolded p95 values** are the targets of the success metric.

`autumn dev-loop-bench --fail-on-regression` checks the p95 and max of each
class that it measures. It does not check p50. One run measures six classes: the
initial boot, the Rust route edit of the example, and the CSS, static asset,
config and watch-dir edits. The weekly CI job uses `examples/hello`, so it does
not gate the database-backed route edit. No run measures the UI crate markup
edit, so nothing gates its budget.

A class with no samples is `NOT MEASURED`. It never passes, and it fails the
gate.

### Regression allowance

Any release that **exceeds the absolute budgets above**, or **regresses an
accepted baseline by more than 20%** before the absolute budgets are met, must
either fail the documented gate or carry an explicit release-note exception.

---

## Cold-Start Onboarding Budget

The budget matrix above measures the **warm incremental** loop — the experience
of a developer already working in a built project. A brand-new user has a
different, decisive first experience: `autumn new my-app` → `autumn dev` → a page
in the browser, which includes Rust's **first clean compile**. That cold-start
journey is the single biggest onboarding DX tax versus Rails/Django/Phoenix, so
it gets its own budget and gate (issue #977).

| Change class | p50 ms | p95 ms | max ms | Gate |
|---|---:|---:|---:|---|
| Cold start (`autumn new` → first 200, no-DB) | 80 000 | **100 000** | 120 000 | **Gated** |
| Cold start (`autumn new` → first 200, database-backed) | 120 000 | 180 000 | 300 000 | Informational |

**Success metric:** p95 cold start for the no-DB `hello` shape ≤ **100 s** on
the CI reference runner. Autumn's stated goal is still "time-from-`cargo new`
to first served route < 60 s"; the gate above is the realistic ceiling for
today's code, not the goal. See [Cold-start budget history](#cold-start-budget-history)
for why the two differ and what still needs to happen to close the gap.

The **automated** weekly gate checks the **absolute budget** above (it fails when
`all_passed` is `false`), exactly mirroring the warm `dev-loop-latency.yml` model.
The first scheduled run records the baseline number in its uploaded report
artifact; the **> 20%-over-baseline** allowance — used while a runner is still
above the absolute budget — is the same documented **release-checklist policy**
as the warm loop (see [Regression allowance](#regression-allowance)), not a
separately automated check. The database-backed shape is **informational** in
this slice and never fails the gate.

### Cold-start methodology

`autumn dev-loop-bench --cold-start` measures a first clean compile, not a warm
build cache. One untimed preparation step runs before the samples (see
[Running the cold-start benchmark](#running-the-cold-start-benchmark)), so the
pinned toolchain is installed and the crates are downloaded before the clock
starts. Each sample then:

1. Scaffolds a **throwaway project** in a fresh temp directory (`autumn new`).
   The no-DB `hello` shape uses the daemon starter; the database-backed shape
   (`--include-db`) uses the **bundled managed-Postgres** starter, so the app
   self-provisions a real Postgres (via `postgresql_embedded`), runs migrations,
   and connects before serving — no external database service required. The clock
   starts just before scaffolding, so a sample covers scaffold, first clean
   compile, boot and first `200`. It does not cover the downloads of the
   preparation step.
2. Repoints the project's `autumn-web` dependency at the repository's local
   source via `[patch.crates-io]`, so the number reflects the code in the repo
   rather than a possibly-unpublished crates.io release — still a genuine clean
   compile.
3. Runs `cargo build` into the project's **own, empty `target/`** (any inherited
   `CARGO_TARGET_DIR` is removed), so the workspace's warm cache is never reused
   — this is the first clean compile.
4. Reserves a **free ephemeral port** for the sample (override with
   `AUTUMN_BENCH_PORT`), starts the built binary — pinning host/port via the
   highest-precedence `AUTUMN_SERVER__HOST`/`AUTUMN_SERVER__PORT` env vars and
   discarding its logs — and polls `http://127.0.0.1:<port>/` until the first
   HTTP `200`. A fresh port per sample avoids colliding with a lingering
   `TIME_WAIT` socket from the previous sample.
5. Records `duration = first_200 − scaffold_start`, repeats `--runs` times, and
   computes p50/p95/max.

The cold-start report carries the **same environment metadata** as the warm
report (`timestamp_utc`, `runner_os`, `cpu_count`, `cpu_model`, `rust_version`,
`autumn_version`) and, like
it, never includes local absolute paths, usernames, or secrets.

### Running the cold-start benchmark

```bash
# Print the cold-start budget table (no build, no server):
autumn dev-loop-bench --cold-start --dry-run

# Measure the gated no-DB hello shape and write a JSON report:
AUTUMN_BENCH_TIMESTAMP=$(date -u +%Y-%m-%dT%H:%M:%SZ) \
AUTUMN_BENCH_RUST_VERSION="$(rustc --version)" \
autumn dev-loop-bench --cold-start \
  --output cold-start-report.json --fail-on-regression

# Also measure the database-backed shape (informational; needs Postgres):
autumn dev-loop-bench --cold-start --include-db
```

Before the samples of each shape, the driver does one preparation step. It
runs `cargo fetch` in a throwaway scaffold. That installs the toolchain that
the scaffold pins, updates the index and downloads the crates. It compiles
nothing, so each sample still builds from cold. The report shows the time of
the `hello` shape's step as `prepare_ms`. With `--include-db`, the time of
the database shape's step goes to stderr only. The preparation is not in the
samples, because it is network time and not build time. A new user pays it
once, on the first build: the crate downloads, and the toolchain install
when the pinned toolchain is missing.

Two pieces of network work stay in each sample. A scaffold has no lockfile,
so each timed build resolves again and checks the index entry of each crate.
A sample of the database-backed shape also downloads the Postgres archive:
a build script fetches it, and `cargo fetch` runs no build script.

`rust_version` in a cold-start report is the compiler that the scaffold
selects. `AUTUMN_BENCH_RUST_VERSION` is the fallback when that probe fails.

The driver sets `CARGO_INCREMENTAL=0` for the timed build. The `[patch]`
makes `autumn-web` a path dependency, which Cargo builds in incremental mode
by default. With the variable, Cargo builds it the way it builds a registry
dependency: without incremental mode. The variable also applies to the app
crate. A new user's first build compiles the app crate in incremental mode.

### Cold-start budget history

The `Cold-Start Onboarding Gate` began at p95 60s / max 90s. It
failed every scheduled run from 2026-06-29 through at least 2026-09-14. The root
cause: `autumn-macros` had no `[features]` section. A no-DB
app compiled the full `db` codegen (`model.rs` and `repository.rs`, about 40k
lines), even though it could not reach either macro.

Two fixes followed:

1. `autumn-macros` now has a `db` feature. `autumn-web` takes the crate with
   `default-features = false` and forwards its own `db` feature. A no-DB app
   now skips the gated codegen. Measured: `autumn-macros`'s own compile time
   drops from about 83.65s to about 5.3s.
2. The no-DB daemon starter (`autumn new --daemon`) no longer enables
   `cache-moka` or `http-client` by default. The bare `hello` shape has no
   cache and makes no outbound HTTP call, so both features were dead weight.
   Dropping `http-client` also drops `reqwest` and its TLS stack from the
   build.

A later change gated 16 more modules of `autumn-web` behind default-on
features (ADR 0027). The daemon starter turns them off, and `psl` leaves its
build. A default build does not change. On one 4 vCPU box a cold `hello`
build fell from 118 s to 101 s.

An earlier change had raised the budget to p95 130 s / max 160 s. The scheduled
CI runs after ADR 0027 measured 89-104 s. The budget then became p95 125 s /
max 150 s. The gate checks p95 and max only, and with 3 runs p95 is the slowest
sample. p95 is about 20% above the slowest sample seen.

ADR 0045 cut the LLVM IR of `autumn-web` for the daemon starter by 13.4%:

1. Config is read through one serde deserializer (`config::value_de`).
   Before, `toml::from_str` made one `Deserialize` copy of each config struct
   for each toml access type, and the schema walk made one more.
2. The `cluster` module has a default-on feature. The daemon starter turns
   it off.

On one 4 vCPU box, `autumn-web` alone built 5% faster (median of 4). The
cold `hello` build fell by about 2% (median of 5). That is less than the
run-to-run noise there. Backend work (LLVM) runs on all cores, and
the front end does not, so fewer IR lines give a smaller time gain.

ADR 0046 cut the cold `hello` build on one 4 vCPU box from 81.5 s to 71.4 s
(medians of 5 interleaved samples):

1. The panic-catch layer has its own feature, `error-reporting`. The daemon
   starter names it, and does not compile failure capture (the `capsule`
   module, 6.5% of `autumn-web`).
2. The two largest macro analysers moved from `autumn-macros` to the
   `autumn-macros-support` library. `autumn-web` waits for the proc-macro
   crate, and Cargo starts that crate late.
3. The unused `tokio-cron-scheduler` dependency is gone.
4. A new app builds its dependencies with no debug info.

The same ADR changed the gate. In each of the last three scheduled runs, the
first sample was the slowest, by 6-12 s. The probable cause is that the first
`cargo` call in a scaffold installs a toolchain and downloads crates. That
work is now a preparation step before the samples.

The build has three phases on four cores. Dependencies take about 36 s and
use all cores. `autumn-web` then takes about 32 s, mostly on one core. The
app takes 2.5 s. One second less in `autumn-web` saves one second. One
unit-second less in a dependency saves a quarter of a second.

Two CI runs of 5 samples on that tree measured 50.4-52.8 s on one runner
and 75.8-76.9 s on another. The last scheduled run before it measured
101.2 s, 89.3 s and 90.0 s. The budget is now p95 100 s / max 120 s: p95 is
30% above the slowest of the ten samples.

ADR 0049 cut the cold `hello` build on the test box from 74.3 s to 71.6 s
(medians of 6 interleaved pairs, in a later and slower session than the
ADR 0046 samples):

1. The config reader compiles less code for each config type. With step 2,
   `autumn-web` has 13% less LLVM IR.
2. Three more default-on features: `plugin-conformance`, `runtime-config`
   and `axum-ws`. The daemon starter turns them off, and does not compile
   the WebSocket stack.

The report now has `cpu_count` and `cpu_model`, so a run shows which CPU
made its samples. Manual CI runs of 5 samples on that tree measured
58.0-60.9 s on an `AMD EPYC 9V74` runner and 76.2-78.0 s on an
`AMD EPYC 7763` runner. Two runs on trunk, on the same base commit, measured
62.0-65.0 s and 64.4-66.9 s. The trunk report has no CPU field. The
50.4-52.8 s group of the ADR 0046 runs did not appear again, and its CPU is
not known. The budget did not change.

The original 60 s / 90 s target is 1 s away on the `AMD EPYC 9V74` runner
(p95 60.9 s). The `AMD EPYC 7763` runner needs about 18 s more (p95 78.0 s). To meet it on each runner, the build needs less code in
`autumn-web` and a shorter single-core phase: a split of `autumn-web` into
crates that compile in parallel (issue #2795, ADR 0049 "Roadmap"). The work
of today's build packs into about 45 s on four cores of the test box at
best.

---

## Validated Examples

Measurements are taken against at least two example projects to cover the two
main development paths:

| Path | Example | Prerequisites |
|---|---|---|
| No-database | `examples/hello` | Rust toolchain, `cargo` |
| Database-backed | `examples/todo-app` | Rust toolchain, `cargo`, running PostgreSQL |

Run the benchmark from a checkout of this repository. The CSS class needs the
Tailwind CLI, so run `autumn setup` once. The benchmark starts `autumn dev` on a
free port by itself.

### Running `examples/hello` (no database)

```bash
# From the workspace root
autumn setup
autumn dev-loop-bench --example examples/hello --runs 5
```

### Running `examples/todo-app` (database-backed)

```bash
# Start a local Postgres instance
docker compose -f examples/todo-app/docker-compose.yml up -d
# From the workspace root. `autumn dev` applies the migrations.
autumn dev-loop-bench --example examples/todo-app --runs 5
```

---

## Measurement Methodology

`autumn dev-loop-bench` measures **user-visible end-to-end latency**, not
internal watcher events or process-restart log timestamps.

First the tool copies the example to a temporary directory and builds it there,
untimed. The copy uses the local `autumn-web` and the workspace's `Cargo.lock`.
It also gets the files that the edits need, such as a Tailwind input. The tool
edits the copy only, never your working tree. Then, for each edit:

1. Waits until `autumn dev` has sent no reload for 1.5 seconds, so a late
   reload from the last edit does not count for this one.
2. Records a **save timestamp** immediately before writing the file change.
3. Polls at 50 ms intervals until the live-reload endpoint reports a new
   version and the page or asset shows the edit. The limit is 2× the `max_ms`
   budget.
4. Records an **observe timestamp**.
5. `duration = observe_timestamp − save_timestamp`
6. Repeats `--runs` times (default 5) and computes p50, p95, and max.

An error or a timeout in any run makes the class `NOT MEASURED`. The report
gives the reason, and the other classes are still measured.

`autumn dev` waits 500 ms after a save for more file events, so no edit is
faster than that. An open browser tab polls the live-reload endpoint every
700 ms, so it can reload up to 700 ms after the measured time.

The builds are incremental (`CARGO_INCREMENTAL=1`), as on a developer's
machine. CI turns incremental builds off by default.

**What counts as "observable":**

| Change class | Observable result |
|---|---|
| Rust route edit | New reload version, and the HTTP 200 response body contains the changed text |
| CSS/Tailwind edit | New reload version, and the stylesheet contains the new rule |
| Static asset edit | New reload version, and the asset has the new content |
| Config/watch_dirs edit | New reload version, which `autumn dev` sends after the old process stops, then HTTP 200 |
| UI crate markup edit | Not measured yet |
| Initial boot | First HTTP 200 on the example's page |

---

## Environment Metadata

Every report includes enough metadata to interpret variance without leaking
local paths or secrets:

| Field | Description |
|---|---|
| `timestamp_utc` | ISO 8601 UTC timestamp of the measurement run |
| `runner_os` | Operating system identifier (`linux`, `macos`, `windows`) |
| `cpu_count` | Logical CPU cores that the benchmark can use (latency and cold-start reports) |
| `cpu_model` | CPU model name. Only Linux on x86 gives one. Two runners of one kind can have different CPUs |
| `rust_version` | `rustc` version used for the compile steps |
| `autumn_version` | `autumn-web` crate version |
| `example_name` | Which example was benchmarked |

Local absolute paths, usernames, and environment variables are **never
included** in the report output.

---

## Running the Benchmark

### Print the budget table (no server required)

```bash
autumn dev-loop-bench --dry-run
```

### Measure against `examples/hello`

```bash
autumn dev-loop-bench --example examples/hello --runs 5
```

### Write a machine-readable report

```bash
AUTUMN_BENCH_TIMESTAMP=$(date -u +%Y-%m-%dT%H:%M:%SZ) \
AUTUMN_BENCH_RUST_VERSION=$(rustc --version) \
autumn dev-loop-bench \
  --example examples/hello \
  --runs 5 \
  --output dev-loop-report.json
```

### Emit JSON to stdout

```bash
autumn dev-loop-bench --json
```

### Fail CI on regression

```bash
autumn dev-loop-bench --fail-on-regression
# exits 1 if any change class exceeds its budget or is NOT MEASURED
```

---

## Report Format

### Human-readable summary (default)

```
Autumn dev-loop latency report — 2026-05-26T12:00:00Z
Runner: linux  Rust: 1.88.0  autumn-web: 0.5.0
Example: examples/hello

Change class                                        p50 ms   p95 ms   max ms  Status
-------------------------------------------------------------------------------------------
Initial dev boot to first route                      8 234   14 102   22 450  PASS
Rust route edit (examples/hello, no-DB)              1 823    3 991    7 234  PASS
CSS/Tailwind edit to refreshed stylesheet              342      712    1 101  PASS
Static asset edit to browser reload                    198      432      890  PASS
Config edit (autumn.toml) to restarted server        2 341    5 102    9 234  PASS
Custom watch_dirs edit to restarted server           2 234    4 891    8 992  PASS

Overall: PASS
```

### Machine-readable JSON

The `--output` flag writes a JSON file suitable for archiving as release
evidence. Example structure:

```json
{
  "timestamp_utc": "2026-05-26T12:00:00Z",
  "runner_os": "linux",
  "cpu_count": 4,
  "cpu_model": "AMD EPYC 7763 64-Core Processor",
  "rust_version": "rustc 1.88.0 (stable)",
  "autumn_version": "0.5.0",
  "example_name": "examples/hello",
  "all_passed": true,
  "results": [
    {
      "change_class": "css_tailwind",
      "journey_name": "CSS/Tailwind edit to refreshed stylesheet",
      "stats": {
        "p50_ms": 342,
        "p95_ms": 712,
        "max_ms": 1101,
        "sample_count": 5
      },
      "budget": {
        "p50_ms": 500,
        "p95_ms": 1000,
        "max_ms": 2000
      },
      "passed": true,
      "p95_exceeded": false,
      "max_exceeded": false,
      "p95_overage_pct": 0.0,
      "diagnosis": "",
      "next_action": ""
    }
  ]
}
```

---

## Regression Diagnostics

When a change class exceeds its budget the report names the failing user
journey, diagnoses what exceeded the limit, and proposes a concrete next
action. Example failing row:

```
CSS/Tailwind edit to refreshed stylesheet  1 234  1 450  2 100  FAIL
  ↳ Journey 'CSS/Tailwind edit to refreshed stylesheet' regressed:
      p95 1450ms exceeds budget 1000ms (45% over).
  ↳ Next: Check for new CSS plugins or a slow Tailwind config glob.
          Run `autumn dev` manually and time the Tailwind step in the log.
```

### Diagnostic actions by change class

| Change class | Typical causes | Next action |
|---|---|---|
| CSS/Tailwind | New Tailwind plugins, slow glob patterns | Profile `tailwind --watch` independently |
| Static asset | New large assets, spurious reload triggers | Check watcher filter rules |
| Rust route edit | New proc-macro deps, increased monomorphisation | Run `cargo build --timings` |
| Initial boot | New blocking startup tasks, migration growth | Review `autumn dev` startup log |
| Config/watch_dirs | New blocking startup I/O | Audit app initialisation code |

---

## Scaling: Macro-Tax Budget

The budget matrix above measures the **warm incremental** loop at a single,
small app size. Autumn leans heavily on proc-macros (`#[get]`, `#[model]`,
`#[repository]`, `#[secured]`, `#[scheduled]`). If a one-line handler edit
forces re-expansion or re-monomorphization proportional to the total
route/model count, edit-refresh latency rots silently as real apps reach
50–200 routes — invisible in CI because no example is large enough to surface
it (issue #983).

### Scaling budget

| Metric | Budget | Notes |
|---|---|---|
| p95 per size | ≤ **8 000 ms** | At every N ∈ {1, 25, 50, 100} |
| Slope (p95@N=100 / p95@N=1) | ≤ **2×** | Near-flat growth guarantee |
| Slope regression vs baseline | ≤ **20%** | Once a baseline is established; skipped until then |

**Success metric (issue #983):** single-file handler-edit warm incremental
rebuild p95 grows ≤ 2× from N=1 to N=100 routes **and** stays under 8 s
absolute on the reference runner.

### Keep a large app's rebuild short

rustc expands every macro in a crate again on each build, so a one-line edit
costs more as the crate gains models and repositories. If your app reaches
dozens of models, move the schema, the models and the repositories to a library
crate of the same workspace, and keep the handlers in the app crate. An edit to
a handler then does not compile the models.

Measured on 4 cores with Rust 1.99, one line changed in one handler, median of
3 to 5 builds:

| App | Rebuild |
|---|---:|
| 1 model and repository, one crate | 2.1 s |
| 100 models and repositories, one crate | 14.2 s |
| 100 models and repositories, in their own crate | 2.6 s |

An edit to a model still compiles that library again.

### Regression allowance

Any release that **exceeds the absolute 8 s ceiling at any size**, or
**exceeds the 2× slope**, or **regresses an accepted slope baseline by more
than 20%**, must either fail the documented gate or carry an explicit
release-note exception — the same escape hatch as the
[warm-loop regression allowance](#regression-allowance).

### Synthetic-app methodology

`autumn dev-loop-bench --scaling` generates a **deterministic synthetic
Autumn app** at each requested size N (default: `{1, 25, 50, 100}`) from a
built-in code generator — not a hand-checked-in fixture. For each N the
generator produces:

- `Cargo.toml` — standalone workspace root (same `[patch.crates-io]` trick
  as `--cold-start` to point at local `autumn-web`).
- `src/schema.rs` — N `autumn_web::reexports::diesel::table!` declarations.
- `src/models.rs` — N `#[autumn_web::model]` structs.
- `src/repositories.rs` — N `#[autumn_web::repository]` traits.
- `src/handlers.rs` — N `#[get]` handlers; `handler_0` contains a
  `BENCH_EDIT_SENTINEL` constant that is bumped each run to force a
  single-file warm incremental recompile.
- `src/main.rs` — `routes![handler_0 … handler_{n-1}]`.

The generated app depends only on `autumn-web` (default features, which
include `db` + diesel-async). **No Postgres is required** — we `cargo build`
only; the binary is never started.

**Measurement procedure per size N:**

1. Write the generated app to a fresh `tempdir`.
2. Run one **warm build** (untimed) to populate the incremental cache with
   all N routes, models, and repositories compiled.
3. Repeat `--runs` times (default 5):
   a. Bump the `BENCH_EDIT_SENTINEL` in `src/handlers.rs` (exactly one
      line changed in exactly one file).
   b. Time `cargo build` end-to-end.
4. Compute p50/p95/max over the `--runs` samples.
5. Move on to the next N.

The driver sets `CARGO_INCREMENTAL=1` for these builds. Cargo turns incremental
builds off when `CI` is set, and the `dtolnay/rust-toolchain` action exports the
variable as `0`. With either, every timed build compiles the whole app crate.

The **slope** is `p95@N_max / p95@N_min` (last vs first size in the sweep).

### Running the scaling benchmark

```bash
# Print the budget table (no build):
autumn dev-loop-bench --scaling --dry-run

# Run a fast local sweep (2 sizes, 2 runs):
AUTUMN_BENCH_TIMESTAMP=$(date -u +%Y-%m-%dT%H:%M:%SZ) \
AUTUMN_BENCH_RUST_VERSION="$(rustc --version)" \
autumn dev-loop-bench --scaling \
  --sizes 1,25 \
  --runs 2 \
  --output scaling-report.json

# Full sweep with CI regression gate:
autumn dev-loop-bench --scaling \
  --baseline benchmarks/dev-loop-scaling/baseline.json \
  --fail-on-regression

# JSON output:
autumn dev-loop-bench --scaling --json
```

### Scaling CI gate

`.github/workflows/dev-loop-scaling.yml` runs weekly (Monday 08:00 UTC,
after the warm dev-loop and cold-start gates) and on `workflow_dispatch`.
Per-PR runs are limited to the dry-run budget table and the module unit tests.
The `measure` job writes `scaling-report.json`, uploads it as a 90-day
artifact, and fails closed when `all_passed` is `false`.

The accepted slope baseline lives in
`benchmarks/dev-loop-scaling/baseline.json`. Until `"established": true` is
set, the > 20%-regression check is skipped and only the absolute (8 s) and 2×
slope gates apply. To establish the baseline after the first successful run:
set `established: true` and `accepted_slope: <measured_slope>` and document
the decision in `RELEASE_NOTES.md`.

---

## Overload / Load-Shedding Benchmark (issue #1006)

`autumn dev-loop-bench --overload` measures the Success Metric declared by
the overload-protection feature (`server.max_concurrent_requests`, see
[ADR 0009](../adr/0009-adopt-overload-protection-load-shedding.md)): under a
synthetic overload, admitted-request tail latency must stay stable and RSS
must stay bounded, while excess requests are shed near-instantly.

### Budget

| Dimension | Budget |
|---|---|
| Admitted-request p99 latency | ≤ 120% of the unloaded baseline p99 |
| Shed (`503`) response latency | ≤ 5 ms |
| RSS during the overload phase | must not grow unboundedly |

All three must pass for the run to be reported `PASS`.

### Methodology

`autumn dev-loop-bench --overload` measures a genuine live run, not a
synthetic estimate:

1. Scaffolds a minimal throwaway app (a single `/block` handler that sleeps
   `--block-ms`) and compiles it against the workspace's local `autumn-web`
   source via the same `[patch.crates-io]` trick the cold-start and scaling
   benchmarks use.
2. Boots it with `AUTUMN_SERVER__MAX_CONCURRENT_REQUESTS=<--ceiling>` and
   waits for the built-in `/live` probe to report ready.
3. **Baseline**: fires `--ceiling` concurrent requests (offered load == the
   ceiling, no shedding expected) and records admitted-request latency.
4. **Overload**: fires `--ceiling × --load-multiplier` concurrent requests
   simultaneously, classifies each response as admitted (2xx) or shed
   (`503`), and samples the child process's RSS every 30ms throughout
   (Linux only; the RSS check is skipped, not failed, elsewhere).
5. Repeats steps 3-4 `--runs` times against the same running server,
   accumulating samples, then checks the accumulated stats against the
   budget above.

### Measurement caveat: client-side overhead on constrained hardware

The shed/admitted latency samples are measured **client-side**, timed from
just before each request is sent to just after its response is received —
this necessarily includes thread-scheduling and TCP-connection overhead on
the machine running the benchmark, not just the server's processing time.
On a CPU-constrained or heavily virtualized runner, firing `ceiling ×
load_multiplier` concurrent OS threads can itself become the bottleneck,
inflating *all* measured latencies (including shed responses, which the
framework rejects in well under a millisecond server-side — verified
directly, with no network stack involved, by the `crates/autumn-web/tests/integration/
load_shed.rs` and `crates/autumn-web/src/middleware/load_shed.rs` test suites). If
`--overload` reports shed latency far above the 5ms budget on a busy or
small runner, prefer those in-process tests as the authoritative check of
the framework's admission-control contract, and treat the live benchmark's
absolute numbers as most meaningful on dedicated, lightly-loaded hardware —
the same caveat the warm dev-loop and cold-start benchmarks carry for CI
runner variance (see [Regression allowance](#regression-allowance)).

### Running the overload benchmark

```bash
# Print the budget table (no build, no server):
autumn dev-loop-bench --overload --dry-run

# Measure with the default ceiling (64), block time (200ms), and load (2x):
autumn dev-loop-bench --overload

# Tune the synthetic load:
autumn dev-loop-bench --overload --ceiling 32 --block-ms 150 --load-multiplier 3 --runs 3

# Fail CI on regression, writing a JSON report:
autumn dev-loop-bench --overload --fail-on-regression --output overload-report.json
```

### Report format

The JSON report carries the same environment metadata as the other
benchmark modes (`timestamp_utc`, `runner_os`, `rust_version`,
`autumn_version`) plus the run parameters (`ceiling`, `block_ms`,
`load_multiplier`) and a `result` object with each dimension's measured
value and pass/fail flag — suitable for archiving as release evidence
alongside the warm/cold-start/scaling reports.

---

## CI Gate

### Scheduled job (`.github/workflows/dev-loop-latency.yml`)

A weekly CI job runs `autumn dev-loop-bench --fail-on-regression` against
`examples/hello` and uploads the JSON report as a workflow artifact. The job
runs on an `ubuntu-latest` GitHub Actions runner. It fails when a class exceeds
its budget, when a class is `NOT MEASURED`, and when there is no report.

A pull request that changes the benchmark also runs it once. That run fails
only when a class is not measured. Its times do not gate.

For checks that are **too flaky or expensive for every PR** (live browser
polling, database-backed paths), the job is scheduled weekly and can be
triggered manually via `workflow_dispatch`. These checks are excluded from
per-PR required status checks.

### Cold-start scheduled job (`.github/workflows/cold-start-latency.yml`)

The cold-start onboarding budget is gated by a sibling workflow that mirrors this
gating model. A full cold compile is far too slow and variable for a per-PR
required check, so live measurement runs only on a **weekly schedule** and on
manual `workflow_dispatch`; per-PR runs are limited to the `--cold-start
--dry-run` budget-table smoke-check and the measurement unit tests. The
measurement job writes a JSON report, uploads it as an artifact, and fails when
`all_passed` is `false` (the no-DB `hello` shape exceeded its budget). The
database-backed shape is opt-in via the `include_db` dispatch input and is
informational only.

```bash
gh workflow run cold-start-latency.yml --ref your-branch-name
```

### Per-PR opt-in

To run the latency gate against a specific PR branch before merging:

```bash
gh workflow run dev-loop-latency.yml --ref your-branch-name
```

### Release gate

The release checklist (`docs/release-checklist.md`) requires that the most
recent weekly latency run **passed** before a release is tagged, or that an
explicit release-note exception is documented explaining why a regression is
acceptable.

---

## Comparison with Other Frameworks

Autumn's dev-loop budget is designed to be competitive with Rails and Phoenix
for the non-Rust-compile change classes (CSS, static assets, config) while
being honest that Rust warm incremental compiles are slower than Ruby/Elixir
interpreted reloads.

| Change type | Rails/Phoenix | Autumn budget (p95) |
|---|---|---|
| CSS/static reload | < 500 ms | 1 000 ms |
| Config reload | < 2 s | 8 000 ms |
| Code change (server restart) | < 2 s | 5 000 ms (hello) / 10 000 ms (DB) |

The 5 s / 10 s Rust budgets reflect warm incremental compilation with
`cargo build`, not cold builds. Cold builds on underpowered CI runners are
explicitly excluded from the per-PR gate (see `max_ms` limits) and documented
in release notes when they regress.

---

## Out of Scope

- **Hot Module Replacement** that patches Rust handlers without a process
  restart — this is a separate feature tracked in its own issue.
- **Production runtime latency** — this document covers local development only.
- **Browser visual regression testing** — screenshot assertions are not part of
  this budget.
- **Reducing** cold compile time (dependency trimming, `codegen-units`, linker
  swaps, prebuilt artifacts) — the [Cold-Start Onboarding
  Budget](#cold-start-onboarding-budget) above *measures and gates* cold start;
  optimizing it is a separate, evidence-driven slice that this measurement
  unlocks.
