# ⛏️ Prospect: does an identity hasher on the AppState extension map cut job_dispatch Ir by ≥ 2%? (pursue: −2.70% vs 2% line)

## 🎯 Question

**Falsifiable:** on `autumn-web/job_dispatch` (trunk-dev `f6cf3cd`), does keying
`AppStateInner::extensions` / `LateExtensions` with an identity hasher for `TypeId`
(the `IdHasher` pattern `http::Extensions` uses) instead of std's SipHash
`RandomState` cut marginal instructions per job by at least 2%?

**Decision fed:** whether Bolt takes the swap as a production PR, or the lead
("AppState TypeId extension map ~2.6%", left open by #3840) leaves the queue.
**Decider:** Mark, through the Bolt queue.

## ⚖️ Pre-registration

`docs/reports/assay-prereg/2026-12-07-appstate-extension-hasher-prereg.md`, commit
`35f99035` (2026-12-07 09:05 UTC), written before the first build and the first
measurement. Pursue: Ir/job falls ≥ 2.0%. Kill: < 1.0% or a rise. Undetermined:
1.0% to < 2.0%. Allocations/job must not rise. 3 runs per arm, every run reported.
Disclosure: the committed 2026-11-30 profile (SipHash 3.9% in total, not split by
map) was read before the lines were set.

## 🔍 Prior art

- `http::Extensions` (on every axum request) uses `HashMap<TypeId, _,
  BuildHasherDefault<IdHasher>>`; `anymap` and `typemap` do the same. So whether an
  identity hasher is safe for `TypeId` keys is already answered: keys are
  compile-time types, never attacker input, and `TypeId`'s bits are already a
  hash. HashDoS does not apply. The only open question was the size of the win.
- #3840 / #3856 (foldhash on job-dispatch `String` maps) left the TypeId map on
  SipHash and named it as the next lead.

## 🧪 Apparatus

`2026-12-07-prospect-appstate-extension-hasher/apparatus.patch`: an `ExtMap` type
alias with a 6-line `IdHasher` in `state.rs`, and the three places that build the
map (`state.rs` ×2, `app.rs`, `test.rs`) switched to `ExtMap::default()`.

**Stubs list:**
1. `IdHasher::write` is `unreachable!()`. It relies on `TypeId`'s `Hash` impl calling
   only `write_u64`, which is a std implementation detail, not a guarantee. A
   production hasher must fold arbitrary bytes instead of panicking.
2. Only the runtime extension map was changed. `AppBuilder::extensions`
   (`app.rs`, build time) and the authorization `policies`/`scopes` maps stay on
   SipHash; they are not on the measured path.
3. No tests, no clippy, no docs. The `ExtMap` alias is `pub`, which a real change
   would keep `pub(crate)`.

## 📊 Assay

Conditions: cloud box, 4 vCPU, rustc 1.97.0, valgrind 3.22.0, `cargo build --release
-p autumn-web --bench job_dispatch`, `valgrind --tool=callgrind --branch-sim=no
--cache-sim=no`, Ir/job = (Ir at `--iterations 2000` − Ir at `--iterations 0`) / 2000.

**Riskiest assumption first (control caller graph):** `RandomState::hash_one::<&TypeId>`
inclusive = 1,457,346 Ir at n=2000, 37,346 at n=0 → **710 Ir/job = 2.58%** of the
control. Most of it comes through `AppState::extension::<AutumnConfig>`. The cap was
above the 1% kill line, so the treatment was built.

| Arm | Run | Base Ir (n=0) | Run Ir (n=2000) | Ir/job |
|---|---|---|---|---|
| control | 0 (caller-graph run) | 2,075,719 | 57,191,945 | 27,558 |
| control | 1 | 2,074,667 | 57,176,339 | 27,550 |
| control | 2 | 2,075,040 | 57,173,500 | 27,549 |
| control | 3 | 2,074,977 | 57,176,401 | 27,550 |
| treatment | 1 | 2,032,813 | 55,643,478 | 26,805 |
| treatment | 2 | 2,032,783 | 55,642,175 | 26,804 |
| treatment | 3 | 2,033,478 | 55,653,910 | 26,810 |

- Means (registered runs 1–3): control 27,550, treatment 26,806 → **−744 Ir/job, −2.70%**.
- Worst pairing (highest treatment vs lowest control): 26,810 vs 27,549 → −2.68%.
  Run-to-run spread is under 0.03%, far below the gap.
- dhat (n=500 minus n=0): control 32.016 allocs / 3,971.9 B per job, treatment
  identical. No rise.
- In the treatment, `hash_one::<&TypeId>` and `sip::Hasher::write` no longer appear
  in the inclusive profile.
- Worst case not probed: a map with many more extensions than this bench app
  installs. Lookup cost does not depend on entry count for either hasher, and with
  hashbrown the identity hasher spreads entries as well as `TypeId`'s own bits
  do, which is the same bet `http::Extensions` makes on every request.

## 🏁 Verdict

**Pursue.** −2.70% Ir/job against a 2.0% line, all three runs past it, no allocation
change. The extension lookup is also on the request path (extractors and middleware
call `AppState::extension`), so the saving is not limited to jobs; that path was not
measured here (`request_pipeline` is off limits by CLAUDE.md).

## 💰 Cost to productionize

Small, about one Bolt run:
1. (stub 1) An `IdHasher` whose `write` folds bytes (or falls back to foldhash,
   already a dependency) rather than panicking, with a unit test that `TypeId`
   lookups hit and a test that a non-`u64` write still hashes.
2. (stub 2) Decide whether `AppBuilder::extensions` and the authorization maps get
   the same alias. They are build-time, so only for consistency, not speed.
3. (stub 3) Keep the alias `pub(crate)`, clippy pedantic, no changelog fragment
   (not user-visible).
4. Gates: Bolt (re-profile `job_dispatch`, update `docs/perf/bolt/autumn-web/job_dispatch/`),
   Warden sign-off is not needed for HashDoS (keys are types) but welcome.

## 🔬 Reproduce

```bash
git checkout f6cf3cd
cargo build --release -p autumn-web --bench job_dispatch
BIN=$(ls -t target/release/deps/job_dispatch-* | grep -v '\.d$' | head -1)
for n in 0 2000; do valgrind --tool=callgrind --branch-sim=no --cache-sim=no \
  --callgrind-out-file=ctl-$n.out "$BIN" --iterations $n; done
git apply docs/reports/2026-12-07-prospect-appstate-extension-hasher/apparatus.patch
cargo build --release -p autumn-web --bench job_dispatch   # then repeat the loop as trt-$n.out
callgrind_annotate ctl-2000.out | grep 'PROGRAM TOTALS'      # (run − base) / 2000
```

The apparatus never merges. The production change starts clean under Bolt.

---

## Addendum: ADR 0048 recheck (due after 2026-12-07)

The 2026-11-23 report (kill) asked for a recheck at the first Prospect run after
2026-12-07, under its committed pre-registration
(`assay-prereg/2026-11-23-adr-0048-revisit-trigger-prereg.md`). Same lines, same rule.

- **Trigger 2:** the "Limits of the first slice" section of `docs/guide/wire-contracts.md`
  is byte-identical between `1fe2f6ca` (#3737, 2026-11-16) and trunk-dev `f6cf3cd`.
  Later commits to the file (#3755 jiff move, #3828 crates move) did not touch it. 37
  bullets, **+0 IDL-solvable items** against the ≥ 2 line.
- **Trigger 1:** `examples/mesh-catalog`, `examples/mesh-storefront` and
  `examples/reddit-clone` are still in the workspace; 0 contract services moved out.
- The ADR itself has not changed since #3703. No open PR touches the limits list.

**Verdict: kill (the deferral stands).** Recheck when the limits section next changes.
