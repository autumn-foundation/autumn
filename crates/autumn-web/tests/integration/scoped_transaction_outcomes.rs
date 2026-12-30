//! `scoped_transaction` commits, rolls back, and reports the error that caused
//! the end.
//!
//! Requires Docker, or set `AUTUMN_TEST_PG_URL` to use an existing Postgres.

#[cfg(all(feature = "db", not(feature = "sqlite")))]
#[allow(clippy::module_inception)]
mod scoped_transaction_outcomes {
    use autumn_web::__private::scoped_transaction;
    use autumn_web::AutumnError;
    use diesel::result::{DatabaseErrorKind, Error};
    use diesel_async::{
        AsyncConnection as _, AsyncPgConnection, RunQueryDsl as _, SimpleAsyncConnection as _,
    };
    use scoped_futures::ScopedFutureExt as _;
    use testcontainers::ContainerAsync;
    use testcontainers::runners::AsyncRunner;
    use testcontainers_modules::postgres::Postgres;

    #[derive(diesel::QueryableByName)]
    struct Count {
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        n: i64,
    }

    /// A connection with temporary tables. A bad `child` row fails at `COMMIT`.
    async fn connect() -> (AsyncPgConnection, Option<ContainerAsync<Postgres>>) {
        let (url, container) = if let Ok(url) = std::env::var("AUTUMN_TEST_PG_URL") {
            (url, None)
        } else {
            let container = Postgres::default().start().await.expect("start Postgres");
            let host = container.get_host().await.expect("host");
            let port = container.get_host_port_ipv4(5432).await.expect("port");
            let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");
            (url, Some(container))
        };
        let mut conn = AsyncPgConnection::establish(&url).await.expect("connect");
        conn.batch_execute(
            "CREATE TEMP TABLE parent (id INT PRIMARY KEY); \
             CREATE TEMP TABLE child (parent_id INT REFERENCES parent(id) \
                 DEFERRABLE INITIALLY DEFERRED);",
        )
        .await
        .expect("create the tables");
        (conn, container)
    }

    async fn rows(conn: &mut AsyncPgConnection, table: &str) -> i64 {
        diesel::sql_query(format!("SELECT COUNT(*) AS n FROM {table}"))
            .get_result::<Count>(conn)
            .await
            .expect("count")
            .n
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn ok_commits_and_returns_the_value() {
        let (mut conn, _container) = connect().await;
        let value = scoped_transaction::<_, Error, _, _>(&mut conn, |conn| {
            async move {
                conn.batch_execute("INSERT INTO parent VALUES (1)").await?;
                Ok(7)
            }
            .scope_boxed()
        })
        .await;
        assert_eq!(value, Ok(7));
        // A second rollback has nothing to undo, so the row was committed.
        conn.batch_execute("ROLLBACK").await.expect("rollback");
        assert_eq!(rows(&mut conn, "parent").await, 1);
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn err_rolls_back_and_returns_the_error_of_the_closure() {
        let (mut conn, _container) = connect().await;
        let result = scoped_transaction::<(), AutumnError, _, _>(&mut conn, |conn| {
            async move {
                conn.batch_execute("INSERT INTO parent VALUES (1)").await?;
                Err(AutumnError::conflict_msg("from the closure"))
            }
            .scope_boxed()
        })
        .await;
        let error = result.expect_err("the closure failed");
        assert!(error.to_string().contains("from the closure"), "{error}");
        assert_eq!(rows(&mut conn, "parent").await, 0);
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn a_failed_commit_is_an_error_and_keeps_no_row() {
        let (mut conn, _container) = connect().await;
        let result = scoped_transaction::<_, Error, _, _>(&mut conn, |conn| {
            async move {
                conn.batch_execute("INSERT INTO child VALUES (999)").await?;
                Ok(7)
            }
            .scope_boxed()
        })
        .await;
        assert!(
            matches!(
                result,
                Err(Error::DatabaseError(
                    DatabaseErrorKind::ForeignKeyViolation,
                    _
                ))
            ),
            "{result:?}"
        );
        assert_eq!(rows(&mut conn, "child").await, 0);
    }
}
