# `set_{plural}`: write only the links that differ

`repo.set_tags(post_id, &tag_ids)` replaces the tags of a post. An edit form
sends all the tags again with each save, and most saves do not change them. The
generated method deleted every link of the post and inserted every link again.
It now reads and locks the links, then deletes the stale ones and inserts the
missing ones.

## Workload and fixture

* Harness: `crates/autumn-web/tests/integration/m2m_set_links_profile.rs`. It
  drives the generated repository, not copied SQL.
* `fixture.sql`: a blog with 50k / 200k / 800k posts and 0.25M / 1.0M / 4.2M
  links. 10% of the posts have no tag, 80% have 1 to 8, 10% have 9 to 25. Tag
  popularity is skewed. 15% of the posts are drafts, 5% dead tuples.
* 4,000 actions: 60% show a post with its tags, 5% list the newest 20 posts
  with their tags, 7% publish a post with tags, 25% save an edit form, 3% add
  one tag. Of the edits, 80% leave the tags as they were, 15% swap one and 5%
  choose new ones. The mix is an assumption: an app with more reads for each
  save gains less.

Postgres 16, `pg_stat_statements.track = all`, autovacuum off. Buffers are
`shared_blks_hit + shared_blks_read`. The harness leaves its own statements out.

## Profile before (`baseline.txt`, 200k posts)

| statement | calls | % of calls | buffers | % of buffers | % of WAL bytes |
|:--|--:|--:|--:|--:|--:|
| **insert links** (`set_tags`, and 116 `add_tag`) | 1,238 | 5.4% | 158,249 | **55.6%** | 24.5% |
| load the tags of the posts on a page | 3,627 | 15.7% | 86,736 | 30.4% | 31.4% |
| load a post | 3,443 | 14.9% | 13,959 | 4.9% | 24.7% |
| update a post | 982 | 4.2% | 12,577 | 4.4% | 17.6% |
| **`set_tags`: delete links** | 1,239 | 5.4% | 9,654 | **3.4%** | 1.3% |
| everything else | 12,585 | 54.4% | 3,688 | 1.3% | 0.5% |

The two link writes are 68.6% / 58.9% / 58.0% of the buffers at the three
sizes. An inserted link costs about 24 buffers: the heap, two indexes, and a
foreign-key check that locks the post row and the tag row.

## Results

The whole workload:

| posts | buffers | WAL records | WAL bytes | statements | links inserted | dead links |
|--:|--:|--:|--:|--:|--:|--:|
| 50k | 215,896 → 115,015 (−46.7%) | 44,863 → 21,487 (−52%) | −12.2% | 23,121 → 22,575 | 6,224 → 1,845 | 4,674 → 295 |
| 200k | 284,863 → 169,568 (−40.5%) | 48,026 → 23,642 (−51%) | −12.2% | 23,114 → 22,580 | 6,512 → 1,904 | 4,942 → 334 |
| 800k | 297,288 → 178,500 (−40.0%) | 49,764 → 24,706 (−50%) | −18.9% | 23,131 → 22,573 | 6,690 → 1,939 | 5,100 → 349 |

The dead links leave out the ones that the 50k fixture starts with. Most of the
WAL bytes are full-page images, which the first write to a page after a
checkpoint costs in both forms.

One `set_tags`, 800k posts:

| tags | change | buffers | WAL records |
|--:|:--|--:|--:|
| 5 | none | 148 → 10 | 32 → 5 |
| 5 | one swapped | 138 → 39 | 31 → 12 |
| 5 | all new | 130 → 140 | 31 → 37 |
| 25 | none | 682 → 32 | 153 → 25 |
| 25 | one swapped | 680 → 61 | 152 → 32 |
| 25 | all new | 632 → 666 | 153 → 178 |
| 100 | none | 2,759 → 151 | 604 → 101 |
| 100 | one swapped | 2,779 → 210 | 604 → 108 |
| 100 | all new | 2,605 → 2,721 | 606 → 713 |

A call that keeps nothing costs more: one more statement, 4% to 8% more buffers from 5 tags up,
and 16% to 19% more WAL records, because the read locks each link that the
delete then removes. A call that changes nothing sends one statement, not two.
Temp blocks are 0 in all runs. The plans are in `explain-before.txt` and
`explain-after.txt`.

## Equivalence

* The harness hashes the posts and the links left, and every page read on the
  way. All hashes in `baseline.txt` and `after.txt` are the same.
* `set_tags_writes_only_the_links_that_differ`
  (`examples/reddit-clone/tests/m2m_pg_integration.rs`) goes from each of the 16
  subsets of four tags to each other one. The links that stay keep their row. An
  unknown tag still fails and changes nothing.
* Locks: the delete locked every link of the post. `FOR UPDATE` takes the same
  lock on the same rows, in the same index order. So two calls for one post
  still wait for each other
  (`set_tags_waits_for_a_concurrent_unlink`). The foreign-key checks of the
  links that stay are gone, and with them a shared lock on each of those tags.
* A link that stays keeps its row, so other columns of the join table, such as
  a `created_at` default, keep their values. The old form reset them. Triggers
  on the join table fire only for the links that change.

## Reproduce

```bash
export M2M_SET_PROFILE_DATABASE_URL=postgres://…   # Postgres 16, pg_stat_statements preloaded
cargo test -p autumn-web --features test-support --test integration_tests \
  m2m_set_links_profile -- --ignored --nocapture
psql "$M2M_SET_PROFILE_DATABASE_URL" -f docs/perf/m2m-set-links/explain-after.sql
```

For the baseline, run the same on the first commit of this change.
