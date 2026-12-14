//! Integration coverage for the test-harness export
//! [`autumn_web::test::drain_ready_repository_commit_hooks`].
//!
//! Exercises the export exactly as a downstream integration test would: a
//! durable repository commit hook is staged into the real
//! `autumn_repository_commit_hooks` queue, its registered runner has a
//! persisted, observable side effect (a row in a second table), and the drain
//! export drives the real claim → run-registered-runner → ack wiring **without**
//! starting the timing-based background commit-hook worker. The whole flow is
//! deterministic: no `sleep`, no timeout-poll.
//!
//! The enqueue + runner registration go through the same low-level durable
//! surface the framework's own `tests/sqlite_commit_hook_worker.rs` uses, rather
//! than a macro `#[repository(commit_hooks = true)]` `save()`. A macro `save()`
//! auto-kicks the dispatcher, which spawns a background drain worker — exactly
//! the timing-based worker this export exists to avoid — so driving the enqueue
//! directly is what keeps the "not fired yet → drain → fired" assertions
//! deterministic. A private [`TestDb::new`] pool (not the shared one) further
//! guarantees no other test's background worker can touch this queue.
//!
//! Run with:
//!
//!     cargo test -p autumn-web --features "db,test-support" \
//!         --test integration_tests commit_hook_drain -- --ignored

#[cfg(all(feature = "db", feature = "test-support"))]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use autumn_web::AutumnError;
    use autumn_web::test::TestDb;
    use diesel_async::{RunQueryDsl, SimpleAsyncConnection};
    use serde_json::json;

    const COMMIT_HOOK_UP: &str = include_str!(
        "../../repository_commit_hook_migrations/20260515000000_create_repository_commit_hook_queue/up.sql"
    );

    // Process-unique so the globally-registered runner registry never collides
    // with another test's handler key in the same test binary.
    static KEY_SEQ: AtomicU64 = AtomicU64::new(0);

    fn unique_handler_key() -> &'static str {
        let n = KEY_SEQ.fetch_add(1, Ordering::Relaxed);
        Box::leak(format!("test::commit_hook_drain::handler::{n}").into_boxed_str())
    }

    #[derive(diesel::QueryableByName)]
    struct CountRow {
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        n: i64,
    }

    async fn count_marks(db: &TestDb) -> i64 {
        let mut conn = db.pool().get().await.expect("checkout");
        diesel::sql_query("SELECT COUNT(*) AS n FROM hook_marks")
            .get_result::<CountRow>(&mut *conn)
            .await
            .expect("count hook_marks")
            .n
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn drain_export_runs_ready_repository_commit_hook_end_to_end() {
        let db = TestDb::new().await;

        // Real durable queue schema + a second table the hook writes into as its
        // deterministically observable side effect.
        {
            let mut conn = db.pool().get().await.expect("setup connection");
            conn.batch_execute(COMMIT_HOOK_UP)
                .await
                .expect("apply commit-hook queue migration");
            conn.batch_execute(
                "CREATE TABLE IF NOT EXISTS hook_marks (\
                     id BIGSERIAL PRIMARY KEY, \
                     note TEXT NOT NULL\
                 )",
            )
            .await
            .expect("create hook_marks table");
        }

        // Register the durable runner. Its create branch writes a persisted row
        // into the second table, so a fired hook is observable across a fresh
        // connection — the strongest end-to-end assertion.
        let handler_key = unique_handler_key();
        let runner_pool = db.pool();
        autumn_web::__private::register_repository_commit_hook_runner(
            handler_key,
            move |_ctx, _record| {
                let pool = runner_pool.clone();
                async move {
                    let mut conn = pool.get().await.map_err(|error| {
                        AutumnError::internal_server_error_msg(format!("hook pool error: {error}"))
                    })?;
                    diesel::sql_query("INSERT INTO hook_marks (note) VALUES ('fired')")
                        .execute(&mut *conn)
                        .await
                        .map_err(|error| {
                            AutumnError::internal_server_error_msg(format!(
                                "hook insert failed: {error}"
                            ))
                        })?;
                    Ok(())
                }
            },
            |_ctx, _record| async { Ok(()) },
            |_ctx, _record| async { Ok(()) },
        );

        // Stage one durable hook into the real queue (no dispatcher kick, so no
        // background worker is ever spawned on this pool).
        {
            let mut conn = db.pool().get().await.expect("enqueue connection");
            autumn_web::__private::enqueue_repository_commit_hook_on_conn(
                &mut conn,
                handler_key,
                "create",
                None,
                None,
                &json!({ "op": "create" }),
                &json!({ "note": "fired" }),
            )
            .await
            .expect("enqueue durable hook");
        }

        // Precondition: the hook is queued but has NOT run — no worker exists.
        assert_eq!(
            count_marks(&db).await,
            0,
            "the commit hook must not have fired before the drain"
        );

        // Drive the real drain wiring through the export. A cap above the number
        // of enqueued hooks drains everything in one pass.
        let processed = autumn_web::test::drain_ready_repository_commit_hooks(&db.pool(), 16).await;
        assert_eq!(
            processed, 1,
            "the drain must report exactly one ready hook claimed-and-run"
        );

        // The registered runner fired end-to-end through the real claim/ack path.
        assert_eq!(
            count_marks(&db).await,
            1,
            "the commit hook's persisted side effect must exist after the drain"
        );

        // A second drain has nothing ready and is a no-op.
        let processed_again =
            autumn_web::test::drain_ready_repository_commit_hooks(&db.pool(), 16).await;
        assert_eq!(
            processed_again, 0,
            "a drained queue reports zero on re-drain"
        );
        assert_eq!(
            count_marks(&db).await,
            1,
            "re-draining must not run the already-processed hook again"
        );
    }

    #[derive(diesel::QueryableByName)]
    struct PreparedText {
        #[diesel(sql_type = diesel::sql_types::Text)]
        statement: String,
    }

    /// The statements a hooked save and the dispatcher run per hook (enqueue,
    /// stage, mark succeeded, finalize, ack) are prepared once per connection
    /// and kept, so later runs skip the prepare round trip. An uncached
    /// `sql_query` uses the unnamed statement, which `pg_prepared_statements`
    /// does not list.
    #[cfg(not(feature = "sqlite"))]
    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn per_hook_statements_stay_prepared() {
        use diesel_async::pooled_connection::AsyncDieselConnectionManager;
        use diesel_async::pooled_connection::deadpool::Pool;

        let db = TestDb::new().await;
        let manager = AsyncDieselConnectionManager::<autumn_web::db::RuntimeConnection>::new(
            db.url().to_owned(),
        );
        // One connection: every statement below runs on the one we inspect.
        let pool = Pool::builder(manager).max_size(1).build().unwrap();
        pool.get()
            .await
            .unwrap()
            .batch_execute(COMMIT_HOOK_UP)
            .await
            .expect("apply commit-hook queue migration");

        let handler_key = unique_handler_key();
        autumn_web::__private::register_repository_commit_hook_runner(
            handler_key,
            |_ctx, _record| async { Ok(()) },
            |_ctx, _record| async { Ok(()) },
            |_ctx, _record| async { Ok(()) },
        );

        for n in 0..3 {
            let record = json!({ "id": n });
            let mut conn = pool.get().await.unwrap();
            autumn_web::__private::enqueue_repository_commit_hook_on_conn(
                &mut conn,
                handler_key,
                "delete",
                None,
                None,
                &json!({ "op": "delete" }),
                &record,
            )
            .await
            .expect("enqueue");
            let (id, owner) =
                autumn_web::__private::enqueue_repository_commit_hook_pending_on_conn(
                    &mut conn,
                    handler_key,
                    "create",
                    None,
                    None,
                    &json!({ "op": "create" }),
                    &record,
                )
                .await
                .expect("stage");
            drop(conn);
            autumn_web::__private::finalize_repository_commit_hook_after_hook(
                &pool,
                &id,
                &owner,
                &json!({ "op": "create" }),
                &record,
            )
            .await
            .expect("finalize");
        }
        assert_eq!(
            autumn_web::test::drain_ready_repository_commit_hooks(&pool, 16).await,
            6,
            "every enqueued and finalized hook runs"
        );

        let mut conn = pool.get().await.unwrap();
        let prepared: Vec<String> =
            diesel::sql_query("SELECT statement FROM pg_prepared_statements")
                .load::<PreparedText>(&mut *conn)
                .await
                .unwrap()
                .into_iter()
                .map(|row| row.statement)
                .collect();
        for (start, contains) in [
            ("INSERT INTO autumn_repository_commit_hooks ", "'enqueued'"),
            (
                "INSERT INTO autumn_repository_commit_hooks ",
                "'pending_after_hook'",
            ),
            (
                "UPDATE autumn_repository_commit_hooks ",
                "'after_hook_succeeded', ",
            ),
            (
                "UPDATE autumn_repository_commit_hooks ",
                "SET status = 'enqueued'",
            ),
            (
                "UPDATE autumn_repository_commit_hooks ",
                "SET status = 'completed'",
            ),
        ] {
            let count = prepared
                .iter()
                .filter(|statement| statement.starts_with(start) && statement.contains(contains))
                .count();
            assert_eq!(
                count, 1,
                "{start:?} with {contains:?} is prepared once and kept: {prepared:#?}"
            );
        }
    }

    #[derive(diesel::QueryableByName)]
    struct StatusRow {
        #[diesel(sql_type = diesel::sql_types::Text)]
        status: String,
    }

    #[cfg(not(feature = "sqlite"))]
    type HookPool =
        diesel_async::pooled_connection::deadpool::Pool<autumn_web::db::RuntimeConnection>;

    /// A private hook queue whose trigger refuses a write when the row's record
    /// names the status the write moves it to (`{"fail_<status>": 1}`), so each
    /// per-hook statement can be made to fail in turn.
    #[cfg(not(feature = "sqlite"))]
    async fn refusing_hook_queue() -> TestDb {
        let db = TestDb::new().await;
        let mut conn = db.pool().get().await.unwrap();
        conn.batch_execute(COMMIT_HOOK_UP)
            .await
            .expect("apply commit-hook queue migration");
        conn.batch_execute(
            "CREATE FUNCTION refuse_named_status() RETURNS trigger AS $$ \
             BEGIN \
               IF NEW.record ? ('fail_' || NEW.status) \
                  OR (TG_OP = 'UPDATE' AND OLD.record ? ('fail_' || NEW.status)) THEN \
                 RAISE EXCEPTION 'refused move to %', NEW.status; \
               END IF; \
               RETURN NEW; \
             END $$ LANGUAGE plpgsql; \
             CREATE TRIGGER refuse_named_status \
               BEFORE INSERT OR UPDATE ON autumn_repository_commit_hooks \
               FOR EACH ROW EXECUTE FUNCTION refuse_named_status();",
        )
        .await
        .expect("install refusing trigger");
        drop(conn);
        db
    }

    #[cfg(not(feature = "sqlite"))]
    async fn stage(
        pool: &HookPool,
        handler_key: &str,
        record: &serde_json::Value,
    ) -> Result<(String, String), AutumnError> {
        let mut conn = pool.get().await.unwrap();
        autumn_web::__private::enqueue_repository_commit_hook_pending_on_conn(
            &mut conn,
            handler_key,
            "create",
            None,
            None,
            &json!({ "op": "create" }),
            record,
        )
        .await
    }

    #[cfg(not(feature = "sqlite"))]
    async fn enqueue(
        pool: &HookPool,
        handler_key: &str,
        record: &serde_json::Value,
    ) -> Result<(), AutumnError> {
        let mut conn = pool.get().await.unwrap();
        autumn_web::__private::enqueue_repository_commit_hook_on_conn(
            &mut conn,
            handler_key,
            "delete",
            None,
            None,
            &json!({ "op": "delete" }),
            record,
        )
        .await
    }

    /// A failure of each per-hook statement comes back as the error that names
    /// the step; a refused ack leaves the row claimed for stale recovery.
    #[cfg(not(feature = "sqlite"))]
    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn per_hook_statement_failures_name_their_step() {
        use autumn_web::__private::finalize_repository_commit_hook_after_hook as finalize;

        let db = refusing_hook_queue().await;
        let pool = db.pool();
        let handler_key = unique_handler_key();
        autumn_web::__private::register_repository_commit_hook_runner(
            handler_key,
            |_ctx, _record| async { Ok(()) },
            |_ctx, _record| async { Ok(()) },
            |_ctx, _record| async { Ok(()) },
        );
        let ctx = json!({ "op": "create" });

        let error = enqueue(&pool, handler_key, &json!({ "fail_enqueued": 1 }))
            .await
            .expect_err("the enqueue insert is refused");
        assert!(error.message().contains("enqueue failed"));

        let error = stage(&pool, handler_key, &json!({ "fail_pending_after_hook": 1 }))
            .await
            .expect_err("the staging insert is refused");
        assert!(error.message().contains("staging failed"));

        let (id, owner) = stage(&pool, handler_key, &json!({ "n": 1 })).await.unwrap();
        let error = finalize(
            &pool,
            &id,
            &owner,
            &ctx,
            &json!({ "fail_after_hook_succeeded": 1 }),
        )
        .await
        .expect_err("the success mark is refused");
        assert!(error.message().contains("success mark failed"));

        let (id, owner) = stage(&pool, handler_key, &json!({ "n": 2 })).await.unwrap();
        let error = finalize(&pool, &id, &owner, &ctx, &json!({ "fail_enqueued": 1 }))
            .await
            .expect_err("the promotion to enqueued is refused");
        assert!(error.message().contains("finalization failed"));

        enqueue(&pool, handler_key, &json!({ "fail_completed": 1 }))
            .await
            .unwrap();
        assert_eq!(
            autumn_web::test::drain_ready_repository_commit_hooks(&pool, 16).await,
            1
        );
        let mut conn = pool.get().await.unwrap();
        let status = diesel::sql_query(
            "SELECT status FROM autumn_repository_commit_hooks \
             WHERE record ? 'fail_completed'",
        )
        .get_result::<StatusRow>(&mut *conn)
        .await
        .unwrap()
        .status;
        assert_eq!(status, "running", "a refused ack leaves the claim in place");
    }
}
