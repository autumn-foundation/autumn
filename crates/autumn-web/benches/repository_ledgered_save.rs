//! Writes rows through a `#[repository(ledgered = true)]` repository on
//! Postgres, so the per-write framework cost of version history and the
//! record ledger can be profiled.
//!
//! `ledgered = true` implies `versioned = true`. Each write therefore runs,
//! inside its mutation transaction, the row statement itself, one
//! `_autumn_version_history` insert, one chain-state read of the record's
//! ledger head, one `_autumn_ledger_revisions` insert and one
//! `_autumn_ledger_high_water` upsert. Every iteration creates an invoice
//! and then updates it twice (the amount, then the reference), the life of a
//! billing record that gets corrected before it is sent.
//!
//! The repository is built with `with_pool_untracked` on a pool from
//! `db::create_pool`, the constructor a production app uses. The writes run
//! inside `with_actor`, as a request with a signed-in user does.
//!
//! Needs a TLS-free Postgres in `DATABASE_URL`. The bench drops and recreates
//! its own table and the version-history and ledger tables in the `public`
//! schema of that database, so point it at a scratch database.
//!
//! Like the other benches in this crate it is `harness = false` and asserts
//! nothing beyond a sanity check that every write was recorded: it is a
//! workload to point a profiler at.
//!
//! ```sh
//! cargo build --release -p autumn-web --bench repository_ledgered_save
//! BIN=$(find target/release/deps -maxdepth 1 -name "repository_ledgered_save-*" -type f ! -name "*.d")
//! export DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/postgres
//!
//! # Instruction profile, marginal per invoice (two runs, subtracted).
//! valgrind --tool=callgrind --callgrind-out-file=cg0.out "$BIN" --invoices 0
//! valgrind --tool=callgrind --callgrind-out-file=cg.out  "$BIN" --invoices 300
//!
//! # Allocation profile (valgrind's built-in dhat tool).
//! valgrind --tool=dhat --dhat-out-file=dhat-base.json "$BIN" --invoices 0
//! valgrind --tool=dhat --dhat-out-file=dhat-run.json  "$BIN" --invoices 100
//! ```
//!
//! `--invoices N` creates and twice updates N invoices after a fixed
//! 10-invoice warm-up.

use std::hint::black_box;

use autumn_web::config::DatabaseConfig;
use autumn_web::current::with_actor;
use autumn_web::hooks::Patch;
use diesel_async::{RunQueryDsl as _, SimpleAsyncConnection as _};

const WARMUP: u64 = 10;

/// Writes per invoice: one create and two updates.
const WRITES_PER_INVOICE: u64 = 3;

const VERSION_HISTORY_UP: &str =
    include_str!("../version_history_migrations/20260526000000_create_version_history/up.sql");
const LEDGER_UP: &str =
    include_str!("../version_history_migrations/20260826000000_create_ledger_revisions/up.sql");
const LEDGER_HIGH_WATER_UP: &str =
    include_str!("../version_history_migrations/20260901213107_create_ledger_high_water/up.sql");
const DROP_UNREAD_INDEXES_UP: &str = include_str!(
    "../version_history_migrations/20261203154127_drop_unread_version_history_indexes/up.sql"
);

mod schema {
    autumn_web::reexports::diesel::table! {
        bolt_bench_invoices (id) {
            id -> Int8,
            reference -> Text,
            customer -> Text,
            amount_cents -> Int8,
            deleted_at -> Nullable<Timestamp>,
        }
    }
}
use schema::bolt_bench_invoices;

#[autumn_web::model(table = "bolt_bench_invoices")]
pub struct BenchInvoice {
    #[id]
    pub id: i64,
    pub reference: String,
    pub customer: String,
    pub amount_cents: i64,
    #[default]
    pub deleted_at: Option<autumn_web::time::civil::DateTime>,
}

#[autumn_web::repository(
    BenchInvoice,
    table = "bolt_bench_invoices",
    soft_delete,
    ledgered = true
)]
pub trait BenchInvoiceRepository {}

/// Create `count` invoices and correct each one twice.
async fn write_invoices(repo: &PgBenchInvoiceRepository, from: i64, count: u64) {
    for i in 0..i64::try_from(count).unwrap_or(0) {
        let n = from + i;
        let created = repo
            .save(&NewBenchInvoice {
                reference: format!("INV-{n:07}"),
                customer: format!("customer-{}", n % 97),
                amount_cents: 1_000 + n % 5_000,
            })
            .await
            .expect("create must commit");
        let corrected = repo
            .update(
                created.id,
                &UpdateBenchInvoice {
                    amount_cents: Patch::Set(created.amount_cents + 250),
                    ..Default::default()
                },
            )
            .await
            .expect("amount update must commit");
        let renamed = repo
            .update(
                created.id,
                &UpdateBenchInvoice {
                    reference: Patch::Set(format!("{}-R1", corrected.reference)),
                    ..Default::default()
                },
            )
            .await
            .expect("reference update must commit");
        black_box(renamed.id);
    }
}

#[derive(diesel::QueryableByName)]
struct Count {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    n: i64,
}

fn main() {
    let invoices: u64 = std::env::args()
        .position(|a| a == "--invoices")
        .and_then(|i| std::env::args().nth(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must point at a scratch Postgres");

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build tokio runtime");

    let revisions = rt.block_on(async {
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
                "DROP TABLE IF EXISTS bolt_bench_invoices, _autumn_version_history, \
                 _autumn_ledger_revisions, _autumn_ledger_high_water CASCADE",
            )
            .await
            .expect("drop bench tables");
            for ddl in [
                VERSION_HISTORY_UP,
                LEDGER_UP,
                LEDGER_HIGH_WATER_UP,
                DROP_UNREAD_INDEXES_UP,
                "CREATE TABLE bolt_bench_invoices ( \
                    id BIGSERIAL PRIMARY KEY, \
                    reference TEXT NOT NULL, \
                    customer TEXT NOT NULL, \
                    amount_cents BIGINT NOT NULL, \
                    deleted_at TIMESTAMP \
                 )",
            ] {
                conn.batch_execute(ddl)
                    .await
                    .unwrap_or_else(|err| panic!("apply DDL: {err}\n{ddl}"));
            }
        }

        let repo = PgBenchInvoiceRepository::with_pool_untracked(pool.clone());
        with_actor("billing-clerk", async {
            write_invoices(&repo, 0, WARMUP).await;
            write_invoices(&repo, 1_000_000, invoices).await;
        })
        .await;

        let mut conn = pool.get().await.expect("connect to Postgres");
        diesel::sql_query("SELECT COUNT(*) AS n FROM _autumn_ledger_revisions")
            .get_result::<Count>(&mut conn)
            .await
            .expect("count revisions")
            .n
    });

    let expected = (WARMUP + invoices) * WRITES_PER_INVOICE;
    assert_eq!(
        u64::try_from(revisions).unwrap_or(0),
        expected,
        "every write appended one ledger revision"
    );
    println!("recorded {revisions} ledger revisions");
}
