# Keystone review: the Linux build fix is closed, and the three deferral ADRs still hold

- Date: 2026-12-14
- Scope: every open Keystone record with a metric or a trigger
  - `2026-11-30-keystone-linux-test-build-memory.md` (#3846): success metric
  - ADR 0012 (core crate decomposition), ADR 0013 (deny config sync),
    ADR 0014 (custom-domain issuance budget): revisit triggers
  - one new measure: how much of trunk-dev CI the concurrency group cancels
- Outcome: one metric closed, three deferrals re-checked (all hold; ADR 0012
  gets an amendment because one of its triggers fired in November and was
  answered without a crate split), one new deferral record. No new decision.

## 1. #3846 metric: closed

Metric: Linux `Build tests` jobs killed by the runner (exit 143), target 0 over
30 trunk-dev builds. The 2026-12-07 review counted 25 builds with no kill
through 2026-12-07 14:08 UTC.

Evidence (tier 2, Actions API, `ci.yml` runs on `trunk-dev` created
2026-12-07 14:09 UTC → 2026-12-14 14:09 UTC, no overlap with the last window):

| Measure | Before #3846 | 11-30 → 12-07 | 12-07 → 12-14 |
| --- | --- | --- | --- |
| `ci.yml` runs | – | 64 | 122 (13 success, 8 failure, 100 cancelled, 1 running) |
| Linux `Build tests` that finished | 14 | 25 | 40 |
| … killed by the runner | 3 (21%) | 0 | **0** |

65 finished builds since the fix, 0 kills (at the old rate, p ≈ 0.79^65 < 10⁻⁶).
The metric is met and closed. The `integration_tests` split stays deferred on
the same trigger (any Linux `Build tests` exit 143, or rustc peak > 14.5 GB);
the 2027-03-01 review can be skipped unless that trigger fires.

## 2. ADR 0012 (core crate decomposition): holds, with an amendment

| Trigger | State |
| --- | --- |
| Second maintainer, ≥3 merge conflicts on one of the four files in a quarter | Not fired. Since 2026-09-15, 876 of 948 trunk-dev commits (92%) are one human author; the rest are dependabot and AI assistants. |
| ≥3 CI compile/link resource incidents in 90 days | **Fired in November** (3 Linux `Build tests` OOM kills in 14 builds, 11-16 → 11-30). Answered by #3846 (build ordering, ~0 engineer-weeks) instead of a crate split. 0 kills in 65 builds since. |
| Dated commitment to publish one subsystem alone | Not fired. |

The default path also happened on its own. All four files were split into
same-crate topic modules in ordinary PRs, with no API change and no review:
`config.rs` (#3905, 12-06), `app.rs` (#3906, 12-07), `job.rs` (#3925, 12-08),
`router.rs` (#3930, 12-08). The largest non-test file in `crates/autumn-web/src`
is now `db.rs` (9,531 lines); the four `tests.rs` files are the largest overall.
That is what the ADR predicted: a two-way door, opened by the maintainer in PRs
when it got locally painful. ADR 0012 gets a dated amendment recording both.

## 3. ADR 0013 (deny.toml / deny-sqlite.toml sync): holds

- Still two configs (`deny.toml`, `deny-sqlite.toml`); no third backend graph.
- Parsed both today: `[advisories].ignore`, `[licenses].allow` and `[sources]`
  are equal. One shared waiver (`RUSTSEC-2026-0440`). #4026 (12-14) edited both
  files in one PR, the fifth hand-synced edit with no drift.
- No test compares them yet. Still a PR-level fix for whoever next touches them.

## 4. ADR 0014 (custom-domain issuance budget): holds

- `docs/guide/tls.md:989-994` still says "Run custom domains on a single host"
  (HTTP-01 token map and certificate store are per-process).
- #2644 (the single-instance fixes) closed 2026-10-29.
- No operator report of multi-replica custom-domain issuance in issues.
  Fleet-wide coordination stays deferred.

## 5. New deferral record: trunk-dev `cancel-in-progress`

**Decision:** whether trunk-dev pushes should stop cancelling the in-progress
`ci.yml` run (`concurrency.cancel-in-progress: true` applies to `github.ref`
too, `ci.yml:9-11`).

**Evidence (tier 2, same window):** 100 of 122 trunk-dev runs (82%) were
cancelled, up from 69% on 12-07. Between consecutive completed runs, the
median suspect set is 6 first-parent commits (range 1–13). Trunk-dev was red
for about 54 of 168 hours, almost all in one streak (12-09 01:24 → 12-11 03:57).
The causes were found every time, and none depended on knowing which of the
batched commits came first:

- the new CLI exit-count ratchet (#3937, 12-09) went red as soon as #3954,
  branched before it, merged more `process::exit` calls (a one-off skew on a
  new baseline; #3969/#3965 repaired it);
- a new advisory in `Supply chain (cargo-deny)` (external, not merge-caused);
- the Windows SQLite fleet flake (fixed by #4031);
- `Migration guide coverage` on 12-13.

**Door class:** two-way. Reversal is one line in `ci.yml`, minutes. Not an RFC.

**Default path:** keep cancelling. Running every trunk-dev push to completion
would add roughly 5× trunk-dev CI minutes (122 runs instead of ~22) to name a
culprit that was never in doubt this week.

**Seam kept open:** the concurrency group key. A trunk-dev-only
`cancel-in-progress: ${{ github.event_name == 'pull_request' }}` is the whole
change.

**Trigger to revisit:** ≥3 trunk-dev reds in 30 days whose cause could not be
pinned to one commit of the suspect set without re-running CI on intermediate
commits.

## Noted, not decided

- 19 ADR numbers are used twice or more (0005, 0012, 0015–0017, 0021, 0025,
  0027, 0031, 0033, 0035, 0036, 0039, 0045–0047, 0052, 0054, 0056). No measured
  cost (no broken reference found); a uniqueness check is a PR-level call.

## Reproduce

```bash
git fetch --unshallow origin trunk-dev   # history queries are wrong on a shallow clone

# runs and their conclusions
gh api "repos/autumn-foundation/autumn/actions/workflows/ci.yml/runs?branch=trunk-dev&per_page=100&page=N&created=>=2026-12-07" \
  --jq '.workflow_runs[] | "\(.id) \(.created_at) \(.conclusion) \(.head_sha[0:7])"' > runs.txt
# Linux Build tests per run
while read id t c s; do
  gh api "repos/autumn-foundation/autumn/actions/runs/$id/jobs?per_page=100&filter=latest" \
    --jq ".jobs[] | select(.name|test(\"Build tests\")) | \"$id $t \(.name) \(.conclusion)\""
done < runs.txt
# suspect set between consecutive completed runs
git rev-list --count --first-parent <prev_sha>..<sha>

# ADR 0012
git log origin/trunk-dev --since=2026-09-15 --format='%an' | sort | uniq -c | sort -rn
find crates/autumn-web/src -name '*.rs' -exec wc -l {} + | sort -n | tail -6
# ADR 0013
python3 -c "import tomllib as t;a=t.load(open('deny.toml','rb'));b=t.load(open('deny-sqlite.toml','rb'));print([a[s].get(k)==b[s].get(k) for s,k in [('advisories','ignore'),('licenses','allow')]], a.get('sources')==b.get('sources'))"
# ADR 0014
grep -n "single host" docs/guide/tls.md
```
