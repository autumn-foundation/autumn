//! Ledger profiling harness for the steady state of a `DbRoomStore`
//! deployment: members poll the roster, heartbeat, and rooms come and go.
//!
//! Peer discovery is by client polling of the member-gated roster
//! (`GET {prefix}/rooms/{room_id}`), so in a busy deployment the roster poll
//! and the heartbeat are the statements the room store issues most. Each one
//! refreshes the member's `last_seen_at`. This harness drives every call
//! through the public `RoomStore` methods, the same calls the HTTP handlers
//! make, and leaves the counters (`pg_stat_statements`, `pg_stat_user_tables`,
//! WAL) for `docs/perf/media-room-poll/run.sh` to report.
//!
//! **Requires a Postgres server with `pg_stat_statements` preloaded**, named by
//! `LEDGER_PG_URL`. The harness drops and recreates the two room tables there.
//! It is not swept by any CI job. Run it with:
//!
//! ```text
//! LEDGER_PG_URL=postgres://... docs/perf/media-room-poll/run.sh
//! ```
//!
//! ## Fixture
//!
//! 2,000 live rooms across 40 namespaces (8 busy namespaces hold 70% of the
//! rooms). Seats per room are skewed toward small calls: 1 seat 15%, 2 seats
//! 30%, 3 seats 25%, 4 seats 15%, 5 seats 10%, 6 seats 5% (5,800 seats).
//! About 40% of members set a display name. One warm-up round of polls runs
//! before the counters are reset, so the tables hold the dead tuples a live
//! deployment has between autovacuum passes.
//!
//! ## Workload (one round = one roster poll period, 3 s in a client)
//!
//! - every member polls the roster once;
//! - every 5th round, every member also heartbeats (a 15 s heartbeat);
//! - each round, 10 new rooms are created and 2 members join each one, and 10
//!   fixture members leave.
//!
//! After `LEDGER_ROUNDS` rounds (default 10) the reaper sweeps once, as it
//! does every 60 s.

#![allow(clippy::cast_possible_wrap, clippy::cast_possible_truncation)]

use std::sync::Arc;

use autumn_media_plugin::rooms::RoomStore;
use autumn_media_plugin::rooms_db::DbRoomStore;
use diesel::sql_types::Text;
use diesel::{Connection, PgConnection, QueryableByName, RunQueryDsl as _};
use diesel_async::AsyncPgConnection;
use diesel_async::pooled_connection::AsyncDieselConnectionManager;
use diesel_async::pooled_connection::deadpool::Pool;
use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};

/// The plugin's migrations, applied in order after the tables are dropped.
const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/20260720000000_media_rooms/up.sql"),
    include_str!("../migrations/20261210000000_media_room_participants_drop_last_seen_idx/up.sql"),
];

/// Default number of live rooms (`LEDGER_ROOMS` overrides it).
const ROOMS: usize = 2_000;
const WORKERS: usize = 8;
const SESSION_MAX: SignedDuration = SignedDuration::from_hours(12);
const TOKEN_TTL: SignedDuration = SignedDuration::from_mins(5);
const IDLE_TTL: SignedDuration = SignedDuration::from_mins(15);

/// One seeded member: where it sits and the token it polls with.
#[derive(Clone)]
struct Member {
    namespace: String,
    room_id: String,
    participant_id: String,
    token: String,
}

fn namespace_for(i: usize) -> String {
    if i % 10 < 7 {
        format!("tenant-busy-{}", i % 8)
    } else {
        format!("tenant-tail-{}", i % 32)
    }
}

/// Seats for room `i`: 1/2/3/4/5/6 at 15/30/25/15/10/5 %.
const fn seats_for(i: usize) -> usize {
    match i % 20 {
        0..=2 => 1,
        3..=8 => 2,
        9..=13 => 3,
        14..=16 => 4,
        17..=18 => 5,
        _ => 6,
    }
}

fn fmt_ts(ts: Timestamp) -> String {
    Offset::UTC
        .to_datetime(ts)
        .strftime("%Y-%m-%d %H:%M:%S%.6f")
        .to_string()
}

/// A 32-hex-digit token, the shape `SessionToken::generate` mints.
fn token_for(i: usize, seat: usize) -> String {
    format!(
        "{:032x}",
        (i as u128) << 8 | seat as u128 | 0x5eed_0000_0000_0000_0000
    )
}

fn seed_fixture(conn: &mut PgConnection, rooms: usize) -> Vec<Member> {
    use diesel::connection::SimpleConnection;
    conn.batch_execute(
        "DROP TABLE IF EXISTS media_room_participants; DROP TABLE IF EXISTS media_rooms;",
    )
    .expect("drop tables");
    for migration in MIGRATIONS {
        conn.batch_execute(migration).expect("migrate");
    }

    let now = Timestamp::now();
    let created = fmt_ts(now - SignedDuration::from_mins(10));
    let mut members = Vec::new();
    let mut room_rows = Vec::new();
    let mut seat_rows = Vec::new();
    for i in 0..rooms {
        let ns = namespace_for(i);
        let room_id = format!("{:08x}-room-{i}", i * 2_654_435_761 % 0xffff_ffff);
        room_rows.push(format!("('{ns}', '{room_id}', 6, '{created}')"));
        for seat in 0..seats_for(i) {
            let pid = format!(
                "{:08x}-member-{seat}",
                (i * 7 + seat) * 40_503 % 0xffff_ffff
            );
            let token = token_for(i, seat);
            let name = if (i + seat) % 5 < 2 {
                format!("'guest {seat}'")
            } else {
                "NULL".to_owned()
            };
            let joined = fmt_ts(now - SignedDuration::from_secs((600 - seat * 30) as i64));
            let expires = fmt_ts(now + TOKEN_TTL);
            seat_rows.push(format!(
                "('{ns}', '{room_id}', '{pid}', {name}, '{token}', '{joined}', '{expires}', '{joined}')"
            ));
            members.push(Member {
                namespace: ns.clone(),
                room_id: room_id.clone(),
                participant_id: pid,
                token,
            });
        }
    }
    for chunk in room_rows.chunks(500) {
        conn.batch_execute(&format!(
            "INSERT INTO media_rooms (namespace, room_id, max_participants, created_at) VALUES {}",
            chunk.join(", ")
        ))
        .expect("seed rooms");
    }
    for chunk in seat_rows.chunks(500) {
        conn.batch_execute(&format!(
            "INSERT INTO media_room_participants (namespace, room_id, participant_id, \
             display_name, token, joined_at, token_expires_at, last_seen_at) VALUES {}",
            chunk.join(", ")
        ))
        .expect("seed seats");
    }
    conn.batch_execute("ANALYZE media_rooms; ANALYZE media_room_participants;")
        .expect("analyze");
    members
}

/// Every member polls the roster once, split over `WORKERS` tasks.
async fn poll_round(store: &Arc<DbRoomStore>, members: &Arc<Vec<Member>>, heartbeat: bool) {
    let mut tasks = Vec::new();
    for worker in 0..WORKERS {
        let store = Arc::clone(store);
        let members = Arc::clone(members);
        tasks.push(tokio::spawn(async move {
            for m in members.iter().skip(worker).step_by(WORKERS) {
                // A member that left this run gets RoomNotFound; that is fine.
                let _ = store
                    .roster(&m.namespace, &m.room_id, &m.token, SESSION_MAX)
                    .await;
                if heartbeat {
                    let _ = store
                        .heartbeat(
                            &m.namespace,
                            &m.room_id,
                            &m.participant_id,
                            &m.token,
                            TOKEN_TTL,
                            SESSION_MAX,
                        )
                        .await;
                }
            }
        }));
    }
    for task in tasks {
        task.await.expect("poll worker");
    }
}

#[derive(QueryableByName)]
struct Lsn {
    #[diesel(sql_type = Text)]
    lsn: String,
}

fn lsn(conn: &mut PgConnection) -> String {
    diesel::sql_query("SELECT pg_current_wal_lsn()::text AS lsn")
        .get_result::<Lsn>(conn)
        .expect("lsn")
        .lsn
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a Postgres server with pg_stat_statements (LEDGER_PG_URL)"]
async fn room_poll_steady_state_profile() {
    use diesel::connection::SimpleConnection;
    let url = std::env::var("LEDGER_PG_URL").expect("set LEDGER_PG_URL");
    let rounds: usize = std::env::var("LEDGER_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10);
    let rooms: usize = std::env::var("LEDGER_ROOMS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(ROOMS);
    let mut sync = PgConnection::establish(&url).expect("connect");
    let members = Arc::new(seed_fixture(&mut sync, rooms));
    let pool = || {
        let manager = AsyncDieselConnectionManager::<AsyncPgConnection>::new(&url);
        Pool::builder(manager)
            .max_size(WORKERS)
            .build()
            .expect("pool")
    };

    // Warm-up: one round of polls leaves one dead version per seat. Its pool
    // is closed before the reset: a backend reports its table counters when
    // it exits, so none of the warm-up lands in the measured counters.
    {
        let warm = Arc::new(DbRoomStore::new(pool(), 6));
        poll_round(&warm, &members, false).await;
    }
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;

    let store = Arc::new(DbRoomStore::new(pool(), 6));
    sync.batch_execute(
        "CHECKPOINT; SELECT pg_stat_statements_reset(); SELECT pg_stat_reset(); \
         SELECT pg_stat_reset_shared('wal');",
    )
    .expect("reset stats");
    let lsn0 = lsn(&mut sync);

    let mut ops = [0usize; 5]; // roster, heartbeat, create, join, leave
    let mut leaver = 0usize;
    for round in 0..rounds {
        let heartbeat = round % 5 == 4;
        poll_round(&store, &members, heartbeat).await;
        ops[0] += members.len();
        if heartbeat {
            ops[1] += members.len();
        }
        for _ in 0..10 {
            let ns = namespace_for(leaver);
            let room = store.create_room(&ns, 6).await.expect("create");
            ops[2] += 1;
            for _ in 0..2 {
                store
                    .join_room(&ns, &room.id, None, TOKEN_TTL)
                    .await
                    .expect("join");
                ops[3] += 1;
            }
            // Members leave from across the fixture, one per stride.
            let m = &members[(leaver * 577) % members.len()];
            leaver += 1;
            if store
                .leave_room(&m.namespace, &m.room_id, &m.participant_id, &m.token)
                .await
                .is_ok()
            {
                ops[4] += 1;
            }
        }
    }
    let stats = store.reap_stale(Timestamp::now(), IDLE_TTL).await;
    // Close the pool so every backend reports its table counters.
    drop(store);
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;

    let lsn1 = lsn(&mut sync);
    println!(
        "LEDGER rooms={rooms} rounds={rounds} members={} roster={} heartbeat={} create={} join={} leave={} \
         reaped_rooms={} reaped_seats={}",
        members.len(),
        ops[0],
        ops[1],
        ops[2],
        ops[3],
        ops[4],
        stats.rooms_reaped,
        stats.participants_reaped
    );
    println!("LEDGER lsn_start={lsn0} lsn_end={lsn1}");
}
