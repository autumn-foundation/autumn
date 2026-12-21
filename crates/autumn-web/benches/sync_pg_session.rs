//! Offline-sync traffic against [`PgSyncBackend`], the Postgres backend a
//! deployed app mounts behind `sync::server::router`, so the per-sync server
//! cost of push and pull can be profiled.
//!
//! The workload is the steady state the offline-sync guide describes: a
//! user's devices each sync a few changes at a time. Per sync the run does
//! what a user causes:
//!
//! 1. Device A edits two notes offline (`SyncStore::put`, then a second
//!    `put` that coalesces in the journal) and syncs (`SyncEngine::sync_once`):
//!    one push of the two changes, then a pull of what changed since its
//!    cursor.
//! 2. Device B, a second install of the same account, syncs and pulls those
//!    two rows.
//!
//! The server is `sync::server::router` over `PgSyncBackend`, served on a
//! loopback port in the same process, so each push and pull goes through
//! the real HTTP transport and the backend's real connection path.
//!
//! Needs a TLS-free Postgres in `DATABASE_URL`. The bench drops and recreates
//! the `autumn_sync_*` tables and sequence there, so point it at a scratch
//! database. Use a URL with a password over TCP: that is what a deployed app
//! connects with, and connection set-up is part of the cost.
//!
//! Like the other benches in this crate it is `harness = false` and asserts
//! nothing beyond sanity checks on the synced state: it is a workload to
//! point a profiler at.
//!
//! ```sh
//! cargo build --release -p autumn-web --features offline-sync --bench sync_pg_session
//! BIN=$(find target/release/deps -maxdepth 1 -name "sync_pg_session-*" -type f ! -name "*.d")
//! export DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/postgres
//!
//! # Instruction profile, marginal per sync (two runs, subtracted).
//! valgrind --tool=callgrind --callgrind-out-file=cg0.out "$BIN" --syncs 0
//! valgrind --tool=callgrind --callgrind-out-file=cg.out  "$BIN" --syncs 100
//!
//! # Allocation profile (valgrind's built-in dhat tool).
//! valgrind --tool=dhat --dhat-out-file=dhat-base.json "$BIN" --syncs 0
//! valgrind --tool=dhat --dhat-out-file=dhat-run.json  "$BIN" --syncs 50
//! ```
//!
//! `--syncs N` runs N syncs after a fixed 10-sync warm-up.

use std::sync::Arc;

use autumn_web::sync::{LwwResolver, PgSyncBackend, SyncConfig, SyncEngine, SyncStore, server};
use diesel::connection::SimpleConnection as _;
use diesel::{Connection as _, PgConnection};
use serde::{Deserialize, Serialize};

const WARMUP: u64 = 10;

/// Notes device A edits per sync.
const EDITS_PER_SYNC: u64 = 2;

const RESET_SQL: &str = "
DROP TABLE IF EXISTS autumn_sync_rows;
DROP TABLE IF EXISTS autumn_sync_applied;
DROP TABLE IF EXISTS autumn_sync_horizons;
DROP SEQUENCE IF EXISTS autumn_sync_version_seq;
";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Note {
    title: String,
    body: String,
    pinned: bool,
}

/// Edit `EDITS_PER_SYNC` notes on `store` offline, starting at note `from`.
fn edit_offline(store: &SyncStore, from: u64) {
    for i in from..from + EDITS_PER_SYNC {
        let pk = format!("note-{i:08}");
        let mut note = Note {
            title: format!("Note {i}"),
            body: format!("Written offline on the train, draft {i}."),
            pinned: false,
        };
        store.put("notes", &pk, &note).expect("put must succeed");
        note.body.push_str(" Edited before sync.");
        note.pinned = i % 7 == 0;
        store.put("notes", &pk, &note).expect("edit must succeed");
    }
}

fn main() {
    let syncs: u64 = std::env::args()
        .position(|a| a == "--syncs")
        .and_then(|i| std::env::args().nth(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(100);
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    PgConnection::establish(&database_url)
        .expect("connect to DATABASE_URL")
        .batch_execute(RESET_SQL)
        .expect("drop the sync tables");
    let backend = PgSyncBackend::new(database_url);
    backend.ensure_schema().expect("create the sync tables");

    let dir = tempfile::tempdir().expect("temporary directory");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build tokio runtime");

    let pulled = rt.block_on(async {
        let router: axum::Router = axum::Router::new().nest(
            "/sync",
            server::router(Arc::new(backend), Arc::new(LwwResolver)),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let base_url = format!("http://{}/sync", listener.local_addr().expect("addr"));
        tokio::spawn(async move {
            axum::serve(listener, router).await.expect("serve");
        });

        let device_a = SyncStore::open(dir.path().join("a.db")).expect("open device A store");
        let device_b = SyncStore::open(dir.path().join("b.db")).expect("open device B store");
        let engine_a = SyncEngine::new(device_a.clone(), SyncConfig::new(&base_url));
        let engine_b = SyncEngine::new(device_b.clone(), SyncConfig::new(&base_url));

        for sync in 0..WARMUP + syncs {
            edit_offline(&device_a, sync * EDITS_PER_SYNC);
            Box::pin(engine_a.sync_once())
                .await
                .expect("device A sync must succeed");
            Box::pin(engine_b.sync_once())
                .await
                .expect("device B sync must succeed");
        }
        assert_eq!(
            device_a.pending_count().expect("pending"),
            0,
            "A pushed all"
        );
        let pulled: Vec<(String, Note)> = device_b.list("notes").expect("list");
        assert_eq!(
            pulled.len() as u64,
            (WARMUP + syncs) * EDITS_PER_SYNC,
            "B pulled every note"
        );
        pulled.len()
    });

    println!("ran {syncs} syncs after a {WARMUP}-sync warm-up; device B holds {pulled} notes");
}
