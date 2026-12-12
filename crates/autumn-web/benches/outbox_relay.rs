//! Writes messages through the **transactional outbox** on Postgres and drains
//! them through the relay, so the per-message framework cost of write → claim
//! → handler → mark sent can be profiled.
//!
//! The app registers one topic handler the way an app does
//! (`outbox_handler`) and turns the outbox on (`outbox.enabled = true`). The
//! handler is the consumer the outbox guide shows: it opens a transaction and
//! records the message in its [`Inbox`] to drop copies. The pool comes from
//! `db::create_pool`, the same constructor a production app uses.
//!
//! The run has two phases per batch. First `--messages N` messages are
//! written, each by [`Outbox::write`] in its own transaction, as request
//! handlers do. Then `outbox::drain` sends them: one claim
//! `UPDATE … FOR UPDATE SKIP LOCKED` per `batch_size` (100) messages, the
//! handler (one inbox `INSERT` in a transaction), and one mark-sent `UPDATE`
//! per message. `outbox::drain` is the call the relay worker makes in its
//! loop. The handler does nothing else, so what the profile shows is
//! framework and driver overhead.
//!
//! Needs a TLS-free Postgres in `DATABASE_URL`. The bench drops and recreates
//! the outbox tables in the `public` schema of that database, so point it at
//! a scratch database.
//!
//! Like the other benches in this crate it is `harness = false` and asserts
//! nothing beyond a sanity check that every message was handled: it is a
//! workload to point a profiler at.
//!
//! ```sh
//! cargo build --release -p autumn-web --bench outbox_relay
//! BIN=$(find target/release/deps -maxdepth 1 -name "outbox_relay-*" -type f ! -name "*.d")
//! export DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/postgres
//!
//! # Instruction profile, marginal per message (two runs, subtracted).
//! valgrind --tool=callgrind --callgrind-out-file=cg0.out "$BIN" --messages 0
//! valgrind --tool=callgrind --callgrind-out-file=cg.out  "$BIN" --messages 500
//!
//! # Allocation profile (valgrind's built-in dhat tool).
//! valgrind --tool=dhat --dhat-out-file=dhat-base.json "$BIN" --messages 0
//! valgrind --tool=dhat --dhat-out-file=dhat-run.json  "$BIN" --messages 200
//! ```
//!
//! `--messages N` writes and drains N messages after a fixed 20-message
//! warm-up, which runs through both phases the same way.

use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};

use autumn_web::config::{DatabaseConfig, OutboxConfig};
use autumn_web::outbox::{self, Inbox, Outbox, OutboxMessage};
use autumn_web::prelude::*;
use autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
use autumn_web::test::TestApp;
use diesel_async::SimpleAsyncConnection as _;
use serde::Serialize;

static HANDLED: AtomicU64 = AtomicU64::new(0);

const WARMUP: u64 = 20;
const TOPIC: &str = "order.placed";

#[derive(Debug, Serialize)]
struct OrderPlaced {
    order_id: i64,
    customer: String,
    total_cents: i64,
}

/// The consumer from the outbox guide: record the message in the inbox, in
/// the same transaction as the (here empty) side effect.
async fn on_order_placed(state: AppState, message: OutboxMessage) -> AutumnResult<()> {
    let mut conn = state.pool().expect("database").get().await?;
    let copy = autumn_web::db::scoped_transaction(&mut *conn, |conn| {
        async move { Inbox::new("ledger").seen(conn, &message.id).await }.scope_boxed()
    })
    .await?;
    black_box(copy);
    HANDLED.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

/// Write `count` messages, each in its own transaction, then drain them.
async fn write_then_drain(state: &AppState, from: i64, count: u64) {
    let outbox = Outbox::new(state);
    let pool = state.pool().expect("database");
    for i in 0..i64::try_from(count).unwrap_or(0) {
        let order_id = from + i;
        let mut conn = pool.get().await.expect("connection");
        let outbox = &outbox;
        autumn_web::db::scoped_transaction(&mut *conn, |conn| {
            async move {
                let event = OrderPlaced {
                    order_id,
                    customer: format!("customer-{}", order_id % 97),
                    total_cents: 1_000 + order_id % 5_000,
                };
                outbox
                    .write(conn, &format!("order:{order_id}"), TOPIC, &event)
                    .await
            }
            .scope_boxed()
        })
        .await
        .expect("outbox write must commit");
    }

    let target = HANDLED.load(Ordering::SeqCst) + count;
    while HANDLED.load(Ordering::SeqCst) < target {
        let handled = outbox::drain(state, usize::MAX)
            .await
            .expect("drain must succeed");
        assert!(handled > 0, "the relay must make progress");
    }
}

fn main() {
    let messages: u64 = std::env::args()
        .position(|a| a == "--messages")
        .and_then(|i| std::env::args().nth(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(500);
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must point at a scratch Postgres");

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build tokio runtime");

    rt.block_on(async {
        let config = DatabaseConfig {
            url: Some(url),
            ..DatabaseConfig::default()
        };
        let pool = autumn_web::db::create_pool(&config)
            .expect("pool must build")
            .expect("a database URL is configured");
        {
            let mut conn = pool.get().await.expect("connect to Postgres");
            conn.batch_execute("DROP TABLE IF EXISTS autumn_outbox, autumn_inbox CASCADE")
                .await
                .expect("drop outbox tables");
        }
        outbox::ensure_schema(&pool)
            .await
            .expect("outbox schema must apply");

        let client = TestApp::new()
            .with_db(pool)
            .with_outbox(OutboxConfig::default())
            .outbox_handler(TOPIC, on_order_placed)
            .build();
        let state = client.state().clone();

        write_then_drain(&state, 0, WARMUP).await;
        write_then_drain(&state, 1_000_000, messages).await;
    });

    let handled = HANDLED.load(Ordering::SeqCst);
    assert_eq!(handled, messages + WARMUP, "every message was handled");
    println!("handled {handled} messages");
}
