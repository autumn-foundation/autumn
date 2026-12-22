//! A `unique_for_ms` window of any size dedupes on the durable backends.
//!
//! `u64::MAX` is a natural way to write "dedupe forever". The window goes into
//! a Postgres interval or a Redis `PX` argument, and each has a limit below
//! `u64::MAX`. A window past the limit must hold the key, not fail the enqueue
//! (issue #3987).
//!
//! Requires Docker (testcontainers). Run:
//!
//! ```text
//! cargo test -p autumn-web --features redis --test integration_tests \
//!   job_unique_window_limits -- --ignored
//! ```

#![cfg(any(feature = "redis", all(feature = "db", not(feature = "sqlite"))))]

use std::future::Future;
use std::pin::Pin;

use autumn_web::config::JobConfig;
use autumn_web::job::{self, JobInfo, JobUniqueness, JobUniquenessWindow};
use autumn_web::{AppState, AutumnResult};
use serde_json::Value;

/// The first window whose start is before the first Postgres timestamp, the
/// first ones past `i64`, and the largest.
const WINDOWS_MS: [u64; 4] = [
    213_000_000_000_000,
    i64::MAX as u64,
    i64::MAX as u64 + 1,
    u64::MAX,
];

fn noop_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(async move { Ok(()) })
}

fn job_name(window_ms: u64) -> String {
    format!("window_{window_ms}")
}

/// Enqueues each window's job twice, and returns the coalesced count per window.
async fn enqueue_twice_per_window(state: &AppState, config: &JobConfig) -> Vec<(u64, u64)> {
    let shutdown = tokio_util::sync::CancellationToken::new();
    let jobs = WINDOWS_MS
        .iter()
        .map(|&window_ms| {
            let mut info = JobInfo::new(job_name(window_ms), 1, 10, noop_handler);
            info.uniqueness = Some(JobUniqueness {
                by: Vec::new(),
                window: JobUniquenessWindow::TtlMs(window_ms),
            });
            info
        })
        .collect();
    // Enqueue only: no worker settles a row while the window is checked.
    job::start_runtime(jobs, state, &shutdown, config, false)
        .expect("enqueue-only runtime should start");

    for window_ms in WINDOWS_MS {
        for _ in 0..2 {
            job::enqueue(&job_name(window_ms), serde_json::json!({}))
                .await
                .unwrap_or_else(|error| panic!("enqueue with window {window_ms} ms: {error}"));
        }
    }
    shutdown.cancel();

    let jobs = state.job_registry().snapshot();
    WINDOWS_MS
        .iter()
        .map(|&window_ms| {
            let status = jobs.get(&job_name(window_ms));
            (window_ms, status.map_or(0, |s| s.total_deduplicated))
        })
        .collect()
}

#[cfg(all(feature = "db", not(feature = "sqlite")))]
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_huge_unique_window_dedupes_on_postgres() {
    use diesel_async::AsyncPgConnection;
    use diesel_async::pooled_connection::AsyncDieselConnectionManager;
    use diesel_async::pooled_connection::deadpool::Pool;
    use testcontainers::runners::AsyncRunner as _;
    use testcontainers_modules::postgres::Postgres;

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
    let state = AppState::for_test().with_profile("dev").with_pool(pool);
    let config = JobConfig {
        backend: "postgres".to_owned(),
        ..Default::default()
    };

    let coalesced = enqueue_twice_per_window(&state, &config).await;
    job::clear_global_job_client();

    assert_eq!(coalesced, WINDOWS_MS.map(|window_ms| (window_ms, 1)));
}

#[cfg(feature = "redis")]
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_huge_unique_window_dedupes_on_redis() {
    use autumn_web::config::JobRedisConfig;
    use testcontainers::runners::AsyncRunner as _;
    use testcontainers_modules::redis::Redis;

    let _guard = job::global_job_runtime_test_lock().lock().await;
    job::clear_global_job_client();

    let container = Redis::default()
        .start()
        .await
        .expect("start Redis container");
    let host = container.get_host().await.expect("host");
    let port = container.get_host_port_ipv4(6379).await.expect("port");
    let state = AppState::for_test().with_profile("dev");
    let config = JobConfig {
        backend: "redis".to_owned(),
        redis: JobRedisConfig {
            url: Some(format!("redis://{host}:{port}")),
            ..Default::default()
        },
        ..Default::default()
    };

    let coalesced = enqueue_twice_per_window(&state, &config).await;
    job::clear_global_job_client();

    assert_eq!(coalesced, WINDOWS_MS.map(|window_ms| (window_ms, 1)));
}
