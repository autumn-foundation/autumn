//! The indexes on `_autumn_version_history` after the real migrator runs on
//! Postgres.
//!
//! History reads filter on `(table_name, record_id)`. No framework query reads
//! by `actor` or by time alone, so `_actor` and `_time` only add write cost
//! to each append.
//!
//! Set `VERSION_HISTORY_INDEXES_DATABASE_URL` to use a server you already
//! have. Each test makes its own database there and drops it at the end.

#![cfg(all(feature = "db", not(feature = "sqlite")))]

use autumn_web::migrate::{EmbeddedMigrations, FRAMEWORK_MIGRATIONS, run_pending};
use autumn_web::reexports::diesel::{self, Connection as _, PgConnection, RunQueryDsl as _};
use autumn_web::reexports::diesel_migrations::MigrationHarness as _;
use autumn_web::version_history::VERSION_HISTORY_MIGRATIONS;
use testcontainers::ImageExt as _;
use testcontainers::runners::AsyncRunner as _;

const KEPT: [&str; 3] = [
    "_autumn_version_history_pkey",
    "idx_autumn_version_history_record",
    "idx_autumn_version_history_tenant_record",
];

const SHIPPED: [&str; 5] = [
    "_autumn_version_history_pkey",
    "idx_autumn_version_history_actor",
    "idx_autumn_version_history_record",
    "idx_autumn_version_history_tenant_record",
    "idx_autumn_version_history_time",
];

/// A Postgres server URL, and the container that serves it, if any.
async fn server() -> (String, Option<Box<dyn std::any::Any>>) {
    if let Ok(url) = std::env::var("VERSION_HISTORY_INDEXES_DATABASE_URL") {
        return (url, None);
    }
    let container = testcontainers_modules::postgres::Postgres::default()
        .with_tag("16-alpine")
        .start()
        .await
        .expect("start Postgres container");
    let host = container.get_host().await.expect("host");
    let port = container.get_host_port_ipv4(5432).await.expect("port");
    (
        format!("postgres://postgres:postgres@{host}:{port}/postgres"),
        Some(Box::new(container)),
    )
}

/// `url` with its database name set to `database`. Keeps a query string.
fn with_database(url: &str, database: &str) -> String {
    let (head, query) = url.split_once('?').map_or((url, ""), |(h, q)| (h, q));
    let (base, _) = head.rsplit_once('/').unwrap_or((head, ""));
    if query.is_empty() {
        format!("{base}/{database}")
    } else {
        format!("{base}/{database}?{query}")
    }
}

/// An empty database on a server. It is dropped when this value is dropped.
struct ScratchDatabase {
    server: String,
    name: String,
    url: String,
}

impl ScratchDatabase {
    /// Makes a database whose name has `tag` and this process id, so two
    /// runs on one server do not share it.
    fn new(server: &str, tag: &str) -> Self {
        let name = format!("vh_indexes_{tag}_{}", std::process::id());
        let mut admin = PgConnection::establish(server).expect("connect");
        diesel::sql_query(format!("DROP DATABASE IF EXISTS {name}"))
            .execute(&mut admin)
            .expect("drop an old database");
        diesel::sql_query(format!("CREATE DATABASE {name}"))
            .execute(&mut admin)
            .expect("create database");
        Self {
            server: server.to_owned(),
            url: with_database(server, &name),
            name,
        }
    }
}

impl Drop for ScratchDatabase {
    fn drop(&mut self) {
        if let Ok(mut admin) = PgConnection::establish(&self.server) {
            let _ = diesel::sql_query(format!("DROP DATABASE IF EXISTS {}", self.name))
                .execute(&mut admin);
        }
    }
}

#[derive(diesel::QueryableByName)]
struct IndexName {
    #[diesel(sql_type = diesel::sql_types::Text)]
    indexname: String,
}

/// The index names on `_autumn_version_history`, in byte order.
fn history_indexes(url: &str) -> Vec<String> {
    let mut conn = PgConnection::establish(url).expect("connect");
    let mut names: Vec<String> = diesel::sql_query(
        "SELECT indexname FROM pg_indexes \
         WHERE schemaname = current_schema() AND tablename = '_autumn_version_history'",
    )
    .load::<IndexName>(&mut conn)
    .expect("list indexes")
    .into_iter()
    .map(|row| row.indexname)
    .collect();
    names.sort();
    names
}

fn indexes_after(server: &str, tag: &str, set: EmbeddedMigrations) -> Vec<String> {
    let db = ScratchDatabase::new(server, tag);
    run_pending(&db.url, set).expect("migrations apply");
    history_indexes(&db.url)
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers) or VERSION_HISTORY_INDEXES_DATABASE_URL"]
async fn both_migration_sets_keep_only_the_indexes_history_reads_use() {
    let (server, _container) = server().await;
    assert_eq!(
        indexes_after(&server, "shard", VERSION_HISTORY_MIGRATIONS),
        KEPT
    );
    assert_eq!(
        indexes_after(&server, "control", FRAMEWORK_MIGRATIONS),
        KEPT
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers) or VERSION_HISTORY_INDEXES_DATABASE_URL"]
async fn reverting_the_drop_restores_the_shipped_indexes() {
    let (server, _container) = server().await;
    let db = ScratchDatabase::new(&server, "revert");
    run_pending(&db.url, VERSION_HISTORY_MIGRATIONS).expect("migrations apply");

    let reverted = PgConnection::establish(&db.url)
        .expect("connect")
        .revert_last_migration(VERSION_HISTORY_MIGRATIONS)
        .expect("revert the last migration")
        .to_string();
    assert_eq!(reverted, "20261203154127");
    assert_eq!(history_indexes(&db.url), SHIPPED);

    run_pending(&db.url, VERSION_HISTORY_MIGRATIONS).expect("migrations apply again");
    assert_eq!(history_indexes(&db.url), KEPT);
}
