# Pre-registration: does foldhash cut job_dispatch Ir by ≥ 5%?

Written 2026-11-30, before any apparatus build or measurement.

## Question

On the `autumn-web/job_dispatch` workload (local job backend, the bench added
by #3832, measured at that branch's tip `e733a24`), does replacing std's
`RandomState` (SipHash-1-3) with `foldhash::fast::RandomState` in the
`String`-keyed `HashMap`/`HashSet`s that the dispatch path touches reduce
**marginal instructions per job** by at least 5%?

## Decision fed

Bolt's 2026-11-30 run listed SipHash (~15% self cost: `sip::Hasher::write` 8.3%
+ `RandomState::hash_one` 7.0%) as a remaining hot spot that "needs a dep
decision". Decider: Mark (via the Bolt queue). Yes: Bolt takes the swap as a
production PR. No: the hot spot is marked dry and dropped from the queue.

Prior art read before writing this: `foldhash = "0.2"` is already a direct,
non-optional dependency of `autumn-web` (added by #3731, used by
`metrics.rs` and `middleware/metrics.rs`). The swap adds no crate to the
graph, so the "dep decision" is already made. What is left is whether the win
is worth the diff.

## Lines (fixed now, do not move)

- **Pursue:** Ir/job falls by ≥ 5.0% against the control.
- **Kill:** Ir/job falls by < 2.0% (or rises).
- **Undetermined:** 2.0% to < 5.0%.
- Reported but not gating: allocations/job and bytes/job (dhat), which must
  not rise. A rise in allocations/job turns a pursue into undetermined.

## Riskiest assumption, tested first

That the SipHash cost comes from maps autumn-web owns. If most `hash_one`
callers are inside dependencies (tokio, tracing, serde_json, lru), a swap in
autumn-web cannot reach them. Before building the treatment, the control's
callgrind caller graph is read and the share of SipHash Ir reachable from
autumn-web types is recorded. That share caps the possible gain.

## Conditions

- Same machine, same `rustc` (1.97.0 local), release profile as the bench docs.
- `valgrind --tool=callgrind`, marginal Ir/job = (Ir at `--iterations 2000`
  − Ir at `--iterations 0`) / 2000, as `scripts/perf/bolt_profile.py` does.
- **3 runs per arm**, every run reported. std's and foldhash's seeds are random
  per process, so runs can differ slightly.
- Control: `e733a24` unchanged. Treatment: same tree, only the hasher type of
  the dispatch-path maps changed (type alias), no other edits.

## Time box and containment

This run (one session, ~3 hours). Apparatus lives on branch
`claude/project-thread-snzavz` only and never merges. The report PR carries
this file, the report and the apparatus diff as a `.patch`.
