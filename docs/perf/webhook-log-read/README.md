# Webhook delivery: read the stored log only for a failure

Harness: `extract_sql.py` writes the SQL that
`crates/autumn-web/src/webhook_outbound/sql_store.rs` ships as two pgbench delivery
scripts, in the order the store issues it. `run.sh <N>` runs N deliveries on
the 1,000,000-log fixture of `../webhook-reactivate/` (`fixture.sql`) and
prints `../webhook-reactivate/report.sql`. `explain.sh` plans the read.
Artifacts: `baseline-<N>.txt`, `explain.txt` (commit before the change);
`after-<N>.txt`.

Reproduce: Postgres 16 with `pg_stat_statements` preloaded and autovacuum
off, PG* env set, then `run.sh 20000` and `explain.sh`. For the baseline, run
`SQL_STORE_RS=<(git show HEAD~1:crates/autumn-web/src/webhook_outbound/sql_store.rs) run.sh 20000`.
`extract_sql.py` reads the stored log for every outcome unless the source
gates it on `reads_stored_log`, so one script measures both versions.

Fixture: 200 subscriptions (194 healthy, 3 flaky, 2 disabled, 1 failed) and
1,000,000 delivery logs over 30 days (97.5% 2xx, 1% retrying, 1% DLQ, 0.5%
pending), receivers zipf-skewed. Workload: 98% a first-attempt success, 2% a
500 then a success on attempt 2, receiver drawn zipf(1.2), seeded.

## Mechanism

`log_with_outcome` writes every delivery log. It opened its transaction with
`SELECT … FROM autumn_webhook_deliveries WHERE id = $1` and fed the row to
`log_delivery_repeats_failure`. That answer, `counted`, is used in one arm:
`Outcome::Failure if counted`. A pending log (the dispatch write, and the
pre-send write of a retry) and a success never consult it, and
`log_delivery_repeats_failure` is `false` for any success. So two of the
three log writes of every delivery paid for a primary-key probe whose result
was dropped.

The change reads the stored log only when `reads_stored_log(log)`: when the
outcome is a failure. The upsert's own `WHERE` (`SKIP_IGNORED_SQL`) still
checks the stored row for every outcome, so the final-success and
stale-attempt rules are unchanged.

## Profile (baseline, N = 20,000)

| statement | calls | % calls | buffers | % buffers |
| --- | ---: | ---: | ---: | ---: |
| log `INSERT … ON CONFLICT` | 40,854 | 22.3 | 439,590 | 46.1 |
| **stored log `SELECT … WHERE id = $1`** | **61,281** | **33.4** | **226,067** | **23.7** |
| subscription by id | 20,854 | 11.4 | 104,270 | 10.9 |
| active subscriptions (dispatch) | 20,000 | 10.9 | 100,003 | 10.5 |
| `REACTIVATE_SQL` | 40,000 | 21.8 | 80,880 | 8.5 |

The read's plan (`explain.txt`) is a primary-key Index Scan: 3 buffers for a
new id, 4 for an existing one. It is inherent per call. 40,854 of its 61,281
calls came from `log_with_outcome`, and 427 of those were failures.

## Measurement (pg_stat_statements, same fixture, same session)

| | N | before | after | delta |
| --- | ---: | ---: | ---: | ---: |
| stored-log `SELECT` calls | 20,000 | 61,281 | 20,854 | −66.0% |
| stored-log `SELECT` buffers | 20,000 | 226,067 | 83,887 | **−62.9%** |
| workload statements | 20,000 | 183,432 | 143,005 | −22.0% |
| workload buffers | 20,000 | 953,814 | 811,686 | −14.9% |
| workload statements | 5,000 | 45,792 | 35,695 | −22.0% |
| workload buffers | 5,000 | 237,992 | 202,514 | −14.9% |
| workload statements | 50,000 | 458,072 | 357,065 | −22.1% |
| workload buffers | 50,000 | 2,381,683 | 2,026,655 | −14.9% |
| WAL bytes (pg_stat_statements) | 20,000 | 34,355,495 | 34,355,495 | 0 |
| temp blocks written | all | 0 | 0 | |

Per delivery: 9.17 → 7.15 statements and 47.7 → 40.6 buffers, flat in N.
WAL does not move: the read writes nothing but hint bits.

## Equivalence

* End state: the ordered md5 of every subscription row (`bbac99a2…`) and of
  every delivery log (`ca0c4cf2…`, `12998edd…`, `9f47be3f…` at N = 5,000,
  20,000, 50,000) is identical before and after.
* The skipped read cannot change a result: `counted` is read only in the
  `Outcome::Failure` arm, and a failure still reads. Unit tests
  `only_a_failure_reads_the_stored_log` and
  `a_skipped_read_cannot_change_the_outcome` pin that.
* Isolation: the read was a plain `SELECT` (no `FOR UPDATE`) in a READ
  COMMITTED transaction, so dropping it takes no lock away.
* The SQLite store suite (`tests/sqlite_outbox_writers.rs`: final success,
  repeated failure counted once, stale attempt, failure counting like the
  in-memory store) passes unchanged.

## Write cost

No index, no migration, no lock.
