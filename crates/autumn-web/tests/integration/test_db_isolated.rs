//! `TestDb::isolated` on Postgres: one database per test, copied from a
//! migrated template in the shared container.
//!
//! Needs Docker (testcontainers), so every test is `#[ignore]`d. CI runs them
//! in the Docker sweep.
#![cfg(all(feature = "db", feature = "test-support", not(feature = "sqlite")))]

use std::time::{Duration, Instant};

use autumn_web::migrate::{EmbeddedMigrations, embed_migrations};
use autumn_web::prelude::*;
use autumn_web::test::{IsolatedDb, TestApp, TestDb};
use diesel::sql_types::{BigInt, Text};
use diesel_async::RunQueryDsl as _;

const MIGRATIONS: EmbeddedMigrations = embed_migrations!("tests/fixtures/isolated_db_migrations");

#[derive(diesel::QueryableByName)]
struct Count {
    #[diesel(sql_type = BigInt)]
    n: i64,
}

#[derive(diesel::QueryableByName)]
struct Name {
    #[diesel(sql_type = Text)]
    name: String,
}

type PgPool = diesel_async::pooled_connection::deadpool::Pool<diesel_async::AsyncPgConnection>;

async fn count(pool: &PgPool, sql: &str) -> i64 {
    let mut conn = pool.get().await.expect("connection");
    diesel::sql_query(sql)
        .get_result::<Count>(&mut *conn)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .n
}

/// Names of the databases on the server of `db`.
async fn database_names(db: &TestDb) -> Vec<String> {
    let mut conn = db.pool().get().await.expect("connection");
    diesel::sql_query("SELECT datname AS name FROM pg_database")
        .load::<Name>(&mut *conn)
        .await
        .expect("list databases")
        .into_iter()
        .map(|row| row.name)
        .collect()
}

async fn insert_shared_key(db: &IsolatedDb) {
    db.execute_sql("INSERT INTO accounts (email) VALUES ('same@example.com')")
        .await;
}

// Two test functions write the same unique key. On one shared database, the
// second insert fails with a unique violation, in parallel or one after the
// other. The barrier test below proves the concurrent case.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn parallel_test_a_inserts_the_same_unique_key() {
    let db = TestDb::isolated(&MIGRATIONS).await;
    insert_shared_key(&db).await;
    assert_eq!(
        count(&db.pool(), "SELECT COUNT(*) AS n FROM accounts").await,
        1
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn parallel_test_b_inserts_the_same_unique_key() {
    let db = TestDb::isolated(&MIGRATIONS).await;
    insert_shared_key(&db).await;
    assert_eq!(
        count(&db.pool(), "SELECT COUNT(*) AS n FROM accounts").await,
        1
    );
}

// The same check with a barrier, so the two inserts occur at the same time.
// Each side runs on its own runtime and thread, as two tests do.
//
// Both databases are made before the threads start, so a failed setup cannot
// leave one thread at the barrier.
#[test]
#[ignore = "requires Docker (testcontainers)"]
fn concurrent_tests_insert_the_same_unique_key() {
    let setup = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let dbs = setup.block_on(async {
        [
            TestDb::isolated(&MIGRATIONS).await,
            TestDb::isolated(&MIGRATIONS).await,
        ]
    });
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let sides: Vec<_> = dbs
        .into_iter()
        .map(|db| {
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("runtime")
                    .block_on(async move {
                        barrier.wait();
                        insert_shared_key(&db).await;
                        count(&db.pool(), "SELECT COUNT(*) AS n FROM accounts").await
                    })
            })
        })
        .collect();
    for side in sides {
        assert_eq!(side.join().expect("side panicked"), 1);
    }
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn isolated_database_has_every_migration_and_no_rows() {
    let db = TestDb::isolated(&MIGRATIONS).await;
    let pool = db.pool();

    let mut conn = pool.get().await.expect("connection");
    let versions: Vec<Name> =
        diesel::sql_query("SELECT version AS name FROM __diesel_schema_migrations ORDER BY 1")
            .load(&mut *conn)
            .await
            .expect("versions");
    drop(conn);
    let versions: Vec<String> = versions.into_iter().map(|v| v.name).collect();
    assert_eq!(versions, ["20261217000000", "20261217000001"]);

    for table in ["accounts", "notes"] {
        let n = count(&pool, &format!("SELECT COUNT(*) AS n FROM {table}")).await;
        assert_eq!(n, 0, "{table} is empty");
    }
    // A write from another test does not show up here.
    let other = TestDb::isolated(&MIGRATIONS).await;
    insert_shared_key(&other).await;
    assert_eq!(count(&pool, "SELECT COUNT(*) AS n FROM accounts").await, 0);
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn isolated_database_is_dropped_with_its_handle() {
    let shared = TestDb::shared().await;
    let db = TestDb::isolated(&MIGRATIONS).await;
    let name = db.name().to_owned();
    assert!(name.starts_with("autumn_test_"), "{name}");
    assert!(database_names(shared).await.contains(&name));

    // An open connection does not stop the drop.
    let held = db.pool().get().await.expect("connection");
    drop(db);
    drop(held);

    assert!(
        !database_names(shared).await.contains(&name),
        "{name} is dropped with its handle"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn stale_databases_are_dropped_on_start() {
    let server = TestDb::new().await;
    server
        .execute_sql("CREATE DATABASE autumn_test_999999")
        .await;
    server
        .execute_sql("CREATE DATABASE autumn_test_template_00000000000000ff")
        .await;
    server.execute_sql("CREATE DATABASE app_owned").await;
    // A name that only starts with the prefix belongs to the app.
    server
        .execute_sql("CREATE DATABASE autumn_test_fixtures")
        .await;

    let db = server.create_isolated(&MIGRATIONS).await;

    let names = database_names(&server).await;
    assert!(
        !names.iter().any(|n| n == "autumn_test_999999"),
        "{names:?}"
    );
    assert!(
        !names
            .iter()
            .any(|n| n == "autumn_test_template_00000000000000ff"),
        "{names:?}"
    );
    assert!(names.iter().any(|n| n == "app_owned"), "{names:?}");
    assert!(
        names.iter().any(|n| n == "autumn_test_fixtures"),
        "{names:?}"
    );
    assert!(names.iter().any(|n| n == db.name()), "{names:?}");
}

#[get("/accounts/{email}")]
async fn create_account(mut db: Db, Path(email): Path<String>) -> AutumnResult<String> {
    diesel::sql_query("INSERT INTO accounts (email) VALUES ($1)")
        .bind::<Text, _>(&email)
        .execute(&mut *db)
        .await?;
    Ok(email)
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn test_app_with_isolated_db_serves_from_its_own_database() {
    let first = TestApp::new()
        .routes(routes![create_account])
        .with_isolated_db(TestDb::isolated(&MIGRATIONS).await)
        .build();
    let second = TestApp::new()
        .routes(routes![create_account])
        .with_isolated_db(TestDb::isolated(&MIGRATIONS).await)
        .build();

    first
        .get("/accounts/a@example.com")
        .send()
        .await
        .assert_ok();
    second
        .get("/accounts/a@example.com")
        .send()
        .await
        .assert_ok();
    // The same key twice in one database fails.
    let again = first.get("/accounts/a@example.com").send().await;
    assert!(!again.status.is_success(), "{}", again.status);
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn dropping_the_client_drops_its_isolated_database() {
    let shared = TestDb::shared().await;
    let db = TestDb::isolated(&MIGRATIONS).await;
    let name = db.name().to_owned();
    let client = TestApp::new()
        .routes(routes![create_account])
        .with_isolated_db(db)
        .build();
    client
        .get("/accounts/a@example.com")
        .send()
        .await
        .assert_ok();
    assert!(database_names(shared).await.contains(&name));

    drop(client);

    assert!(
        !database_names(shared).await.contains(&name),
        "{name} is dropped with the client"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn several_migration_sets_build_one_template() {
    const EXTRA: EmbeddedMigrations = embed_migrations!("tests/fixtures/boundary_core_migrations");

    let db = TestDb::isolated(&[&MIGRATIONS, &EXTRA]).await;
    let pool = db.pool();
    assert_eq!(count(&pool, "SELECT COUNT(*) AS n FROM accounts").await, 0);
    assert_eq!(count(&pool, "SELECT COUNT(*) AS n FROM contacts").await, 0);
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn sets_with_the_same_version_both_apply_as_at_app_start() {
    const GIZMOS: EmbeddedMigrations = embed_migrations!("tests/fixtures/plugin_migrations_ok");
    const THINGS: EmbeddedMigrations =
        embed_migrations!("tests/fixtures/plugin_migrations_collision_2");

    let db = TestDb::isolated(&[&GIZMOS, &THINGS]).await;
    let pool = db.pool();
    assert_eq!(count(&pool, "SELECT COUNT(*) AS n FROM gizmos").await, 0);
    assert_eq!(
        count(&pool, "SELECT COUNT(*) AS n FROM third_migration_things").await,
        0
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn isolated_database_with_no_migrations_has_no_tables() {
    let db = TestDb::isolated(&[]).await;
    let tables = "SELECT COUNT(*) AS n FROM information_schema.tables \
                  WHERE table_schema = 'public'";
    assert_eq!(count(&db.pool(), tables).await, 0);

    // The test makes its own tables. Another test can make the same table.
    let other = TestDb::isolated(&[]).await;
    for each in [&db, &other] {
        each.execute_sql("CREATE TABLE widgets (id BIGSERIAL PRIMARY KEY)")
            .await;
    }
    assert_eq!(count(&db.pool(), tables).await, 1);
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn isolated_reset_table_empties_it_and_restarts_ids() {
    let db = TestDb::isolated(&[]).await;
    db.execute_sql("CREATE TABLE widgets (id BIGSERIAL PRIMARY KEY, v TEXT)")
        .await;
    db.execute_sql("INSERT INTO widgets (v) VALUES ('a'), ('b')")
        .await;
    db.reset_table("widgets").await;
    assert_eq!(
        count(&db.pool(), "SELECT COUNT(*) AS n FROM widgets").await,
        0
    );

    db.execute_sql("INSERT INTO widgets (v) VALUES ('c')").await;
    assert_eq!(count(&db.pool(), "SELECT id AS n FROM widgets").await, 1);
}

// `autumn generate … --searchable` writes a stored generated column, which
// needs Postgres 12 (#4102).
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_searchable_migration_applies_and_indexes_new_rows() {
    const SEARCHABLE: EmbeddedMigrations =
        embed_migrations!("tests/fixtures/isolated_db_searchable_migrations");

    let db = TestDb::isolated(&SEARCHABLE).await;
    db.execute_sql("INSERT INTO articles (title, body) VALUES ('marmot', 'field guide')")
        .await;
    let hits = "SELECT COUNT(*) AS n FROM articles \
                WHERE search_vector @@ plainto_tsquery('simple', 'marmot')";
    assert_eq!(count(&db.pool(), hits).await, 1);
}

// A migration can fail because the server is too old for it. The message
// gives the server version, so the reader can tell.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
#[should_panic(expected = "failed to migrate the test template on Postgres 16.")]
async fn a_failed_migration_names_the_server_version() {
    const BROKEN: EmbeddedMigrations =
        embed_migrations!("tests/fixtures/isolated_db_broken_migrations");

    drop(TestDb::isolated(&BROKEN).await);
}

/// Prints the setup time of each method. It asserts nothing on time, so a
/// slow runner cannot fail it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn setup_time_isolated_vs_new() {
    const RUNS: u32 = 10;

    let started = Instant::now();
    let fresh = TestDb::new().await;
    let new_time = started.elapsed();

    // The first call builds the template. Later calls only copy it.
    let started = Instant::now();
    drop(fresh.create_isolated(&MIGRATIONS).await);
    let first_time = started.elapsed();

    let mut create = Duration::ZERO;
    let mut teardown = Duration::ZERO;
    for _ in 0..RUNS {
        let started = Instant::now();
        let db = fresh.create_isolated(&MIGRATIONS).await;
        create += started.elapsed();
        let started = Instant::now();
        drop(db);
        teardown += started.elapsed();
    }
    println!(
        "TestDb::new: {new_time:?}; isolated (first, builds template): {first_time:?}; \
         isolated (mean of {RUNS}): {:?}; drop (mean of {RUNS}): {:?}",
        create / RUNS,
        teardown / RUNS
    );
}
