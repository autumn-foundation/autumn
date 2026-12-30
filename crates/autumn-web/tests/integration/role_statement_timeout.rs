//! A `statement_timeout` set with `ALTER ROLE` stays in force when the app
//! configures none. Each path that sets the timeout on a pooled connection is
//! covered: `Db`, a generated repository, a framework transaction and the
//! shard directory lookup.
//!
//! Each test drives a one-connection pool, so the test reads the value that
//! the path under test left on the connection. The connection first gets a
//! value of its own, as from a borrower that did not clean up.
//!
//! Requires Docker, or set `AUTUMN_TEST_PG_URL` to use an existing Postgres
//! as a role that can create roles.

use std::sync::Arc;
use std::time::Duration;

use autumn_web::config::{AutumnConfig, DatabaseConfig, ShardConfig};
use autumn_web::db::{Db, Pool, StatementTimeout, create_pool};
use autumn_web::prelude::*;
use autumn_web::sharding::{
    DirectoryShardRouter, HashShardRouter, ShardKey, ShardRouter as _, Shards, create_shard_set,
};
use autumn_web::test::{TestApp, TestClient};
use diesel_async::{
    AsyncConnection as _, AsyncPgConnection, RunQueryDsl as _, SimpleAsyncConnection as _,
};
use scoped_futures::ScopedFutureExt as _;
use testcontainers::ContainerAsync;
use testcontainers::runners::AsyncRunner as _;
use testcontainers_modules::postgres::Postgres;

/// The timeout of the test role.
const ROLE_TIMEOUT: &str = "321ms";

mod schema {
    autumn_web::reexports::diesel::table! {
        role_timeout_notes (id) {
            id -> Int8,
            content -> Text,
        }
    }
}

use schema::role_timeout_notes;

#[autumn_web::model(table = "role_timeout_notes")]
pub struct RoleTimeoutNote {
    #[id]
    pub id: i64,
    pub content: String,
}

#[autumn_web::repository(RoleTimeoutNote, table = "role_timeout_notes")]
pub trait RoleTimeoutNoteRepository {}

/// A Postgres with a login role whose `statement_timeout` is [`ROLE_TIMEOUT`],
/// and a pool of one connection as that role. `name` keeps the roles of tests
/// that share a server apart.
async fn role_pool(name: &str) -> (Option<ContainerAsync<Postgres>>, Pool<AsyncPgConnection>) {
    let (container, admin_url) = if let Ok(url) = std::env::var("AUTUMN_TEST_PG_URL") {
        (None, url)
    } else {
        let container = Postgres::default()
            .start()
            .await
            .expect("start Postgres container");
        let host = container.get_host().await.expect("host");
        let port = container.get_host_port_ipv4(5432).await.expect("port");
        let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");
        (Some(container), url)
    };
    let role = format!("autumn_role_timeout_{name}");
    let mut admin = AsyncPgConnection::establish(&admin_url)
        .await
        .expect("admin connection");
    // The batch is one transaction. Its advisory lock keeps two tests on one
    // server from creating the table at the same time.
    admin
        .batch_execute(&format!(
            "SELECT pg_advisory_xact_lock(7203115); \
             CREATE TABLE IF NOT EXISTS role_timeout_notes (id BIGSERIAL PRIMARY KEY, content TEXT NOT NULL); \
             GRANT SELECT ON role_timeout_notes TO PUBLIC; \
             DROP ROLE IF EXISTS {role}; \
             CREATE ROLE {role} LOGIN PASSWORD 'test'; \
             ALTER ROLE {role} SET statement_timeout = '{ROLE_TIMEOUT}'"
        ))
        .await
        .expect("create the role");

    let mut url = url::Url::parse(&admin_url).expect("admin URL");
    url.set_username(&role).expect("username");
    url.set_password(Some("test")).expect("password");
    let pool = create_pool(&DatabaseConfig {
        url: Some(url.into()),
        pool_size: 1,
        ..Default::default()
    })
    .expect("pool")
    .expect("url configured");
    (container, pool)
}

#[derive(diesel::QueryableByName)]
struct Setting {
    #[diesel(sql_type = diesel::sql_types::Text)]
    value: String,
}

async fn current(conn: &mut AsyncPgConnection) -> Result<String, diesel::result::Error> {
    Ok(
        diesel::sql_query("SELECT current_setting('statement_timeout') AS value")
            .get_result::<Setting>(conn)
            .await?
            .value,
    )
}

/// The value the last borrower left on the pool's one connection.
async fn left_behind(pool: &Pool<AsyncPgConnection>) -> String {
    let mut conn = pool.get().await.expect("connection");
    current(&mut conn).await.expect("current_setting")
}

/// Leave a session value on the pool's one connection.
async fn leave_a_session_value(pool: &Pool<AsyncPgConnection>) {
    let mut conn = pool.get().await.expect("connection");
    conn.batch_execute("SET statement_timeout = 1234")
        .await
        .expect("set");
}

#[get("/db")]
async fn through_db(mut db: Db) -> AutumnResult<String> {
    Ok(current(&mut db).await?)
}

#[get("/repository")]
async fn through_repository(repo: PgRoleTimeoutNoteRepository) -> AutumnResult<String> {
    Ok(repo.count().await?.to_string())
}

#[get("/tx")]
async fn through_tx(mut db: Db) -> AutumnResult<String> {
    // As behind a transaction pooler: the session value is another client's.
    db.batch_execute("SET statement_timeout = 1234").await?;
    db.tx(|conn| async move { current(conn).await }.scope_boxed())
        .await
}

#[get("/slow")]
async fn slow(mut db: Db) -> AutumnResult<String> {
    db.batch_execute("SELECT pg_sleep(20)").await?;
    Ok("slept".to_owned())
}

#[get("/db-with-route-timeout")]
async fn through_db_with_route_timeout(mut db: Db) -> AutumnResult<String> {
    Ok(current(&mut db).await?)
}

#[get("/directory")]
async fn through_directory(shards: Shards) -> &'static str {
    // The lookup sets the timeout before it reads the directory table, so the
    // result of the read does not matter here.
    let _ = shards.db_for("tenant").await;
    "looked up"
}

fn shard0() -> ShardConfig {
    ShardConfig {
        name: "shard0".to_owned(),
        // Port 1 refuses at once: no test needs the shard itself.
        primary_url: "postgres://127.0.0.1:1/shard0".to_owned(),
        ..Default::default()
    }
}

fn client(pool: &Pool<AsyncPgConnection>, statement_timeout: Option<Duration>) -> TestClient {
    let mut config = AutumnConfig::default();
    config.database.statement_timeout = statement_timeout;
    // Without either timeout, a transaction sends no `SET LOCAL`.
    config.database.idle_in_transaction_timeout = Some(Duration::from_secs(60));
    let mut routes = routes![
        through_db,
        through_repository,
        through_tx,
        slow,
        through_db_with_route_timeout
    ];
    for route in &mut routes {
        if route.name == "through_db_with_route_timeout" {
            route.handler = route
                .handler
                .clone()
                .layer(axum::Extension(StatementTimeout(Duration::from_millis(
                    1500,
                ))));
        }
    }
    TestApp::new()
        .routes(routes)
        .config(config)
        .with_db(pool.clone())
        .build()
}

async fn body(client: &TestClient, path: &str) -> String {
    let response = client.get(path).send().await;
    response.assert_ok();
    response.text()
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_unset_timeout_keeps_the_timeout_of_the_role() {
    let (_container, pool) = role_pool("unset").await;
    let client = client(&pool, None);

    leave_a_session_value(&pool).await;
    assert_eq!(body(&client, "/db").await, ROLE_TIMEOUT);

    leave_a_session_value(&pool).await;
    body(&client, "/repository").await;
    assert_eq!(left_behind(&pool).await, ROLE_TIMEOUT);

    leave_a_session_value(&pool).await;
    let repo = PgRoleTimeoutNoteRepository::with_pool_untracked(pool.clone());
    repo.count().await.expect("count");
    assert_eq!(left_behind(&pool).await, ROLE_TIMEOUT);

    assert_eq!(body(&client, "/tx").await, ROLE_TIMEOUT);
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_timeout_of_the_role_cancels_a_slow_statement() {
    let (_container, pool) = role_pool("cancel").await;
    let client = client(&pool, None);

    let response = tokio::time::timeout(Duration::from_secs(15), client.get("/slow").send())
        .await
        .expect("Postgres did not cancel the statement");
    assert!(
        response.text().contains("autumn.query_timeout"),
        "{}",
        response.text()
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_zero_timeout_turns_the_timeout_of_the_role_off() {
    let (_container, pool) = role_pool("zero").await;
    let client = client(&pool, Some(Duration::ZERO));

    assert_eq!(body(&client, "/db").await, "0");

    leave_a_session_value(&pool).await;
    body(&client, "/repository").await;
    assert_eq!(left_behind(&pool).await, "0");

    assert_eq!(body(&client, "/tx").await, "0");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_route_timeout_does_not_reach_the_next_borrower() {
    let (_container, pool) = role_pool("route").await;
    let client = client(&pool, None);

    assert_eq!(body(&client, "/db-with-route-timeout").await, "1500ms");
    assert_eq!(body(&client, "/db").await, ROLE_TIMEOUT);

    body(&client, "/db-with-route-timeout").await;
    body(&client, "/repository").await;
    assert_eq!(left_behind(&pool).await, ROLE_TIMEOUT);
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_directory_lookup_keeps_the_timeout_of_the_role() {
    let (_container, pool) = role_pool("directory").await;
    let shards = create_shard_set(
        &DatabaseConfig {
            shards: vec![shard0()],
            ..Default::default()
        },
        Arc::new(HashShardRouter),
    )
    .expect("lazy shard pools build")
    .expect("one shard configured");

    // The lookup sets the timeout before it reads the directory table, so the
    // result of the read does not matter here.
    for (router, expected) in [
        (DirectoryShardRouter::new(pool.clone()), ROLE_TIMEOUT),
        (
            DirectoryShardRouter::new(pool.clone()).with_statement_timeout_ms(0),
            "0",
        ),
        (
            DirectoryShardRouter::new(pool.clone()).with_statement_timeout_ms(700),
            "700ms",
        ),
    ] {
        leave_a_session_value(&pool).await;
        let _ = router.route(ShardKey::Str("tenant"), &shards).await;
        assert_eq!(left_behind(&pool).await, expected);
    }
}

/// The app's own directory router, built from the config.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn directory_routing_uses_the_configured_timeout() {
    let (_container, pool) = role_pool("directory_app").await;
    for (configured, expected) in [
        (None, ROLE_TIMEOUT),
        (Some(Duration::ZERO), "0"),
        (Some(Duration::from_millis(700)), "700ms"),
    ] {
        let mut config = AutumnConfig::default();
        config.database.statement_timeout = configured;
        config.database.directory_shard_router = true;
        config.database.shards = vec![shard0()];
        config.database.connect_timeout_secs = 1;
        let client = TestApp::new()
            .routes(routes![through_directory])
            .config(config)
            .with_db(pool.clone())
            .build();

        leave_a_session_value(&pool).await;
        body(&client, "/directory").await;
        assert_eq!(left_behind(&pool).await, expected);
    }
}
