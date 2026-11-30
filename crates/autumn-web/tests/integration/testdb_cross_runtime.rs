//! `TestDb` connections outlive the test that opened them.
//!
//! Every `#[tokio::test]` runs on its own runtime, and `TestDb::shared()`
//! gives one pool to all of them. Test A can open a connection, return it to
//! the pool and keep running while test B checks it out. If the connection's
//! socket task ran on A's runtime, B's next query after A returns fails with
//! `connection closed`: the signature `shard_local_jobs` hit in CI.

#[cfg(all(feature = "db", feature = "test-support", not(feature = "sqlite")))]
mod testdb_cross_runtime_tests {
    use std::time::Duration;

    use autumn_web::test::TestDb;
    use diesel_async::SimpleAsyncConnection;

    fn current_thread_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
    }

    #[test]
    #[ignore = "requires Docker (testcontainers)"]
    fn a_pooled_connection_survives_the_runtime_that_opened_it() {
        let setup = current_thread_runtime();
        let db = setup.block_on(TestDb::new());
        let pool = db.pool();

        // Test A: open a connection on A's runtime, hand it back to the pool,
        // and keep running until told to return.
        let (opened_tx, opened_rx) = std::sync::mpsc::channel();
        let (finish_tx, finish_rx) = tokio::sync::oneshot::channel::<()>();
        let pool_a = pool.clone();
        let test_a = std::thread::spawn(move || {
            current_thread_runtime().block_on(async move {
                let mut conn = pool_a.get().await.expect("test A connection");
                conn.batch_execute("SELECT 1").await.expect("test A query");
                drop(conn);
                opened_tx.send(()).expect("signal test B");
                let _ = finish_rx.await;
            });
        });
        opened_rx.recv().expect("test A opened a connection");

        // Test B takes the connection test A returned (the pool holds only
        // that one) and uses it before and after test A returns.
        let test_b = current_thread_runtime();
        let limit = Duration::from_secs(10);
        let mut conn = test_b.block_on(async { pool.get().await.expect("test B connection") });
        let while_a_runs = test_b
            .block_on(async { tokio::time::timeout(limit, conn.batch_execute("SELECT 1")).await });
        finish_tx.send(()).expect("let test A return");
        test_a.join().expect("test A thread");
        let after_a_returned = test_b
            .block_on(async { tokio::time::timeout(limit, conn.batch_execute("SELECT 1")).await });
        drop(conn);

        assert!(
            matches!(while_a_runs, Ok(Ok(()))),
            "query while test A runs: {while_a_runs:?}"
        );
        assert!(
            matches!(after_a_returned, Ok(Ok(()))),
            "a TestDb connection must not die with the runtime of the test that \
             opened it, got {after_a_returned:?}"
        );

        setup.block_on(async move { drop(db) });
    }
}
