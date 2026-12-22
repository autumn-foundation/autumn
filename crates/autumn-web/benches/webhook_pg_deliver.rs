//! Dispatches outbound webhook events through the durable
//! [`SqlOutboundWebhookStore`] on Postgres and runs each delivery job, so the
//! per-delivery framework and store cost can be profiled.
//!
//! The app installs the store with `OutboundWebhookPlugin::new` on a
//! [`SqlOutboundWebhookStore`] over the app pool, which is the store
//! `OutboundWebhookPlugin::sql()` builds. (`sql()` also adds a startup hook
//! that creates the tables; the bench calls `ensure_schema` itself, as
//! `TestApp` users are told to.) There are three subscriptions on three
//! topics. Each iteration is one event to one of those topics:
//!
//! 1. [`WebhookOutboundManager::dispatch`] reads the active subscriptions,
//!    writes the pending delivery log and hands the delivery off;
//! 2. [`deliver_webhook_job`], the `autumn_webhook_delivery` job handler,
//!    reads the log and the current subscription, signs and POSTs the event,
//!    and writes the 2xx log and the subscription's reset in one transaction.
//!
//! What the bench leaves out, so that what remains is the store's work:
//!
//! - The hand-off goes through the [`WebhookDelegateExt`] hook instead of the
//!   job queue. The bench then calls `deliver_webhook_job` with the payload
//!   the fallback job carries (`{"log_id": …}`). The job engine's own cost is
//!   the `job_dispatch` and `job_pg_drain` workloads.
//! - The POST goes to an HTTP mock (`TestApp::http_mock`), not a socket. A
//!   delivery sends with `.ssrf_safe()`, which refuses loopback, so no
//!   in-process receiver is reachable; the real transport is the
//!   `webhook_send` workload.
//!
//! Needs a TLS-free Postgres in `DATABASE_URL`. The bench drops and recreates
//! the webhook tables in the `public` schema of that database, so point it at
//! a scratch database.
//!
//! Like the other benches in this crate it is `harness = false` and asserts
//! nothing beyond a sanity check that every delivery succeeded: it is a
//! workload to point a profiler at.
//!
//! ```sh
//! cargo build --release -p autumn-web --bench webhook_pg_deliver
//! BIN=$(find target/release/deps -maxdepth 1 -name "webhook_pg_deliver-*" -type f ! -name "*.d")
//! export DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/postgres
//!
//! # Instruction profile, marginal per delivery (two runs, subtracted).
//! valgrind --tool=callgrind --callgrind-out-file=cg0.out "$BIN" --deliveries 0
//! valgrind --tool=callgrind --callgrind-out-file=cg.out  "$BIN" --deliveries 500
//!
//! # Allocation profile (valgrind's built-in dhat tool).
//! valgrind --tool=dhat --dhat-out-file=dhat-base.json "$BIN" --deliveries 0
//! valgrind --tool=dhat --dhat-out-file=dhat-run.json  "$BIN" --deliveries 200
//!
//! # Syscalls (each statement round trip is a send + recv).
//! strace -f -c -o st0.out "$BIN" --deliveries 0
//! strace -f -c -o st.out  "$BIN" --deliveries 500
//! ```
//!
//! `--deliveries N` dispatches and delivers N events after a fixed 20-event
//! warm-up, which runs the same way.

use std::hint::black_box;
use std::sync::{Arc, Mutex};

use autumn_web::config::DatabaseConfig;
use autumn_web::http_client::MockHandle;
use autumn_web::prelude::*;
use autumn_web::test::TestApp;
use autumn_web::webhook_outbound::{
    OutboundWebhookPlugin, SqlOutboundWebhookStore, WebhookDelegate, WebhookDelegateExt,
    WebhookDeliveryId, WebhookOutboundManager, WebhookSubscription, WebhookSubscriptionStatus,
    deliver_webhook_job,
};
use diesel_async::SimpleAsyncConnection as _;
use serde::Serialize;

const WARMUP: u64 = 20;
const RECEIVER: &str = "http://mock-receiver";
const TOPICS: [&str; 3] = ["order.placed", "order.refunded", "customer.created"];

#[derive(Debug, Serialize)]
struct OrderEvent {
    order_id: u64,
    customer: String,
    total_cents: u64,
    currency: &'static str,
}

/// Dispatch `count` events, round-robin over the topics, and run the
/// delivery job of each delivery the dispatch hands off.
async fn dispatch_and_deliver(
    state: &AppState,
    handed_off: &Mutex<Vec<WebhookDeliveryId>>,
    from: u64,
    count: u64,
) -> usize {
    let manager = state
        .extension::<WebhookOutboundManager>()
        .expect("OutboundWebhookPlugin installs the manager");
    let mut delivered = 0;
    for i in from..from + count {
        let topic = TOPICS[usize::try_from(i % 3).unwrap_or(0)];
        let event = OrderEvent {
            order_id: i,
            customer: format!("customer-{}", i % 97),
            total_cents: 1_000 + i % 5_000,
            currency: "USD",
        };
        manager
            .dispatch(state, topic, &event)
            .await
            .expect("dispatch must succeed");
        let ids = std::mem::take(&mut *handed_off.lock().expect("hand-off list"));
        assert_eq!(ids.len(), 1, "one subscription per topic");
        for log_id in ids {
            Box::pin(deliver_webhook_job(
                state.clone(),
                serde_json::json!({ "log_id": log_id }),
            ))
            .await
            .expect("delivery must succeed");
            delivered += 1;
        }
    }
    black_box(delivered)
}

fn main() {
    let deliveries: u64 = std::env::args()
        .position(|a| a == "--deliveries")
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
            conn.batch_execute(
                "DROP TABLE IF EXISTS autumn_webhook_deliveries, \
                 autumn_webhook_subscriptions CASCADE",
            )
            .await
            .expect("drop webhook tables");
        }
        let store = SqlOutboundWebhookStore::new(pool.clone());
        store.ensure_schema().await.expect("webhook schema");
        for (n, topic) in TOPICS.iter().enumerate() {
            let target_url = format!("{RECEIVER}/hooks/{n}");
            store
                .create_subscription(WebhookSubscription {
                    id: format!("sub_{n}").into(),
                    target_url,
                    event_topics: vec![(*topic).to_owned()],
                    secret: "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw".to_owned(),
                    status: WebhookSubscriptionStatus::Active,
                    consecutive_failures: 0,
                })
                .await
                .expect("subscription write");
        }

        let mut app = TestApp::new()
            .with_db(pool)
            .plugin(OutboundWebhookPlugin::new(Arc::new(store)));
        let mut mocks = Vec::new();
        for n in 0..TOPICS.len() {
            let target_url = format!("{RECEIVER}/hooks/{n}");
            mocks.push(
                app.http_mock(&target_url)
                    .post(&format!("/hooks/{n}"))
                    .respond_with(200, serde_json::json!({ "received": true })),
            );
        }
        let client = app.build();
        let state = client.state().clone();

        let handed_off = Arc::new(Mutex::new(Vec::new()));
        let delegate: WebhookDelegate = {
            let handed_off = handed_off.clone();
            Arc::new(move |_, _, log| {
                handed_off.lock().expect("hand-off list").push(log.id);
                Box::pin(async { Ok(()) })
            })
        };
        state.insert_extension(WebhookDelegateExt(delegate));

        let warm = dispatch_and_deliver(&state, &handed_off, 0, WARMUP).await;
        let run = dispatch_and_deliver(&state, &handed_off, 1_000_000, deliveries).await;
        let sent: usize = mocks.iter().map(MockHandle::call_count).sum();
        assert_eq!(sent, warm + run, "every delivery reached the receiver");
        println!("delivered {}", warm + run);
    });
}
