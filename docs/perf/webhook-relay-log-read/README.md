# Outbox-relayed webhook dispatch: read a message's delivery logs at once

Harness: `extract_sql.py` (the SQL `crates/autumn-web/src/webhook_outbound/sql_store.rs`
ships), `gen.py` (seeded fixture and workload), `fixture.sql` (delivery
history), `run.sh <platform|tenant> <N>`, `report.sql`,
`explain.sh <shape> <N>`, `equivalence.sh <shape> <N>`.
Artifacts: `baseline-<shape>-<N>.txt` and `explain-before-platform-<N>.txt`
(the baseline commit), `after-<shape>-<N>.txt`,
`explain-after-platform-<N>.txt`, `equivalence.txt`.

Reproduce: Postgres 16 with `pg_stat_statements` preloaded
(`pg_stat_statements.track = all`), autovacuum off, `max_wal_size = 16GB`,
PG* env set. Then `./run.sh tenant 1000`, and so on for `tenant`/`platform`
× 1000/10000/50000. The first run of a size builds a template database
(`ledger_wrl_<shape>_<N>_template`); each run works on a fresh copy of it.
For the baseline after the change, run with
`SQL_STORE_RS=<(git show <baseline commit>:crates/autumn-web/src/webhook_outbound/sql_store.rs)`.
Run nothing else on the server during a run: WAL and stats are cluster-wide.

## Workload

`dispatch_in_tx` writes a webhook event to the transactional outbox. The
relay then calls `WebhookOutboundManager::dispatch_for_message` once per
message: it reads the topic's subscriptions, and for each one the delivery
log whose id comes from (message id, subscription id). A log with a result
means a re-send: skip. A pending log means the first send may have stopped
before the enqueue: enqueue again without a write. No log: write the
pending log, then enqueue the delivery job. The job reads the log and the
subscription, writes the 2xx log with `REACTIVATE_SQL` in one transaction,
and runs `REACTIVATE_SQL` again.

The replay issues those statements in that order, as prepared statements, on
`SqlOutboundWebhookStore`'s SQL. The job queue's own statements are not
replayed. Two fixture shapes (the seeds of `docs/perf/webhook-dispatch-topic`),
three sizes each: 1,000 / 10,000 / 50,000 subscriptions, 95% active, 3%
failed, 2% disabled, random ids; 1,000,000 stored delivery logs with random
UUID ids, as the relay and `dispatch` make them.

* **platform**: 60 platform-wide topics, zipf(1.0). A popular event fans out
  to tens of percent of the subscriptions (50 / 20 / 10 events).
* **tenant**: the tenant in the topic (`t42.order.created`), 2,000 events,
  each 0 to a few subscriptions.

Relay re-sends: every 25th event is relayed again after its deliveries, and
every 50th again before them.

## Baseline profile (pg_stat_statements, whole run)

The relay's log read is `get_delivery_log`, one statement (and one pool
checkout) per subscription. The job's read of its own log uses the same
text; the relay's share below is the read's calls minus one per delivery.

| shape, N | relays | relay log reads | share of statements | share of buffers |
| --- | --: | --: | --: | --: |
| tenant, 1,000 | 2,120 | 1,527 | 12.4% | 3.5% |
| tenant, 10,000 | 2,120 | 1,415 | 12.3% | 0.6% |
| tenant, 50,000 | 2,120 | 1,217 | 11.9% | 0.1% |
| platform, 1,000 | 53 | 10,756 | 15.4% | 9.5% |
| platform, 10,000 | 22 | 48,257 | 15.7% | 9.5% |
| platform, 50,000 | 12 | 146,272 | 16.8% | 9.7% |

Statements exclude `BEGIN`/`COMMIT`. Each read is a primary-key probe: 3
buffers for a new delivery id, 4 for a stored log
(`explain-before-platform-*.txt`).

## Mechanism

The relay knows every delivery id before it reads any log: each one is a
hash of the message id and a subscription id. It still reads them one
statement at a time, so a message to S subscriptions costs S round trips and
S pool checkouts before its first write. That is an N+1 on the relay path,
and it grows with fan-out: 12,189 reads per relayed message at platform
50,000.

## Change

The trait gets a provided method,
`OutboundWebhookHandler::get_delivery_logs_by_id(&[WebhookDeliveryId])`,
whose default calls `get_delivery_log` for each id in order (a store that
does not override it behaves as before). `dispatch_inner` builds the
message's delivery ids for its non-disabled subscriptions, reads them with one
call, then runs the same per-subscription loop on the result.

`SqlOutboundWebhookStore` overrides it on Postgres with one statement per
10,000 ids, kept prepared with `cached()`:

```sql
SELECT … FROM autumn_webhook_deliveries WHERE id = ANY($1)
```

`SQLite` reads one by one (no array bind, no round trip). No index, no
schema change, no migration. The generic plan is a primary-key index scan
(`explain-after-platform-*.txt`), so the prepared statement has no
generic-plan hazard.

## Measurement (pg_stat_statements, same fixture, same session)

Relay log reads, whole run:

| shape, N | statements before | after | buffers before | after |
| --- | --: | --: | --: | --: |
| tenant, 1,000 | 1,527 | 956 | 4,732 | 4,712 |
| tenant, 10,000 | 1,415 | 942 | 4,405 | 4,383 |
| tenant, 50,000 | 1,217 | 879 | 3,759 | 3,745 |
| platform, 1,000 | 10,756 | 53 | 34,317 | 33,407 |
| platform, 10,000 | 48,257 | 22 | 155,514 | 146,503 |
| platform, 50,000 | 146,272 | 22 | 493,264 | 493,234 |

Per relayed message: O(subscriptions) → one statement per 10,000 ids (platform
50,000: 12,189 → 1.8). A tenant relay matches 0 to a few subscriptions, so
it saves the second and later reads only (−37%), and a relay with no
subscription now reads nothing.

Whole workload:

| shape, N | statements before | after | delta | buffers before | after | WAL bytes |
| --- | --: | --: | --: | --: | --: | --- |
| tenant, 1,000 | 12,282 | 11,711 | −4.6% | 136,638 | 136,618 | equal |
| tenant, 10,000 | 11,522 | 11,049 | −4.1% | 770,415 | 770,393 | equal |
| tenant, 50,000 | 10,226 | 9,888 | −3.3% | 3,750,135 | 3,750,121 | equal |
| platform, 1,000 | 69,838 | 59,135 | −15.3% | 360,266 | 359,346 | +0.05% |
| platform, 10,000 | 307,174 | 258,939 | −15.7% | 1,635,853 | 1,626,488 | +0.001% |
| platform, 50,000 | 869,009 | 722,759 | −16.8% | 5,093,126 | 5,093,096 | equal |

Buffers do not move: Postgres 16 descends the primary key once per array
element, as it did once per statement. The win is statements, round trips
and pool checkouts, not buffers.

The `temp_blks` on `logs_by_ids` in the platform runs are a replay artifact:
psql's `EXECUTE` is a utility statement and stores its result in a
tuplestore that spills past `work_mem`. The app sends Bind/Execute, which
streams rows, and the plans show no temp I/O.

## Equivalence (`equivalence.txt`)

`equivalence.sh` runs both texts from `sql_store.rs` through
`EXECUTE … USING` on a copy of each fixture, for every event's delivery ids,
after giving the first half of each event's ids a stored log with a mixed
outcome (pending, 2xx, 5xx, DLQ, error only), plus edge lists: stored history
logs of every outcome, a missing id, a repeated id, case and space variants of
a stored id, and a 10,050-id list. Full rows compared with `EXCEPT ALL`
both ways (the single reads deduplicated, as the app keys them by id; the
batched read must have no duplicate of its own). Identical for every list at
every size: 2,003/2,003 (tenant) and 53/53, 23/23, 13/13 (platform).

Dispatch semantics: the per-subscription loop is unchanged (skip a log with a
result, enqueue a pending one again without a write, write a new one), and so
is the plain `dispatch` path, which reads no log. Two differences: a read
error now fails the relay before any subscription is handled (it used to fail
after the ones before it), and all reads happen before the first write. The
relay retries a failed message; a concurrent duplicate relay still meets the
upsert's skip guard (`SKIP_IGNORED_SQL`), as before.

Tests: `webhook_outbound::tests::outbox_relay_reads_the_logs_of_all_subscriptions_at_once`
(one batch call, no single reads, no disabled subscription, the three cases),
`default_batch_log_read_matches_single_reads`, and the Docker test
`outbox_pg::docker_webhook_store::pg_sql_webhook_store_reads_a_relays_logs_in_one_statement`
(every outcome, a missing and a repeated id, the 10,000-id split, and no
read-by-id statement prepared).
