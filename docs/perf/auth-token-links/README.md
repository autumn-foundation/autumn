# The emailed account links: find the account by index

`autumn generate auth` mails three kinds of links: confirm the email address,
confirm a new address, and reset the password. Each link finds the account by
the SHA-256 digest of its token. The generated migration had no index on the two
digest columns, so each click read the whole users table. It now creates one
partial index for each.

## Workload and fixture

* Harness: `run.sh`. It boots an app that `autumn generate auth User` wrote and
  sends it HTTP requests only (`drive.py`). The tokens come from the mails of
  the app.
* `fixture.sql`: 10k / 100k / 1M accounts, 1.3 sessions and 0.3 remember-me rows
  per account. 6% of the accounts never confirmed and keep an expired digest,
  1.5% have an unused reset digest, 0.3% wait for an address change, and 5% have
  a dead row version.
* 4,975 requests: 4,000 account pages, 400 sign-ins (one in ten with a wrong
  password), 200 sign-ups, 230 clicks on a confirmation link (40 of them on a
  used link), 60 forgotten passwords with 45 resets, and 20 address changes. The
  mix is an assumption.

Postgres 16, autovacuum off. Buffers are `shared_blks_hit + shared_blks_read`
from `pg_stat_statements`. All tables fit in `shared_buffers`, so the disk reads
say nothing.

## Profile before (`baseline/`)

Share of all buffers of the workload:

| statement | calls | 10k | 100k | 1M | buffers per call, 1M |
|:--|--:|--:|--:|--:|--:|
| **confirm the email address** | 230 | 48.7% | 81.6% | 77.3% | 20,669 |
| **find the account of a reset link** | 45 | 3.6% | 7.9% | 15.1% | 20,662 |
| **find the account of an address change** | 20 | 1.7% | 2.6% | 6.7% | 20,661 |
| all three | 295 | **54.0%** | **92.0%** | **99.1%** | |

The three are 2.6% of the statements. The top two by calls are the session and
the account of each page, 36.0% each, 4 to 5 buffers per call.

## Plan

Confirm the email address at 1M accounts (`explain-1000000.txt`):

```text
before  Seq Scan on users                                    buffers 20,670, rows removed 1,000,199
after   Index Scan using idx_users_confirm_token_digest      buffers 4
```

A click on a used or made-up link reads the same 20,670 buffers before, and 3
after. At 1M accounts the two `SELECT`s also start two parallel workers before.

## Results

The whole workload:

| accounts | buffers | rows read by sequential scans | statements |
|--:|--:|--:|--:|
| 10k | 99,503 → 50,091 (−49.7%) | 2,580,704 → 0 | 11,177 = |
| 100k | 581,942 → 51,417 (−91.2%) | 25,974,342 → 0 | 11,210 = |
| 1M | 6,153,461 → 61,390 (−99.0%) | 295,011,568 → 0 | 11,176 = |

Before, the cost follows the number of accounts. After, it does not. Temp blocks
are 0 in all runs. `idx_scan` is 45 for the reset index and 250 to 270 for the
confirm index.

## Write cost

| | 10k accounts |
|:--|--:|
| WAL records, whole workload | 5,162 → 5,997 (+16.2%) |
| WAL bytes, whole workload | 4,190,526 → 4,483,038 (+7.0%) |
| HOT updates of `users` | 701 → 391 of 732 |
| buffers of a sign-up `INSERT` | 6.3 → 8.5 |

A write that sets or clears a digest is no longer a HOT update. A sign-in, which
writes the lockout columns, still is. At 100k and 1M accounts the WAL falls
(21.4 → 10.6 MB and 160 → 13 MB). Do not read that as a saving of the index: the
first full scan removes the dead row versions of the fixture and logs each page.
In production, vacuum does that work.

Size at 1M accounts: 1.4 MB (reset) and 5.9 MB (confirm) when built, next to
78 MB for the unique index on `email`. A partial index holds only accounts with a
digest.

For an app that already has accounts, `CREATE INDEX CONCURRENTLY` took 0.2 s for
each index at 1M accounts. It takes `SHARE UPDATE EXCLUSIVE`, which does not
block reads or writes. In a new app the indexes come in the migration that
creates the table.

## Equivalence

* `equivalence.sql` runs the three lookups for 162 digests (live, expired,
  unknown, empty and NULL) at three times, and hashes each answer. It also hashes
  the accounts and the sessions after the requests. All hashes in `baseline/` and
  `after/` are the same at each size, and so are the 4,975 HTTP statuses.
* The indexes are not unique, so no write can fail that did not fail before.
* `= $1` is never true for NULL, so Postgres and SQLite can use an index with
  `WHERE … IS NOT NULL`, also for a prepared statement with a generic plan.
* A unit test in `crates/autumn-cli/src/generate/auth/tests.rs` runs the SQLite
  migration and checks that the three lookups use the indexes.

## Reproduce

```bash
cargo build -p autumn-cli
target/debug/autumn new app && cd app && ../target/debug/autumn generate auth User
printf '\n[mail]\ntransport = "file"\n' >> autumn.toml
# Cargo.toml: patch autumn-web to this checkout, and set opt-level = 3 for
# bcrypt and blowfish under [profile.dev.package], or each sign-in takes seconds.
cargo build && cd ..
export DATABASE_URL_BASE=postgres://root:root@127.0.0.1:5432
docs/perf/auth-token-links/run.sh app /tmp/links 10000 100000 1000000
```

For the baseline, generate the app with the CLI of the first commit of this
change.
