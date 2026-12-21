//! Docker-gated integration tests for the Redis/Postgres tracked-job stores
//! (issue #1373): prove `enqueue_tracked` persists through the backend that
//! `jobs.backend` selects, not the in-memory fallback, and that the TTL
//! expires records on each backend.
//!
//! The tests need Docker and are `#[ignore]`. Run them with:
//!
//! ```text
//! cargo test -p autumn-web --features redis,db --test integration_tests job_tracking_stores -- --ignored
//! ```

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use autumn_web::config::JobConfig;
use autumn_web::job::{self, JobInfo};
use autumn_web::{AppState, AutumnResult};
use serde_json::Value;

fn noop_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(async move { Ok(()) })
}

fn noop_job_info() -> JobInfo {
    JobInfo {
        version: 1,
        name: "noop".to_string(),
        max_attempts: 1,
        initial_backoff_ms: 1,
        queue: "default".to_string(),
        uniqueness: None,
        concurrency: None,
        handler: noop_handler,
        timeout: None,
    }
}

#[cfg(feature = "redis")]
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn redis_backend_persists_tracked_job_and_expires_it() {
    use redis::AsyncCommands as _;
    use testcontainers::runners::AsyncRunner;
    use testcontainers_modules::redis::Redis as RedisImage;

    let _guard = job::global_job_runtime_test_lock().lock().await;
    job::clear_global_job_client();

    let container = RedisImage::default()
        .start()
        .await
        .expect("start Redis container");
    let port = container
        .get_host_port_ipv4(6379)
        .await
        .expect("redis port");
    let redis_url = format!("redis://127.0.0.1:{port}");

    let config = JobConfig {
        backend: "redis".to_owned(),
        redis: autumn_web::config::JobRedisConfig {
            url: Some(redis_url.clone()),
            ..Default::default()
        },
        tracking: autumn_web::config::JobTrackingConfig {
            ttl_secs: 1,
            ..Default::default()
        },
        ..Default::default()
    };

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    job::start_runtime(vec![noop_job_info()], &state, &shutdown, &config, true)
        .expect("start redis-backed job runtime");

    let handle = job::enqueue_tracked("noop", serde_json::json!({}))
        .await
        .expect("enqueue_tracked");

    // Query Redis directly, bypassing the JobTrackingStore abstraction, to
    // prove the config-selected backend really is Redis — not the in-memory
    // fallback, which would leave nothing here to find.
    // Through the guard, not `redis::Client::open`: this file is outside the
    // `src/` scan in `autumn_web::redis_tls`, and a bare call left here is a
    // copy-paste source for the very pattern that scan exists to eradicate
    // (#2172).
    let client = autumn_web::redis_tls::open_client(&redis_url).expect("open redis client");
    let mut conn = client
        .get_multiplexed_async_connection()
        .await
        .expect("connect to redis");
    let key = format!(
        "{}:tracking:{}",
        config.redis.key_prefix,
        autumn_web::auth::hash_api_token(&handle.token)
    );

    let payload: String = conn
        .get(&key)
        .await
        .expect("tracked record should be persisted in redis");
    let record: Value = serde_json::from_str(&payload).expect("stored record is valid JSON");
    assert!(
        record["status"].is_string(),
        "expected a status field: {record}"
    );

    // The 1s TTL configured above (rather than the 86400s default) should
    // expire the key via Redis's own EX mechanism.
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    let exists: bool = conn.exists(&key).await.expect("check key existence");
    assert!(!exists, "tracked record should have expired via redis TTL");

    shutdown.cancel();
    job::clear_global_job_client();
}

#[cfg(feature = "redis")]
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn redis_retry_reset_is_a_no_op_after_a_later_write() {
    use autumn_web::job_tracking::{
        JobTrackingStore as _, RedisJobTrackingStore, TrackedJobOwner, TrackedJobStatus,
    };
    use testcontainers::runners::AsyncRunner;
    use testcontainers_modules::redis::Redis as RedisImage;

    let container = RedisImage::default()
        .start()
        .await
        .expect("start Redis container");
    let port = container
        .get_host_port_ipv4(6379)
        .await
        .expect("redis port");
    let client = autumn_web::redis_tls::open_client(&format!("redis://127.0.0.1:{port}"))
        .expect("open redis client");
    let connection = redis::aio::ConnectionManager::new(client)
        .await
        .expect("connect to redis");
    let store = RedisJobTrackingStore::new(connection, "t", 60);

    store
        .create("k", TrackedJobOwner::Anonymous)
        .await
        .expect("create");
    store.fail("k", "boom".to_owned()).await.expect("fail");
    let (_, token) = store.get_with_token("k").await.expect("get").expect("live");

    store.mark_running("k").await.expect("mark_running");
    store
        .reset_for_retry("k", TrackedJobOwner::Anonymous, token)
        .await
        .expect("reset");
    let after = store.get("k").await.expect("get").expect("live");
    assert_eq!(after.status, TrackedJobStatus::Failed);

    // A fresh token applies the reset.
    let (_, fresh) = store.get_with_token("k").await.expect("get").expect("live");
    store
        .reset_for_retry("k", TrackedJobOwner::Anonymous, fresh)
        .await
        .expect("reset");
    let after = store.get("k").await.expect("get").expect("live");
    assert_eq!(after.status, TrackedJobStatus::Pending);
}

#[cfg(feature = "db")]
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
#[allow(clippy::too_many_lines)]
async fn postgres_backend_persists_tracked_job_and_expires_it() {
    use diesel_async::pooled_connection::AsyncDieselConnectionManager;
    use diesel_async::pooled_connection::deadpool::Pool;
    use diesel_async::{AsyncPgConnection, RunQueryDsl, SimpleAsyncConnection};
    use testcontainers::runners::AsyncRunner;
    use testcontainers_modules::postgres::Postgres;

    const CREATE_AUTUMN_JOBS: &str =
        include_str!("../../migrations/20260513000000_create_job_queue/up.sql");
    // The base `create_job_queue` table predates several additive `autumn_jobs`
    // columns the store's enqueue path writes (trace context, uniqueness /
    // concurrency keys, the pending-unique-key, and — critically — the named
    // `queue` column added by `add_queue_to_jobs`). Seed the same additive
    // migrations the production runner applies on top of the base table so the
    // schema matches production at enqueue time; otherwise enqueue fails with
    // `column "queue" of relation "autumn_jobs" does not exist`.
    const ADD_TRACE_CONTEXT_TO_JOBS: &str =
        include_str!("../../migrations/20260519000000_add_trace_context_to_jobs/up.sql");
    const ADD_JOB_UNIQUENESS_CONCURRENCY: &str =
        include_str!("../../migrations/20260610000000_add_job_uniqueness_concurrency/up.sql");
    const ADD_PENDING_UNIQUE_KEY_TO_JOBS: &str =
        include_str!("../../migrations/20260611000000_add_pending_unique_key_to_jobs/up.sql");
    const ADD_QUEUE_TO_JOBS: &str =
        include_str!("../../migrations/20260628000000_add_queue_to_jobs/up.sql");
    const CREATE_JOB_TRACKING: &str =
        include_str!("../../migrations/20260702000000_create_job_tracking/up.sql");
    const ADD_TRACKING_VERSION: &str =
        include_str!("../../migrations/20261022120000_add_version_to_job_tracking/up.sql");

    #[derive(diesel::QueryableByName)]
    struct RecordRow {
        #[diesel(sql_type = diesel::sql_types::Text)]
        record: String,
    }

    #[derive(diesel::QueryableByName)]
    struct ExpiredRow {
        #[diesel(sql_type = diesel::sql_types::Bool)]
        expired: bool,
    }

    #[derive(diesel::QueryableByName)]
    struct RemainingSecsRow {
        #[diesel(sql_type = diesel::sql_types::Double)]
        remaining_secs: f64,
    }

    let _guard = job::global_job_runtime_test_lock().lock().await;
    job::clear_global_job_client();

    let container = Postgres::default()
        .start()
        .await
        .expect("start Postgres container");
    let port = container
        .get_host_port_ipv4(5432)
        .await
        .expect("postgres port");
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let manager = AsyncDieselConnectionManager::<AsyncPgConnection>::new(url);
    let pool = Pool::builder(manager)
        .max_size(4)
        .build()
        .expect("build pool");

    {
        let mut conn = pool.get().await.expect("get connection");
        // Apply the migration `up.sql` scripts through the simple-query
        // protocol (`batch_execute`), matching the production migration runner:
        // these files contain multiple statements, which the prepared/extended
        // query path (`sql_query(..).execute(..)`) rejects with "cannot insert
        // multiple commands into a prepared statement".
        conn.batch_execute(CREATE_AUTUMN_JOBS)
            .await
            .expect("apply create_job_queue migration");
        // Bring `autumn_jobs` up to the full production schema (in migration
        // order) so every column the enqueue path writes — including `queue` —
        // exists before `enqueue_tracked` runs.
        conn.batch_execute(ADD_TRACE_CONTEXT_TO_JOBS)
            .await
            .expect("apply add_trace_context_to_jobs migration");
        conn.batch_execute(ADD_JOB_UNIQUENESS_CONCURRENCY)
            .await
            .expect("apply add_job_uniqueness_concurrency migration");
        conn.batch_execute(ADD_PENDING_UNIQUE_KEY_TO_JOBS)
            .await
            .expect("apply add_pending_unique_key_to_jobs migration");
        conn.batch_execute(ADD_QUEUE_TO_JOBS)
            .await
            .expect("apply add_queue_to_jobs migration");
        // Proves the migration in this PR actually creates the table the
        // store depends on — not just that hand-written SQL happens to work.
        conn.batch_execute(CREATE_JOB_TRACKING)
            .await
            .expect("apply create_job_tracking migration");
        conn.batch_execute(ADD_TRACKING_VERSION)
            .await
            .expect("apply add_version_to_job_tracking migration");
    }

    // 10s, not 1s: `PgJobTrackingStore::update` (see the comment below) only
    // applies a lifecycle write while `expires_at > now` — it silently
    // no-ops once the row is already expired. At ttl_secs: 1, a
    // `mark_running`/`settle_success` write delayed past one second by
    // ordinary Docker-CI-runner scheduler or database contention would find
    // its own write vetoed, leaving `status` stuck at "pending" forever and
    // turning the poll loop below into a second, load-dependent flake
    // (caught on review, PR #2867, before this ever ran organically). 10s
    // gives real job dispatch — normally sub-second even under load —
    // comfortable room to land before the row's own TTL could veto it.
    let config = JobConfig {
        backend: "postgres".to_owned(),
        tracking: autumn_web::config::JobTrackingConfig {
            ttl_secs: 10,
            ..Default::default()
        },
        ..Default::default()
    };

    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();
    job::start_runtime(vec![noop_job_info()], &state, &shutdown, &config, true)
        .expect("start postgres-backed job runtime");

    let handle = job::enqueue_tracked("noop", serde_json::json!({}))
        .await
        .expect("enqueue_tracked");

    let key = autumn_web::auth::hash_api_token(&handle.token);
    let mut conn = pool.get().await.expect("get connection");
    // Cast to ::TEXT to match the store's own read path (job_tracking.rs); this
    // strips the binary JSONB header so `record` is proper JSON text, not a
    // 0x01-prefixed blob that serde_json::from_str would reject.
    let row =
        diesel::sql_query("SELECT record::TEXT AS record FROM autumn_job_tracking WHERE key = $1")
            .bind::<diesel::sql_types::Text, _>(&key)
            .get_result::<RecordRow>(&mut *conn)
            .await
            .expect("tracked record should be persisted in postgres");
    let record: Value = serde_json::from_str(&row.record).expect("stored record is valid JSON");
    assert!(
        record["status"].is_string(),
        "expected a status field: {record}"
    );

    // `PgJobTrackingStore::update` (job_tracking.rs) rewrites `expires_at`
    // to `now + ttl` on lifecycle writes, not only on enqueue —
    // `mark_running` (when its last refresh is older than 1% of the TTL) and
    // `settle_success` (always) both go through it. A
    // fixed sleep measured from the read above races the job runtime's own
    // dispatch: if `mark_running` or `settle_success` lands after the read
    // but before the sleep elapses, it pushes `expires_at` back out and the
    // TTL check below can see a record that hasn't expired yet, even though
    // the *original* enqueue-time expiry already passed
    // (docs/ci-health/quarantine-ledger.md, "record should be past its
    // configured TTL", 1/50 same-commit rerun rate — confirmed by CI-native
    // rerun campaign). Refreshing `expires_at` on every lifecycle write is
    // deliberate, correct store behavior (a job still being worked on
    // shouldn't expire out from under it), so the fix is in this test: await
    // the job's own terminal status — the point after which nothing will
    // touch `expires_at` again for this key — before starting the TTL clock,
    // instead of guessing a sleep long enough to outrun a write whose timing
    // this test doesn't control.
    // Bounded to 8s — under the 10s TTL above, so a completion this slow
    // still leaves margin before the row could expire out from under a
    // still-in-flight `mark_running`/`settle_success` write.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    loop {
        let row = diesel::sql_query(
            "SELECT record::TEXT AS record FROM autumn_job_tracking WHERE key = $1",
        )
        .bind::<diesel::sql_types::Text, _>(&key)
        .get_result::<RecordRow>(&mut *conn)
        .await
        .expect("tracked record should still exist while polling for completion");
        let record: Value = serde_json::from_str(&row.record).expect("stored record is valid JSON");
        if record["status"] == "succeeded" || record["status"] == "failed" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "noop job never reached a terminal tracked status within 8s: {record}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // The job is terminal, so `mark_running`/`settle_success` have made
    // their last write for this key and nothing else will touch
    // `expires_at` again. Rather than guess how much of the configured TTL
    // that last write already consumed, ask Postgres directly how long is
    // left on the row's *actual* `expires_at` (whichever write set it last)
    // and sleep exactly that plus a small margin — deterministic regardless
    // of how much of the 10s TTL the completion wait above used up. Lazy
    // expiry means the row itself isn't deleted, only ignored on read.
    let remaining_secs = diesel::sql_query(
        "SELECT GREATEST(EXTRACT(EPOCH FROM (expires_at - NOW())), 0)::FLOAT8 AS remaining_secs \
         FROM autumn_job_tracking WHERE key = $1",
    )
    .bind::<diesel::sql_types::Text, _>(&key)
    .get_result::<RemainingSecsRow>(&mut *conn)
    .await
    .expect("row should still exist to compute remaining TTL")
    .remaining_secs;
    tokio::time::sleep(Duration::from_secs_f64(remaining_secs + 0.3)).await;
    let expired = diesel::sql_query(
        "SELECT (expires_at <= NOW()) AS expired FROM autumn_job_tracking WHERE key = $1",
    )
    .bind::<diesel::sql_types::Text, _>(&key)
    .get_result::<ExpiredRow>(&mut *conn)
    .await
    .expect("row should still exist")
    .expired;
    assert!(expired, "record should be past its configured TTL");

    shutdown.cancel();
    job::clear_global_job_client();
}

/// Clock skew between replicas (#2875). Only the database clock decides
/// expiry. A writer's clock must not change a record's TTL.
#[cfg(feature = "db")]
mod pg_clock_skew {
    use std::sync::Arc;
    use std::time::Duration;

    use autumn_web::job_tracking::{JobTrackingStore as _, PgJobTrackingStore, TrackedJobOwner};
    use autumn_web::time::{FixedClock, SignedDuration, Timestamp};
    use diesel_async::pooled_connection::AsyncDieselConnectionManager;
    use diesel_async::pooled_connection::deadpool::Pool;
    use diesel_async::{AsyncPgConnection, SimpleAsyncConnection as _};
    use testcontainers::ContainerAsync;
    use testcontainers::runners::AsyncRunner as _;
    use testcontainers_modules::postgres::Postgres;

    type PgPool = Pool<AsyncPgConnection>;

    const CREATE_JOB_TRACKING: &str =
        include_str!("../../migrations/20260702000000_create_job_tracking/up.sql");
    const ADD_TRACKING_VERSION: &str =
        include_str!("../../migrations/20261022120000_add_version_to_job_tracking/up.sql");

    async fn start_pool() -> (ContainerAsync<Postgres>, PgPool) {
        let (container, _url, pool) = start_pool_with_url().await;
        (container, pool)
    }

    async fn start_pool_with_url() -> (ContainerAsync<Postgres>, String, PgPool) {
        let container = Postgres::default().start().await.expect("start Postgres");
        let port = container.get_host_port_ipv4(5432).await.expect("port");
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
        let pool = Pool::builder(AsyncDieselConnectionManager::<AsyncPgConnection>::new(
            url.clone(),
        ))
        .max_size(4)
        .build()
        .expect("build pool");
        pool.get()
            .await
            .expect("connection")
            .batch_execute(CREATE_JOB_TRACKING)
            .await
            .expect("apply create_job_tracking migration");
        pool.get()
            .await
            .expect("connection")
            .batch_execute(ADD_TRACKING_VERSION)
            .await
            .expect("apply add_version_to_job_tracking migration");
        (container, url, pool)
    }

    fn skewed(pool: &PgPool, ttl_secs: u64, skew: SignedDuration) -> PgJobTrackingStore {
        PgJobTrackingStore::new(pool.clone(), ttl_secs)
            .with_clock(Arc::new(FixedClock::at(Timestamp::now() + skew)))
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn lagging_writer_clock_does_not_expire_a_record_early() {
        let (_container, pool) = start_pool().await;
        let writer = skewed(&pool, 60, -SignedDuration::from_hours(1));
        writer
            .create("lag", TrackedJobOwner::Anonymous)
            .await
            .expect("create");
        writer.mark_running("lag").await.expect("mark_running");

        let reader = PgJobTrackingStore::new(pool.clone(), 60);
        let record = reader.get("lag").await.expect("get");
        assert!(
            record.is_some_and(|r| r.status == autumn_web::job_tracking::TrackedJobStatus::Running),
            "a 60s record written by a clock 1h behind must still be live and updated"
        );
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn leading_writer_clock_does_not_extend_a_record() {
        let (_container, pool) = start_pool().await;
        let writer = skewed(&pool, 1, SignedDuration::from_hours(1));
        writer
            .create("lead", TrackedJobOwner::Anonymous)
            .await
            .expect("create");
        tokio::time::sleep(Duration::from_millis(1_500)).await;

        let reader = PgJobTrackingStore::new(pool.clone(), 1);
        assert!(
            reader.get("lead").await.expect("get").is_none(),
            "a 1s record written by a clock 1h ahead must expire after 1s"
        );
        assert!(
            writer.get("lead").await.expect("get").is_none(),
            "the writer's own clock must not keep the record alive either"
        );
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn retry_reset_is_a_no_op_after_a_write_under_a_frozen_clock() {
        let (_container, pool) = start_pool().await;
        let store = skewed(&pool, 60, SignedDuration::ZERO);
        store
            .create("frozen", TrackedJobOwner::Anonymous)
            .await
            .expect("create");
        let (_, token) = store
            .get_with_token("frozen")
            .await
            .expect("get")
            .expect("live");

        // Same frozen instant: `updated_at` does not move, the token must.
        store.mark_running("frozen").await.expect("mark_running");
        store
            .reset_for_retry("frozen", TrackedJobOwner::Anonymous, token)
            .await
            .expect("reset");

        let after = store.get("frozen").await.expect("get").expect("live");
        assert_eq!(
            after.status,
            autumn_web::job_tracking::TrackedJobStatus::Running,
            "a reset holding a stale token must not overwrite a later write"
        );
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn retry_reset_uses_the_database_clock_for_expiry() {
        let (_container, pool) = start_pool().await;
        let writer = skewed(&pool, 60, -SignedDuration::from_hours(1));
        writer
            .create("retry", TrackedJobOwner::Anonymous)
            .await
            .expect("create");
        writer.mark_running("retry").await.expect("mark_running");
        let (_, token) = writer
            .get_with_token("retry")
            .await
            .expect("get")
            .expect("live");
        writer
            .reset_for_retry("retry", TrackedJobOwner::Anonymous, token)
            .await
            .expect("reset");

        let reader = PgJobTrackingStore::new(pool.clone(), 60);
        let after = reader.get("retry").await.expect("get").expect("live");
        assert_eq!(
            after.status,
            autumn_web::job_tracking::TrackedJobStatus::Pending,
            "the reset must apply and leave a live record"
        );
    }

    #[derive(diesel::QueryableByName)]
    struct ExpiryRow {
        #[diesel(sql_type = diesel::sql_types::Double)]
        remaining_secs: f64,
        #[diesel(sql_type = diesel::sql_types::Bool)]
        same_expiry: bool,
        #[diesel(sql_type = diesel::sql_types::Bool)]
        same_updated_at: bool,
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        version: i64,
    }

    /// Seconds left on `key`, and whether `expires_at` / `updated_at` still
    /// equal the values in `autumn_test_mark`.
    async fn expiry(pool: &PgPool, key: &str) -> ExpiryRow {
        use diesel_async::RunQueryDsl as _;
        diesel::sql_query(
            "SELECT EXTRACT(EPOCH FROM (t.expires_at - NOW()))::FLOAT8 AS remaining_secs, \
                    t.expires_at = m.expires_at AS same_expiry, \
                    t.updated_at = m.updated_at AS same_updated_at, t.version \
             FROM autumn_job_tracking t JOIN autumn_test_mark m ON m.key = t.key \
             WHERE t.key = $1",
        )
        .bind::<diesel::sql_types::Text, _>(key)
        .get_result(&mut *pool.get().await.expect("connection"))
        .await
        .expect("expiry row")
    }

    async fn mark(pool: &PgPool, key: &str) {
        pool.get()
            .await
            .expect("connection")
            .batch_execute(&format!(
                "CREATE TABLE IF NOT EXISTS autumn_test_mark \
                   (key TEXT PRIMARY KEY, expires_at TIMESTAMPTZ, updated_at TIMESTAMPTZ); \
                 DELETE FROM autumn_test_mark WHERE key = '{key}'; \
                 INSERT INTO autumn_test_mark \
                   SELECT key, expires_at, updated_at FROM autumn_job_tracking WHERE key = '{key}'"
            ))
            .await
            .expect("mark expiry");
    }

    /// Progress writes leave both indexed timestamps alone while the last
    /// refresh is under the slack (1% of the TTL, at most 60 s), so Postgres
    /// can update the row in place. Older than that, or on a settling write,
    /// the record gets the full TTL again.
    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn progress_writes_keep_a_fresh_expiry_and_settling_refreshes_it() {
        let (_container, pool) = start_pool().await;
        let store = PgJobTrackingStore::new(pool.clone(), 3_600);
        store
            .create("p", TrackedJobOwner::Anonymous)
            .await
            .expect("create");
        mark(&pool, "p").await;

        store.mark_running("p").await.expect("mark_running");
        for pct in [10, 50, 90] {
            store
                .set_progress("p", pct, Some(format!("{pct}%")))
                .await
                .expect("set_progress");
        }
        let row = expiry(&pool, "p").await;
        assert!(
            row.same_expiry && row.same_updated_at,
            "progress within the slack must not move expires_at or updated_at"
        );
        assert_eq!(row.version, 4, "every progress write still moves the token");
        let record = store.get("p").await.expect("get").expect("live");
        assert_eq!(record.progress_pct, Some(90));
        assert_eq!(record.progress_message.as_deref(), Some("90%"));

        // A refresh older than the slack (36 s at a 1 h TTL): the next progress
        // write gives the full TTL back.
        pool.get()
            .await
            .expect("connection")
            .batch_execute(
                "UPDATE autumn_job_tracking \
                 SET expires_at = NOW() + INTERVAL '3600 seconds' - INTERVAL '37 seconds' \
                 WHERE key = 'p'",
            )
            .await
            .expect("age the refresh");
        mark(&pool, "p").await;
        store
            .set_progress("p", 95, None)
            .await
            .expect("set_progress");
        let row = expiry(&pool, "p").await;
        assert!(
            !row.same_expiry && !row.same_updated_at,
            "a stale refresh moves both"
        );
        assert!(row.remaining_secs > 3_590.0, "{}", row.remaining_secs);

        // Any write leaves at least the TTL less the slack.
        mark(&pool, "p").await;
        store
            .complete("p", serde_json::json!({"ok": true}))
            .await
            .expect("complete");
        let row = expiry(&pool, "p").await;
        assert!(
            !row.same_expiry,
            "a settling write always refreshes expires_at"
        );
        assert!(row.remaining_secs > 3_590.0, "{}", row.remaining_secs);
        assert_eq!(
            store.get("p").await.expect("get").expect("live").status,
            autumn_web::job_tracking::TrackedJobStatus::Succeeded
        );
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn extreme_ttl_neither_errors_nor_expires() {
        let (_container, pool) = start_pool().await;
        let store = PgJobTrackingStore::new(pool.clone(), u64::MAX);
        store
            .create("forever", TrackedJobOwner::Anonymous)
            .await
            .expect("an extreme TTL must clamp");
        assert!(store.get("forever").await.expect("get").is_some());
    }

    /// A statement's name and a test that picks out its prepared text.
    type StatementCheck = (&'static str, fn(&str) -> bool);

    #[derive(diesel::QueryableByName)]
    struct PreparedText {
        #[diesel(sql_type = diesel::sql_types::Text)]
        statement: String,
    }

    /// Every statement a tracked job runs against the store (create, the
    /// record read, the progress and settling writes, the retry reset) is
    /// prepared once on a connection and kept, not prepared and closed on
    /// every call.
    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn tracking_statements_stay_prepared() {
        use diesel_async::RunQueryDsl as _;

        let (_container, url, _pool) = start_pool_with_url().await;
        // One connection: every call below runs on the one we inspect.
        let single = Pool::builder(AsyncDieselConnectionManager::<AsyncPgConnection>::new(url))
            .max_size(1)
            .build()
            .expect("build pool");
        let store = PgJobTrackingStore::new(single.clone(), 3_600);
        for n in 0..3 {
            let key = format!("prep-{n}");
            store
                .create(&key, TrackedJobOwner::Anonymous)
                .await
                .expect("create");
            let (_, token) = store
                .get_with_token(&key)
                .await
                .expect("get")
                .expect("live");
            store
                .reset_for_retry(&key, TrackedJobOwner::Anonymous, token)
                .await
                .expect("reset");
            store.mark_running(&key).await.expect("mark_running");
            store
                .set_progress(&key, 50, Some("half".to_owned()))
                .await
                .expect("progress");
            store
                .complete(&key, serde_json::json!({"ok": true}))
                .await
                .expect("complete");
        }

        let prepared: Vec<String> =
            diesel::sql_query("SELECT statement FROM pg_prepared_statements")
                .load::<PreparedText>(&mut *single.get().await.expect("connection"))
                .await
                .expect("prepared statements")
                .into_iter()
                .map(|row| row.statement)
                .collect();
        let checks: [StatementCheck; 5] = [
            ("create", |s| {
                s.starts_with("INSERT INTO autumn_job_tracking")
            }),
            ("record read", |s| {
                s.starts_with("SELECT record::TEXT AS record, version FROM autumn_job_tracking")
            }),
            ("retry reset", |s| {
                s.ends_with("WHERE key = $1 AND version = $5")
            }),
            ("progress write", |s| {
                s.starts_with("UPDATE autumn_job_tracking") && s.contains("THEN $3 ELSE updated_at")
            }),
            ("settling write", |s| {
                s.starts_with("UPDATE autumn_job_tracking SET record = $2::JSONB, updated_at = $3,")
                    && s.ends_with("WHERE key = $1 AND expires_at > NOW()")
            }),
        ];
        for (name, matches) in checks {
            let count = prepared.iter().filter(|s| matches(s)).count();
            assert_eq!(count, 1, "{name} is prepared once and kept: {prepared:#?}");
        }
    }
}
