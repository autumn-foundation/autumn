//! An offline-first client session through the local `SQLite` [`SyncStore`]
//! and the [`SyncEngine`], so the per-note client cost of local writes, push
//! and pull can be profiled.
//!
//! The workload is the one the offline-sync guide describes: an app opens
//! its store once, the user edits notes while offline, and the engine later
//! syncs with a remote Autumn app that mounts `sync::server::router` under
//! `/sync`. The server here is that router over `MemorySyncBackend`, served
//! on a loopback port in the same process, so the measured client cost goes
//! through the real HTTP transport.
//!
//! Per note the run does what a user causes:
//!
//! 1. Device A writes the note offline (`SyncStore::put`), edits it once
//!    (a second `put`, which coalesces in the journal), and every tenth note
//!    is deleted again (`SyncStore::delete`).
//! 2. Device A syncs (`SyncEngine::sync_once`): the pending changes are
//!    pushed in batches of 100, then the rows are pulled back in pages of
//!    500.
//! 3. Device B, a fresh install of the same account, syncs from zero and
//!    pulls every row.
//!
//! Like the other benches in this crate it is `harness = false` and asserts
//! nothing beyond sanity checks on the synced state: it is a workload to
//! point a profiler at.
//!
//! ```sh
//! cargo build --release -p autumn-web --features offline-sync --bench sync_offline_session
//! BIN=$(find target/release/deps -maxdepth 1 -name "sync_offline_session-*" -type f ! -name "*.d")
//!
//! # Instruction profile, marginal per note (two runs, subtracted).
//! valgrind --tool=callgrind --callgrind-out-file=cg0.out "$BIN" --notes 0
//! valgrind --tool=callgrind --callgrind-out-file=cg.out  "$BIN" --notes 500
//!
//! # Allocation profile (valgrind's built-in dhat tool).
//! valgrind --tool=dhat --dhat-out-file=dhat-base.json "$BIN" --notes 0
//! valgrind --tool=dhat --dhat-out-file=dhat-run.json  "$BIN" --notes 200
//! ```
//!
//! `--notes N` runs N notes through the session after a fixed 20-note
//! warm-up session, which runs the same three steps.

use std::sync::Arc;

use autumn_web::sync::{LwwResolver, MemorySyncBackend, SyncConfig, SyncEngine, SyncStore, server};
use serde::{Deserialize, Serialize};

const WARMUP: u64 = 20;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Note {
    title: String,
    body: String,
    pinned: bool,
}

/// Write `count` notes on `store` offline: create, edit, and delete every
/// tenth one. Returns how many notes stay live.
fn edit_offline(store: &SyncStore, from: u64, count: u64) -> u64 {
    let mut live = 0;
    for i in from..from + count {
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
        if i % 10 == 9 {
            store.delete("notes", &pk).expect("delete must succeed");
        } else {
            live += 1;
        }
    }
    live
}

fn main() {
    let notes: u64 = std::env::args()
        .position(|a| a == "--notes")
        .and_then(|i| std::env::args().nth(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(500);
    let dir = tempfile::tempdir().expect("temporary directory");

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build tokio runtime");

    let live = rt.block_on(async {
        let router: axum::Router = axum::Router::new().nest(
            "/sync",
            server::router(Arc::new(MemorySyncBackend::new()), Arc::new(LwwResolver)),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let base_url = format!("http://{}/sync", listener.local_addr().expect("addr"));
        tokio::spawn(async move {
            axum::serve(listener, router).await.expect("serve");
        });

        let mut live = 0;
        for (session, (from, count)) in [(0, WARMUP), (1_000_000, notes)].into_iter().enumerate() {
            let device_a = SyncStore::open(dir.path().join(format!("a-{session}.db")))
                .expect("open device A store");
            live = edit_offline(&device_a, from, count);
            Box::pin(SyncEngine::new(device_a.clone(), SyncConfig::new(&base_url)).sync_once())
                .await
                .expect("device A sync must succeed");
            assert_eq!(
                device_a.pending_count().expect("pending"),
                0,
                "A pushed all"
            );

            let device_b = SyncStore::open(dir.path().join(format!("b-{session}.db")))
                .expect("open device B store");
            Box::pin(SyncEngine::new(device_b.clone(), SyncConfig::new(&base_url)).sync_once())
                .await
                .expect("device B sync must succeed");
            let pulled: Vec<(String, Note)> = device_b.list("notes").expect("list");
            // Device B sees every live note of every session so far.
            assert!(pulled.len() as u64 >= live, "B pulled the live notes");
        }
        live
    });

    println!("synced {notes} notes ({live} live) after a {WARMUP}-note warm-up");
}
