# Keystone review: the test-binary split stays deferred, and the macro-scaling gate timed the wrong build

- Date: 2026-12-28
- Scope: the deferred split of `integration_tests` (#3846), whose trigger
  fired on 2026-12-24; the open triggers from the 12-21 review; and the
  weekly Macro-Scaling gate, red since November, because it times the same
  generated code.
- Outcome: one deferral renewed with measured options and a new trigger, one
  gate fixed in this PR, one issue filed (#4264), four records re-checked. No
  RFC.

## 1. Splitting `integration_tests`: the trigger fired, swap answers it

### 🎯 Scope

`Build tests (ubuntu-latest)` in every finished `ci.yml` job on every branch,
2026-12-21 to 2026-12-28 13:30 UTC (216 jobs), and the memory of the
`integration_tests` rustc at `2aa7835c`.

### 📈 Evidence

Tier 2, job logs:

| Measure | Value |
| --- | --- |
| Runner kills (exit 143, "shutdown signal") | 6, all between 12-24 08:21 and 12-25 00:49, one on trunk-dev |
| Kills since the job adds swap (#4220, merged 12-25 05:00) | **0 of 53** |
| Builds since then that wrote to swap | 46 of 53; the other 7 took the binary from the cache |
| Swap written, median per day, 12-25 → 12-28 | 4.0, 5.1, 5.2, 5.9 GB |
| `integration_tests` compile, median, before → with swap | 10.9 → 11.9 min |

Tier 3, spike on a 4-core, 16 GB box with swap. The same rustc command each
time, resident plus swapped memory sampled twice a second:

| Binary | Peak memory | Time |
| --- | --- | --- |
| All 420 modules (today) | **19.0 GB** | 10 min 9 s |
| The 67 modules that use `#[repository]` | 13.4 GB | 8 min 24 s |
| The other 353 modules | 6.2 GB | 1 min 47 s |
| All modules, `debuginfo=0` | 18.0 GB | not comparable, other builds ran beside it |

The 11-30 memo measured 13.2 GB. That box had no swap and a 14.5 GB limit, so
that number was a floor and not the peak.

### 💡 Mechanism

The cost is the code `#[repository]` generates, not the number of tests. The
67 files that use it hold 288 repositories. They are 16% of the modules and
83% of the compile time. One plain repository expands to about 2,100 lines
with 26 async methods. rustc type-checks, borrow-checks and checks `Send` on
each of them, used or not: 0.9 s of front-end time per repository in a crate
of 20 (24.2 s, against 5.6 s for 20 models with no repository).

### 🧭 Do nothing / decide later

With swap, the ceiling is about 34 GB (16 GB of memory, 16 GB from #4220 and
the image's own 2 GB). The peak is 19 GB. The price today is 1 minute per
build. By a plain count of attribute lines, the file set went from 212
repositories on 11-01 to 237 today, about 13 a month. At that rate nothing
forces the split within 12 months. Swap written grew 1.9 GB in three days,
which is too fast to ignore and too short to be a trend.

### 🔧 Decision: deferred again

- Door: two-way, 1 to 2 engineer-weeks (75 places in CI and `xtask` name
  `--test integration_tests`).
- Default path: one binary, built alone, with swap.
- Seam, now measured: the `#[repository]` modules against the rest. It takes
  the peak under 16 GB with the same total compile time, so no swap would be
  needed. A split by any other line would not: the peak follows the
  repositories.
- **New trigger**, replacing the one from 11-30: any runner kill in
  `Build tests (ubuntu-latest)` with swap on, or a median above 10 GB in the
  job's `swap: N MiB written to swap` line. `Test (Docker)` builds the same
  file without swap, with fewer features and usually from the cache. It had
  no kill in this window. A kill there also counts; try the swap step first.
- Review by 2027-03-01, as before.

### ⚖️ Alternatives

- **Split now.** Clears the memory, costs 1 to 2 weeks, and saves about one
  minute per build. Under the impact floor while swap holds.
- **`debuginfo=0` for the test profile.** It removes 1 GB of 19 and takes the line
  numbers out of every backtrace in a failed test. Rejected.
- **A larger runner.** New spend. Ask first.

## 2. The Macro-Scaling gate timed full rebuilds

### 📈 Evidence

The gate (`dev-loop-scaling.yml`, #983) edits one handler in an app with N
models and repositories, and times a "warm incremental" build. Budget: p95
8 s at each N, and at most 2× from N=1 to N=100. It has never passed on its
schedule. The run of 2026-12-21:

| N | Gate, p95 |
| --- | --- |
| 1 | 6.2 s |
| 25 | 38.9 s |
| 50 | 71.1 s |
| 100 | 138.8 s |

### 💡 Mechanism

Two settings turn incremental builds off in the job, and each is enough alone.
`dtolnay/rust-toolchain` exports `CARGO_INCREMENTAL=0`. Without that variable,
Cargo 1.99 still turns incremental off when `CI` is set. So each sample compiled
the whole app. A developer who runs `autumn dev` has incremental builds on. The same app and edit with Cargo's default:

| App, 4-core box, Rust 1.99 | Rebuild, median | Against N=1 |
| --- | --- | --- |
| N=1 | 2.1 s | 1× |
| N=100, 100 models and no repository | 7.3 s | 3.5× |
| N=100 | 14.2 s | 6.8× |
| N=100, models and repositories in a library crate | **2.6 s** | **1.2×** |

A first fix only removed `CARGO_INCREMENTAL`. It worked on that box, which has no
`CI` variable, and not on the runner: run 52326695955 still took 124.1 s at
N=100. The driver now sets the variable to `1`. The numbers of the gate's run
with that are in the PR.

What is left at N=100 has no single cause. rustc keeps no cache for macro
expansion, so it expands, resolves and lowers the generated code of every
model again (about 9 s of a profiled 24 s build), then loads, checks and
writes the dependency graph for it. Linking takes 4 s of the 24 s. The last
row shows that the cost is the size of the crate that holds the edit.

### 🔧 Decision

- **In this PR:** the driver sets `CARGO_INCREMENTAL=1` for the build. A
  unit test holds it. Reversal: one line.
- **In this PR:** `docs/guide/dev-loop-latency.md` tells an app with dozens of
  models to put them in a library crate, with the numbers above. It needs no
  framework change.
- **Filed, not fixed:** #4264. The other weekly gate, Dev-Loop Latency, runs
  no measurement. It reports 0 ms and PASS for every class since May. The two
  gates for the edit loop were one that could not pass and one that cannot
  fail, so the budgets in `docs/guide/dev-loop-latency.md` have had no test.

## 3. Records re-checked

- **kache S3 key (12-21 §1): closed.** The key works again since 2026-12-22
  02:57 UTC. 0 rejected keys in the 168 Linux test builds since. The Docker
  step's median went from 96 min (44 jobs) back to 71 min (162 jobs, max 99),
  under the 85 min target. Its limit stays at 120: the slowest run is over the
  old limit of 90. This PR also makes the probe report a 5xx answer as a store
  error and not as a rejected key, which #4152 had agreed to in review.
- **next.md fragments: the trigger fired at its edge, re-deferred.** Since
  11-28: 57 merges replayed, 37 with a conflict, 13 of them in `next.md`, 5
  with no other conflict (trigger: 5). All 5 come from two branches, three on
  12-09 and two on 12-22. Fragments would clear 5 of 37 (14%), under the 20%
  floor. 0 of 13 resolutions lost or doubled a section. New trigger: a lost
  or doubled section, or 5 such merges from 4 or more branches in 30 days.
- **trunk-dev `cancel-in-progress` (#4032): holds.** 124 runs since 12-21, 102
  cancelled, 17 green, 5 red. Each red is named by its failing job: the memory
  kill of §1, a new advisory (ammonia, 12-23), and a cache-test race three
  times (fixed on trunk-dev since).
- **ADR 0013 and ADR 0014: hold.** Both deny files agree, 0 waivers.
  `docs/guide/tls.md:998` still says single host.

## 📊 Success metrics

| Metric | Now | Target | Review |
| --- | --- | --- | --- |
| Kills in `Build tests (ubuntu-latest)` with swap | 0 of 53 | 0 | 2027-01-04 |
| Swap written, median | 5.9 GB | under 10 GB | 2027-01-04 |
| Macro-Scaling gate, p95 at N=100 | 14.2 s on the 4-core box | 8 s (#983) | 2027-01-04 |

## 🔬 Reproduce

```bash
# §1, CI: jobs, then each log
gh api "repos/autumn-foundation/autumn/actions/workflows/ci.yml/runs?per_page=100&page=N&created=>=2026-12-21" --jq '.workflow_runs[].id'
gh api "repos/autumn-foundation/autumn/actions/runs/<run>/jobs?per_page=100&filter=all"   # name "Build tests (ubuntu-latest)"
gh api "repos/autumn-foundation/autumn/actions/jobs/<job>/logs"                           # grep 'shutdown signal|MiB written to swap|kache-s3-probe='

# §1, spike: add 16 GB of swap, build once, and keep the rustc command line
cargo +1.99.0 test --workspace --no-run --test integration_tests &
tr '\0' '\n' < /proc/$(pgrep -f 'crate-name integration_tests')/cmdline > rustc.args
# Sample VmRSS + VmSwap of that process from /proc/<pid>/status.
# For each half: copy tests/ to a sibling directory, keep only the `mod` lines
# whose files match (or do not match) '#\[(autumn_web::)?repository', and run
# rustc.args again on that copy with a new --out-dir and a 4-token jobserver.

# §1, per repository: a file with 20 `#[model]` + `#[repository]` pairs, same
# rustc.args, `--emit=metadata -Z time-passes` with RUSTC_BOOTSTRAP=1

# §2
autumn dev-loop-bench --scaling --sizes 1,25,100 --runs 3
# Cargo's own rule, in any small crate: prints 0, then 1
CI=true cargo build -v 2>&1 | grep -c 'C incremental'; cargo clean
CI=true CARGO_INCREMENTAL=1 cargo build -v 2>&1 | grep -c 'C incremental'

# §3: see 2026-12-21-keystone-decision-review.md
```
