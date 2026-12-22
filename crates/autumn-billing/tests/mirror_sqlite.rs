//! `SQLite` suite for `DbBillingStore`: the shared store contract and its
//! concurrency properties (#4144) on a file database.
//!
//! The pool comes from `autumn_web::db::create_pool`, so the store runs with
//! the pragmas an app gets (WAL, `busy_timeout`). Needs no Docker.
//!
//! `#[ignore]`d, because the default build has the Postgres backend. Run with
//! `cargo test -p autumn-billing --features autumn-web/sqlite --test mirror_sqlite -- --ignored`.

#[path = "cases/store_contract.rs"]
mod store_contract;

use std::sync::Arc;

use autumn_billing::DbBillingStore;
use autumn_web::config::DatabaseConfig;
use autumn_web::reexports::diesel_migrations::MigrationHarness;
use diesel::Connection;

/// A store on a new migrated file database. The directory must stay alive for
/// the test.
fn setup() -> (Arc<DbBillingStore>, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("billing.db");
    let path = path.to_str().expect("UTF-8 path");
    diesel::SqliteConnection::establish(path)
        .expect("sync connection")
        .run_pending_migrations(autumn_billing::MIGRATIONS)
        .expect("apply billing migrations");
    let config = DatabaseConfig {
        url: Some(format!("sqlite://{path}")),
        pool_size: 4,
        ..Default::default()
    };
    let pool = autumn_web::db::create_pool(&config)
        .expect("build pool")
        .expect("a url is set");
    (Arc::new(DbBillingStore::new(pool)), dir)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs --features autumn-web/sqlite"]
async fn contract_suite_on_sqlite() {
    let (store, _dir) = setup();
    store_contract::run_contract(store.as_ref()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs --features autumn-web/sqlite"]
async fn concurrent_ties_are_reported_once_on_sqlite() {
    let (store, _dir) = setup();
    store_contract::subscription_concurrent_ties_are_reported_once(store).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs --features autumn-web/sqlite"]
async fn concurrent_writes_to_distinct_rows_succeed_on_sqlite() {
    let (store, _dir) = setup();
    store_contract::concurrent_writes_to_distinct_rows_succeed(store).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs --features autumn-web/sqlite"]
async fn concurrent_customers_of_one_user_converge_on_sqlite() {
    let (store, _dir) = setup();
    store_contract::concurrent_customers_of_one_user_converge(store).await;
}
