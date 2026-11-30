# Keystone findings: the Linux test build is killed for memory, not disk

- Date: 2026-11-30
- Scope: `Build tests (ubuntu-latest)` (`test-build` in `.github/workflows/ci.yml`)
- Follows: `2026-11-23-keystone-linux-test-build-disk-headroom.md` (#3787)
- Outcome: findings memo, one abort-safe fix (this PR), one deferral record

## What the 11-23 memo predicted, and what happened

The 11-23 memo read the two runner kills of 11-20 and 11-21 as a full disk and
projected free disk at the end of a green build falling about 2.6 GB a day
(38 → 22 → 9.9 GB). Its recommendations were not implemented. The projection
did not hold:

| End of green build | Free disk on `/` |
| --- | --- |
| 11-23 04:12 | 9.9 GB |
| 11-23 14:23 | 36 GB |
| 11-24 (two runs) | 35 GB, 35 GB |
| 11-25 (two runs) | 31 GB, 17 GB |
| 11-26 | 34 GB |
| 11-28 | 40 GB |
| 11-29 (two runs) | 36 GB, 34 GB |

Free disk is noisy, with no trend. Every build starts at about 115.7 GB free.

## Evidence (tier 2, CI record, 2026-11-16 → 11-30)

- 297 `ci.yml` runs. Of the 98 runs where `Build tests (ubuntu-latest)` ran
  to a result and the jobs API answered, 95 passed and **3 failed**. All 3
  are trunk-dev pushes (11-20, 11-21, 11-27): 3 of 14 completed trunk-dev
  builds.
- All 3 have one signature: `exit code 143`, "The runner has received a shutdown
  signal", no error from cargo, **3.5 to 4 minutes after the last
  `Compiling` line**. That is the window where the test targets' rustc
  processes run. In a green build that window lasts about 6.5 minutes, up to
  `Finished`. 26 runs returned HTTP 502 from the jobs API and are not counted.
- The clippy shards already document this signature as memory (ci.yml, `lint`
  job: "exit 143 … the host reclaiming the runner agent"), and cap them at
  `CARGO_BUILD_JOBS: 2`. The macOS leg already builds `integration_tests`
  first and alone because "its rustc needs about 13.5 GB". The Linux leg had
  neither.

## Spike (tier 3)

On a 4-core, 15 GB box with no swap (close to `ubuntu-latest`: 4 vCPU,
16 GB), I ran
`cargo test --workspace --no-run --test integration_tests` cold at
`36996031`, sampling every rustc's RSS each second:

| rustc | peak RSS |
| --- | --- |
| `integration_tests` (test) | **13,201 MiB** |
| `autumn_web` (lib) | 5,166 MiB |
| `chromiumoxide_cdp` (lib) | 2,390 MiB |
| `diesel` (lib) | 1,423 MiB |

The `integration_tests` rustc ran for 14 minutes and at the end was the only
rustc alive. The box's memory cgroup still OOM-killed the build at
14,483 MiB total used. So on Linux this one rustc needs most of a 16 GB
runner on its own. When `autumn_web`'s test target or `chromiumoxide_cdp`
overlaps it, it does not fit.

## Do nothing / decide later

At the current rate, about 1 in 5 trunk-dev builds dies, and every Linux
test slice, trybuild shard and coverage lane behind it is skipped, so
`Test suite` goes red. The consolidated binary's source grows about
1.1 MB a month (`autumn/tests/integration`, now `crates/autumn-web/tests/integration`: 2.5 MB on 08-01, 3.5, 4.9, 6.3,
6.8 MB on 11-30; 198 → 412 files). The headroom only shrinks.

## Decision (two-way door, decided in this PR)

`test-build` builds `integration_tests` first and alone, as `test-archive`
does on macOS. `repo_hygiene` fails if that step is removed or moved below
the archive. Reversal: delete one line, minutes. Cost: up to a few minutes of
wall clock on a job that is not the critical path (macOS is, at about 1h30m).

Alternatives: `CARGO_BUILD_JOBS: 2` on the whole job (it would slow all 759
units to protect one); a larger runner (new spend, ask first); splitting
the binary (below).

## Deferral record: splitting `integration_tests` into two binaries

- Door: two-way, about 1 to 2 engineer-weeks (the Docker sweep, trybuild
  archive, `compile_fail` shards and several CI filters name
  `--test integration_tests`).
- Not forced yet: the binary alone fits a 16 GB runner.
- Default path: one consolidated binary, built alone on Linux and macOS.
- Seam kept open: `tests/integration/mod.rs` already gates modules by feature,
  so a second `[[test]]` can take a feature-gated group without moving files.
- Trigger: any `Build tests (ubuntu-latest)` exit 143 after this PR lands, or
  the `integration_tests` rustc peak measured above 14.5 GB. Review by
  2027-03-01.

## Success metric

`Build tests (ubuntu-latest)` runner kills on trunk-dev: 3 of 14 (11-16 →
11-30) → 0 over the next 30 completed trunk-dev builds.

## Unmeasured

`Test (Docker)` and the coverage lanes also compile `integration_tests`, with
more features (and instrumentation). Semaphore counted 6 runner shutdowns in
the same window, so some of those may be this. I did not measure them.

## Reproduce

```sh
# CI record
gh api "repos/autumn-foundation/autumn/actions/workflows/250427287/runs?per_page=100&page=N&created=>=2026-11-16"
gh api "repos/autumn-foundation/autumn/actions/runs/<run>/jobs?per_page=100"   # Build tests (ubuntu-latest)
gh api "repos/autumn-foundation/autumn/actions/jobs/<job>/logs"                # grep '/dev/root', 'Compiling', '##[error]'

# Spike: sample each rustc's RSS once a second while building cold
while :; do ps -eo rss=,args= | awk '/rustc/ && /--crate-name/ {for(i=1;i<=NF;i++) if($i=="--crate-name") n=$(i+1); print systime(), n, $1/1024}'; sleep 1; done > mem.tsv &
cargo test --workspace --no-run --test integration_tests
```
