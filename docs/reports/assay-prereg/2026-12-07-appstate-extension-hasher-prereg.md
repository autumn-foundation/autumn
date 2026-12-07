# Pre-registration: does an identity hasher on the AppState extension map cut job_dispatch Ir by ≥ 2%?

Written 2026-12-07, before any apparatus build or measurement.

## Question

On the `autumn-web/job_dispatch` workload (trunk-dev `f6cf3cd`), does
replacing std's `RandomState` (SipHash-1-3) with an identity hasher for
`TypeId` keys (the `IdHasher` pattern the `http` crate uses for
`http::Extensions`) on `AppStateInner::extensions` and `LateExtensions`
reduce **marginal instructions per job** by at least 2%?

## Decision fed

The 2026-11-30 assay (#3840) left "AppState TypeId extension map ~2.6%" as
the next candidate. Decider: Mark, through the Bolt queue. Yes: Bolt takes the
swap as a production PR (one type alias in `state.rs`, plus the app-builder and
test-app maps if they are on a hot path). No: the lead is marked dry and
leaves the queue.

## Prior art read before writing this

- `http::Extensions` (used by every axum request) keys a `HashMap<TypeId, _>`
  on `BuildHasherDefault<IdHasher>`, an identity hasher over the `u64` that
  `TypeId`'s `Hash` impl writes. Same pattern in `anymap`/`typemap`. So the
  correctness and HashDoS questions are already answered: keys are
  compile-time types, never attacker input, and `TypeId`'s hash bits are
  already well mixed.
- The committed profile `docs/perf/bolt/autumn-web/job_dispatch/callgrind.txt`
  (2026-11-30, after #3856) shows `RandomState::hash_one` 613 Ir (2.2%),
  `sip::Hasher::write` 464 Ir (1.7%), `AppState::extension` 305 Ir (1.1%).
  It does not say which map the SipHash calls belong to. Disclosure: I read
  this profile before writing the lines below. The 2% line is set from it:
  all of the SipHash cost is 3.9%, so a swap that reaches only part of it
  cannot reach 2% unless the extension map is the main caller.

## Lines (fixed now, do not move)

- **Pursue:** Ir/job falls by ≥ 2.0% against the control.
- **Kill:** Ir/job falls by < 1.0% (or rises).
- **Undetermined:** 1.0% to < 2.0%.
- Reported but not gating: allocations/job (dhat), which must not rise.

## Riskiest assumption, tested first

That the extension map is the one paying the SipHash cost per job. The
remaining SipHash maps are the local job coordination maps, keyed by payload
data, which #3856 left on SipHash on purpose. Before building the treatment,
the control's callgrind caller graph is read and the SipHash Ir reached from
`AppState::extension` / `extension_or_insert_with` is recorded. That share
caps the possible gain; if it is under 1% of Ir/job the verdict is kill
without a treatment build.

## Conditions

- Same machine (cloud box, 4 vCPU), `rustc` 1.97.0, release profile, built by
  `cargo build --release -p autumn-web --bench job_dispatch`.
- `valgrind --tool=callgrind`, marginal Ir/job = (Ir at `--iterations 2000`
  − Ir at `--iterations 0`) / 2000, as `scripts/bolt-profile.sh` does.
- **3 runs per arm**, every run reported. SipHash seeds are random per process.
- Control: `f6cf3cd` unchanged. Treatment: same tree, only the hasher type of
  the extension maps changed, no other edits.

## Time box and containment

This session (~3 hours). Apparatus lives on branch
`claude/project-thread-ptl9ri` and never merges; the report PR carries this
file, the report, and the apparatus diff as a `.patch`.
