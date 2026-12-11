# Media room poll: the last_seen_at refresh is a HOT update

`DbRoomStore` (`crates/autumn-media-plugin/src/rooms_db.rs`) keeps mesh-room
seats in `media_room_participants`. Clients find their peers by polling the
member-gated roster, and they hold their seat with a heartbeat. Both calls
refresh the member's `last_seen_at`:

```sql
UPDATE "media_room_participants" SET "last_seen_at" = $1
WHERE ((("namespace" = $2) AND ("room_id" = $3)) AND ("participant_id" = $4))
```

The first media migration indexed `last_seen_at`
(`media_room_participants_last_seen_idx`) for the reaper. An `UPDATE` that
changes an indexed column cannot be a heap-only (HOT) update. So each refresh
wrote a new heap tuple, a new entry in the primary key and a new entry in the
`last_seen_at` index, and left a dead tuple that only VACUUM reclaims. The
index serves one statement, the reaper's idle sweep, once a minute.

Migration `20261210173412_media_room_participants_drop_last_seen_idx` drops
the index. The refresh is then a HOT update: it stays on its heap page, and
page pruning reclaims the old version.

## Harness

| File | What it does |
| --- | --- |
| `crates/autumn-media-plugin/tests/room_poll_profile.rs` | The workload. It applies the plugin's migrations, seeds the fixture, and drives `RoomStore::roster`, `heartbeat`, `create_room`, `join_room`, `leave_room` and `reap_stale` on a real `DbRoomStore`, 8 workers on an 8-connection pool. |
| `run.sh [ROUNDS] [ROOMS]` | Runs the workload and prints the `pg_stat_statements` profile, table and index counters, `pg_statio` and WAL (`report.sql`). |
| `explain.sh` | `EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS)` of one roster refresh, one heartbeat refresh and the reaper's idle sweep, and whether each refresh was a HOT update. |
| `equivalence.sh` | Runs the reaper's idle sweep with and without the index on copies of the same rows and diffs what it deletes and what it leaves. |

**Fixture.** `ROOMS` live rooms (500, 2,000 and 8,000 here) across 40
namespaces, 8 of which hold 70% of the rooms. Seats per room: 1 (15%),
2 (30%), 3 (25%), 4 (15%), 5 (10%), 6 (5%), so 2.9 seats per room. 40% of
seats have a display name. One warm-up round of polls runs before the
counters are reset, so each seat starts with one dead version.

**Workload.** One round is one roster poll period (3 s in a client). Each
round every member polls the roster once, and every 5th round every member
also heartbeats. Each round 10 rooms are created, 2 members join each, and 10
fixture members leave. After 10 rounds the reaper sweeps once (it runs every
60 s).

Postgres 16.15, `pg_stat_statements.track = all`, autovacuum off.

## Profile (baseline, 2,000 rooms)

| Statement | calls | % calls | buffers | % buffers | buffers/call | % WAL bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| roster `UPDATE last_seen_at` | 57,550 | 29.0 | 682,164 | **50.1** | 11.85 | **71.5** |
| roster `SELECT` seats | 58,171 | 29.3 | 320,313 | 23.5 | 5.51 | 12.4 |
| roster `SELECT` room | 58,200 | 29.3 | 174,607 | 12.8 | 3.00 | 0.0 |
| heartbeat `UPDATE last_seen_at, token_expires_at` | 11,470 | 5.8 | 133,878 | 9.8 | 11.67 | 12.2 |
| heartbeat `SELECT token, joined_at` | 11,600 | 5.8 | 40,678 | 3.0 | 3.51 | 2.0 |
| everything else (create, join, leave, reaper) | 1,716 | 0.9 | 10,467 | 0.8 | | 1.9 |

`n_tup_hot_upd` was 0 of 69,020 updates. The `last_seen_at` index was
scanned once (the reaper sweep), and at 1.75 MB it was 2.8× the size of the
primary key. The seat `SELECT` reads 5.5 buffers to return 2.9 rows because
the primary key points at every dead version.

## Plan

One roster refresh, after a run (`explain-before.txt`, `explain-after.txt`):

| | before | after |
| --- | --- | --- |
| `Update` node buffers | 14 | 9 |
| HOT update in the transaction | 0 | 1 |
| reaper sweep plan | `Index Scan using media_room_participants_last_seen_idx`, 2 buffers | `Seq Scan`, 127 buffers |

## Measurement

`pg_stat_statements` totals over every room statement, `pg_stat_user_tables`,
and the LSN delta of the whole server, same harness and fixture, 10 rounds:

| Counter (tool) | 500 before | 500 after | 2,000 before | 2,000 after | 8,000 before | 8,000 after |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| statements (`pg_stat_statements.calls`) | 50,807 | 50,807 | 198,707 | 198,707 | 790,307 | 790,307 |
| buffers (`shared_blks_hit + read`) | 335,433 | 214,891 (**−35.9%**) | 1,362,107 | 842,141 (**−38.2%**) | 6,169,072 | 3,897,709 (**−36.8%**) |
| roster `UPDATE` buffers/call | 11.63 | 6.03 | 11.85 | 6.02 | 13.44 | 7.02 |
| statement WAL bytes | 6,070,277 | 2,465,413 (**−59.4%**) | 25,062,294 | 10,207,824 (**−59.3%**) | 100,869,066 | 41,860,174 (**−58.5%**) |
| WAL records | 68,159 | 28,617 | 285,473 | 123,545 | 1,153,028 | 518,405 |
| WAL bytes, whole server (LSN delta) | 6,957,024 | 3,292,112 | 28,751,656 | 13,590,512 | 115,695,752 | 55,446,696 |
| HOT updates / updates (`n_tup_hot_upd`) | 0 / 16,820 | 16,762 / 16,820 | 0 / 69,020 | 68,775 / 69,020 | 0 / 277,820 | 276,890 / 277,820 |
| dead seat tuples (`n_dead_tup`) | 16,920 | 421 | 69,120 | 431 | 277,920 | 849 |
| seat heap size after the run | | | 2.7 MB | 1.0 MB | | |
| reaper idle sweep buffers | 2 | 41 | 2 | 127 | 3 | 467 |
| temp blocks written | 0 | 0 | 0 | 0 | 0 | 0 |

The reaper sweep is the one statement that gets more expensive: it reads the
seat table once a minute. At 8,000 rooms that is 467 buffers a minute, against
2.27 M buffers saved over 10 poll rounds (30 s of polling).

## Equivalence

- The index only changes how the reaper's idle sweep finds its rows, never
  which rows match. `equivalence.sh` runs the sweep with the index (bitmap
  heap scan) and without it (seq scan) on 10,500 seats across 7 namespaces:
  `last_seen_at` exactly on the cutoff, 1 µs either side, 3 h past, fresh, and
  2 days ahead (a fast clock), with the same participant ids in many rooms.
  The deleted rows (4,000) and the remaining rows (6,500) are identical
  (`equivalence.txt`).
- No other statement read the index (`idx_scan` = 1 per run, the sweep).
- The 22 `room_store_db` Docker tests (seat cap, join/leave/reaper races,
  namespace isolation, heartbeat) and `room_reaper_batch_profile` pass
  unchanged. `room_store_db`'s schema now matches both migrations.

## Migration

`DROP INDEX IF EXISTS` takes `ACCESS EXCLUSIVE` on `media_room_participants`
for the drop: 0.34 ms on 23,230 seats (`migration.txt`). It waits for
transactions that hold any lock on the table, and blocks new ones while it
waits. A room transaction is short (join and leave hold the room row for a
few statements), so the wait is that long. `down.sql` rebuilds the index
under a `SHARE` lock: 8.6 ms on the same table. Both run on SQLite as written.

## Reproduce

```bash
export LEDGER_PG_URL=postgres://postgres:postgres@localhost/ledger
for n in 500 2000 8000; do docs/perf/media-room-poll/run.sh 10 $n > after-$n.txt; done
docs/perf/media-room-poll/explain.sh
docs/perf/media-room-poll/equivalence.sh
```

For the baseline, check out the commit before the migration.
