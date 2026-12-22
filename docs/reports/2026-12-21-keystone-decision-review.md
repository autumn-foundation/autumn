# Keystone review: the CI build cache has been off since 2026-12-17, and the next.md trigger fired without a case for fragments

- Date: 2026-12-21
- Scope: the open Keystone triggers (next.md conflicts from #3742/#3917,
  trunk-dev `cancel-in-progress` from #4032, ADR 0013, ADR 0014), plus one new
  measure found while reading the trunk-dev runs: the kache S3 remote.
- Outcome: one findings item that needs a maintainer (rotate the kache S3
  keys), one fitness function in this PR (a probe that names a rejected key
  on the run), one trigger re-examined and re-deferred with a tighter trigger,
  one cheap alternative rejected by a spike, three records re-checked (hold).
  No RFC.

## 1. Findings: the kache S3 remote rejects the CI keys

### 🎯 Scope

Every `ci.yml` run on `trunk-dev` that finished (success or failure) from
2026-11-25 to 2026-12-21: 67 runs. For each, the `Build tests (ubuntu-latest)`
job log and the per-job durations. See 🔬 Reproduce.

### 📈 Evidence (tier 2, Actions API and job logs)

From run 50128081049 (2026-12-17 18:36 UTC) on, every Linux test build log
has the same lines:

```
error: downloading manifest to merge: the store does not know this access key ID: … PermissionDenied (permanent)
| Failed downloads | 2486 |
| Failed uploads   | 848  |
```

| Measure | 56 runs, 11-25 → 12-17 16:13 | 10 runs, 12-17 18:36 → 12-21 |
| --- | --- | --- |
| Linux test builds with a rejected key | 0 | **10** |
| Artifacts downloaded from the store, per build | 2–285 | **0** (2,486–2,501 failed) |
| Linux test builds under 20 min (warm) | 13 | 0 (33–39 min) |

The Windows test build and `Test (Docker)` logs show the same error. The
uploads fail too, so no protected-ref push has refilled the store since.

Cost, on runs with today's 64-job shape (9 before, 9 after):

| Per trunk-dev run | Before (12-14 → 12-17 16:13) | After (12-17 18:36 → 12-21) |
| --- | --- | --- |
| Job minutes, median | 904 | 1,050 (+16%) |
| Longest job (wall), median | 76 min | 99 min (+30%) |
| `Run Docker-dependent tests` step, median (max) | 71 (85) min | 92 (103) min |

The first run after the change hit the Docker step's 90-minute limit
(50128081049). #4093 then raised the limit to 120, and its `ci.yml` comment
explains it as test growth ("the passing runs took 79-87 min"). The step had
taken 43–85 min the three days before. Today it takes up to 103 min, 17 min
under the new limit.

### 💡 Mechanism

kache handles a rejected key the way it handles a cold store: each download
fails, rustc runs, the job passes. Nothing in the run says the cache is off.
The repository did not change on 2026-12-17 (no commit to
`.github/actions/kache` between #4021 on 12-14 and today), so the key itself
stopped working: deleted, rotated, or expired at the store. That is outside
the repository and cannot be confirmed from here.

### 🔧 Decision

- **Needs a maintainer:** issue new read and write tokens for the bucket and
  update `AUTUMN_KACHE_S3_READ_ACCESS_KEY_ID`/`_SECRET_ACCESS_KEY` and
  `AUTUMN_KACHE_S3_WRITE_ACCESS_KEY_ID`/`_SECRET_ACCESS_KEY` in the
  repository secrets. Then the first trunk-dev push refills the store.
- **In this PR (fitness function):** `.github/actions/kache/probe-s3.sh`. The
  kache action's `backend` step makes one signed `ListObjectsV2`
  (`max-keys=1`) with the key the job will use. A 4xx answer writes a
  `kache S3 key rejected` warning annotation with the S3 error code
  (`InvalidAccessKeyId`, `SignatureDoesNotMatch`) and a line in the job
  summary. No answer in 20 s writes `kache S3 remote unreachable`. The probe
  never fails the job. Tested against a local S3 server with signature
  checks: a valid key → ok, a deleted key → `InvalidAccessKeyId`, a wrong
  secret → `SignatureDoesNotMatch`, a closed port → unreachable. A protected
  ref probes the write key, others probe the read key.
- Door class: two-way. Reversal: delete one step and one file, minutes.

### ⚖️ Alternatives

- **Do nothing / decide later.** The next rejected or expired key costs the
  same, silently: on this week's numbers, about 150 job minutes and 20 min of
  wall time per trunk-dev run, plus timeouts raised to fit a cold build.
- **Fail the job on a rejected key.** Rejected: a cache outage would turn
  every PR red. The build is correct without the cache, only slower.
- **Fall back to the GitHub Actions cache on a rejected key.** Not done. The
  store held up to 46 GiB per Linux build (2026-12-13, see the action's
  comment), far above the GitHub cache's 10 GB per repository, so the fallback
  would thrash and add save time. It is a PR-level call if anyone wants to
  measure it.

### 📊 Success metric

Runs with a rejected key that carry the warning: 0 of 10 today → every one.
Once the keys are rotated: Linux test builds with 0 downloads → 0, and the
Docker step median back under 85 min. Re-check at the next review.

## 2. next.md conflicts: the trigger fired, fragments still do not clear the floor

#3917 withdrew the `next.d/` fragment proposal (#3742) with the trigger "≥5
`next.md` conflicts in 30 days".

### 📈 Evidence (tier 2, merge replay)

Every merge commit on the 978 remote branches since 2026-11-21, replayed with
`git merge-tree`:

| Measure | Value |
| --- | --- |
| Merge commits replayed | 65 |
| With a conflict | 40 (62%) |
| … in `docs/migrations/next.md` | **14 (trigger fired)** |
| … of those, in the ADR 0061 typed-ID stack (6 branches, 12-20 → 12-21) | 11 |
| … of those, on one branch (`api-gate`, 12-09) | 3 |
| Merges whose **only** conflict is `next.md` | 3 (7.5% of conflicted) |
| Merges whose conflicts are only `next.md` + `skills/autumn-web/references/api-reference.md` | 8 |
| Resolutions that lost or duplicated a `###` section | **0 of 14** |
| trunk-dev commits touching `next.md` since 11-21 | 25 of 271 (9%) |

The other conflicts follow the same pattern as on 12-07: waves from one
effort. `autumn-ui` (12-01 → 12-03, `docs/adr/0054`, the crate README,
`widgets/mod.rs`) and the typed-ID stack (`docs/adr/0061`, `next.md`,
`api-reference.md`). Each of the 7 typed-ID stages adds a breaking-change
section, an API reference line and an ADR stage note, in parallel.

### Spike: `merge=union` on next.md (rejected)

The cheapest fix is a `.gitattributes` line, `docs/migrations/next.md
merge=union`. Replayed on the 14 merges, it made 7 merges clean. In 6 of the
14 the merged `next.md` differs from the resolution the author wrote. Union
keeps one copy of lines both sides share (`**Before (`{X.Y}`):**`, a code
fence), so two new sections interleave into broken Markdown, and git reports
success. Silent corruption of the migration guide is worse than a conflict.
Do not add it.

### Decision: re-deferred

- `next.d/` fragments would make 3 of 40 conflicted merges clean (7.5%),
  under the 20% floor. Most `next.md` conflicts sit next to an
  `api-reference.md` conflict in the same merge, and that file has no
  fragment form. Every resolution was correct.
- Door class: two-way. Fragments are about 1 engineer-week (gate, release
  fold, Folio's docs checks).
- New trigger: a resolution that loses or duplicates a `next.md` section, or
  ≥5 merges in 30 days whose only conflict is `next.md`. Today: 0 and 3.

## 3. trunk-dev `cancel-in-progress` (#4032): holds

2026-12-14 14:09 → 2026-12-21: 66 runs, 48 cancelled (73%), 9 success,
8 failure. Seven reds are named by their failing job, and none needed the
order of the batched commits:

- `Coverage` lanes, 5 runs: the runner killed the instrumented link (swap
  added in #4131, 12-20) and the autumn-edge closed-port flake (#4149);
- `Test (Docker)` 12-17: the 90-minute limit, on the first cold build (§1);
- `Build tests (windows-latest)` 12-20: `install-action` bash startup
  failure, a runner-image fault.

The eighth (50406070523) returned HTTP 502 on its jobs listing. 0
unattributable reds. Trigger (≥3 in 30 days) not fired.

## 4. ADR 0013 and ADR 0014: hold

- ADR 0013: `deny.toml` and `deny-sqlite.toml` still match on
  `[advisories].ignore`, `[licenses].allow` and `[sources]`. Both now carry
  0 waivers (#4146 dropped the last).
- ADR 0014: `docs/guide/tls.md:994` still says "Run custom domains on a
  single host".

## 🔬 Reproduce

```bash
git fetch --unshallow origin trunk-dev
git fetch origin '+refs/heads/*:refs/remotes/origin/*'

# §1: finished trunk-dev runs, then each Linux test build's cache summary
gh api "repos/autumn-foundation/autumn/actions/workflows/ci.yml/runs?branch=trunk-dev&per_page=100&page=N&created=>=2026-11-25" \
  --jq '.workflow_runs[] | select(.conclusion=="success" or .conclusion=="failure") | "\(.id) \(.created_at)"' > done.txt
while read id t; do
  j=$(gh api "repos/autumn-foundation/autumn/actions/runs/$id/jobs?per_page=100&filter=latest" \
    --jq '.jobs[] | select(.name|test("^Build tests \\(ubuntu")) | .id')
  gh api "repos/autumn-foundation/autumn/actions/jobs/$j/logs" > log.txt
  echo "$t rejected=$(grep -c 'does not know this access key' log.txt) $(grep -o 'Failed downloads | [0-9]*' log.txt | tail -1) $(grep -o '| Downloaded | [0-9]*' log.txt | head -1)"
done < done.txt
# job minutes, longest job and Docker step per run
gh api "repos/autumn-foundation/autumn/actions/runs/$id/jobs?per_page=100&filter=latest" \
  --jq '[.jobs[] | select(.completed_at and .started_at and .conclusion!="skipped")
         | ((.completed_at|fromdateiso8601)-(.started_at|fromdateiso8601))/60] | "\(add) \(max)"'

# §1 probe, against any S3 server
BUCKET=… ENDPOINT=… REGION=… PROBE_KEY=… PROBE_SECRET=… bash .github/actions/kache/probe-s3.sh

# §2: replay
git rev-list --merges --remotes=origin --since=2026-11-21 > merges.txt
while read m; do
  p=($(git rev-list --parents -n1 "$m")); [ ${#p[@]} -ne 3 ] && continue
  out=$(git merge-tree --write-tree --name-only --no-messages "${p[1]}" "${p[2]}")
  [ $? -eq 1 ] && echo "$out" | tail -n +2 | grep -v '^$' | sed "s|^|$m |"
done < merges.txt > conf.txt
awk '{print $2}' conf.txt | sort | uniq -c | sort -rn | head
# union spike: same replay with a local attribute, then compare to the real merge
printf 'docs/migrations/next.md merge=union\n' > "$(git rev-parse --git-dir)/info/attributes"
#   tree=$(git merge-tree --write-tree … | head -1); diff <(git show $tree:docs/migrations/next.md) <(git show $m:docs/migrations/next.md)
# lost sections: `###` headings in the merge vs (both parents' headings, minus ones deleted from the base)

# §4
python3 -c "import tomllib as t;a=t.load(open('deny.toml','rb'));b=t.load(open('deny-sqlite.toml','rb'));print(a['advisories'].get('ignore'),b['advisories'].get('ignore'),a['licenses']['allow']==b['licenses']['allow'],a.get('sources')==b.get('sources'))"
grep -n "single host" docs/guide/tls.md
```
