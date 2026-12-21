# Outbound webhook dispatch: read only the topic's subscriptions

Harness: `extract_sql.py` (the SQL `crates/autumn-web/src/webhook_outbound/sql_store.rs`
ships), `gen.py` (seeded fixture and workload), `fixture.sql` (delivery
history), `run.sh <platform|tenant> <N>`, `report.sql`,
`explain.sh <shape> <N> <topic>...`, `equivalence.py <old.json> <new.json>`.
Artifacts: `baseline-<shape>-<N>.txt`, `explain-before-*.txt` (the baseline
commit); `after-<shape>-<N>.txt`, `explain-after-*.txt`, `equivalence.txt`,
and `baseline-tenant-{20000,30000}.txt` (taken with `SQL_STORE_RS` set to the
baseline commit's file, to find where the plan flips).

Reproduce: Postgres 16 with `pg_stat_statements` preloaded
(`pg_stat_statements.track = all`), autovacuum off, PG* env set. Then
`./run.sh tenant 1000`, and so on for `tenant`/`platform` × 1000/10000/50000.
For the baseline after the change, run with
`SQL_STORE_RS=<(git show <baseline commit>:crates/autumn-web/src/webhook_outbound/sql_store.rs)`.

## Workload

`WebhookOutboundManager::dispatch` on `SqlOutboundWebhookStore`: an app calls
it once per business event. The store's `get_subscriptions(topic)` reads
**every active subscription** (`WHERE status = 'active' ORDER BY id`) and
keeps the ones whose `event_topics` holds the topic in Rust. Then, per
matched subscription, dispatch writes the pending log and the delivery job
reads the log and the subscription, writes the 2xx log with
`REACTIVATE_SQL`, and runs `REACTIVATE_SQL` again. The replay issues those
statements in that order, as prepared statements (the store keeps them
prepared with `cached()`). The job queue's own statements are not replayed.

Two fixture shapes, three sizes each (1,000 / 10,000 / 50,000 subscriptions;
95% active, 3% failed, 2% disabled; ids random, so id order is not heap
order; 200,000 delivery logs; 3% of subscriptions carry a dead version):

* **tenant**: a multi-tenant app scopes deliveries the only way this API
  allows, by putting the tenant in the topic (`t42.order.created`). N/2
  tenants, about 2 subscriptions each on 1 to ~6 of 12 event types. 2,000
  events, tenant zipf(0.8), event type zipf(1.0). An event matches 0 to a few
  subscriptions.
* **platform**: 60 platform-wide topics. Each subscription picks 1 to ~8,
  zipf(1.0) by topic. Events are zipf(1.0) over the same topics (50 / 20 / 10
  events), so a popular event fans out to tens of percent of subscriptions.

## Baseline profile (pg_stat_statements)

| shape, N | dispatch read buffers/call | share of workload buffers | share of calls | rows returned/call |
| --- | --: | --: | --: | --: |
| tenant, 1,000 | 40.0 | 65.8% | 18.8% | 958 |
| tenant, 10,000 | 340.0 | 94.7% | 20.0% | 9,536 |
| tenant, 50,000 | 50,512.9 | 100.0% | 22.5% | 47,491 |
| platform, 1,000 | 40.1 | 0.7% | 0.1% | 943 |
| platform, 10,000 | 336.2 | 0.5% | 0.0% | 9,530 |
| platform, 50,000 | 50,684.5 | 10.5% | 0.0% | 47,510 |

Up to ~10,000 subscriptions the plan is a seq scan and an in-memory sort of
every active row. At 50,000 the sort no longer fits `work_mem`, so the
planner walks the primary key in id order instead: one heap visit per row,
50,512 buffers for a 1,680-page table (`explain-before-tenant-50000.txt`).

The `temp_blks` in the 50,000 runs are a replay artifact: psql's `EXECUTE`
is a utility statement, and Postgres stores its result in a tuplestore that
spills past `work_mem`. The app sends Bind/Execute, which streams rows. The
plans show no temp I/O.

## Mechanism

The statement has no predicate but `status = 'active'`, so it returns every
active subscription, and its `ORDER BY id` must sort all of them. Below
~15,000 rows the sort fits in `work_mem` and the plan is a seq scan of the
table: buffers = table pages. Past that the planner avoids the large sort by
walking the primary key in id order. Subscription ids are random, so each row
is a separate heap page visit: buffers = rows, ~30× the table at 50,000.

## Change

`get_subscriptions` on Postgres matches the topic in SQL:

```sql
SELECT … FROM autumn_webhook_subscriptions
 WHERE CASE WHEN strpos(event_topics, E'\\u0000') > 0 THEN TRUE
       ELSE event_topics::jsonb @> jsonb_build_array($1::text) END
   AND status = 'active' ORDER BY id
```

The sort then holds only the topic's rows, so the plan is a seq scan at every
size. The Rust check after it is unchanged and stays the authority; the SQL
only narrows. Two guards keep the old results:

* `jsonb` cannot hold U+0000, so `::jsonb` fails on a row whose JSON holds
  `\u0000` (a topic with a NUL is legal in Rust and in the store). Such a row
  skips the cast and comes back for every topic; Rust filters it.
* A topic with a NUL byte cannot be bound as Postgres text. That dispatch
  sends the old statement (every active row).

`SQLite` keeps the old statement. No index, no schema change, no migration.

## Measurement (pg_stat_statements)

Dispatch read, buffers per call (`shared_blks_hit + shared_blks_read`):

| N subscriptions | tenant before | tenant after | delta | platform before | platform after | delta |
| --: | --: | --: | --: | --: | --: | --: |
| 1,000 | 40.0 | 40.0 | 0 | 40.1 | 40.1 | 0 |
| 10,000 | 340.0 | 340.0 | 0 | 336.2 | 336.2 | 0 |
| 20,000 | 20,202.3 | 720.0 | −96.4% | | | |
| 30,000 | 30,302.5 | 1,040.0 | −96.6% | | | |
| 50,000 | 50,512.9 | 1,747.0 | −96.5% | 50,684.5 | 1,697.2 | −96.7% |

Workload buffers (every statement): tenant 40,443,227 → 1,478,600 (−96.3%)
at 20,000, 60,644,969 → 2,119,965 (−96.5%) at 30,000, 101,062,463 →
3,530,694 (−96.5%) at 50,000; platform 4,844,465 → 4,356,518 (−10.1%) at
50,000. Unchanged at 1,000 and 10,000 in both shapes. The old cost grows with
rows (~1 buffer per subscription), the new one with table pages.

Rows the read returns to the app, whole run: tenant 1,916,000 → 1,439 (1,000),
19,072,000 → 1,331 (10,000), 94,982,000 → 1,148 (50,000); platform 47,150 →
9,838, 190,600 → 43,149, 475,100 → 120,454. Each of those rows carried the
subscription's signing secret and was JSON-parsed in Rust; that cost is gone
at every size, including where buffers did not move.

WAL bytes, temp blocks in the plans, and every other statement: unchanged.
The remaining read is still a scan of the whole table (99% of the tenant
workload at 50,000). Making it O(matches) needs an index on the topics,
which this change does not add.

## Equivalence (`equivalence.txt`)

`equivalence.py` compares old statement + Rust filter with new statement +
Rust filter, full rows in order, on every fixture: every topic in the table
(a seeded 300 in the tenant shape) plus 16 edge topics, with 20 edge rows
added in a rolled-back transaction: a NUL in a topic, `\u00e9`-escaped and
raw UTF-8, free spacing, duplicates, `[]`, case, trailing space, quotes,
backslashes, `%`/`_`, `\/`, an escaped letter, a literal `\u0000` text,
a 300-char topic, failed / disabled / `ACTIVE` status, and ids whose byte
order differs from the collation order. 316/316 and 76/76 topics identical at
every size. The Docker test
`outbox_pg::docker_webhook_store::pg_sql_webhook_store_reads_only_the_topics_subscriptions`
covers the same cases through the store, including a dispatch of a topic with
a NUL byte.
