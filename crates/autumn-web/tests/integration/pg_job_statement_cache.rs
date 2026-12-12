//! The Postgres job runtime keeps its per-job statements prepared.
//!
//! Diesel never caches a raw `sql_query`, so each run of one prepares the
//! statement, executes it and closes it: two round trips. The job runtime's
//! enqueue `INSERT`, claim `UPDATE` and ack `UPDATE` run once per job, so they
//! are cached on the connection instead. This test runs jobs through a pool
//! of one connection and then reads `pg_prepared_statements` on that same
//! session: an uncached statement has been closed again and is not listed.
//!
//! Requires Docker (testcontainers). Run:
//!
//! ```text
//! cargo test -p autumn-web --test integration_tests pg_job_statement_cache -- --ignored
//! ```

#![cfg(all(feature = "db", not(feature = "sqlite")))]

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use autumn_web::config::JobConfig;
use autumn_web::job::{self, JobInfo, JobUniqueness, JobUniquenessWindow};
use autumn_web::{AppState, AutumnResult};
use diesel_async::pooled_connection::AsyncDieselConnectionManager;
use diesel_async::pooled_connection::deadpool::Pool;
use diesel_async::{AsyncPgConnection, RunQueryDsl as _};
use serde_json::Value;

static RAN: AtomicUsize = AtomicUsize::new(0);

fn count_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    RAN.fetch_add(1, Ordering::SeqCst);
    Box::pin(async move { Ok(()) })
}

fn ran() -> usize {
    RAN.load(Ordering::SeqCst)
}

#[derive(diesel::QueryableByName)]
struct PreparedRow {
    #[diesel(sql_type = diesel::sql_types::Text)]
    statement: String,
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn job_enqueue_claim_and_ack_statements_stay_prepared() {
    use testcontainers::runners::AsyncRunner as _;
    use testcontainers_modules::postgres::Postgres;

    let _guard = job::global_job_runtime_test_lock().lock().await;
    job::clear_global_job_client();
    RAN.store(0, Ordering::SeqCst);

    let container = Postgres::default()
        .start()
        .await
        .expect("start Postgres container");
    let host = container.get_host().await.expect("host");
    let port = container.get_host_port_ipv4(5432).await.expect("port");
    let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");
    autumn_web::migrate::run_pending(&url, autumn_web::migrate::FRAMEWORK_MIGRATIONS)
        .expect("apply framework migrations");

    // One connection: enqueue, claim, ack and the probe below share a session,
    // and prepared statements are per session.
    let manager = AsyncDieselConnectionManager::<AsyncPgConnection>::new(&url);
    let pool = Pool::builder(manager).max_size(1).build().expect("pool");
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let config = JobConfig {
        backend: "postgres".to_owned(),
        workers: 1,
        ..Default::default()
    };
    job::start_runtime(
        vec![JobInfo::new("stmt_cache_count", 1, 10, count_handler)],
        &state,
        &shutdown,
        &config,
        true,
    )
    .expect("worker runtime should start");

    for i in 0..3 {
        job::enqueue("stmt_cache_count", serde_json::json!({ "i": i }))
            .await
            .expect("enqueue");
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while ran() < 3 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(ran(), 3, "the worker must run every job");

    let prepared: Vec<String> = {
        let mut conn = pool.get().await.expect("conn");
        diesel::sql_query("SELECT statement FROM pg_prepared_statements")
            .load::<PreparedRow>(&mut conn)
            .await
            .expect("read pg_prepared_statements")
            .into_iter()
            .map(|row| row.statement)
            .collect()
    };
    shutdown.cancel();
    job::clear_global_job_client();

    let has = |needle: &str| prepared.iter().any(|sql| sql.contains(needle));
    assert!(
        has("INSERT INTO autumn_jobs"),
        "enqueue INSERT must stay prepared; prepared: {prepared:#?}"
    );
    assert!(
        has("SET status = 'running'"),
        "claim UPDATE must stay prepared; prepared: {prepared:#?}"
    );
    assert!(
        has("SET status = 'completed'"),
        "ack UPDATE must stay prepared; prepared: {prepared:#?}"
    );
}

/// A TTL-window unique job takes its own cached enqueue text. Repeat enqueues
/// of one key inside the window coalesce, past the plan cache's switch to a
/// generic plan (the sixth run), and a different key does not.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn ttl_window_enqueue_stays_prepared_and_coalesces() {
    use testcontainers::runners::AsyncRunner as _;
    use testcontainers_modules::postgres::Postgres;

    #[derive(diesel::QueryableByName)]
    struct CountRow {
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        n: i64,
    }

    let _guard = job::global_job_runtime_test_lock().lock().await;
    job::clear_global_job_client();

    let container = Postgres::default()
        .start()
        .await
        .expect("start Postgres container");
    let host = container.get_host().await.expect("host");
    let port = container.get_host_port_ipv4(5432).await.expect("port");
    let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");
    autumn_web::migrate::run_pending(&url, autumn_web::migrate::FRAMEWORK_MIGRATIONS)
        .expect("apply framework migrations");

    let manager = AsyncDieselConnectionManager::<AsyncPgConnection>::new(&url);
    let pool = Pool::builder(manager).max_size(1).build().expect("pool");
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let config = JobConfig {
        backend: "postgres".to_owned(),
        ..Default::default()
    };
    let mut info = JobInfo::new("stmt_cache_ttl", 1, 10, count_handler);
    info.uniqueness = Some(JobUniqueness {
        by: vec!["order_id".to_owned()],
        window: JobUniquenessWindow::TtlMs(3_600_000),
    });
    // Enqueue only: no worker settles a row while the window is checked.
    job::start_runtime(vec![info], &state, &shutdown, &config, false)
        .expect("enqueue-only runtime should start");

    for _ in 0..7 {
        job::enqueue("stmt_cache_ttl", serde_json::json!({ "order_id": 7 }))
            .await
            .expect("enqueue");
    }
    job::enqueue("stmt_cache_ttl", serde_json::json!({ "order_id": 8 }))
        .await
        .expect("enqueue");

    let (rows, prepared) = {
        let mut conn = pool.get().await.expect("conn");
        let rows = diesel::sql_query("SELECT COUNT(*) AS n FROM autumn_jobs")
            .get_result::<CountRow>(&mut conn)
            .await
            .expect("count jobs")
            .n;
        let prepared: Vec<String> =
            diesel::sql_query("SELECT statement FROM pg_prepared_statements")
                .load::<PreparedRow>(&mut conn)
                .await
                .expect("read pg_prepared_statements")
                .into_iter()
                .map(|row| row.statement)
                .collect();
        (rows, prepared)
    };
    shutdown.cancel();
    job::clear_global_job_client();

    assert_eq!(
        rows, 2,
        "repeat enqueues inside the TTL window coalesce; a different key does not"
    );
    assert!(
        prepared
            .iter()
            .any(|sql| sql.contains("INSERT INTO autumn_jobs") && sql.contains("dup.enqueued_at >")),
        "the TTL-window enqueue INSERT must stay prepared; prepared: {prepared:#?}"
    );
}
