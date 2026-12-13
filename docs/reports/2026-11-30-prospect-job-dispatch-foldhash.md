# ⛏️ Prospect: does foldhash cut job_dispatch Ir by ≥ 5%? (pursue: −9.3% vs 5% line)

## 🎯 Question

**Falsifiable:** on the `autumn-web/job_dispatch` workload (local job backend,
bench from #3832 at `e733a24`), does replacing std's `RandomState` (SipHash-1-3)
with `foldhash::fast::RandomState` in the `String`-keyed maps the dispatch path
touches cut marginal instructions per job by at least 5%?

**Decision fed:** Bolt's 2026-11-30 run listed SipHash (~15% self cost) as a
remaining hot spot that "needs a dep decision". Yes: Bolt takes the swap as a
production PR. No: the hot spot is marked dry. **Decider:** Mark.

## ⚖️ Pre-registration

`docs/reports/assay-prereg/2026-11-30-job-dispatch-foldhash-prereg.md`, first
committed as `f13e278` at 09:11:14Z on top of #3832 (cherry-picked here as the
first commit of this PR, author date kept). The first measurement (control
`--iterations 0` callgrind file) is stamped 09:19:12Z.

- Pursue: Ir/job falls by ≥ 5.0%. Kill: < 2.0%. Undetermined between.
- Allocations/job and bytes/job must not rise, or a pursue drops to undetermined.
- Riskiest assumption first: that the SipHash cost comes from maps autumn-web owns.

## 🔍 Prior art

- `foldhash = "0.2"` is **already a direct, non-optional dependency of
  autumn-web** (#3731, 2026-11-15). `metrics.rs` (`RecordMap`) and
  `middleware/metrics.rs` (`SeriesMap`) already key `String` maps with
  `foldhash::fast::RandomState`. So the swap adds no crate, no feature and no
  lockfile line. The "dep decision" Bolt flagged was already made.
- No earlier Prospect or Bolt measurement of hasher cost on the job path exists
  in `docs/reports/` or `docs/perf/`.

## 🧪 Apparatus

[`apparatus.patch`](2026-11-30-prospect-job-dispatch-foldhash/apparatus.patch)
(18 lines in 3 files, applies to `e733a24`): the hasher type parameter on
`JobRegistry.inner`, `QueueGaugeState.{name_to_queue, waiting}`,
`JobAdminMemoryInner.{records, delay_cancelers}`,
`LocalJobCoordinationInner.{unique_holds, running_slots, waiting}`,
`LocalQueueBuffer.{inner, fair}` and the capsule capture `REGISTRY`, with
`HashMap::new()` → `HashMap::default()` at their constructors. The
measurement script is inlined under Reproduce.

**Stubs list (what the apparatus did not do):**

1. `JobRegistry::snapshot()` keeps its public `HashMap<String, JobStatus>`
   return type by re-collecting. Not on the measured path; a real change must
   decide whether to keep that copy.
2. No HashDoS review. `unique_holds` is keyed by the app's unique key, which an
   app may derive from request data. foldhash seeds per process but does not
   claim cryptographic DoS resistance.
3. `db`/`redis`-only maps (`local_claims`, the Postgres marks) are untouched and
   unmeasured: the bench runs the local backend only.
4. `fair` (tenant lanes, `[jobs.tenants]`) is retyped but not exercised: the
   bench has no tenants.
5. The `AppState` extension map (`TypeId` keys) is left on SipHash on purpose,
   because the pre-registration scoped the question to `String` keys.
6. No tests run on the apparatus. It compiles (`cargo check -p autumn-web --lib`)
   and the bench's own every-job-ran assert passed on all runs.

## 📊 Assay

Conditions: rustc 1.97.0, release profile, valgrind 3.22 callgrind, 4 vCPU
cloud container, marginal Ir/job = (Ir at 2000 − Ir at 0) / 2000. Every run:

| Arm | Run 1 | Run 2 | Run 3 | Mean |
|---|---|---|---|---|
| Control (`e733a24`) | 30,572 | 30,566 | 30,573 | 30,570 |
| foldhash (`e733a24` + patch) | 27,739 | 27,735 | 27,734 | 27,736 |

**Δ = −2,834 Ir/job, −9.27%.** The closest pair (control min 30,566 vs
treatment max 27,739) is −9.25%. Run-to-run spread is ≤ 7 Ir in each arm. The
control matches Bolt's committed profile (30,574).

Allocations (valgrind dhat, (run at 500 − run at 0) / 500):

| Arm | Blocks/job | Bytes/job |
|---|---|---|
| Control | 32.02 | 3,971.9 |
| foldhash | 32.02 | 3,971.9 |

Unchanged, so the allocation guard holds.

**Riskiest assumption (checked on control before building the treatment):**
every caller of `RandomState::hash_one` and `sip::Hasher::write` in the
callgrind caller tree is an autumn-web type: `JobRegistry`
(`record_enqueue_at`, `pop_waiting`, `record_start`, `record_success`),
`JobAdminMemoryBackend`, `LocalQueueBuffer`, the capsule `REGISTRY`, and
`AppState::extension` (`TypeId`). No dependency's map shows up. The assumption held.

**What is left after the swap:** `sip::Hasher::write` falls from 5.21M to
0.95M Ir (2000 jobs). About 0.57M of the remainder is the `TypeId` extension map,
~0.19M each from two `String` maps outside the patch. With `hash_one<TypeId>`
itself (0.88M), the `TypeId` map is ~730 Ir/job (~2.6% of the new total).

**Worst case / limits:** this is a happy-path shape: one job name, one queue,
short keys, no tenants, no unique keys, local backend. Longer keys favour
foldhash more (SipHash is per-byte heavier). A key set built to collide is not
measured, which is stub 2.

## 🏁 Verdict

**Pursue.** −9.27% Ir/job against a pre-set 5% line, allocations unchanged,
no new dependency.

## 💰 Cost to productionize

Each stub is a line item. Estimated as one small Bolt PR, ~half a day:

1. A crate-private alias (for example `type FastMap<K, V> = HashMap<K, V,
   foldhash::fast::RandomState>`) beside the existing `RecordMap`, used for the
   fields in the patch. No public type changes; `snapshot()` keeps returning a
   std map (stub 1).
2. **Keep SipHash on `unique_holds`** unless Warden signs off: it is the one map
   whose keys the app can take from request input (stub 2). Measure the swap
   without it; the bench has no unique keys, so the number should hold.
3. Re-run `scripts/bolt-profile.sh autumn-web/job_dispatch` and commit the new
   profile (Bolt gate). Run the existing job tests, `cargo xtask pre-push`.
4. Optional follow-up assay: an identity/`TypeId` hasher for the `AppState`
   extension map (~2.6% left, stub 5). It sits on the request path too.
5. Sequence after #3832: the bench and the baseline profile live there.

Gates: Bolt (profile), Warden (stub 2). No changelog fragment: nothing a user sees.

## 🔬 Reproduce

Save this as `/tmp/run.sh` (marginal Ir per job for one run):

```bash
#!/usr/bin/env bash
# Prospect 2026-11-30 apparatus: marginal callgrind Ir per job of the job_dispatch bench.
# usage: run.sh <out-dir> <run-index>   (run from the repo root after building the bench)
# Not production code. Never wire this into CI.
set -euo pipefail
OUT=$1; mkdir -p "$OUT"
BIN=$(ls -t target/release/deps/job_dispatch-* | grep -v '\.d$' | head -1)
cp "$BIN" "$OUT/bin"
valgrind --tool=callgrind --callgrind-out-file="$OUT/cg0-$2.out" "$OUT/bin" --iterations 0 >/dev/null 2>&1
valgrind --tool=callgrind --callgrind-out-file="$OUT/cgN-$2.out" "$OUT/bin" --iterations 2000 >/dev/null 2>&1
a=$(grep -m1 '^summary:' "$OUT/cg0-$2.out" | awk '{print $2}')
b=$(grep -m1 '^summary:' "$OUT/cgN-$2.out" | awk '{print $2}')
echo "$OUT run$2 base=$a n2000=$b per_job=$(( (b-a)/2000 ))"
```

Then, from the repo root:

```bash
git fetch origin claude/project-thread-w8h8h9 && git checkout e733a24
git show origin/claude/project-thread-snzavz:docs/reports/2026-11-30-prospect-job-dispatch-foldhash/apparatus.patch > /tmp/apparatus.patch
cargo build --release -p autumn-web --bench job_dispatch
for i in 1 2 3; do bash /tmp/run.sh /tmp/assay/control $i; done
git apply /tmp/apparatus.patch
cargo build --release -p autumn-web --bench job_dispatch
for i in 1 2 3; do bash /tmp/run.sh /tmp/assay/foldhash $i; done
git checkout -- autumn
```

The apparatus never merges. This PR carries only the pre-registration, this
report and the patch.
