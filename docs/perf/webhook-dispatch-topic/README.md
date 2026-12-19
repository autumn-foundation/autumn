# Outbound webhook dispatch: read only the topic's subscriptions

Harness: `extract_sql.py` (the SQL `crates/autumn-web/src/webhook_outbound/sql_store.rs`
ships), `gen.py` (seeded fixture and workload), `fixture.sql` (delivery
history), `run.sh <platform|tenant> <N>`, `report.sql`,
`explain.sh <shape> <N> <topic>...`, `equivalence.py <old.json> <new.json>`.
Artifacts: `baseline-<shape>-<N>.txt`, `explain-before-*.txt` (the baseline
commit).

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
