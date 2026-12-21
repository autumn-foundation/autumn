//! Transactional outbox on Postgres (issue #3062).
//!
//! The `SQLite` path runs in `src/outbox/tests.rs` and the sim suites. These
//! tests check the Postgres SQL: `FOR UPDATE SKIP LOCKED`, aggregate order,
//! rollback, and the inbox. They share one container, so each test uses its
//! own topics.

#![cfg(feature = "db")]

#[cfg(feature = "test-support")]
mod docker {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use autumn_web::config::OutboxConfig;
    use autumn_web::outbox::{self, Inbox, Outbox, OutboxMessage, OutboxMessageId};
    use autumn_web::test::TestApp;
    use autumn_web::{AppState, AutumnError};
    use diesel_async::pooled_connection::deadpool::Pool;
    use scoped_futures::ScopedFutureExt as _;

    type PgPool = Pool<autumn_web::db::RuntimeConnection>;
    type Log = Arc<Mutex<Vec<(String, String)>>>;

    async fn pool() -> PgPool {
        let pool = autumn_web::test::TestDb::shared().await.pool();
        outbox::ensure_schema(&pool).await.expect("outbox tables");
        pool
    }

    /// A test app with one logging handler for `topic`.
    fn relay(pool: &PgPool, topic: &str, log: &Log) -> AppState {
        let log = log.clone();
        TestApp::new()
            .with_db(pool.clone())
            .with_outbox(OutboxConfig::default())
            .outbox_handler(topic, move |_, message: OutboxMessage| {
                let log = log.clone();
                async move {
                    log.lock()
                        .unwrap()
                        .push((message.aggregate.clone(), message.id.to_string()));
                    // Let the other relay run between claim and mark.
                    tokio::task::yield_now().await;
                    Ok(())
                }
            })
            .build()
            .state()
            .clone()
    }

    async fn write(state: &AppState, aggregate: &str, topic: &str) -> String {
        let mut conn = state.pool().unwrap().get().await.unwrap();
        Outbox::new(state)
            .write(&mut conn, aggregate, topic, &serde_json::json!({}))
            .await
            .unwrap()
            .into_string()
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_outbox_two_relays_send_each_message_once_in_aggregate_order() {
        let pool = pool().await;
        let topic = "pg.race";
        let log = Log::default();
        let first = relay(&pool, topic, &log);
        let second = relay(&pool, topic, &log);

        let mut written: HashMap<String, Vec<String>> = HashMap::new();
        for n in 0..200 {
            let aggregate = format!("race-{}", n % 20);
            let id = write(&first, &aggregate, topic).await;
            written.entry(aggregate).or_default().push(id);
        }

        let (a, b) = tokio::join!(
            async {
                let mut total = 0;
                for _ in 0..50 {
                    total += outbox::drain(&first, 10).await.unwrap();
                }
                total
            },
            async {
                let mut total = 0;
                for _ in 0..50 {
                    total += outbox::drain(&second, 10).await.unwrap();
                }
                total
            },
        );
        assert!(a + b >= 200, "the relays handle every message");

        let log = log.lock().unwrap().clone();
        assert_eq!(log.len(), 200, "each message is handled once");
        let mut sent: HashMap<String, Vec<String>> = HashMap::new();
        for (aggregate, id) in &log {
            sent.entry(aggregate.clone()).or_default().push(id.clone());
        }
        assert_eq!(sent, written, "each aggregate is sent once, in write order");
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_outbox_rolled_back_message_is_not_sent() {
        let pool = pool().await;
        let topic = "pg.rollback";
        let log = Log::default();
        let state = relay(&pool, topic, &log);

        let outbox = Outbox::new(&state);
        let mut conn = pool.get().await.unwrap();
        let result: Result<(), AutumnError> =
            autumn_web::db::scoped_transaction(&mut *conn, |conn| {
                async move {
                    outbox
                        .write(conn, "rollback", topic, &serde_json::json!({}))
                        .await?;
                    Err(AutumnError::bad_request_msg("business rule failed"))
                }
                .scope_boxed()
            })
            .await;
        assert!(result.is_err());
        drop(conn);

        assert_eq!(outbox::drain(&state, 100).await.unwrap(), 0);
        assert!(log.lock().unwrap().is_empty());
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_outbox_failure_retries_then_dead_letters() {
        let pool = pool().await;
        let topic = "pg.dead";
        let state = TestApp::new()
            .with_db(pool.clone())
            .with_outbox(OutboxConfig {
                max_attempts: 2,
                initial_backoff_ms: 1,
                max_backoff_ms: 1,
                ..OutboxConfig::default()
            })
            .outbox_handler(topic, |_, _| async {
                Err(AutumnError::internal_server_error_msg("receiver down"))
            })
            .build()
            .state()
            .clone();

        let id = write(&state, "dead", topic).await;
        for _ in 0..20 {
            outbox::drain(&state, 10).await.unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let outbox = Outbox::new(&state);
        let mut conn = pool.get().await.unwrap();
        let dead = outbox.dead_letters(&mut conn, 1_000).await.unwrap();
        let letter = dead
            .iter()
            .find(|letter| letter.message.id == id)
            .expect("the message is a dead letter");
        assert_eq!(letter.last_error.as_deref(), Some("receiver down"));
        assert!(outbox.requeue(&mut conn, &id).await.unwrap());
    }

    /// A message whose attempts crashes or expired leases used up is moved to
    /// the dead letters without running the handler, and its count stays at
    /// the limit.
    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_outbox_attempts_spent_in_crashes_dead_letter_without_running_the_handler() {
        use diesel_async::RunQueryDsl as _;

        let pool = pool().await;
        let topic = "pg.crashed";
        let log = Log::default();
        let handled = log.clone();
        let state = TestApp::new()
            .with_db(pool.clone())
            .with_outbox(OutboxConfig {
                max_attempts: 2,
                ..OutboxConfig::default()
            })
            .outbox_handler(topic, move |_, message: OutboxMessage| {
                let handled = handled.clone();
                async move {
                    handled
                        .lock()
                        .unwrap()
                        .push((message.aggregate, message.id.into_string()));
                    Ok(())
                }
            })
            .build()
            .state()
            .clone();

        let id = write(&state, "crashed", topic).await;
        // Two earlier claims ended without a mark: a crash or an expired lease.
        let mut conn = pool.get().await.unwrap();
        diesel::sql_query("UPDATE autumn_outbox SET attempts = 2 WHERE id = $1")
            .bind::<diesel::sql_types::Text, _>(&id)
            .execute(&mut *conn)
            .await
            .unwrap();
        drop(conn);

        outbox::drain(&state, 10).await.unwrap();
        assert!(log.lock().unwrap().is_empty(), "the handler does not run");

        let outbox = Outbox::new(&state);
        let mut conn = pool.get().await.unwrap();
        let dead = outbox.dead_letters(&mut conn, 1_000).await.unwrap();
        let letter = dead
            .iter()
            .find(|letter| letter.message.id == id)
            .expect("the message is a dead letter");
        assert_eq!(letter.message.attempt, 2, "the count stays at the limit");
        assert!(
            letter
                .last_error
                .as_deref()
                .is_some_and(|error| error.starts_with("no attempts left")),
            "last_error: {:?}",
            letter.last_error
        );
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_inbox_reports_a_copy() {
        let pool = pool().await;
        let mut conn = pool.get().await.unwrap();
        let inbox = Inbox::new("pg-inbox-test");
        let id = OutboxMessageId::new(uuid::Uuid::new_v4().to_string());
        assert!(!inbox.seen(&mut conn, &id).await.unwrap());
        assert!(inbox.seen(&mut conn, &id).await.unwrap());
    }

    #[derive(diesel::QueryableByName)]
    struct PreparedText {
        #[diesel(sql_type = diesel::sql_types::Text)]
        statement: String,
    }

    /// The per-message statements (write, inbox, mark sent) are prepared once
    /// per connection and kept, so later runs skip the prepare round trip.
    /// An uncached `sql_query` uses the unnamed statement, which
    /// `pg_prepared_statements` does not list.
    #[cfg(not(feature = "sqlite"))]
    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_outbox_keeps_its_per_message_statements_prepared() {
        use diesel_async::RunQueryDsl as _;
        use diesel_async::pooled_connection::AsyncDieselConnectionManager;

        let shared = pool().await;
        drop(shared);
        let url = autumn_web::test::TestDb::shared().await.url().to_owned();
        let manager = AsyncDieselConnectionManager::<autumn_web::db::RuntimeConnection>::new(url);
        // One connection: every statement below runs on the one we inspect.
        let pool: PgPool = Pool::builder(manager).max_size(1).build().unwrap();
        let topic = "pg.prepared";
        let log = Log::default();
        let state = relay(&pool, topic, &log);

        for n in 0..3 {
            let id = write(&state, &format!("prepared-{n}"), topic).await;
            let mut conn = pool.get().await.unwrap();
            assert!(
                !Inbox::new("pg-prepared")
                    .seen(&mut conn, &id.as_str().into())
                    .await
                    .unwrap()
            );
        }
        assert_eq!(outbox::drain(&state, 100).await.unwrap(), 3);
        assert_eq!(log.lock().unwrap().len(), 3);

        let mut conn = pool.get().await.unwrap();
        let prepared: Vec<String> =
            diesel::sql_query("SELECT statement FROM pg_prepared_statements")
                .load::<PreparedText>(&mut *conn)
                .await
                .unwrap()
                .into_iter()
                .map(|row| row.statement)
                .collect();
        for start in [
            "INSERT INTO autumn_outbox ",
            "INSERT INTO autumn_inbox ",
            "UPDATE autumn_outbox SET dispatched_at = ",
        ] {
            let count = prepared
                .iter()
                .filter(|statement| statement.starts_with(start))
                .count();
            assert_eq!(
                count, 1,
                "{start:?} is prepared once and kept: {prepared:#?}"
            );
        }
    }

    #[derive(diesel::QueryableByName)]
    struct IndexValid {
        #[diesel(sql_type = diesel::sql_types::Bool)]
        valid: bool,
    }

    /// Tables made before `idx_autumn_outbox_claim` existed get the index from
    /// `ensure_schema`, built in the background (it must not delay boot).
    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_outbox_ensure_schema_adds_claim_index_to_existing_tables() {
        use diesel_async::RunQueryDsl as _;

        let pool = pool().await;
        let mut conn = pool.get().await.unwrap();
        diesel::sql_query("DROP INDEX IF EXISTS idx_autumn_outbox_claim")
            .execute(&mut *conn)
            .await
            .unwrap();

        outbox::ensure_schema(&pool).await.unwrap();

        // A concurrent build is in the catalog with `indisvalid = false` first.
        let mut valid = false;
        for _ in 0..100 {
            let rows = diesel::sql_query(
                "SELECT i.indisvalid AS valid FROM pg_index i \
                 JOIN pg_class c ON c.oid = i.indexrelid \
                 WHERE c.relname = 'idx_autumn_outbox_claim'",
            )
            .load::<IndexValid>(&mut *conn)
            .await
            .unwrap();
            if rows.len() == 1 && rows[0].valid {
                valid = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            valid,
            "ensure_schema builds the claim index in the background"
        );
    }

    /// A pool of one has no connection to spare for the background build, so
    /// `ensure_schema` skips it (and still succeeds).
    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_outbox_ensure_schema_skips_the_index_build_on_a_single_connection_pool() {
        use diesel_async::AsyncPgConnection;
        use diesel_async::pooled_connection::AsyncDieselConnectionManager;

        let db = autumn_web::test::TestDb::shared().await;
        outbox::ensure_schema(&db.pool()).await.unwrap();
        let single: PgPool = Pool::builder(AsyncDieselConnectionManager::<AsyncPgConnection>::new(
            db.url(),
        ))
        .max_size(1)
        .build()
        .unwrap();
        outbox::ensure_schema(&single).await.unwrap();
    }

    /// A pool of one has no connection to spare for the background build of
    /// the delivered-logs index, so the webhook store's `ensure_schema` skips
    /// it (and still succeeds).
    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_sql_webhook_store_ensure_schema_skips_the_index_build_on_a_single_connection_pool()
    {
        use autumn_web::webhook_outbound::SqlOutboundWebhookStore;
        use diesel_async::AsyncPgConnection;
        use diesel_async::pooled_connection::AsyncDieselConnectionManager;

        let db = autumn_web::test::TestDb::shared().await;
        SqlOutboundWebhookStore::new(db.pool())
            .ensure_schema()
            .await
            .unwrap();
        let single: PgPool = Pool::builder(AsyncDieselConnectionManager::<AsyncPgConnection>::new(
            db.url(),
        ))
        .max_size(1)
        .build()
        .unwrap();
        SqlOutboundWebhookStore::new(single)
            .ensure_schema()
            .await
            .unwrap();
    }

    /// Sent rows that the purge has not deleted yet. Their `seq` is lower than
    /// the `seq` of each pending row.
    const SENT_ROWS: i64 = 50_000;

    /// Pending rows in backoff, after the edge rows. With these rows, Postgres 11
    /// walks `autumn_outbox_pkey` when the claim index is missing. Without them,
    /// it sorts the few pending rows, and the test passes with no claim index.
    const WAITING_ROWS: i64 = 500;

    #[derive(diesel::QueryableByName, PartialEq, Eq)]
    struct OutboxStats {
        /// Table rows that scans read: `seq_tup_read` plus `idx_tup_fetch`.
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        heap_reads: i64,
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        inserts: i64,
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        updates: i64,
    }

    /// The counters of `autumn_outbox`, when `ready` accepts them and two
    /// samples in a row are equal. A flush can send only part of the counters.
    ///
    /// Postgres 11 sends the counters of a connection at the end of a
    /// transaction, at most once in 500 ms. Thus this helper waits 600 ms, then
    /// runs a query on each connection of `pool` (`max_size` 2). The query sends
    /// the counters of that connection.
    async fn outbox_stats(pool: &PgPool, ready: impl Fn(&OutboxStats) -> bool) -> OutboxStats {
        use diesel_async::RunQueryDsl as _;

        let mut last = None;
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(600)).await;
            let (first, second) = tokio::join!(pool.get(), pool.get());
            let (mut first, mut second) = (first.unwrap(), second.unwrap());
            diesel::sql_query("SELECT 1")
                .execute(&mut *second)
                .await
                .unwrap();
            drop(second);
            diesel::sql_query("SELECT 1")
                .execute(&mut *first)
                .await
                .unwrap();
            let stats = diesel::sql_query(
                "SELECT seq_tup_read + COALESCE(idx_tup_fetch, 0) AS heap_reads, \
                 n_tup_ins AS inserts, n_tup_upd AS updates \
                 FROM pg_stat_user_tables WHERE relname = 'autumn_outbox'",
            )
            .get_result::<OutboxStats>(&mut *first)
            .await
            .unwrap();
            if ready(&stats) && last.as_ref() == Some(&stats) {
                return stats;
            }
            last = Some(stats);
        }
        panic!("the counters of autumn_outbox did not arrive");
    }

    /// The claim reads the pending rows only, not the sent rows that the purge
    /// has not deleted yet. It takes the edge rows that the fixture marks
    /// (#3203).
    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_outbox_claim_reads_pending_rows_only() {
        use diesel_async::pooled_connection::AsyncDieselConnectionManager;
        use diesel_async::{
            AsyncConnection as _, AsyncPgConnection, RunQueryDsl as _, SimpleAsyncConnection as _,
        };

        #[derive(diesel::QueryableByName)]
        struct Id {
            #[diesel(sql_type = diesel::sql_types::Text)]
            id: String,
        }

        // A database of its own: rows of other tests change the counters.
        // Do not use the shared pool: a connection stops with the runtime
        // that opened it, and other tests can get it from the pool.
        let db = autumn_web::test::TestDb::shared().await;
        let mut admin = AsyncPgConnection::establish(db.url()).await.unwrap();
        admin
            .batch_execute("DROP DATABASE IF EXISTS outbox_claim_cost")
            .await
            .unwrap();
        admin
            .batch_execute("CREATE DATABASE outbox_claim_cost")
            .await
            .unwrap();
        drop(admin);
        let (server, _) = db.url().rsplit_once('/').unwrap();
        let pool: PgPool = Pool::builder(AsyncDieselConnectionManager::<AsyncPgConnection>::new(
            format!("{server}/outbox_claim_cost"),
        ))
        .max_size(2)
        .build()
        .unwrap();
        outbox::ensure_schema(&pool).await.unwrap();

        let now: autumn_web::time::Timestamp = "2026-01-01T00:00:00Z".parse().unwrap();
        let ms = now.as_millisecond();
        let mut conn = pool.get().await.unwrap();
        conn.batch_execute(&format!(
            "INSERT INTO autumn_outbox \
             (id, aggregate, topic, payload, created_at, available_at, dispatched_at) \
             SELECT 'sent-' || g, 'sent-' || (g % 500), 't', '{{}}', {ms}, {ms}, {ms} \
             FROM generate_series(1, {SENT_ROWS}) g"
        ))
        .await
        .unwrap();
        conn.batch_execute(
            &include_str!("../fixtures/outbox/claim_edges.sql").replace("__NOW__", &ms.to_string()),
        )
        .await
        .unwrap();
        conn.batch_execute(&format!(
            "INSERT INTO autumn_outbox (id, aggregate, topic, payload, created_at, available_at) \
             SELECT 'waiting-' || g, 'waiting-' || g, 't', '{{}}', {ms}, {ms} + 3600000 \
             FROM generate_series(1, {WAITING_ROWS}) g"
        ))
        .await
        .unwrap();
        conn.batch_execute("ANALYZE autumn_outbox").await.unwrap();
        let expected: Vec<String> = diesel::sql_query(
            "SELECT id FROM autumn_outbox WHERE payload = '{\"claim\":true}' ORDER BY seq",
        )
        .load::<Id>(&mut *conn)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.id)
        .collect();
        assert_eq!(expected.len(), 5, "the fixture marks 5 rows");
        drop(conn);
        let before = outbox_stats(&pool, |stats| stats.inserts >= SENT_ROWS + WAITING_ROWS).await;

        let log = Log::default();
        let state = TestApp::new()
            .with_db(pool.clone())
            .with_clock(autumn_web::time::FixedClock::at(now))
            .with_outbox(OutboxConfig::default())
            .outbox_handler("t", {
                let log = log.clone();
                move |_, msg: OutboxMessage| {
                    let log = log.clone();
                    async move {
                        log.lock().unwrap().push((msg.aggregate, msg.id.into()));
                        Ok::<_, AutumnError>(())
                    }
                }
            })
            .build()
            .state()
            .clone();
        assert_eq!(outbox::drain(&state, 100).await.unwrap(), expected.len());
        let sent: Vec<String> = log
            .lock()
            .unwrap()
            .iter()
            .map(|(_, id)| id.clone())
            .collect();
        assert_eq!(sent, expected);

        // Each sent message has two updates: the claim and the mark.
        let claimed = i64::try_from(expected.len()).unwrap();
        let after =
            outbox_stats(&pool, |stats| stats.updates - before.updates >= 2 * claimed).await;
        let reads = after.heap_reads - before.heap_reads;
        assert!(
            reads < SENT_ROWS / 10,
            "the relay read {reads} rows of autumn_outbox; \
             it must not read the {SENT_ROWS} sent rows"
        );
    }

    #[derive(diesel::QueryableByName)]
    struct PlanLine {
        #[diesel(sql_type = diesel::sql_types::Text, column_name = "QUERY PLAN")]
        line: String,
    }

    /// Tables made before `idx_autumn_webhook_deliveries_delivered` existed
    /// get the index from `ensure_schema`, built in the background (it must
    /// not delay boot), and the purge's predicate matches the index's.
    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_sql_webhook_store_ensure_schema_adds_delivered_index_to_existing_tables() {
        use diesel_async::RunQueryDsl as _;

        let pool = autumn_web::test::TestDb::shared().await.pool();
        let store = autumn_web::webhook_outbound::SqlOutboundWebhookStore::new(pool.clone());
        store.ensure_schema().await.unwrap();
        let mut conn = pool.get().await.unwrap();
        diesel::sql_query("DROP INDEX IF EXISTS idx_autumn_webhook_deliveries_delivered")
            .execute(&mut *conn)
            .await
            .unwrap();

        store.ensure_schema().await.unwrap();

        // A concurrent build is in the catalog with `indisvalid = false` first.
        let mut valid = false;
        for _ in 0..100 {
            let rows = diesel::sql_query(
                "SELECT i.indisvalid AS valid FROM pg_index i \
                 JOIN pg_class c ON c.oid = i.indexrelid \
                 WHERE c.relname = 'idx_autumn_webhook_deliveries_delivered'",
            )
            .load::<IndexValid>(&mut *conn)
            .await
            .unwrap();
            if rows.len() == 1 && rows[0].valid {
                valid = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(
            valid,
            "ensure_schema builds the delivered-logs index in the background"
        );

        // Once the index exists, the background task finds it and sends no DDL.
        store.ensure_schema().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let rows = diesel::sql_query(
            "SELECT i.indisvalid AS valid FROM pg_index i \
             JOIN pg_class c ON c.oid = i.indexrelid \
             WHERE c.relname = 'idx_autumn_webhook_deliveries_delivered'",
        )
        .load::<IndexValid>(&mut *conn)
        .await
        .unwrap();
        assert!(rows.len() == 1 && rows[0].valid, "one valid index stays");

        // The plan of the purge's DELETE can use the index: its predicate
        // implies the index's.
        diesel::sql_query("SET enable_seqscan = off")
            .execute(&mut *conn)
            .await
            .unwrap();
        let plan = diesel::sql_query(
            "EXPLAIN (COSTS OFF) DELETE FROM autumn_webhook_deliveries \
             WHERE logged_at < 1 AND NOT is_dlq \
             AND response_status BETWEEN 200 AND 299",
        )
        .load::<PlanLine>(&mut *conn)
        .await;
        diesel::sql_query("RESET enable_seqscan")
            .execute(&mut *conn)
            .await
            .unwrap();
        let plan = plan.unwrap();
        assert!(
            plan.iter().any(|step| step
                .line
                .contains("idx_autumn_webhook_deliveries_delivered")),
            "the purge must be able to read idx_autumn_webhook_deliveries_delivered: {:?}",
            plan.iter()
                .map(|step| step.line.as_str())
                .collect::<Vec<_>>()
        );
    }
}

#[cfg(feature = "test-support")]
mod docker_webhook_store {
    use std::collections::HashMap;

    use autumn_web::webhook_outbound::{
        OutboundWebhookHandler as _, SqlOutboundWebhookStore, WebhookDeliveryLog,
        WebhookSubscription, WebhookSubscriptionStatus,
    };

    #[derive(diesel::QueryableByName)]
    struct PreparedText {
        #[diesel(sql_type = diesel::sql_types::Text)]
        statement: String,
    }

    fn prep_log(id: &str, status: Option<u16>) -> WebhookDeliveryLog {
        WebhookDeliveryLog {
            id: id.into(),
            subscription_id: "pg-prep-sub".into(),
            topic: "pg.prep".to_owned(),
            payload: "{}".to_owned(),
            request_headers: HashMap::new(),
            response_status: status,
            response_body: None,
            elapsed_ms: 1,
            attempt: 1,
            max_attempts: 5,
            is_dlq: false,
            last_error: status.filter(|s| *s >= 300).map(|s| s.to_string()),
            timestamp: autumn_web::time::ambient_now(),
        }
    }

    /// A statement name and a match on its SQL text.
    type StatementCheck = (&'static str, fn(&str) -> bool);

    /// One pass over every statement a delivery can run: a delivered log, a
    /// failed log that is then rewritten, and the subscription updates.
    async fn run_every_delivery_statement(store: &SqlOutboundWebhookStore, n: usize) {
        assert_eq!(store.get_subscriptions("pg.prep").await.unwrap().len(), 1);
        let ok = format!("pg-prep-ok-{n}");
        store.log_delivery(prep_log(&ok, None)).await.unwrap();
        assert!(
            store
                .get_delivery_log(&ok.as_str().into())
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .get_subscription(&"pg-prep-sub".into())
                .await
                .unwrap()
                .is_some()
        );
        store.log_delivery(prep_log(&ok, Some(200))).await.unwrap();
        store
            .reactivate_failed_subscription(&"pg-prep-sub".into())
            .await
            .unwrap();

        let failed = format!("pg-prep-failed-{n}");
        store
            .log_delivery(prep_log(&failed, Some(500)))
            .await
            .unwrap();
        store
            .replace_delivery_log(prep_log(&failed, None))
            .await
            .unwrap();
        store
            .reset_subscription_failures(&"pg-prep-sub".into())
            .await
            .unwrap();
    }

    /// The SQL text of each statement the pool's one connection keeps.
    async fn prepared_statements(
        pool: &diesel_async::pooled_connection::deadpool::Pool<diesel_async::AsyncPgConnection>,
    ) -> Vec<String> {
        use diesel_async::RunQueryDsl as _;

        let mut conn = pool.get().await.unwrap();
        diesel::sql_query("SELECT statement FROM pg_prepared_statements")
            .load::<PreparedText>(&mut *conn)
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.statement)
            .collect()
    }

    /// Every statement a delivery runs (subscription reads, log read, the
    /// two log upserts, the failure count, the reset and the reactivation)
    /// is prepared once on a connection and kept, not prepared and closed
    /// on every call.
    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_sql_webhook_store_delivery_statements_stay_prepared() {
        use diesel_async::AsyncPgConnection;
        use diesel_async::pooled_connection::AsyncDieselConnectionManager;
        use diesel_async::pooled_connection::deadpool::Pool;

        let db = autumn_web::test::TestDb::shared().await;
        SqlOutboundWebhookStore::new(db.pool())
            .ensure_schema()
            .await
            .unwrap();
        // One connection: every call below runs on the one we inspect.
        let single = Pool::builder(AsyncDieselConnectionManager::<AsyncPgConnection>::new(
            db.url(),
        ))
        .max_size(1)
        .build()
        .unwrap();
        let store = SqlOutboundWebhookStore::new(single.clone());
        store
            .create_subscription(WebhookSubscription {
                id: "pg-prep-sub".into(),
                target_url: "https://receiver.example/hooks".to_owned(),
                event_topics: vec!["pg.prep".to_owned()],
                secret: "whsec_test_secret_with_32_bytes_ok!!".to_owned(),
                status: WebhookSubscriptionStatus::Active,
                consecutive_failures: 0,
            })
            .await
            .unwrap();

        for n in 0..3 {
            run_every_delivery_statement(&store, n).await;
        }

        let prepared = prepared_statements(&single).await;
        let checks: [StatementCheck; 8] = [
            ("topic's active subscriptions", |s| {
                s.contains("event_topics::jsonb @> jsonb_build_array($1::text)")
                    && s.ends_with("AND status = 'active' ORDER BY id")
            }),
            ("subscription by id", |s| {
                s.contains("FROM autumn_webhook_subscriptions WHERE id = $1")
            }),
            ("log by id", |s| {
                s.contains("FROM autumn_webhook_deliveries WHERE id = $1")
            }),
            ("log upsert", |s| {
                s.starts_with("INSERT INTO autumn_webhook_deliveries")
                    && s.ends_with("logged_at = excluded.logged_at")
            }),
            ("log upsert for an outcome", |s| {
                s.starts_with("INSERT INTO autumn_webhook_deliveries")
                    && s.contains(" WHERE (autumn_webhook_deliveries.response_status IS NULL")
            }),
            ("failure count", |s| {
                s.contains("SET consecutive_failures = consecutive_failures + 1")
            }),
            ("failure reset", |s| {
                s.contains("SET consecutive_failures = 0 WHERE id = $1")
            }),
            ("reactivation", |s| {
                s.contains("SET consecutive_failures = 0, status = CASE")
            }),
        ];
        for (name, matches) in checks {
            let count = prepared.iter().filter(|s| matches(s)).count();
            assert_eq!(count, 1, "{name} is prepared once and kept: {prepared:#?}");
        }
    }

    fn topic_sub(
        id: &str,
        topics: &[&str],
        status: WebhookSubscriptionStatus,
    ) -> WebhookSubscription {
        WebhookSubscription {
            id: id.into(),
            target_url: "https://receiver.example/hooks".to_owned(),
            event_topics: topics.iter().map(|t| (*t).to_owned()).collect(),
            secret: "whsec_test_secret_with_32_bytes_ok!!".to_owned(),
            status,
            consecutive_failures: 0,
        }
    }

    fn ids(subs: &[WebhookSubscription]) -> Vec<&str> {
        subs.iter().map(|s| s.id.as_str()).collect()
    }

    /// The dispatch read matches the topic in SQL on Postgres. It must return
    /// what reading every active row and matching in Rust returns: exact
    /// matches only, active only, in id order, for JSON the store did not write
    /// (escapes, spaces), and for the NUL character `jsonb` cannot hold.
    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_sql_webhook_store_reads_only_the_topics_subscriptions() {
        use diesel_async::RunQueryDsl as _;

        let pool = autumn_web::test::TestDb::shared().await.pool();
        let store = SqlOutboundWebhookStore::new(pool.clone());
        store.ensure_schema().await.unwrap();
        let active = WebhookSubscriptionStatus::Active;
        for sub in [
            topic_sub("pg-topic-a", &["pg.topic.a", "pg.topic.b"], active),
            topic_sub("pg-topic-b", &["pg.topic.b", "pg.topic.a "], active),
            topic_sub("pg-topic-c", &["x\0y", "pg.topic.a"], active),
            topic_sub(
                "pg-topic-d",
                &["pg.topic.a"],
                WebhookSubscriptionStatus::Failed,
            ),
            topic_sub(
                "pg-topic-e",
                &["pg.topic.a"],
                WebhookSubscriptionStatus::Disabled,
            ),
            topic_sub("pg-topic-f", &["PG.TOPIC.A", "pg.topic.%"], active),
        ] {
            store.create_subscription(sub).await.unwrap();
        }
        // Rows written outside the store: an escaped letter and free spacing.
        let mut conn = pool.get().await.unwrap();
        diesel::sql_query(
            "INSERT INTO autumn_webhook_subscriptions VALUES \
             ('pg-topic-g', 'https://receiver.example/hooks', '[\"pg.topic.\\u00e9\"]', 's', 'active', 0), \
             ('pg-topic-h', 'https://receiver.example/hooks', '[ \"pg.topic.b\" ,  \"pg.topic.a\" ]', 's', 'active', 0) \
             ON CONFLICT (id) DO NOTHING",
        )
        .execute(&mut *conn)
        .await
        .unwrap();
        drop(conn);

        let read = |topic: &'static str| {
            let store = store.clone();
            async move { store.get_subscriptions(topic).await.unwrap() }
        };
        assert_eq!(
            ids(&read("pg.topic.a").await),
            ["pg-topic-a", "pg-topic-c", "pg-topic-h"]
        );
        assert_eq!(
            ids(&read("pg.topic.b").await),
            ["pg-topic-a", "pg-topic-b", "pg-topic-h"]
        );
        assert_eq!(ids(&read("pg.topic.\u{e9}").await), ["pg-topic-g"]);
        assert_eq!(ids(&read("pg.topic.%").await), ["pg-topic-f"]);
        assert_eq!(ids(&read("x\0y").await), ["pg-topic-c"]);
        assert!(read("pg.topic.none").await.is_empty());
        assert_eq!(
            read("pg.topic.a").await[0],
            topic_sub("pg-topic-a", &["pg.topic.a", "pg.topic.b"], active)
        );
    }

    /// A relay's batch log read is one `= ANY($1)` statement on Postgres, not
    /// one read per id, and returns what one read per id returns: every
    /// stored outcome (pending, 2xx, failed, DLQ), no missing id, a repeated
    /// id once, the same through the chunk boundary, nothing for no ids.
    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_sql_webhook_store_reads_a_relays_logs_in_one_statement() {
        use autumn_web::webhook_outbound::WebhookDeliveryId;
        use diesel_async::AsyncPgConnection;
        use diesel_async::pooled_connection::AsyncDieselConnectionManager;
        use diesel_async::pooled_connection::deadpool::Pool;

        let db = autumn_web::test::TestDb::shared().await;
        SqlOutboundWebhookStore::new(db.pool())
            .ensure_schema()
            .await
            .unwrap();
        // One connection, so its prepared statements show every read it ran.
        let single = Pool::builder(AsyncDieselConnectionManager::<AsyncPgConnection>::new(
            db.url(),
        ))
        .max_size(1)
        .build()
        .unwrap();
        let store = SqlOutboundWebhookStore::new(single.clone());
        let mut stored = Vec::new();
        for (n, status) in [None, Some(200), Some(500), Some(503)]
            .into_iter()
            .enumerate()
        {
            let mut log = prep_log(&format!("pg-batch-{n}"), status);
            log.is_dlq = status == Some(503);
            store.replace_delivery_log(log.clone()).await.unwrap();
            stored.push(log);
        }
        let mut ids: Vec<WebhookDeliveryId> = stored.iter().map(|log| log.id.clone()).collect();
        ids.push("pg-batch-missing".into());
        ids.push(stored[1].id.clone());
        // Past one chunk (10,000 ids): the last stored id is in the second.
        ids.extend((0..10_000).map(|n| WebhookDeliveryId::new(format!("pg-batch-absent-{n}"))));
        ids.push(stored[3].id.clone());

        let logs = store.get_delivery_logs_by_id(&ids).await.unwrap();

        assert_eq!(logs.len(), stored.len());
        for log in &stored {
            let single_read = SqlOutboundWebhookStore::new(db.pool())
                .get_delivery_log(&log.id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(logs.get(&log.id), Some(&single_read), "{}", log.id);
        }
        assert!(store.get_delivery_logs_by_id(&[]).await.unwrap().is_empty());
        let prepared = prepared_statements(&single).await;
        assert_eq!(
            prepared
                .iter()
                .filter(|s| s.contains("FROM autumn_webhook_deliveries WHERE id = ANY($1)"))
                .count(),
            1,
            "{prepared:#?}"
        );
        assert!(
            !prepared
                .iter()
                .any(|s| s.contains("FROM autumn_webhook_deliveries WHERE id = $1")),
            "no read per id: {prepared:#?}"
        );
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_sql_webhook_store_round_trips_and_fails_after_50() {
        let pool = autumn_web::test::TestDb::shared().await.pool();
        let store = SqlOutboundWebhookStore::new(pool);
        store.ensure_schema().await.unwrap();
        let sub = WebhookSubscription {
            id: "pg-sub-1".into(),
            target_url: "https://receiver.example/hooks".to_owned(),
            event_topics: vec!["pg.paid".to_owned()],
            secret: "whsec_test_secret_with_32_bytes_ok!!".to_owned(),
            status: WebhookSubscriptionStatus::Active,
            consecutive_failures: 0,
        };
        store.create_subscription(sub.clone()).await.unwrap();
        assert_eq!(store.get_subscriptions("pg.paid").await.unwrap(), vec![sub]);

        for n in 0..50 {
            let log = WebhookDeliveryLog {
                id: format!("pg-log-{n}").into(),
                subscription_id: "pg-sub-1".into(),
                topic: "pg.paid".to_owned(),
                payload: "{}".to_owned(),
                request_headers: HashMap::new(),
                response_status: Some(500),
                response_body: None,
                elapsed_ms: 1,
                attempt: 1,
                max_attempts: 5,
                is_dlq: n == 49,
                last_error: Some("500".to_owned()),
                timestamp: autumn_web::time::ambient_now(),
            };
            store.log_delivery(log).await.unwrap();
        }
        let failed = store
            .get_subscription(&"pg-sub-1".into())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(failed.status, WebhookSubscriptionStatus::Failed);
        assert!(
            store
                .get_dlq_logs()
                .await
                .unwrap()
                .iter()
                .any(|log| log.id == "pg-log-49")
        );
    }
}
