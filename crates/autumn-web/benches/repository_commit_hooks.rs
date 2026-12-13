//! Saves rows through a `#[repository(commit_hooks = true)]` repository on
//! Postgres and lets the durable commit-hook dispatcher run every hook, so the
//! per-save framework cost of an `after_create_commit` hook can be profiled.
//!
//! Per save the generated code stages a hook row in the mutation transaction
//! (`INSERT … 'pending_after_hook'`), runs `after_create`, then marks the row
//! finished and enqueues it (two `UPDATE`s on a fresh checkout) and kicks the
//! dispatcher. The dispatcher, a background task on the same runtime, claims
//! the row (`UPDATE … FOR UPDATE SKIP LOCKED`), runs `after_create_commit`
//! and acks it (`UPDATE … 'completed'`). The hook does nothing, so what the
//! profile shows is framework and driver overhead.
//!
//! The repository is built with `with_pool_untracked` on a pool from
//! `db::create_pool`, the constructor a production app uses.
//!
//! Needs a TLS-free Postgres in `DATABASE_URL`. The bench drops and recreates
//! its own table and `autumn_repository_commit_hooks` in the `public` schema
//! of that database, so point it at a scratch database.
//!
//! Like the other benches in this crate it is `harness = false` and asserts
//! nothing beyond a sanity check that every hook ran: it is a workload to
//! point a profiler at.
//!
//! ```sh
//! cargo build --release -p autumn-web --bench repository_commit_hooks
//! BIN=$(find target/release/deps -maxdepth 1 -name "repository_commit_hooks-*" -type f ! -name "*.d")
//! export DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/postgres
//!
//! # Instruction profile, marginal per save (two runs, subtracted).
//! valgrind --tool=callgrind --callgrind-out-file=cg0.out "$BIN" --saves 0
//! valgrind --tool=callgrind --callgrind-out-file=cg.out  "$BIN" --saves 500
//!
//! # Allocation profile (valgrind's built-in dhat tool).
//! valgrind --tool=dhat --dhat-out-file=dhat-base.json "$BIN" --saves 0
//! valgrind --tool=dhat --dhat-out-file=dhat-run.json  "$BIN" --saves 200
//! ```
//!
//! `--saves N` saves N rows after a fixed 20-save warm-up and waits until
//! every hook has run.

// The `commit_hooks = true` expansion builds its idempotency discriminator
// with a `let mut x = None; if let Some(..) = .. { x = .. }` sequence.
#![allow(clippy::useless_let_if_seq)]

use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use autumn_web::config::DatabaseConfig;
use autumn_web::prelude::*;
use diesel_async::SimpleAsyncConnection as _;

static HOOKS_RUN: AtomicU64 = AtomicU64::new(0);

const WARMUP: u64 = 20;

const COMMIT_HOOK_UP: &str = include_str!(
    "../repository_commit_hook_migrations/20260515000000_create_repository_commit_hook_queue/up.sql"
);

mod schema {
    autumn_web::reexports::diesel::table! {
        bolt_bench_orders (id) {
            id -> Int8,
            customer -> Text,
            note -> Text,
            total_cents -> Int8,
        }
    }
}
use schema::bolt_bench_orders;

#[autumn_web::model(table = "bolt_bench_orders")]
pub struct BenchOrder {
    #[id]
    pub id: i64,
    pub customer: String,
    pub note: String,
    pub total_cents: i64,
}

#[derive(Clone, Default)]
pub struct BenchOrderHooks;

impl autumn_web::hooks::MutationHooks for BenchOrderHooks {
    type Model = BenchOrder;
    type NewModel = NewBenchOrder;
    type UpdateModel = UpdateBenchOrder;

    async fn after_create_commit(
        &self,
        _ctx: &mut autumn_web::hooks::MutationContext,
        record: &BenchOrder,
    ) -> AutumnResult<()> {
        black_box(record.id);
        HOOKS_RUN.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[autumn_web::repository(
    BenchOrder,
    table = "bolt_bench_orders",
    hooks = BenchOrderHooks,
    commit_hooks = true
)]
pub trait BenchOrderRepository {}

/// Save `count` orders, each through the generated `save`.
async fn save_then_wait(repo: &PgBenchOrderRepository, from: i64, count: u64) {
    for i in 0..i64::try_from(count).unwrap_or(0) {
        let n = from + i;
        let order = NewBenchOrder {
            customer: format!("customer-{}", n % 97),
            note: format!("Order {n}, placed through the storefront checkout."),
            total_cents: 1_000 + n % 5_000,
        };
        let saved = repo.save(&order).await.expect("save must commit");
        black_box(saved.id);
    }
}

fn main() {
    let saves: u64 = std::env::args()
        .position(|a| a == "--saves")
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
                "DROP TABLE IF EXISTS bolt_bench_orders, autumn_repository_commit_hooks CASCADE",
            )
            .await
            .expect("drop bench tables");
            conn.batch_execute(COMMIT_HOOK_UP)
                .await
                .expect("commit hook queue must apply");
            conn.batch_execute(
                "CREATE TABLE bolt_bench_orders ( \
                    id BIGSERIAL PRIMARY KEY, \
                    customer TEXT NOT NULL, \
                    note TEXT NOT NULL, \
                    total_cents BIGINT NOT NULL \
                 )",
            )
            .await
            .expect("create bench table");
        }

        let repo = PgBenchOrderRepository::with_pool_untracked(pool);
        save_then_wait(&repo, 0, WARMUP).await;
        wait_for(WARMUP).await;
        save_then_wait(&repo, 1_000_000, saves).await;
        wait_for(WARMUP + saves).await;
    });

    let run = HOOKS_RUN.load(Ordering::SeqCst);
    assert_eq!(run, saves + WARMUP, "every hook ran once");
    println!("ran {run} commit hooks");
}

/// Yield to the dispatcher until `target` hooks have run. Each save kicks
/// it, so it drains without the idle poll.
async fn wait_for(target: u64) {
    let mut waited = Duration::ZERO;
    while HOOKS_RUN.load(Ordering::SeqCst) < target {
        assert!(
            waited < Duration::from_secs(60),
            "the dispatcher stopped: {} of {target} hooks ran",
            HOOKS_RUN.load(Ordering::SeqCst)
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
        waited += Duration::from_millis(5);
    }
}
