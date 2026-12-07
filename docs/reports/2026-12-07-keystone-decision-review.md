# Keystone review: the Linux test-build fix holds, and the migration-guide fragments are not needed

- Date: 2026-12-07
- Scope: two earlier Keystone records, checked against the data since they were written
  - `2026-11-30-keystone-linux-test-build-memory.md` (#3846, merged 2026-11-30 22:11 UTC)
  - `2026-11-16-keystone-migration-guide-merge-conflicts.md` (#3742)
- Outcome: one metric check (holds), one negative result (recommendation withdrawn).
  No new decision.

## 1. `Build tests (ubuntu-latest)` runner kills after #3846

#3846 builds the `integration_tests` binary first and alone on Linux, so its
~13.2 GB rustc peak no longer overlaps the other test targets. Success metric:
Linux `Build tests` jobs killed by the runner (exit 143), target 0 over the next
30 trunk-dev builds. Deferral trigger for splitting `integration_tests`: any
such kill.

Evidence (tier 2, Actions API, every `ci.yml` run on `trunk-dev` created after
2026-11-30 22:12 UTC, through 2026-12-07 14:08 UTC):

| Measure | Before #3846 (11-16..11-30) | After #3846 |
| --- | --- | --- |
| `ci.yml` runs on trunk-dev | – | 64 (12 success, 7 failure, 44 cancelled, 1 running) |
| Linux `Build tests` jobs that finished | 14 | 25 |
| … killed by the runner | 3 (21%) | **0** |
| … cancelled | – | 27, all in runs cancelled by the concurrency group |

At the old rate, 25 builds with no kill has a probability of about
0.79^25 ≈ 0.3%. The fix holds. The deferral trigger has not fired. 25 of the 30
builds are in; the next run closes the metric.

The lanes the 11-30 memo did not measure also show no kill in this window.
`Test (Docker)` finished 28 times with one failure, which was the `Start the
Ledger plan server` step. `Coverage (workspace)` finished 15 times with one
failure, the `autumn-edge` 502 test that CI health already tracks. The one
`Build tests` failure, on `macos-15-intel`, was in `upload-artifact`.

**Decision:** none. The `integration_tests` split stays deferred. Same trigger,
same review date (2027-03-01).

## 2. `docs/migrations/next.md` conflicts: negative result

The 11-16 memo found `next.md` was the repo's top merge-conflict file: 20 of 49
conflicted merges in 61 days, and in 19% of commits. It recommended
`docs/migrations/next.d/` fragments, on the pattern `changelog.d/` uses. That was
never built.

Evidence (tier 2, the same `git merge-tree` replay as the 11-16 memo, over every
remote branch, merges since 2026-11-16):

| Measure | 09-16..11-16 | 11-16..12-07 |
| --- | --- | --- |
| Merge commits replayed | 81 (1.33/day) | 26 (1.24/day) |
| Merges with a conflict | 49 | 18 |
| … with a conflict in `next.md` | **20** | **0** |
| trunk-dev commits touching `next.md` | 59 of 306 in 30 days (19%) | 8 of 113 (7%) |

The merge rate is about the same, so the drop is not a sampling gap. The
mechanism is the 0.11.0 release on 11-17 and 11-18. It folded `next.md` into
`0.11.0.md` (963 lines out). Since then 7% of commits edit it, against 19%
before. The file now has 389 lines.

Where the conflicts are now: 10 of the 18 are one long-lived branch merging
`trunk-dev` into itself repeatedly (`autumn-ui`: its own ADR, README and widget
modules). One is a branch cut before the `crates/` move (#3828), which
conflicted in about 120 files. No shared file shows the always-conflicts
pattern `next.md` had. The top file, `skills/autumn-web/SKILL.md`, has 6
conflicts, 5 of them on that one branch.

**Decision:** withdraw the `next.d/` recommendation. It no longer clears the
impact floor. Building it costs about 1 engineer-week and would remove no
conflicts at today's rate. It stays a two-way door that can be built later.

**Trigger to revisit:** 5 or more conflicted merges in `docs/migrations/next.md`
in any 30-day window. The breaking-change wave before a release is the likely
time. Re-run the replay below before the next release prep.

## Not decided, noted

- Duplicate ADR numbers: `0047`, `0052`, `0054` and `0056` each name two ADRs.
  The cost was not measured. The replay shows no conflict from it. Renaming
  would break existing links. No decision.
- 44 of 64 trunk-dev `ci.yml` runs (69%) were cancelled by the concurrency
  group, so most trunk-dev commits get no full CI result of their own. Its
  cost was not measured. No decision.

## 🔬 Reproduce

```bash
# 1. Linux Build tests outcomes since #3846
gh api "repos/autumn-foundation/autumn/actions/workflows/ci.yml/runs?branch=trunk-dev&per_page=100&created=>2026-11-30T22:12:00Z" \
  --jq '.workflow_runs[] | "\(.id) \(.conclusion)"' > runs.txt
for id in $(awk '{print $1}' runs.txt); do
  gh api "repos/autumn-foundation/autumn/actions/runs/$id/jobs?per_page=100&filter=latest" \
    --jq '.jobs[] | select(.name|test("Build tests|Test \\(Docker\\)|Coverage")) | "\(.name)|\(.conclusion)"' \
  | sed "s/^/$id|/"
done > jobs.txt   # the jobs API returns 5xx on some calls; retry those
cut -d'|' -f2,3 jobs.txt | sort | uniq -c

# 2. Merge-conflict replay (needs full history: git fetch --unshallow)
git fetch origin '+refs/heads/*:refs/remotes/origin/*'
git rev-list --merges --remotes=origin --since=2026-11-16 > merges.txt
: > conf.txt
while read m; do
  p=($(git rev-list --parents -n1 "$m")); [ ${#p[@]} -ne 3 ] && continue
  out=$(git merge-tree --write-tree --name-only --no-messages "${p[1]}" "${p[2]}")
  [ $? -eq 1 ] && echo "$out" | tail -n +2 | grep -v '^$' | sed "s|^|$m |" >> conf.txt
done < merges.txt
awk '{print $2}' conf.txt | sort | uniq -c | sort -rn | head
git log origin/trunk-dev --since=2026-11-16 --format=%H -- docs/migrations/next.md | wc -l
```
