# ADR 0056: Drop the Unread Version-History Indexes

- Status: Accepted
- Date: 2026-12-03
- Deciders: Autumn maintainers
- Tags: performance, migrations, version-history

## Context

Each `versioned = true` write appends one row to `_autumn_version_history`.
The shipped migration makes four secondary indexes. Each append writes to all
four.

Issue #3803 and
[`docs/perf/version-history-append/`](../perf/version-history-append/README.md)
measured this table. The appends are 75–82% of buffers and all of the WAL in
the workload.
Two indexes have `idx_scan = 0`:

- `idx_autumn_version_history_time` (`table_name, recorded_at`).
- `idx_autumn_version_history_actor` (`actor, recorded_at DESC`).

All history reads filter on `table_name` and `record_id`. No framework query
reads by `actor` or by time alone.

## Options

1. **tenant**: drop `_time` and `_actor`. Reads stay byte-identical.
   Buffers fall 29–32%. WAL per append falls 16–28%.
2. **covering + stats**: keep only `_record INCLUDE (tenant_id)` and add
   dependencies statistics. Buffers fall 44–48%. WAL per append falls 43–53%.
3. **record**: keep only `_record`. Tenant COUNTs lose the index-only scan.

## Decision

Use option 1. A new migration drops `_time` and `_actor` on Postgres and
SQLite. The shipped migration does not change.

The migration is transactional. `DROP INDEX` takes `ACCESS EXCLUSIVE` for a
short time. The migrator sets `lock_timeout` and tries again, so a long
transaction cannot hold writes behind the drop.

## Why not option 2

- A plain `CREATE INDEX` on a large history table blocks all versioned
  writes for the full build.
- `CREATE INDEX CONCURRENTLY` must run outside a transaction, alone in its
  migration. A failed build leaves an invalid index. No framework migration
  does this now.
- The read plans depend on statistics that only `ANALYZE` builds. Without
  the statistics, the hottest chain's page read takes about 100 times more
  buffers (30 to 3,110).
- SQLite has no `INCLUDE` and no extended statistics.

Option 2 stays open as a follow-up. It can start from the indexes that this
decision keeps.

## Consequences

- Each append writes two fewer index entries.
- An app that queries the table by `actor`, or by time alone, can make its
  own index. It must use its own index name. A framework migration drops
  only the framework names.
- `down.sql` makes the two indexes again with their shipped definitions.
- On SQLite, the migration collision check finds the drop by the absent
  indexes, as it finds other framework migrations by their tables.
