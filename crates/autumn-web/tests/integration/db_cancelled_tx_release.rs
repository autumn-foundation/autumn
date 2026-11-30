//! A cancelled transaction must not go back to the pool (#3844).
//!
//! Needs Docker (testcontainers). Run with:
//!
//!     cargo test -p autumn-web --test integration_tests --features test-support \
//!         -- --ignored db_cancelled_tx_release

#[cfg(all(feature = "db", feature = "test-support", not(feature = "sqlite")))]
mod db_cancelled_tx_release_tests {
    use autumn_web::db::{Db, Pool};
    use autumn_web::prelude::*;
    use autumn_web::test::{TestApp, TestDb};
    use diesel::prelude::*;
    use diesel_async::pooled_connection::AsyncDieselConnectionManager;
    use diesel_async::{AsyncConnection, AsyncPgConnection, RunQueryDsl};
    use scoped_futures::ScopedFutureExt;

    const TABLE_SQL: &str = "CREATE TABLE IF NOT EXISTS cancelled_tx_rows (id INT PRIMARY KEY)";

    static SETUP: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();

    /// Run `sql` on a new connection. The shared `TestDb` pool can hold
    /// connections from an earlier test's runtime, which are closed.
    async fn exec(db: &TestDb, sql: &str) {
        let mut conn = AsyncPgConnection::establish(db.url())
            .await
            .expect("connect");
        diesel::sql_query(sql)
            .execute(&mut conn)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }

    /// One row per test, so tests in parallel do not share a lock.
    async fn setup(db: &TestDb, id: i32) {
        SETUP.get_or_init(|| exec(db, TABLE_SQL)).await;
        exec(
            db,
            &format!("INSERT INTO cancelled_tx_rows (id) VALUES ({id}) ON CONFLICT DO NOTHING"),
        )
        .await;
    }

    /// A pool for this test only, so its size is not shared.
    fn own_pool(db: &TestDb, max_size: usize) -> Pool<AsyncPgConnection> {
        Pool::builder(AsyncDieselConnectionManager::<AsyncPgConnection>::new(
            db.url(),
        ))
        .max_size(max_size)
        .build()
        .expect("pool")
    }

    fn lock_sql(id: i32) -> String {
        format!("SELECT id FROM cancelled_tx_rows WHERE id = {id} FOR UPDATE")
    }

    /// Lock row `id` in a `Db::tx`, then drop the future while it holds the lock.
    async fn cancel_tx_holding_lock(db: &mut Db, id: i32) {
        let (locked, on_locked) = tokio::sync::oneshot::channel::<()>();
        let tx = db.tx(move |conn| {
            async move {
                diesel::sql_query(lock_sql(id)).execute(conn).await?;
                let _ = locked.send(());
                std::future::pending::<()>().await;
                Ok::<_, diesel::result::Error>(())
            }
            .scope_boxed()
        });
        tokio::select! {
            result = tx => panic!("the transaction must not finish: {result:?}"),
            _ = on_locked => {}
        }
    }

    async fn backend_pid(db: &mut Db) -> i32 {
        diesel::select(diesel::dsl::sql::<diesel::sql_types::Integer>(
            "pg_backend_pid()",
        ))
        .get_result(&mut **db)
        .await
        .expect("pid")
    }

    /// The pool's live connection count (idle and checked out).
    fn pool_size(pool: &Pool<AsyncPgConnection>) -> usize {
        pool.status().size
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn cancelled_tx_releases_its_row_lock_at_once() {
        let test_db = TestDb::shared().await;
        setup(test_db, 1).await;
        let pool = own_pool(test_db, 2);

        let mut db = Db::connect_for_test(&pool).await.expect("checkout");
        cancel_tx_holding_lock(&mut db, 1).await;
        drop(db);

        // Another session must get the lock. Before #3844 the idle pooled
        // connection kept it, and this hit the lock timeout.
        let mut other = AsyncPgConnection::establish(test_db.url())
            .await
            .expect("connect");
        diesel::sql_query("SET lock_timeout = '5s'")
            .execute(&mut other)
            .await
            .expect("set lock_timeout");
        diesel::sql_query(lock_sql(1))
            .execute(&mut other)
            .await
            .expect("the cancelled transaction must release its row lock");
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn cancelled_tx_connection_leaves_the_pool() {
        let test_db = TestDb::shared().await;
        setup(test_db, 2).await;
        let pool = own_pool(test_db, 2);

        let mut db = Db::connect_for_test(&pool).await.expect("checkout");
        let cancelled_pid = backend_pid(&mut db).await;
        cancel_tx_holding_lock(&mut db, 2).await;
        drop(db);

        assert_eq!(
            pool_size(&pool),
            0,
            "a connection in a cancelled transaction must not go back to the pool"
        );
        let mut next = Db::connect_for_test(&pool).await.expect("checkout");
        assert_ne!(backend_pid(&mut next).await, cancelled_pid);
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn cancelled_diesel_transaction_through_deref_leaves_the_pool() {
        let test_db = TestDb::shared().await;
        setup(test_db, 3).await;
        let pool = own_pool(test_db, 2);

        let mut db = Db::connect_for_test(&pool).await.expect("checkout");
        {
            let (locked, on_locked) = tokio::sync::oneshot::channel::<()>();
            let conn: &mut AsyncPgConnection = &mut db;
            let tx = conn.transaction(async move |conn| {
                diesel::sql_query(lock_sql(3)).execute(conn).await?;
                let _ = locked.send(());
                std::future::pending::<()>().await;
                Ok::<_, diesel::result::Error>(())
            });
            tokio::select! {
                result = tx => panic!("the transaction must not finish: {result:?}"),
                _ = on_locked => {}
            }
        }
        drop(db);

        assert_eq!(
            pool_size(&pool),
            0,
            "an open diesel transaction must not go back to the pool"
        );
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn finished_tx_keeps_its_connection() {
        let test_db = TestDb::shared().await;
        setup(test_db, 4).await;
        let pool = own_pool(test_db, 1);

        let mut db = Db::connect_for_test(&pool).await.expect("checkout");
        let pid = backend_pid(&mut db).await;
        db.tx(|conn| {
            async move {
                diesel::sql_query(lock_sql(4)).execute(conn).await?;
                Ok::<_, diesel::result::Error>(())
            }
            .scope_boxed()
        })
        .await
        .expect("commit");
        let rolled_back = db
            .tx(|conn| {
                async move {
                    diesel::sql_query(lock_sql(4)).execute(conn).await?;
                    Err::<(), _>(diesel::result::Error::RollbackTransaction)
                }
                .scope_boxed()
            })
            .await;
        assert!(rolled_back.is_err());
        drop(db);

        assert_eq!(
            pool_size(&pool),
            1,
            "a clean connection goes back to the pool"
        );
        let mut next = Db::connect_for_test(&pool).await.expect("checkout");
        assert_eq!(backend_pid(&mut next).await, pid, "the pool reuses it");
    }

    // A transactional `TestApp` keeps all its data in one test transaction on
    // one connection. A cancel inside it must not close that connection.

    const ITEMS_SQL: &str =
        "CREATE TABLE IF NOT EXISTS cancelled_tx_items (id BIGSERIAL PRIMARY KEY)";

    #[post("/items")]
    async fn add_item(mut db: Db) -> AutumnResult<&'static str> {
        diesel::sql_query("INSERT INTO cancelled_tx_items DEFAULT VALUES")
            .execute(&mut *db)
            .await?;
        Ok("added")
    }

    #[post("/cancel")]
    async fn cancel_a_tx(mut db: Db) -> AutumnResult<&'static str> {
        let (started, on_started) = tokio::sync::oneshot::channel::<()>();
        let tx = db.tx(move |conn| {
            async move {
                diesel::sql_query("INSERT INTO cancelled_tx_items DEFAULT VALUES")
                    .execute(conn)
                    .await?;
                let _ = started.send(());
                std::future::pending::<()>().await;
                Ok::<_, diesel::result::Error>(())
            }
            .scope_boxed()
        });
        tokio::select! {
            result = tx => panic!("the transaction must not finish: {result:?}"),
            _ = on_started => {}
        }
        Ok("cancelled")
    }

    #[derive(QueryableByName)]
    struct Count {
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        n: i64,
    }

    #[get("/items/count")]
    async fn count_items(mut db: Db) -> AutumnResult<String> {
        let count: Count = diesel::sql_query("SELECT count(*) AS n FROM cancelled_tx_items")
            .get_result(&mut *db)
            .await?;
        Ok(count.n.to_string())
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn transactional_test_keeps_its_connection_after_a_cancel() {
        let test_db = TestDb::shared().await;
        exec(test_db, ITEMS_SQL).await;

        let client = TestApp::new()
            .routes(routes![add_item, cancel_a_tx, count_items])
            .with_transactional_db(test_db.url())
            .build();

        client.post("/items").send().await.assert_ok();
        client.post("/cancel").send().await.assert_ok();

        // The item from the first request is still there, so the test
        // transaction (and its connection) lived through the cancel.
        let response = client.get("/items/count").send().await;
        response.assert_ok();
        let count: i64 = response.text().parse().expect("a count");
        assert!(count >= 1, "the test transaction lost its data: {count}");
    }
}
