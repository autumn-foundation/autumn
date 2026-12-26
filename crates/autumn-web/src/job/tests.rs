use super::admin::{
    DEFAULT_JOB_ADMIN_HISTORY_LIMIT, DEFAULT_JOB_ADMIN_PER_PAGE, JobAdminMemoryBackend,
    JobAdminPage, JobAdminQuery, JobAdminSnapshot, JobAdminStartDecision, JobAdminStatus,
    is_final_attempt, job_admin_backend, job_concurrency_scope, job_payload_identity,
    job_unique_key,
};
#[cfg(any(test, feature = "reporting"))]
use super::capsule::recorded_delay;
#[cfg(feature = "reporting")]
use super::capsule::{EnqueueSchedule, after_commit_seam};
use super::capsule::{delay_seconds, run_handler_with_interceptor};
use super::enqueue::{
    RelativeDelay, clear_global_job_client, due_at_from, due_origin_for, enqueue,
    enqueue_after_commit, enqueue_at, enqueue_at_after_commit, enqueue_in, enqueue_in_after_commit,
    global_job_client, global_job_runtime_test_lock, init_global_job_client, require_job_client,
};
#[cfg(any(feature = "redis", not(feature = "sqlite")))]
use super::execution::EnqueueOutcome;
#[cfg(feature = "redis")]
use super::execution::LeaseRenewal;
#[cfg(all(any(feature = "db", feature = "redis"), not(feature = "sqlite")))]
use super::execution::record_recovered_failure;
use super::execution::{
    ExecutionBounds, JobClient, JobExecutionOutcome, JobRuntimeSettings, QueuedJob,
    ResolvedJobConstraints,
};
#[cfg(feature = "reporting")]
use super::handler::job_capture_context;
#[cfg(feature = "telemetry-otlp")]
use super::handler::{
    JobMapExtractor, JobMapInjector, capture_job_trace_context, restore_job_trace_context,
};
use super::handler::{format_job_panic, run_job_handler};
use super::info::{JobConcurrency, JobInfo, JobUniqueness, JobUniquenessWindow};
#[cfg(test)]
use super::local::start_local_runtime;
use super::local::{
    JobMaxBackoff, LocalJobCoordination, execute_local_job, job_retry_delay_ms,
    start_local_runtime_inner, start_runtime,
};
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::pg_admin::PgJobAdminBackend;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::pg_worker::pg_ack_success;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::pg_worker::pg_cleanup_expired_tracking_rows;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::pg_worker::pg_nack_failure;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::pg_worker::pg_recover_stale_claims;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::postgres::PG_JOB_SELECT_COLS;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::postgres::PG_STATUS_COMPLETED;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::postgres::PG_STATUS_ENQUEUED;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::postgres::PG_STATUS_FAILED;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::postgres::PG_STATUS_RUNNING;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::postgres::PgDueAt;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::postgres::PgJobRow;
#[cfg(all(feature = "db", not(feature = "sqlite")))]
use super::postgres::PgLifecycleRecord;
#[cfg(feature = "postgres")]
use super::postgres::PgPool;
#[cfg(all(all(feature = "postgres", test), not(feature = "sqlite")))]
use super::postgres::pg_claim_next_job;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::postgres::pg_claim_next_job_except;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::postgres::pg_claim_sql;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::postgres::pg_claim_sql_single_queue;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::postgres::pg_claim_sql_single_queue_deferred;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::postgres::pg_claim_transition_applied;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::postgres::pg_due_from;
#[cfg(all(all(feature = "postgres", test), not(feature = "sqlite")))]
use super::postgres::pg_enqueue_job;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::postgres::pg_enqueue_job_at;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::postgres::pg_enqueue_on_conn_at;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::postgres::pg_refused_the_row;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::postgres::pg_single_queue_claim_sql;
#[cfg(all(feature = "db", not(feature = "sqlite")))]
use super::postgres::record_pg_cancel_after_ack;
#[cfg(all(feature = "db", not(feature = "sqlite")))]
use super::postgres::record_pg_lifecycle_ack_result;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::postgres::record_pg_row_cancel_after_ack;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::postgres::record_pg_row_lifecycle_ack_result;
#[cfg(feature = "db")]
use super::postgres::sql_row_retry_delay_ms;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::postgres::{PG_MAX_RELATIVE_DELAY_MS, pg_interval_ms};
use super::queues::DEFAULT_QUEUE;
#[cfg(feature = "redis")]
use super::queues::QueueLimits;
#[cfg(feature = "redis")]
use super::queues::QueueSchedule;
#[cfg(feature = "redis")]
use super::queues::QueueSlots;
#[cfg(feature = "redis")]
use super::redis_admin::{
    RedisJobAdminBackend, new_redis_connection_manager, redis_admin_operation_result,
    redis_page_spans,
};
#[cfg(all(feature = "redis", test))]
use super::redis_queue::claim_next_redis_job;
#[cfg(feature = "redis")]
use super::redis_queue::{
    CLAIMED_REDIS_TRANSITION_SCRIPT, claim_next_redis_job_except, promote_deferred_redis_jobs,
    promote_due_blocked_redis_jobs, promote_due_redis_retries, update_redis_queue_depth_gauges,
};
#[cfg(all(feature = "redis", test))]
use super::redis_records::claim_redis_record;
#[cfg(feature = "redis")]
use super::redis_records::{
    REDIS_CONCURRENCY_REQUEUE_DELAY_MS, REDIS_DEFERRED_SCORE_BASE,
    REDIS_DELAYED_PROMOTION_MAX_INTERVAL_MS, REDIS_MAX_UNIQUE_WINDOW_MS,
    REDIS_UNIQUE_LOCK_TTL_BACKSTOP_MS, RedisClient, RedisFailureAction, RedisJobRecord,
    RedisMaintenanceThrottle, RedisStaleRecovery, RedisWorkerConfig, encode_redis_record,
    now_unix_ms, prepare_redis_failure_action, prepare_redis_panic_dead_letter,
    recover_stale_redis_record, redis_concurrency_counter_key, redis_queue_key, redis_record_key,
    redis_release_unique_on_settle, redis_requeue_unique_action, redis_retry_promotion_interval_ms,
    redis_running_lock_ttl_ms, redis_unique_lock_key, redis_unique_lock_ttl_ms,
    redis_worker_idle_sleep,
};
#[cfg(feature = "redis")]
use super::redis_worker::{
    REDIS_DEAD_LETTER_TRIM_BATCH, STALE_REDIS_RECOVERY_SCRIPT, ack_redis_success,
    process_redis_job_record, recover_stale_redis_jobs, redis_dead_letter_limit, renew_redis_claim,
    report_redis_dead_letter_trim,
};

use super::*;
#[cfg(feature = "redis")]
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::mpsc;
use tokio::time::{Duration, timeout};

#[cfg(feature = "redis")]
static REDIS_HANDLER_CALLS: AtomicUsize = AtomicUsize::new(0);

fn always_fail_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(async move {
        Err(AutumnError::internal_server_error(std::io::Error::other(
            "forced failure",
        )))
    })
}

fn seeded_state(seed: u64) -> AppState {
    AppState::for_test().with_entropy(crate::entropy::SeededEntropy::shared(seed))
}

#[test]
fn job_retry_delay_stays_under_the_exponential_ceiling() {
    let state = seeded_state(0);
    for attempt in 1..=5_u32 {
        let ceiling = 100 * (1_u64 << (attempt - 1));
        for _ in 0..256 {
            let delay = job_retry_delay_ms(&state, 100, attempt);
            assert!(delay <= ceiling, "attempt {attempt}: {delay} > {ceiling}");
        }
    }
}

#[test]
fn job_retry_delay_survives_zero_and_huge_attempts() {
    // Attempt 0 is the first attempt, not an underflow (#1611). A huge attempt saturates at
    // the cap.
    let state = seeded_state(1);
    for _ in 0..64 {
        assert!(job_retry_delay_ms(&state, 100, 0) <= 100);
        assert!(
            job_retry_delay_ms(&state, 100, u32::MAX) <= crate::backoff::DEFAULT_JOB_MAX_BACKOFF_MS
        );
    }
}

#[test]
fn job_retry_delay_obeys_the_configured_cap() {
    let state = seeded_state(2);
    state.insert_extension(JobMaxBackoff(1_000));
    for _ in 0..256 {
        assert!(job_retry_delay_ms(&state, 250, 30) <= 1_000);
    }
}

#[tokio::test]
async fn start_runtime_installs_the_configured_cap() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();
    let state = AppState::for_test();
    let shutdown = tokio_util::sync::CancellationToken::new();
    let config = crate::config::JobConfig {
        max_backoff_ms: 1_234,
        ..Default::default()
    };
    start_runtime(Vec::new(), &state, &shutdown, &config, false).expect("local runtime");
    assert_eq!(
        state.extension::<JobMaxBackoff>().map(|cap| cap.0),
        Some(1_234)
    );
    assert_eq!(
        crate::config::JobConfig::default().max_backoff_ms,
        3_600_000
    );
    shutdown.cancel();
    clear_global_job_client();
}

#[test]
fn job_retry_delay_replays_from_the_seed() {
    let a = seeded_state(42);
    let b = seeded_state(42);
    let delays_a: Vec<u64> = (0..8).map(|_| job_retry_delay_ms(&a, 1_000, 1)).collect();
    let delays_b: Vec<u64> = (0..8).map(|_| job_retry_delay_ms(&b, 1_000, 1)).collect();
    assert_eq!(delays_a, delays_b);
}

/// Issue #3054: N jobs that fail at the same attempt at the same instant
/// get different delays on every backend. Before the fix the durable
/// backends returned `initial_backoff_ms * 2^(attempt-1)` for all N.
#[test]
fn job_retry_delays_differ_for_jobs_that_fail_together() {
    const JOBS: usize = 12;
    let state = seeded_state(0x3054);
    let delays: std::collections::BTreeSet<u64> = (0..JOBS)
        .map(|_| job_retry_delay_ms(&state, 1_000, 1))
        .collect();
    assert!(
        delays.len() > JOBS / 2,
        "{JOBS} jobs got only {} distinct delays: {delays:?}",
        delays.len()
    );
    #[cfg(feature = "postgres")]
    {
        let sql: std::collections::BTreeSet<u64> = (0..JOBS)
            .map(|_| sql_row_retry_delay_ms(&state, 1_000, 1))
            .collect();
        assert!(sql.len() > JOBS / 2, "SQL rows: {sql:?}");
    }
}

#[test]
fn is_final_attempt_matches_attempt_greater_or_equal_max_attempts() {
    assert!(!is_final_attempt(&1_u32, &3));
    assert!(!is_final_attempt(&2_u32, &3));
    assert!(is_final_attempt(&3_u32, &3));
    assert!(is_final_attempt(&4_u32, &3));
    // Every backend's retry-vs-terminal branches are written as `attempt
    // < max_attempts`, i.e. exactly `!is_final_attempt(..)`.
    assert_eq!(is_final_attempt(&1_i32, &3), 1_i32 >= 3);
    assert_eq!(is_final_attempt(&3_i32, &3), 3_i32 >= 3);
}

#[cfg(feature = "redis")]
fn redis_counting_success_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(async move {
        REDIS_HANDLER_CALLS.fetch_add(1, Ordering::SeqCst);
        Ok(())
    })
}

#[cfg(feature = "redis")]
fn redis_counting_failure_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(async move {
        REDIS_HANDLER_CALLS.fetch_add(1, Ordering::SeqCst);
        Err(AutumnError::internal_server_error(std::io::Error::other(
            "redis forced failure",
        )))
    })
}

fn panicking_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(async move {
        panic!("forced panic");
    })
}

fn instantly_panicking_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    panic!("panic before future")
}

/// A backend that does not override `counts` answers from its snapshot.
#[tokio::test]
async fn job_admin_counts_default_to_the_snapshot_totals() {
    let backend = JobAdminMemoryBackend::new_for_test(32);
    for _ in 0..30 {
        backend.record_enqueue_for_test("digest", serde_json::json!({}), 1, 1);
    }
    let running = backend.record_enqueue_for_test("digest", serde_json::json!({}), 1, 1);
    backend.try_record_start(&running, 1);
    let failed = backend.record_enqueue_for_test("digest", serde_json::json!({}), 1, 1);
    backend.record_failure(&failed, "down".to_owned());

    assert_eq!(
        backend.counts().await.unwrap(),
        crate::job::JobAdminCounts {
            enqueued: 30,
            running: 1,
            failed: 1,
            ..Default::default()
        }
    );
}

#[tokio::test]
async fn job_admin_backend_lists_and_operates_failed_jobs() {
    let backend = JobAdminMemoryBackend::new_for_test(32);
    let enqueued_id = backend.record_enqueue_for_test(
        "send_email",
        serde_json::json!({
            "user_id": 42,
            "correlation_id": "req-123",
            "subject": "Welcome"
        }),
        1,
        5,
    );
    let running_id = backend.record_enqueue_for_test("reindex", serde_json::json!({}), 1, 3);
    backend.record_start_for_test(&running_id, 1);
    let completed_id = backend.record_enqueue_for_test("digest", serde_json::json!({}), 1, 3);
    backend.record_start_for_test(&completed_id, 1);
    backend.record_success_for_test(&completed_id);
    let failed_id =
        backend.record_enqueue_for_test("send_email", serde_json::json!({"user_id": 7}), 2, 5);
    backend.record_start_for_test(&failed_id, 2);
    backend.record_failure_for_test(&failed_id, "smtp refused recipient");

    let snapshot = backend
        .snapshot(JobAdminQuery {
            enqueued_page: 1,
            scheduled_page: 1,
            running_page: 1,
            completed_page: 1,
            failed_page: 1,
            per_page: 10,
        })
        .await
        .expect("snapshot should render");

    assert_eq!(snapshot.enqueued.records[0].id, enqueued_id);
    assert_eq!(
        snapshot.enqueued.records[0]
            .principal_id
            .as_ref()
            .map(crate::auth::PrincipalId::as_str),
        Some("42")
    );
    assert_eq!(
        snapshot.enqueued.records[0].correlation_id.as_deref(),
        Some("req-123")
    );
    // The local backend keeps an over-cap job in `enqueued` status, so it
    // never reports the Redis-only parked marker (#1186).
    assert!(!snapshot.enqueued.records[0].blocked_on_concurrency);
    assert_eq!(snapshot.running.records[0].id, running_id);
    assert_eq!(snapshot.completed.records[0].id, completed_id);
    assert_eq!(snapshot.failed.records[0].id, failed_id);
    assert_eq!(
        snapshot.failed.records[0].last_error.as_deref(),
        Some("smtp refused recipient")
    );

    backend
        .discard(&failed_id.as_str().into())
        .await
        .expect("failed job should be discardable");
    backend
        .cancel(&enqueued_id.as_str().into())
        .await
        .expect("enqueued job should be cancelable");
    assert_eq!(
        backend.try_record_start(&enqueued_id, 1),
        JobAdminStartDecision::Canceled,
        "canceled jobs must not race into running"
    );

    let snapshot = backend
        .snapshot(JobAdminQuery::default())
        .await
        .expect("snapshot after operations");
    assert!(snapshot.failed.records.is_empty());
    assert!(snapshot.enqueued.records.is_empty());
}

/// W3 (issue #1797): a job id is minted from the injected entropy source, so
/// two clients seeded identically produce a byte-identical job-id stream and
/// a differently-seeded client diverges.
#[tokio::test]
async fn job_ids_are_deterministic_under_seeded_entropy() {
    fn client_with(
        entropy: std::sync::Arc<dyn crate::entropy::Entropy>,
        sender: tokio::sync::mpsc::Sender<QueuedJob>,
    ) -> JobClient {
        let mut per_job_settings = HashMap::new();
        per_job_settings.insert("welcome".to_owned(), JobRuntimeSettings::default());
        JobClient {
            local_sender: Some(sender),
            local_coordination: None,
            #[cfg(feature = "redis")]
            redis: None,
            #[cfg(feature = "postgres")]
            pg_pool: None,
            #[cfg(feature = "sqlite")]
            sqlite: None,
            registry: crate::actuator::JobRegistry::new(),
            job_admin: JobAdminMemoryBackend::new_for_test(64),
            default_max_attempts: 3,
            default_initial_backoff_ms: 250,
            per_job_settings,
            interceptor: None,
            entropy,
            clock: std::sync::Arc::new(crate::time::SystemClock),
            resilience_config: None,
            #[cfg(feature = "postgres")]
            shard_local: false,
        }
    }

    async fn minted_ids(seed: u64) -> Vec<String> {
        // A live receiver kept in scope so the bounded channel accepts every
        // send (a failed send would undo the admin record we read back).
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let client = client_with(crate::entropy::SeededEntropy::shared(seed), tx);
        for _ in 0..3 {
            client
                .enqueue_with_outcome("welcome", serde_json::json!({}))
                .await
                .expect("enqueue should succeed with a live local sender");
        }
        let snapshot = client
            .job_admin
            .snapshot(JobAdminQuery::default())
            .await
            .expect("snapshot");
        let mut ids: Vec<String> = snapshot
            .enqueued
            .records
            .iter()
            .map(|record| record.id.as_str().to_owned())
            .collect();
        ids.sort();
        ids
    }

    let a = minted_ids(0x5eed).await;
    let b = minted_ids(0x5eed).await;
    assert_eq!(a.len(), 3, "all three enqueues were recorded");
    assert_eq!(a, b, "same seed ⇒ byte-identical job-id stream");

    let c = minted_ids(0x1234).await;
    assert_ne!(a, c, "a different seed ⇒ different job ids");
}

/// A relative delay is measured from the clock the **serving backend** will
/// compare it against — not unconditionally from the injected one.
///
/// Local and redis filter due-at against `self.clock`, so they must read the
/// injected clock (this is what `sim_delayed_enqueue` proves end to end).
/// Postgres compares `run_at <= NOW()` in the database, so stamping that
/// column from a virtual clock would leave it years off the timeline it is
/// judged against — claimable immediately if the clock is behind, never if
/// it is ahead. Regression test for the P1 raised on #2192.
#[test]
fn due_origin_follows_the_backend_that_decides_dueness() {
    let epoch = "2020-01-01T00:00:00Z".parse::<Timestamp>().unwrap();

    // A local-backed client: the injected (2020) clock decides dueness, so
    // the delay is measured from it.
    let (tx, _rx) = tokio::sync::mpsc::channel::<QueuedJob>(1);
    let mut local =
        JobClient::bare_for_test(std::sync::Arc::new(crate::time::FixedClock::at(epoch)));
    local.local_sender = Some(tx);
    assert_eq!(
        local.due_origin(),
        epoch,
        "a local-backed client measures a delay from its injected clock"
    );

    // With no backend installed at all there is nothing comparing against a
    // database, so the injected clock still governs.
    let bare = JobClient::bare_for_test(std::sync::Arc::new(crate::time::FixedClock::at(epoch)));
    assert_eq!(
        bare.due_origin(),
        epoch,
        "with no durable backend the injected clock governs"
    );

    // The Postgres arm, reachable here only because the decision is split
    // out of the clock read — through `JobClient` it needs a live pool.
    let clock = crate::time::FixedClock::at(epoch);
    let before = Timestamp::now();
    let pg_origin = due_origin_for(true, &clock);
    let after = Timestamp::now();
    assert!(
        pg_origin >= before && pg_origin <= after,
        "a Postgres-served delay must be measured from real time (the clock its \
             `run_at <= NOW()` claim query uses), not from the injected {epoch}; got \
             {pg_origin}"
    );
    assert_eq!(
        due_origin_for(false, &clock),
        epoch,
        "every other backend compares against the injected clock, so it stamps from it"
    );
}

/// `enqueue_many_due`'s batched single-round-trip path
/// (`JobClient::can_batch_enqueue`) must turn on only in one case:
/// a Postgres-served backend, no registered `JobInterceptor`, a
/// registered job, and no TTL uniqueness window (its per-key eviction
/// needs its own round trip, which the batch does not run). Every
/// other case must fall back to the sequential per-item path,
/// unchanged. Regression test for the batching fix in issue #2748.
#[cfg(feature = "postgres")]
#[test]
#[allow(clippy::too_many_lines)]
fn can_batch_enqueue_only_when_postgres_uninterrupted_and_non_ttl() {
    struct NoopInterceptor;
    impl crate::interceptor::JobInterceptor for NoopInterceptor {
        fn intercept_enqueue<'a>(
            &'a self,
            _name: &'a str,
            _payload: &'a serde_json::Value,
            next: std::pin::Pin<
                Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>,
            >,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>>
        {
            next
        }

        fn intercept_execute<'a>(
            &'a self,
            _name: &'a str,
            _payload: &'a serde_json::Value,
            next: std::pin::Pin<
                Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>,
            >,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>>
        {
            next
        }
    }

    fn clock() -> Arc<dyn crate::time::ClockSource> {
        Arc::new(crate::time::FixedClock::at(Timestamp::now()))
    }

    // A deadpool `Pool` dials only on `.get()`, and `can_batch_enqueue` only checks
    // `is_some()`, so this pool never reaches the bogus host.
    fn dummy_pg_pool() -> PgPool {
        use diesel_async::pooled_connection::AsyncDieselConnectionManager;
        use diesel_async::pooled_connection::deadpool::Pool;
        let manager = AsyncDieselConnectionManager::<diesel_async::AsyncPgConnection>::new(
            "postgres://bogus-host-never-dialed/db",
        );
        Pool::builder(manager)
            .max_size(1)
            .build()
            .expect("pool builder never dials a connection")
    }

    // Postgres backend, no interceptor, plain (non-unique) job: eligible.
    let mut client = JobClient::bare_for_test(clock());
    client.pg_pool = Some(dummy_pg_pool());
    client
        .per_job_settings
        .insert("plain_job".to_string(), JobRuntimeSettings::basic(3, 250));
    assert!(
        client.can_batch_enqueue("plain_job"),
        "Postgres, no interceptor, no uniqueness window: must be eligible for batching"
    );

    assert!(
        !client.can_batch_enqueue("unregistered_job"),
        "an unregistered job name must fall back rather than batch"
    );

    // A registered interceptor must disable batching: it observes each
    // enqueue individually, and the batch never calls it per row.
    let mut with_interceptor = JobClient::bare_for_test(clock());
    with_interceptor.pg_pool = Some(dummy_pg_pool());
    with_interceptor
        .per_job_settings
        .insert("plain_job".to_string(), JobRuntimeSettings::basic(3, 250));
    with_interceptor.interceptor = Some(Arc::new(NoopInterceptor));
    assert!(
        !with_interceptor.can_batch_enqueue("plain_job"),
        "a registered JobInterceptor must fall back to the sequential path"
    );

    // A TTL uniqueness window needs a per-key eviction round trip the
    // batch does not perform.
    let mut ttl_windowed = JobClient::bare_for_test(clock());
    ttl_windowed.pg_pool = Some(dummy_pg_pool());
    ttl_windowed.per_job_settings.insert(
        "ttl_job".to_string(),
        JobRuntimeSettings {
            uniqueness: Some(JobUniqueness {
                by: vec![],
                window: JobUniquenessWindow::TtlMs(60_000),
            }),
            ..JobRuntimeSettings::basic(3, 250)
        },
    );
    assert!(
        !ttl_windowed.can_batch_enqueue("ttl_job"),
        "a TTL uniqueness window must fall back to the sequential path"
    );

    // A non-`pending`/`running` uniqueness window has no per-key
    // eviction step, so it stays eligible.
    let mut running_windowed = JobClient::bare_for_test(clock());
    running_windowed.pg_pool = Some(dummy_pg_pool());
    running_windowed.per_job_settings.insert(
        "running_job".to_string(),
        JobRuntimeSettings {
            uniqueness: Some(JobUniqueness {
                by: vec![],
                window: JobUniquenessWindow::Running,
            }),
            ..JobRuntimeSettings::basic(3, 250)
        },
    );
    assert!(
        running_windowed.can_batch_enqueue("running_job"),
        "a status-based (non-TTL) uniqueness window is still eligible for batching"
    );

    // The local in-process backend has no round trip to collapse.
    let mut local_backed = JobClient::bare_for_test(clock());
    let (tx, _rx) = tokio::sync::mpsc::channel::<QueuedJob>(1);
    local_backed.local_sender = Some(tx);
    local_backed
        .per_job_settings
        .insert("plain_job".to_string(), JobRuntimeSettings::basic(3, 250));
    assert!(
        !local_backed.can_batch_enqueue("plain_job"),
        "the local in-process backend must fall back to the sequential path"
    );
}

/// `enqueue_many_due`'s sequential fallback path (used for a local
/// backend, a registered interceptor, an unregistered job, or a TTL
/// job) must reject a top-level `__autumn_tracked` key, the same as
/// the public `enqueue_due` does. That check lives in `enqueue_due`,
/// not in the crate-private `enqueue_with_outcome_due` the fallback
/// calls, so the fallback loop must run the check itself. Regression
/// test for a finding on PR #2816.
#[tokio::test]
async fn enqueue_many_due_rejects_reserved_envelope_marker_on_the_fallback_path() {
    let (tx, _rx) = tokio::sync::mpsc::channel::<QueuedJob>(1);
    let mut client = JobClient::bare_for_test(Arc::new(crate::time::SystemClock));
    client.local_sender = Some(tx);

    let payload = serde_json::json!({"__autumn_tracked": {"k": "v"}, "other": 1});
    let results = client
        .enqueue_many_due("some_unregistered_job", vec![(payload, None)])
        .await;

    assert_eq!(results.len(), 1, "one result per item");
    let error = results
        .first()
        .expect("one result")
        .as_ref()
        .expect_err("a reserved envelope marker must be rejected");
    assert!(
        error.to_string().contains("__autumn_tracked"),
        "unexpected error: {error}"
    );
}

/// The deadline and the "is it in the future?" filter must share an origin.
///
/// `enqueue_with_outcome_due` / `enqueue_on_conn_due` drop a `due_at` that
/// is not strictly in the future. If the Postgres path stamps from real time
/// while that filter reads the injected clock, a `TestApp` pinned *ahead* of
/// real time discards every durable deadline as already past and inserts an
/// immediately-runnable job instead of a delayed one. Asserted on the pair
/// of functions both call sites now go through.
#[test]
fn a_stamped_deadline_survives_the_filter_that_judges_it() {
    // A clock pinned a decade ahead of real time — the case that breaks when
    // the stamp and the filter disagree.
    let ahead = "2036-01-01T00:00:00Z".parse::<Timestamp>().unwrap();
    let clock = crate::time::FixedClock::at(ahead);
    let delay = std::time::Duration::from_secs(60);

    for durable_is_pg in [true, false] {
        let stamped = due_at_from(due_origin_for(durable_is_pg, &clock), delay);
        let filter_now = due_origin_for(durable_is_pg, &clock);
        assert!(
            stamped > filter_now,
            "a {delay:?} deadline must still read as delayed when filtered \
                 (durable_is_pg = {durable_is_pg}); stamped {stamped}, filtered against \
                 {filter_now}"
        );
    }
}

/// A relative-delay enqueue must compute its due instant and submit it
/// through the **same** client handle.
///
/// `enqueue_in` used to read the clock (one global lookup) and then call
/// `enqueue_at` (a second global lookup) to submit. The global is a
/// swappable `RwLock`, so a concurrent
/// `TestApp::build` landing between the two lookups stamped the due instant
/// from app A's virtual clock and handed it to app B — whose runtime filters
/// due-at against *its own* clock, leaving the job years off B's timeline
/// and never runnable. Same failure mode as the real-time bug this
/// migration fixed, reached from the other direction.
///
/// The test swaps the global between the two points the old code looked it
/// up, then asserts the recorded due instant belongs to the clock of the
/// client that actually received the job.
#[tokio::test]
async fn relative_enqueue_reads_the_clock_of_the_client_it_submits_to() {
    fn client_at(epoch: Timestamp) -> JobClient {
        JobClient {
            local_sender: None,
            local_coordination: None,
            #[cfg(feature = "redis")]
            redis: None,
            #[cfg(feature = "postgres")]
            pg_pool: None,
            #[cfg(feature = "sqlite")]
            sqlite: None,
            registry: crate::actuator::JobRegistry::new(),
            job_admin: JobAdminMemoryBackend::new_for_test(32),
            default_max_attempts: 3,
            default_initial_backoff_ms: 250,
            per_job_settings: HashMap::new(),
            interceptor: None,
            entropy: std::sync::Arc::new(crate::entropy::OsEntropy),
            clock: std::sync::Arc::new(crate::time::FixedClock::at(epoch)),
            resilience_config: None,
            #[cfg(feature = "postgres")]
            shard_local: false,
        }
    }

    let epoch_a = "2020-01-01T00:00:00Z".parse::<Timestamp>().unwrap();
    let epoch_b = "2030-01-01T00:00:00Z".parse::<Timestamp>().unwrap();

    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    // Install A, take the handle as `enqueue_in` does, then swap the global to B between
    // reading the clock and submitting.
    init_global_job_client(client_at(epoch_a));
    let held = require_job_client().expect("client A is installed");
    init_global_job_client(client_at(epoch_b));

    let when = due_at_from(held.due_origin(), std::time::Duration::from_secs(60));
    assert_eq!(
        when,
        epoch_a + SignedDuration::from_secs(60),
        "the due instant must come from the clock of the handle we submit \
             through (A), not from whichever client happens to be global now (B)"
    );

    // The swap really did land: a fresh resolution returns B, so the
    // assertion above is about the handle we held, not a no-op.
    assert_eq!(
        due_at_from(
            require_job_client()
                .expect("client B is installed")
                .due_origin(),
            std::time::Duration::from_secs(60)
        ),
        epoch_b + SignedDuration::from_secs(60),
        "a fresh resolution sees B, confirming the global was swapped"
    );

    clear_global_job_client();
}

/// Regression for the Codex P2 raised on commit 608a3b8: a Postgres-backed
/// enqueue registers its id in `pg_marks_by_job_id` provisionally, before
/// knowing whether the attempt will actually insert its own row or
/// coalesce into an existing unique job. A coalesced attempt's id can
/// never be looked up by an admin-cancel — no row was ever inserted under
/// it — so its provisional entry has to be forgotten explicitly, or it
/// would only ever clear via `PG_MARKS_BY_JOB_ID_CAP`'s eviction, crowding
/// out genuinely queued jobs' mappings under high dedup churn.
#[test]
fn record_deduplicated_enqueue_forgets_the_provisional_exact_mark() {
    fn minimal_client() -> JobClient {
        JobClient {
            local_sender: None,
            local_coordination: None,
            #[cfg(feature = "redis")]
            redis: None,
            #[cfg(feature = "postgres")]
            pg_pool: None,
            #[cfg(feature = "sqlite")]
            sqlite: None,
            registry: crate::actuator::JobRegistry::new(),
            job_admin: JobAdminMemoryBackend::new_for_test(32),
            default_max_attempts: 3,
            default_initial_backoff_ms: 250,
            per_job_settings: HashMap::new(),
            interceptor: None,
            entropy: std::sync::Arc::new(crate::entropy::OsEntropy),
            clock: std::sync::Arc::new(crate::time::SystemClock),
            resilience_config: None,
            #[cfg(feature = "postgres")]
            shard_local: false,
        }
    }

    let client = minimal_client();
    client.registry.record_pg_enqueue(
        "send_email",
        "dead-id",
        Some(1_000),
        crate::actuator::PgMarkTimeline::Real,
    );
    assert_eq!(client.registry.pg_marks_len_for_test(), 1);

    client.record_deduplicated_enqueue("send_email", "dead-id", false);

    assert_eq!(
        client.registry.pg_marks_len_for_test(),
        0,
        "a coalesced enqueue's provisional exact-mark entry must not linger \
             forever just because its id will never be looked up again"
    );
}

#[tokio::test]
async fn global_job_client_survives_concurrent_init_and_clear() {
    fn make_client() -> JobClient {
        JobClient {
            local_sender: None,
            local_coordination: None,
            #[cfg(feature = "redis")]
            redis: None,
            #[cfg(feature = "postgres")]
            pg_pool: None,
            #[cfg(feature = "sqlite")]
            sqlite: None,
            registry: crate::actuator::JobRegistry::new(),
            job_admin: JobAdminMemoryBackend::new_for_test(32),
            default_max_attempts: 3,
            default_initial_backoff_ms: 250,
            per_job_settings: HashMap::new(),
            interceptor: None,
            entropy: std::sync::Arc::new(crate::entropy::OsEntropy),
            clock: std::sync::Arc::new(crate::time::SystemClock),
            resilience_config: None,
            #[cfg(feature = "postgres")]
            shard_local: false,
        }
    }

    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    // Hammer the global slot from several std threads at once: installs,
    // reads, and clears must never panic or poison the lock, no matter
    // how they interleave.
    let mut handles = Vec::new();
    for _ in 0..4 {
        let client = make_client();
        handles.push(std::thread::spawn(move || init_global_job_client(client)));
        handles.push(std::thread::spawn(|| {
            let _ = global_job_client();
        }));
        handles.push(std::thread::spawn(clear_global_job_client));
    }
    for handle in handles {
        handle.join().expect("concurrent global client op panicked");
    }

    // An install made after every concurrent operation has finished must be observable: a
    // losing `OnceLock::set` racing a concurrent init or clear must not drop the client.
    init_global_job_client(make_client());
    assert!(
        global_job_client().is_some(),
        "install after concurrent init/clear must win"
    );

    clear_global_job_client();
    assert!(global_job_client().is_none());
}

#[tokio::test]
async fn job_admin_retry_reenqueues_failed_payload() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let backend = JobAdminMemoryBackend::new_for_test(32);
    let (tx, mut rx) = mpsc::channel(1);
    init_global_job_client(JobClient {
        local_sender: Some(tx),
        local_coordination: None,
        #[cfg(feature = "redis")]
        redis: None,
        #[cfg(feature = "postgres")]
        pg_pool: None,
        #[cfg(feature = "sqlite")]
        sqlite: None,
        registry: crate::actuator::JobRegistry::new(),
        job_admin: backend.clone(),
        default_max_attempts: 5,
        default_initial_backoff_ms: 250,
        per_job_settings: HashMap::from([(
            "send_email".to_string(),
            JobRuntimeSettings::basic(5, 250),
        )]),
        interceptor: None,
        entropy: std::sync::Arc::new(crate::entropy::OsEntropy),
        clock: std::sync::Arc::new(crate::time::SystemClock),
        resilience_config: None,
        #[cfg(feature = "postgres")]
        shard_local: false,
    });

    let failed_id = backend.record_enqueue_for_test(
        "send_email",
        serde_json::json!({
            "user_id": 7,
            "correlation_id": "req-retry"
        }),
        2,
        5,
    );
    backend.record_start_for_test(&failed_id, 2);
    backend.record_failure_for_test(&failed_id, "smtp refused recipient");

    backend
        .retry(&failed_id.as_str().into())
        .await
        .expect("failed job should be retried");
    let queued = timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("retry should enqueue promptly")
        .expect("retry should enqueue a job");

    assert_eq!(queued.name, "send_email");
    assert_eq!(queued.attempt, 1);
    assert_eq!(queued.max_attempts, 5);
    assert_eq!(queued.payload["user_id"], 7);
    assert_eq!(queued.payload["correlation_id"], "req-retry");

    let snapshot = backend
        .snapshot(JobAdminQuery::default())
        .await
        .expect("snapshot after retry");
    assert!(snapshot.failed.records.is_empty());
    assert_eq!(snapshot.enqueued.total, 1);

    clear_global_job_client();
}

#[tokio::test]
async fn local_admin_retry_resets_tracked_record_off_its_stale_terminal_status() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let store: Arc<dyn crate::job_tracking::JobTrackingStore> =
        Arc::new(crate::job_tracking::InMemoryJobTrackingStore::new(60));
    let state = AppState::for_test().with_profile("dev");
    crate::job_tracking::install_tracking_store(&state, store.clone());

    let key = "retry-reset-key";
    store
        .create(key, crate::job_tracking::TrackedJobOwner::Anonymous)
        .await
        .unwrap();
    // The original attempt settled the record terminally, as `run_job_handler` does on a
    // final-attempt failure.
    store
        .fail(key, "smtp refused recipient".to_string())
        .await
        .unwrap();
    let payload = crate::job_tracking::wrap_tracked_payload(key, &serde_json::json!({}));

    let backend = JobAdminMemoryBackend::new_for_test(32);
    let (tx, mut rx) = mpsc::channel(1);
    init_global_job_client(JobClient {
        local_sender: Some(tx),
        local_coordination: None,
        #[cfg(feature = "redis")]
        redis: None,
        #[cfg(feature = "postgres")]
        pg_pool: None,
        #[cfg(feature = "sqlite")]
        sqlite: None,
        registry: crate::actuator::JobRegistry::new(),
        job_admin: backend.clone(),
        default_max_attempts: 5,
        default_initial_backoff_ms: 250,
        per_job_settings: HashMap::from([(
            "send_email".to_string(),
            JobRuntimeSettings::basic(5, 250),
        )]),
        interceptor: None,
        entropy: std::sync::Arc::new(crate::entropy::OsEntropy),
        clock: std::sync::Arc::new(crate::time::SystemClock),
        resilience_config: None,
        #[cfg(feature = "postgres")]
        shard_local: false,
    });

    let failed_id = backend.record_enqueue_for_test("send_email", payload, 2, 5);
    backend.record_start_for_test(&failed_id, 2);
    backend.record_failure_for_test(&failed_id, "smtp refused recipient");

    backend
        .retry(&failed_id.as_str().into())
        .await
        .expect("failed job should be retried");
    let _ = timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("retry should enqueue promptly")
        .expect("retry should enqueue a job");

    let record = store.get(key).await.unwrap().expect("record");
    assert_eq!(
        record.status,
        crate::job_tracking::TrackedJobStatus::Pending,
        "an operator retry must reset the tracked record off its stale terminal status so \
             the retried attempt's mark_running/set_progress calls surface instead of no-op'ing \
             against a still-Failed record"
    );

    clear_global_job_client();
}

#[tokio::test]
async fn job_admin_retry_restores_failed_record_when_enqueue_fails() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let backend = JobAdminMemoryBackend::new_for_test(32);
    let registry = crate::actuator::JobRegistry::new();
    registry.register("send_email");
    let (tx, rx) = mpsc::channel(1);
    drop(rx);
    init_global_job_client(JobClient {
        local_sender: Some(tx),
        local_coordination: None,
        #[cfg(feature = "redis")]
        redis: None,
        #[cfg(feature = "postgres")]
        pg_pool: None,
        #[cfg(feature = "sqlite")]
        sqlite: None,
        registry: registry.clone(),
        job_admin: backend.clone(),
        default_max_attempts: 5,
        default_initial_backoff_ms: 250,
        per_job_settings: HashMap::from([(
            "send_email".to_string(),
            JobRuntimeSettings::basic(5, 250),
        )]),
        interceptor: None,
        entropy: std::sync::Arc::new(crate::entropy::OsEntropy),
        clock: std::sync::Arc::new(crate::time::SystemClock),
        resilience_config: None,
        #[cfg(feature = "postgres")]
        shard_local: false,
    });

    let failed_id =
        backend.record_enqueue_for_test("send_email", serde_json::json!({"user_id": 7}), 2, 5);
    backend.record_start_for_test(&failed_id, 2);
    backend.record_failure_for_test(&failed_id, "smtp refused recipient");

    let error = backend
        .retry(&failed_id.as_str().into())
        .await
        .expect_err("closed worker channel should make retry enqueue fail");
    assert!(
        error.to_string().contains("failed to enqueue job"),
        "unexpected retry error: {error}"
    );

    let snapshot = backend
        .snapshot(JobAdminQuery::default())
        .await
        .expect("snapshot after failed retry enqueue");
    assert_eq!(snapshot.failed.total, 1);
    assert_eq!(snapshot.failed.records[0].id, failed_id);
    assert_eq!(
        snapshot.failed.records[0].last_error.as_deref(),
        Some("smtp refused recipient")
    );
    assert_eq!(snapshot.enqueued.total, 0);
    let status = registry.snapshot()["send_email"].clone();
    assert_eq!(status.queued, 0);

    clear_global_job_client();
}

#[tokio::test]
async fn job_admin_retry_claims_failed_record_before_enqueueing() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let backend = JobAdminMemoryBackend::new_for_test(32);
    let (tx, mut rx) = mpsc::channel(2);
    init_global_job_client(JobClient {
        local_sender: Some(tx),
        local_coordination: None,
        #[cfg(feature = "redis")]
        redis: None,
        #[cfg(feature = "postgres")]
        pg_pool: None,
        #[cfg(feature = "sqlite")]
        sqlite: None,
        registry: crate::actuator::JobRegistry::new(),
        job_admin: backend.clone(),
        default_max_attempts: 5,
        default_initial_backoff_ms: 250,
        per_job_settings: HashMap::from([(
            "send_email".to_string(),
            JobRuntimeSettings::basic(5, 250),
        )]),
        interceptor: None,
        entropy: std::sync::Arc::new(crate::entropy::OsEntropy),
        clock: std::sync::Arc::new(crate::time::SystemClock),
        resilience_config: None,
        #[cfg(feature = "postgres")]
        shard_local: false,
    });

    let failed_id =
        backend.record_enqueue_for_test("send_email", serde_json::json!({"user_id": 7}), 2, 5);
    backend.record_start_for_test(&failed_id, 2);
    backend.record_failure_for_test(&failed_id, "smtp refused recipient");

    let (first, second) = tokio::join!(
        backend.retry(&failed_id.as_str().into()),
        backend.retry(&failed_id.as_str().into())
    );
    assert!(
        first.is_ok() ^ second.is_ok(),
        "exactly one concurrent retry should claim the failed job"
    );
    let queued = timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("one retry should enqueue promptly")
        .expect("one retry should enqueue a job");
    assert_eq!(queued.name, "send_email");
    assert!(timeout(Duration::from_millis(25), rx.recv()).await.is_err());

    clear_global_job_client();
}

#[tokio::test]
async fn job_admin_retry_payload_claim_is_single_use() {
    let backend = JobAdminMemoryBackend::new_for_test(32);
    let failed_id =
        backend.record_enqueue_for_test("send_email", serde_json::json!({"user_id": 7}), 2, 5);
    backend.record_start_for_test(&failed_id, 2);
    backend.record_failure_for_test(&failed_id, "smtp refused recipient");

    let first = backend
        .retry_payload(&failed_id)
        .expect("first retry claim should return the payload");
    assert_eq!(first.0, "send_email");
    let second = backend
        .retry_payload(&failed_id)
        .expect_err("second retry claim must be rejected before enqueue");
    assert!(
        second
            .to_string()
            .contains("only failed jobs can be retried"),
        "unexpected second retry error: {second}"
    );
}

/// #2351 item 6: the capture settings and filter are built once per app,
/// not on every job execution.
#[cfg(feature = "reporting")]
#[test]
fn job_capture_context_is_built_once_per_app() {
    let state = AppState::for_test();
    let mut config = crate::config::AutumnConfig::default();
    config.failure_capture.enabled = true;
    state.insert_extension(config);
    let first = job_capture_context(&state).expect("capture is on");
    let second = job_capture_context(&state).expect("capture is on");
    assert!(Arc::ptr_eq(&first, &second));
    let off = AppState::for_test();
    assert!(job_capture_context(&off).is_none());
}

/// #2351 item 14: a replayed job runs in the event app it ran in
/// during production, so a free `publish` reaches the same app.
#[tokio::test]
async fn replay_dispatch_publishes_against_the_replayed_app() {
    #[derive(serde::Serialize, serde::Deserialize)]
    struct ReplayProbe {
        n: u8,
    }
    impl crate::events::Event for ReplayProbe {
        const NAME: &'static str = "replay_probe";
    }
    fn publishing_handler(
        _state: AppState,
        _payload: Value,
    ) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
        Box::pin(async move { crate::events::publish(ReplayProbe { n: 1 }).await })
    }
    let state = AppState::for_test();
    state.insert_extension(crate::events::EventRecorder::default());
    run_handler_with_interceptor(
        "probe",
        publishing_handler,
        state.clone(),
        serde_json::json!({}),
    )
    .await
    .expect("publish succeeds");
    let recorder = state
        .extension::<crate::events::EventRecorder>()
        .expect("installed");
    assert_eq!(recorder.count::<ReplayProbe>(), 1);
}

/// #2351 item 9: a registration that fails is recorded as the failure
/// it was, not as a queued job.
#[cfg(feature = "reporting")]
#[tokio::test]
async fn a_failed_after_commit_registration_is_recorded_as_a_failure() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();
    let scope = Arc::new(crate::capsule::CaptureScope::new(
        "after-commit".to_owned(),
        Arc::new(crate::capsule::CaptureSettings::default()),
        Arc::new(crate::log::filter::ParameterFilter::default()),
    ));
    let result = crate::capsule::capture::with_capture_scope(
        Arc::clone(&scope),
        enqueue_after_commit("never_registered", serde_json::json!({})),
    )
    .await;
    let error = result.expect_err("no job runtime");
    let jobs = scope.effects_snapshot().jobs;
    assert_eq!(jobs.len(), 1, "{jobs:?}");
    assert_eq!(jobs[0].error.as_deref(), Some(error.message().as_str()));
}

/// Codex review on #3222: a positive sub-second delay is not immediate.
/// Capture and replay both round it up to whole seconds.
#[test]
fn a_sub_second_delay_rounds_up_on_both_sides() {
    assert_eq!(delay_seconds(Duration::from_millis(500)), 1);
    assert_eq!(delay_seconds(Duration::from_secs(2)), 2);
    assert_eq!(delay_seconds(Duration::ZERO), 0);
    assert_eq!(recorded_delay(SignedDuration::from_millis(500)), 1);
    assert_eq!(recorded_delay(SignedDuration::from_secs(2)), 2);
    assert_eq!(recorded_delay(SignedDuration::ZERO), 0);
}

/// Codex review on #3222: a rejected enqueue replays with the status it
/// had, not always as a 500. A reserved payload key is a 400.
#[cfg(feature = "reporting")]
#[tokio::test]
async fn a_recorded_enqueue_error_replays_with_its_status() {
    let scope = Arc::new(crate::capsule::CaptureScope::new(
        "after-commit".to_owned(),
        Arc::new(crate::capsule::CaptureSettings::default()),
        Arc::new(crate::log::filter::ParameterFilter::default()),
    ));
    let payload = serde_json::json!({"order": 7});
    let recorded = crate::capsule::capture::with_capture_scope(
        Arc::clone(&scope),
        after_commit_seam(
            "send_receipt",
            &payload,
            EnqueueSchedule::Immediate,
            Box::pin(async { Err(AutumnError::bad_request_msg("reserved key")) }),
        ),
    )
    .await
    .expect_err("the registration failed");
    assert_eq!(recorded.status(), http::StatusCode::BAD_REQUEST);

    let tape = Arc::new(crate::capsule::ReplayEffects::new(scope.effects_snapshot()));
    let replayed = crate::capsule::with_effect_tape(Arc::clone(&tape), async {
        after_commit_seam(
            "send_receipt",
            &payload,
            EnqueueSchedule::Immediate,
            Box::pin(async { Ok(()) }),
        )
        .await
    })
    .await
    .expect_err("the replay reproduces the failure");
    assert_eq!(replayed.status(), http::StatusCode::BAD_REQUEST);
    assert_eq!(replayed.message(), recorded.message());
    assert_eq!(replayed.code(), recorded.code());
    assert!(tape.divergences().is_empty(), "{:?}", tape.divergences());
    assert!(!scope.is_truncated(), "a plain error replays as recorded");
}

/// Codex review on #3222: an enqueue error that carries field details
/// cannot be rebuilt on replay, so the capsule is marked incomplete.
#[cfg(feature = "reporting")]
#[tokio::test]
async fn an_enqueue_error_with_field_details_marks_the_capsule_incomplete() {
    let scope = Arc::new(crate::capsule::CaptureScope::new(
        "after-commit".to_owned(),
        Arc::new(crate::capsule::CaptureSettings::default()),
        Arc::new(crate::log::filter::ParameterFilter::default()),
    ));
    let details =
        std::collections::HashMap::from([("email".to_owned(), vec!["is taken".to_owned()])]);
    let _ = crate::capsule::capture::with_capture_scope(
        Arc::clone(&scope),
        after_commit_seam(
            "send_receipt",
            &serde_json::json!({}),
            EnqueueSchedule::Immediate,
            Box::pin(async move { Err(AutumnError::validation(details)) }),
        ),
    )
    .await;
    assert!(scope.is_truncated());
}

/// Codex review on #3222: an empty field map has the plain error's
/// `code()`, but replay would give it no `details()`. Refused too.
#[cfg(feature = "reporting")]
#[tokio::test]
async fn an_enqueue_error_with_an_empty_details_map_marks_the_capsule_incomplete() {
    let scope = Arc::new(crate::capsule::CaptureScope::new(
        "after-commit".to_owned(),
        Arc::new(crate::capsule::CaptureSettings::default()),
        Arc::new(crate::log::filter::ParameterFilter::default()),
    ));
    let _ = crate::capsule::capture::with_capture_scope(
        Arc::clone(&scope),
        after_commit_seam(
            "send_receipt",
            &serde_json::json!({}),
            EnqueueSchedule::Immediate,
            Box::pin(async { Err(AutumnError::validation(std::collections::HashMap::new())) }),
        ),
    )
    .await;
    assert!(scope.is_truncated());
}

#[tokio::test]
async fn run_job_handler_reports_immediate_panics() {
    let state = AppState::for_test().with_profile("dev");
    let outcome = run_job_handler(
        "test_job",
        instantly_panicking_handler,
        state,
        serde_json::json!({}),
        true,
        ExecutionBounds::default(),
        crate::cost::WorkRun::default(),
    )
    .await;
    assert_eq!(
        outcome,
        JobExecutionOutcome::Panicked("job handler panicked: panic before future".to_string())
    );
}

#[tokio::test]
async fn run_job_handler_catches_interceptor_setup_panics() {
    struct PanickingJobInterceptor;
    impl crate::interceptor::JobInterceptor for PanickingJobInterceptor {
        fn intercept_enqueue<'a>(
            &'a self,
            _name: &'a str,
            _payload: &'a serde_json::Value,
            next: std::pin::Pin<
                Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>,
            >,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>>
        {
            next
        }

        fn intercept_execute<'a>(
            &'a self,
            _name: &'a str,
            _payload: &'a serde_json::Value,
            _next: std::pin::Pin<
                Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>,
            >,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>>
        {
            panic!("interceptor execution setup panicked")
        }
    }

    fn success_handler(
        _state: AppState,
        _payload: Value,
    ) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
        Box::pin(async move { Ok(()) })
    }

    let state = AppState::for_test().with_profile("dev");
    state.insert_extension(
        Arc::new(PanickingJobInterceptor) as Arc<dyn crate::interceptor::JobInterceptor>
    );

    let outcome = run_job_handler(
        "test_job",
        success_handler,
        state,
        serde_json::json!({}),
        true,
        ExecutionBounds::default(),
        crate::cost::WorkRun::default(),
    )
    .await;

    assert_eq!(
        outcome,
        JobExecutionOutcome::Panicked(
            "job handler panicked: interceptor execution setup panicked".to_string()
        )
    );
}

#[tokio::test]
async fn run_job_handler_interceptor_short_circuit_prevents_sync_execution() {
    struct ShortCircuitInterceptor;
    impl crate::interceptor::JobInterceptor for ShortCircuitInterceptor {
        fn intercept_enqueue<'a>(
            &'a self,
            _name: &'a str,
            _payload: &'a serde_json::Value,
            next: std::pin::Pin<
                Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>,
            >,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>>
        {
            next
        }

        fn intercept_execute<'a>(
            &'a self,
            _name: &'a str,
            _payload: &'a serde_json::Value,
            _next: std::pin::Pin<
                Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>,
            >,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>>
        {
            Box::pin(async move {
                Err(crate::AutumnError::bad_request_msg(
                    "blocked by interceptor",
                ))
            })
        }
    }

    static SYNC_CALLS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

    fn side_effect_handler(
        _state: AppState,
        _payload: Value,
    ) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
        SYNC_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move { Ok(()) })
    }

    let state = AppState::for_test().with_profile("dev");
    state.insert_extension(
        Arc::new(ShortCircuitInterceptor) as Arc<dyn crate::interceptor::JobInterceptor>
    );

    SYNC_CALLS.store(0, std::sync::atomic::Ordering::SeqCst);

    let outcome = run_job_handler(
        "test_job",
        side_effect_handler,
        state,
        serde_json::json!({}),
        true,
        ExecutionBounds::default(),
        crate::cost::WorkRun::default(),
    )
    .await;

    assert_eq!(
        outcome,
        JobExecutionOutcome::Failed("blocked by interceptor".to_string())
    );

    assert_eq!(SYNC_CALLS.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn job_client_enqueue_catches_interceptor_setup_panic() {
    struct PanickingEnqueueInterceptor;
    impl crate::interceptor::JobInterceptor for PanickingEnqueueInterceptor {
        fn intercept_enqueue<'a>(
            &'a self,
            _name: &'a str,
            _payload: &'a serde_json::Value,
            _next: std::pin::Pin<
                Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>,
            >,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>>
        {
            panic!("interceptor enqueue setup panicked")
        }

        fn intercept_execute<'a>(
            &'a self,
            _name: &'a str,
            _payload: &'a serde_json::Value,
            next: std::pin::Pin<
                Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>,
            >,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>>
        {
            next
        }
    }

    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let client = JobClient {
        local_sender: Some(tx),
        local_coordination: None,
        #[cfg(feature = "redis")]
        redis: None,
        #[cfg(feature = "postgres")]
        pg_pool: None,
        #[cfg(feature = "sqlite")]
        sqlite: None,
        registry: crate::actuator::JobRegistry::new(),
        job_admin: JobAdminMemoryBackend::new_for_test(32),
        default_max_attempts: 3,
        default_initial_backoff_ms: 100,
        per_job_settings: std::collections::HashMap::from([(
            "test_job".to_string(),
            JobRuntimeSettings::basic(3, 100),
        )]),
        interceptor: Some(Arc::new(PanickingEnqueueInterceptor)),
        entropy: std::sync::Arc::new(crate::entropy::OsEntropy),
        clock: std::sync::Arc::new(crate::time::SystemClock),
        resilience_config: None,
        #[cfg(feature = "postgres")]
        shard_local: false,
    };

    let res = client.enqueue("test_job", serde_json::json!({})).await;
    assert!(res.is_err());
    let err_msg = res.unwrap_err().to_string();
    assert!(
        err_msg.contains("job enqueue panicked: interceptor enqueue setup panicked"),
        "expected panic error message, got: {err_msg}"
    );
}

#[tokio::test]
async fn job_client_enqueue_catches_interceptor_async_panic() {
    struct AsyncPanickingEnqueueInterceptor;
    impl crate::interceptor::JobInterceptor for AsyncPanickingEnqueueInterceptor {
        fn intercept_enqueue<'a>(
            &'a self,
            _name: &'a str,
            _payload: &'a serde_json::Value,
            _next: std::pin::Pin<
                Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>,
            >,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>>
        {
            Box::pin(async move { panic!("interceptor enqueue async panicked") })
        }

        fn intercept_execute<'a>(
            &'a self,
            _name: &'a str,
            _payload: &'a serde_json::Value,
            next: std::pin::Pin<
                Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>,
            >,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>>
        {
            next
        }
    }

    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let client = JobClient {
        local_sender: Some(tx),
        local_coordination: None,
        #[cfg(feature = "redis")]
        redis: None,
        #[cfg(feature = "postgres")]
        pg_pool: None,
        #[cfg(feature = "sqlite")]
        sqlite: None,
        registry: crate::actuator::JobRegistry::new(),
        job_admin: JobAdminMemoryBackend::new_for_test(32),
        default_max_attempts: 3,
        default_initial_backoff_ms: 100,
        per_job_settings: std::collections::HashMap::from([(
            "test_job".to_string(),
            JobRuntimeSettings::basic(3, 100),
        )]),
        interceptor: Some(Arc::new(AsyncPanickingEnqueueInterceptor)),
        entropy: std::sync::Arc::new(crate::entropy::OsEntropy),
        clock: std::sync::Arc::new(crate::time::SystemClock),
        resilience_config: None,
        #[cfg(feature = "postgres")]
        shard_local: false,
    };

    let res = client.enqueue("test_job", serde_json::json!({})).await;
    assert!(res.is_err());
    let err_msg = res.unwrap_err().to_string();
    assert!(
        err_msg.contains("job enqueue panicked: interceptor enqueue async panicked"),
        "expected panic error message, got: {err_msg}"
    );
}

#[tokio::test]
async fn local_enqueue_p99_is_under_5ms() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![JobInfo {
            version: 1,
            name: "noop".to_string(),
            max_attempts: 3,
            initial_backoff_ms: 10,
            queue: "default".to_string(),
            uniqueness: None,
            concurrency: None,
            handler: |_state, _payload| Box::pin(async move { Ok(()) }),
            timeout: None,
        }],
        &state,
        &shutdown,
        1,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    // Best p99 of three rounds. A slow enqueue is slow in every round. A
    // stall of a loaded runner seldom puts three slow samples in each.
    let mut best_p99 = std::time::Duration::MAX;
    for _ in 0..3 {
        let mut samples = Vec::new();
        for _ in 0..300 {
            let started = std::time::Instant::now();
            enqueue("noop", serde_json::json!({})).await.unwrap();
            samples.push(started.elapsed());
        }
        samples.sort_unstable();
        best_p99 = best_p99.min(samples[(samples.len() * 99) / 100]);
    }
    assert!(
        best_p99 < std::time::Duration::from_millis(5),
        "expected p99 enqueue latency < 5ms, got {best_p99:?} (best of three rounds)",
    );

    shutdown.cancel();
    clear_global_job_client();
}

#[tokio::test]
async fn local_enqueue_in_delays_then_runs_through_normal_path() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![JobInfo {
            version: 1,
            name: "delayed".to_string(),
            max_attempts: 3,
            initial_backoff_ms: 10,
            queue: "default".to_string(),
            uniqueness: None,
            concurrency: None,
            handler: |_state, _payload| Box::pin(async move { Ok(()) }),
            timeout: None,
        }],
        &state,
        &shutdown,
        1,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    enqueue_in("delayed", serde_json::json!({}), Duration::from_millis(400))
        .await
        .unwrap();

    // Before the due time elapses, the job sits in the "scheduled" list and
    // must not have executed.
    tokio::time::sleep(Duration::from_millis(120)).await;
    let admin = job_admin_backend(&state).unwrap();
    let snap = admin.snapshot(JobAdminQuery::default()).await.unwrap();
    assert_eq!(
        snap.scheduled.total, 1,
        "delayed job should be listed as scheduled before its due time"
    );
    assert_eq!(
        snap.completed.total, 0,
        "delayed job must not run before its due time"
    );
    assert_eq!(snap.enqueued.total, 0);

    // After the due time it runs through the normal claim/execute path.
    tokio::time::sleep(Duration::from_millis(700)).await;
    let snap = admin.snapshot(JobAdminQuery::default()).await.unwrap();
    assert_eq!(
        snap.completed.total, 1,
        "delayed job should run once its due time passes"
    );
    assert_eq!(snap.scheduled.total, 0);

    shutdown.cancel();
    clear_global_job_client();
}

#[tokio::test]
async fn local_enqueue_at_in_the_past_runs_immediately() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![JobInfo {
            version: 1,
            name: "past".to_string(),
            max_attempts: 3,
            initial_backoff_ms: 10,
            queue: "default".to_string(),
            uniqueness: None,
            concurrency: None,
            handler: |_state, _payload| Box::pin(async move { Ok(()) }),
            timeout: None,
        }],
        &state,
        &shutdown,
        1,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    let when = Timestamp::now() - SignedDuration::from_secs(60);
    enqueue_at("past", serde_json::json!({}), when)
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(200)).await;
    let admin = job_admin_backend(&state).unwrap();
    let snap = admin.snapshot(JobAdminQuery::default()).await.unwrap();
    assert_eq!(
        snap.completed.total, 1,
        "a job scheduled for the past should run immediately"
    );
    assert_eq!(snap.scheduled.total, 0);

    shutdown.cancel();
    clear_global_job_client();
}

#[tokio::test]
async fn local_scheduled_job_can_be_canceled_before_due() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![JobInfo {
            version: 1,
            name: "cancelable".to_string(),
            max_attempts: 3,
            initial_backoff_ms: 10,
            queue: "default".to_string(),
            uniqueness: None,
            concurrency: None,
            handler: |_state, _payload| Box::pin(async move { Ok(()) }),
            timeout: None,
        }],
        &state,
        &shutdown,
        1,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    enqueue_in(
        "cancelable",
        serde_json::json!({}),
        Duration::from_secs(3600),
    )
    .await
    .unwrap();

    let admin = job_admin_backend(&state).unwrap();
    let snap = admin.snapshot(JobAdminQuery::default()).await.unwrap();
    assert_eq!(snap.scheduled.total, 1);
    let id = snap.scheduled.records[0].id.clone();
    assert!(snap.scheduled.records[0].scheduled_for.is_some());

    admin
        .cancel(&id.as_str().into())
        .await
        .expect("scheduled job should cancel");

    let snap = admin.snapshot(JobAdminQuery::default()).await.unwrap();
    assert_eq!(
        snap.scheduled.total, 0,
        "canceled scheduled job should leave the scheduled list"
    );

    shutdown.cancel();
    clear_global_job_client();
}

#[tokio::test]
async fn intercept_enqueue_sees_unwrapped_args_for_a_tracked_job() {
    static CAPTURED: std::sync::OnceLock<std::sync::Mutex<Option<Value>>> =
        std::sync::OnceLock::new();
    fn captured() -> &'static std::sync::Mutex<Option<Value>> {
        CAPTURED.get_or_init(|| std::sync::Mutex::new(None))
    }

    struct CapturingInterceptor;
    impl crate::interceptor::JobInterceptor for CapturingInterceptor {
        fn intercept_enqueue<'a>(
            &'a self,
            _name: &'a str,
            payload: &'a serde_json::Value,
            next: std::pin::Pin<
                Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>,
            >,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>>
        {
            *captured().lock().unwrap() = Some(payload.clone());
            next
        }

        fn intercept_execute<'a>(
            &'a self,
            _name: &'a str,
            _payload: &'a serde_json::Value,
            next: std::pin::Pin<
                Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>,
            >,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>>
        {
            next
        }
    }

    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();
    *captured().lock().unwrap() = None;

    let state = AppState::for_test().with_profile("dev");
    state.insert_extension(
        Arc::new(CapturingInterceptor) as Arc<dyn crate::interceptor::JobInterceptor>
    );

    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![JobInfo::new(
            "intercepted_tracked",
            1,
            10,
            |_state, _payload| Box::pin(async move { Ok(()) }),
        )],
        &state,
        &shutdown,
        1,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    crate::job_tracking::enqueue_tracked(
        "intercepted_tracked",
        serde_json::json!({"account_id": 9}),
    )
    .await
    .unwrap();

    let seen = captured()
        .lock()
        .unwrap()
        .clone()
        .expect("intercept_enqueue should have been called");
    assert_eq!(
        seen,
        serde_json::json!({"account_id": 9}),
        "intercept_enqueue must see the real args, not the tracked envelope: {seen}"
    );
    assert!(seen.get("__autumn_tracked").is_none(), "{seen}");

    shutdown.cancel();
    clear_global_job_client();
}

#[tokio::test]
async fn test_interceptor_rejection_rolls_back_enqueue_bookkeeping() {
    struct RejectingInterceptor;
    impl crate::interceptor::JobInterceptor for RejectingInterceptor {
        fn intercept_enqueue<'a>(
            &'a self,
            _name: &'a str,
            _payload: &'a serde_json::Value,
            _next: std::pin::Pin<
                Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>,
            >,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>>
        {
            Box::pin(async move {
                Err(crate::AutumnError::bad_request_msg(
                    "blocked by interceptor",
                ))
            })
        }

        fn intercept_execute<'a>(
            &'a self,
            _name: &'a str,
            _payload: &'a serde_json::Value,
            next: std::pin::Pin<
                Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>,
            >,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>>
        {
            next
        }
    }

    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let state = AppState::for_test().with_profile("dev");
    state.insert_extension(
        Arc::new(RejectingInterceptor) as Arc<dyn crate::interceptor::JobInterceptor>
    );

    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![JobInfo {
            version: 1,
            name: "noop".to_string(),
            max_attempts: 3,
            initial_backoff_ms: 10,
            queue: "default".to_string(),
            uniqueness: None,
            concurrency: None,
            handler: |_state, _payload| Box::pin(async move { Ok(()) }),
            timeout: None,
        }],
        &state,
        &shutdown,
        1,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    let res = enqueue("noop", serde_json::json!({})).await;
    assert!(res.is_err());
    assert_eq!(res.unwrap_err().to_string(), "blocked by interceptor");

    // The rejected enqueue rolls back its bookkeeping.
    let snapshot = state.job_registry().snapshot();
    assert_eq!(snapshot["noop"].queued, 0);

    let admin = job_admin_backend(&state).unwrap();
    let admin_snapshot = admin.snapshot(JobAdminQuery::default()).await.unwrap();
    assert_eq!(admin_snapshot.enqueued.total, 0);

    shutdown.cancel();
    clear_global_job_client();
}

#[tokio::test]
async fn local_panicking_handler_records_terminal_failure_without_requeue() {
    let state = AppState::for_test().with_profile("dev");
    state.job_registry().register("panic");
    state.job_registry().record_enqueue("panic");

    let mut jobs = HashMap::new();
    jobs.insert(
        "panic".to_string(),
        JobInfo {
            version: 1,
            name: "panic".to_string(),
            max_attempts: 3,
            initial_backoff_ms: 1,
            queue: "default".to_string(),
            uniqueness: None,
            concurrency: None,
            handler: panicking_handler,
            timeout: None,
        },
    );
    let jobs_by_name = Arc::new(RwLock::new(jobs));

    let (tx, mut rx) = mpsc::channel(1);
    let job_admin = JobAdminMemoryBackend::new_for_test(32);
    let job_id = job_admin.record_enqueue_for_test("panic", serde_json::json!({}), 1, 3);
    execute_local_job(
        QueuedJob {
            id: job_id,
            name: "panic".to_string(),
            queue: "default".to_string(),
            payload: serde_json::json!({}),
            attempt: 1,
            max_attempts: 3,
            initial_backoff_ms: 1,
            tenant: None,
            cost_waited: false,
            #[cfg(feature = "telemetry-otlp")]
            traceparent: None,
            #[cfg(feature = "telemetry-otlp")]
            tracestate: None,
        },
        &jobs_by_name,
        &tx,
        &state,
        &job_admin,
        &Arc::new(LocalJobCoordination::default()),
    )
    .await;

    assert!(timeout(Duration::from_millis(25), rx.recv()).await.is_err());

    let snapshot = state.job_registry().snapshot();
    let status = snapshot.get("panic").expect("job should be registered");
    assert_eq!(status.queued, 0);
    assert_eq!(status.in_flight, 0);
    assert_eq!(status.total_failures, 1);
    assert_eq!(status.dead_letters, 1);
    assert_eq!(
        status.last_error.as_deref(),
        Some("job handler panicked: forced panic")
    );
}

#[tokio::test]
async fn local_retry_records_enqueue_before_requeue() {
    let state = AppState::for_test().with_profile("dev");
    state.job_registry().register("flaky");
    state.job_registry().record_enqueue("flaky");

    let mut jobs = HashMap::new();
    jobs.insert(
        "flaky".to_string(),
        JobInfo {
            version: 1,
            name: "flaky".to_string(),
            max_attempts: 2,
            initial_backoff_ms: 1,
            queue: "default".to_string(),
            uniqueness: None,
            concurrency: None,
            handler: always_fail_handler,
            timeout: None,
        },
    );
    let jobs_by_name = Arc::new(RwLock::new(jobs));

    let (tx, mut rx) = mpsc::channel(1);
    let job_admin = JobAdminMemoryBackend::new_for_test(32);
    let job_id = job_admin.record_enqueue_for_test("flaky", serde_json::json!({}), 1, 2);
    execute_local_job(
        QueuedJob {
            id: job_id.clone(),
            name: "flaky".to_string(),
            queue: "default".to_string(),
            payload: serde_json::json!({}),
            attempt: 1,
            max_attempts: 2,
            initial_backoff_ms: 1,
            tenant: None,
            cost_waited: false,
            #[cfg(feature = "telemetry-otlp")]
            traceparent: None,
            #[cfg(feature = "telemetry-otlp")]
            tracestate: None,
        },
        &jobs_by_name,
        &tx,
        &state,
        &job_admin,
        &Arc::new(LocalJobCoordination::default()),
    )
    .await;

    // The bound only catches a hang. A loaded runner can take more than
    // 100 ms to run the spawned retry task.
    let retried = timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("retry should be scheduled")
        .expect("retry payload should be sent");
    assert_eq!(retried.id, job_id);
    assert_eq!(retried.name, "flaky");
    assert_eq!(retried.attempt, 2);

    let snapshot = state.job_registry().snapshot();
    let status = snapshot.get("flaky").expect("job should be registered");
    assert_eq!(status.queued, 1);
    assert_eq!(status.in_flight, 0);
    assert_eq!(status.total_failures, 0);
    assert!(status.last_error.is_some());
}

#[tokio::test]
async fn local_terminal_failure_does_not_requeue() {
    let state = AppState::for_test().with_profile("dev");
    state.job_registry().register("flaky");
    state.job_registry().record_enqueue("flaky");

    let mut jobs = HashMap::new();
    jobs.insert(
        "flaky".to_string(),
        JobInfo {
            version: 1,
            name: "flaky".to_string(),
            max_attempts: 1,
            initial_backoff_ms: 1,
            queue: "default".to_string(),
            uniqueness: None,
            concurrency: None,
            handler: always_fail_handler,
            timeout: None,
        },
    );
    let jobs_by_name = Arc::new(RwLock::new(jobs));

    let (tx, mut rx) = mpsc::channel(1);
    let job_admin = JobAdminMemoryBackend::new_for_test(32);
    let job_id = job_admin.record_enqueue_for_test("flaky", serde_json::json!({}), 1, 1);
    execute_local_job(
        QueuedJob {
            id: job_id,
            name: "flaky".to_string(),
            queue: "default".to_string(),
            payload: serde_json::json!({}),
            attempt: 1,
            max_attempts: 1,
            initial_backoff_ms: 1,
            tenant: None,
            cost_waited: false,
            #[cfg(feature = "telemetry-otlp")]
            traceparent: None,
            #[cfg(feature = "telemetry-otlp")]
            tracestate: None,
        },
        &jobs_by_name,
        &tx,
        &state,
        &job_admin,
        &Arc::new(LocalJobCoordination::default()),
    )
    .await;

    assert!(timeout(Duration::from_millis(25), rx.recv()).await.is_err());

    let snapshot = state.job_registry().snapshot();
    let status = snapshot.get("flaky").expect("job should be registered");
    assert_eq!(status.queued, 0);
    assert_eq!(status.in_flight, 0);
    assert_eq!(status.total_failures, 1);
    assert_eq!(status.dead_letters, 1);
    assert!(status.last_error.is_some());
}

/// Entropy whose every `u64` draw is one value, so a full-jitter delay is
/// known in advance.
#[derive(Debug)]
struct FixedDraw(u64);

impl crate::entropy::Entropy for FixedDraw {
    fn next_u64(&self) -> u64 {
        self.0
    }
    fn fill_bytes(&self, dest: &mut [u8]) {
        crate::entropy::OsEntropy.fill_bytes(dest);
    }
}

#[tokio::test]
async fn job_admin_local_retriable_failure_is_not_operator_retryable_failed_work() {
    // The retry delay is full jitter in [0, 60 s]. A random draw under
    // 25 ms would requeue inside the window this test asserts is quiet,
    // so pin the draw to the 60 s ceiling (60_000 % 60_001).
    let state = AppState::for_test()
        .with_profile("dev")
        .with_entropy(Arc::new(FixedDraw(60_000)));
    assert_eq!(job_retry_delay_ms(&state, 60_000, 1), 60_000);
    state.job_registry().register("flaky");
    state.job_registry().record_enqueue("flaky");

    let mut jobs = HashMap::new();
    jobs.insert(
        "flaky".to_string(),
        JobInfo {
            version: 1,
            name: "flaky".to_string(),
            max_attempts: 2,
            initial_backoff_ms: 60_000,
            queue: "default".to_string(),
            uniqueness: None,
            concurrency: None,
            handler: always_fail_handler,
            timeout: None,
        },
    );
    let jobs_by_name = Arc::new(RwLock::new(jobs));

    let (tx, mut rx) = mpsc::channel(1);
    let job_admin = JobAdminMemoryBackend::new_for_test(32);
    let job_id = job_admin.record_enqueue_for_test("flaky", serde_json::json!({}), 1, 2);
    execute_local_job(
        QueuedJob {
            id: job_id.clone(),
            name: "flaky".to_string(),
            queue: "default".to_string(),
            payload: serde_json::json!({}),
            attempt: 1,
            max_attempts: 2,
            initial_backoff_ms: 60_000,
            tenant: None,
            cost_waited: false,
            #[cfg(feature = "telemetry-otlp")]
            traceparent: None,
            #[cfg(feature = "telemetry-otlp")]
            tracestate: None,
        },
        &jobs_by_name,
        &tx,
        &state,
        &job_admin,
        &Arc::new(LocalJobCoordination::default()),
    )
    .await;

    let snapshot = job_admin
        .snapshot(JobAdminQuery::default())
        .await
        .expect("job admin snapshot");
    assert!(
        snapshot.failed.records.is_empty(),
        "automatic retries must stay out of terminal failed work"
    );
    let retry_error = job_admin
        .retry(&job_id.as_str().into())
        .await
        .expect_err("operator retry must reject sleeping automatic retries");
    assert!(
        retry_error
            .to_string()
            .contains("only failed jobs can be retried"),
        "unexpected retry error: {retry_error}"
    );
    assert!(timeout(Duration::from_millis(25), rx.recv()).await.is_err());
}

#[cfg(feature = "redis")]
fn redis_test_record(attempt: u32, max_attempts: u32) -> RedisJobRecord {
    RedisJobRecord {
        id: "job-1".to_string(),
        name: "send_email".to_string(),
        queue: "default".to_string(),
        payload: serde_json::json!({ "user_id": 42 }),
        attempt,
        max_attempts,
        initial_backoff_ms: 250,
        enqueued_at_ms: Some(1_000),
        started_at_ms: None,
        finished_at_ms: None,
        claimed_by: None,
        claimed_at_ms: None,
        last_error: None,
        unique_key: None,
        unique_window: None,
        concurrency_key: None,
        concurrency_limit: None,
        #[cfg(feature = "telemetry-otlp")]
        traceparent: None,
        #[cfg(feature = "telemetry-otlp")]
        tracestate: None,
    }
}

#[cfg(feature = "redis")]
#[test]
fn redis_claim_metadata_records_worker_and_deadline() {
    let claimed = claim_redis_record(redis_test_record(1, 3), "worker-a", 10_000, 30_000);

    assert_eq!(claimed.deadline_ms, 40_000);
    assert_eq!(claimed.record.claimed_by.as_deref(), Some("worker-a"));
    assert_eq!(claimed.record.claimed_at_ms, Some(10_000));
    assert_eq!(claimed.record.attempt, 1);
}

#[cfg(feature = "redis")]
#[test]
fn redis_maintenance_throttle_runs_immediately_then_waits_for_interval() {
    let start = tokio::time::Instant::now();
    let mut throttle = RedisMaintenanceThrottle::new(start, Duration::from_secs(1));

    assert!(throttle.take_due(start));
    assert!(!throttle.take_due(start + Duration::from_millis(999)));
    assert!(throttle.take_due(start + Duration::from_secs(1)));
}

#[cfg(feature = "redis")]
#[test]
fn redis_maintenance_throttle_with_extreme_interval_does_not_panic() {
    // The throttle interval comes from the configured retry backoff, and `Instant + Duration`
    // panics on overflow (#1611). An extreme interval must clamp the next deadline, making
    // the pass one-shot, rather than crash the Redis worker task.
    let start = tokio::time::Instant::now();
    for interval in [Duration::MAX, Duration::from_secs(u64::MAX)] {
        let mut throttle = RedisMaintenanceThrottle::new(start, interval);
        assert!(throttle.take_due(start), "the first pass always runs");
        assert!(
            !throttle.take_due(start + Duration::from_secs(3_600)),
            "a clamped deadline must still be far in the future"
        );
    }
}

#[cfg(feature = "redis")]
#[test]
fn redis_retry_promotion_interval_uses_smallest_configured_backoff() {
    let jobs = vec![
        JobInfo {
            version: 1,
            name: "slow".to_string(),
            max_attempts: 3,
            initial_backoff_ms: 250,
            queue: "default".to_string(),
            uniqueness: None,
            concurrency: None,
            handler: redis_counting_success_handler,
            timeout: None,
        },
        JobInfo {
            version: 1,
            name: "fast".to_string(),
            max_attempts: 3,
            initial_backoff_ms: 25,
            queue: "default".to_string(),
            uniqueness: None,
            concurrency: None,
            handler: redis_counting_success_handler,
            timeout: None,
        },
    ];

    assert_eq!(redis_retry_promotion_interval_ms(250, &jobs), 25);
    assert_eq!(redis_retry_promotion_interval_ms(0, &[]), 1);

    // Large retry backoffs must not delay one-shot delayed-job promotion.
    let slow_jobs = vec![JobInfo {
        version: 1,
        name: "very_slow".to_string(),
        max_attempts: 3,
        initial_backoff_ms: 60_000,
        queue: "default".to_string(),
        uniqueness: None,
        concurrency: None,
        handler: redis_counting_success_handler,
        timeout: None,
    }];
    assert_eq!(
        redis_retry_promotion_interval_ms(60_000, &slow_jobs),
        REDIS_DELAYED_PROMOTION_MAX_INTERVAL_MS,
        "large backoff must be capped so delayed jobs are promoted within ~1s"
    );
}

#[cfg(feature = "redis")]
#[test]
fn redis_worker_idle_sleep_is_bounded_by_retry_promotion_interval() {
    assert_eq!(
        redis_worker_idle_sleep(Duration::from_millis(25)),
        Duration::from_millis(25)
    );
    assert_eq!(
        redis_worker_idle_sleep(Duration::from_millis(250)),
        Duration::from_millis(200)
    );
}

#[cfg(feature = "redis")]
#[test]
fn redis_failed_job_schedules_next_attempt_after_the_given_delay() {
    let mut record = redis_test_record(2, 4);
    record.claimed_by = Some("worker-a".to_string());
    record.claimed_at_ms = Some(20_000);

    let action = prepare_redis_failure_action(record, "stripe timed out".to_string(), 50_000, 500);

    let RedisFailureAction::Retry(schedule) = action else {
        panic!("second attempt below max should be scheduled for retry");
    };
    assert_eq!(schedule.due_at_ms, 50_500);
    assert_eq!(schedule.record.attempt, 3);
    assert_eq!(schedule.record.claimed_by, None);
    assert_eq!(schedule.record.claimed_at_ms, None);
    assert_eq!(
        schedule.record.last_error.as_deref(),
        Some("stripe timed out")
    );
}

#[cfg(feature = "redis")]
#[test]
fn redis_failed_job_dead_letters_after_max_attempts() {
    let mut record = redis_test_record(3, 3);
    record.claimed_by = Some("worker-a".to_string());
    record.claimed_at_ms = Some(20_000);

    let action = prepare_redis_failure_action(record, "permanent failure".to_string(), 50_000, 500);

    let RedisFailureAction::DeadLetter(record) = action else {
        panic!("max attempt failure should dead-letter");
    };
    assert_eq!(record.attempt, 3);
    assert_eq!(record.claimed_by, None);
    assert_eq!(record.claimed_at_ms, None);
    assert_eq!(record.last_error.as_deref(), Some("permanent failure"));
}

#[cfg(feature = "redis")]
#[test]
fn redis_panicking_job_dead_letters_without_retry_even_when_attempts_remain() {
    let mut record = redis_test_record(1, 3);
    record.claimed_by = Some("worker-a".to_string());
    record.claimed_at_ms = Some(20_000);

    let dead = prepare_redis_panic_dead_letter(record, "job handler panicked".to_string(), 50_000);

    assert_eq!(dead.attempt, 1);
    assert_eq!(dead.max_attempts, 3);
    assert_eq!(dead.claimed_by, None);
    assert_eq!(dead.claimed_at_ms, None);
    assert_eq!(dead.finished_at_ms, Some(50_000));
    assert_eq!(dead.last_error.as_deref(), Some("job handler panicked"));
}

#[cfg(feature = "redis")]
#[test]
fn redis_stale_claim_recovery_requeues_next_attempt() {
    let mut record = redis_test_record(1, 3);
    record.claimed_by = Some("worker-a".to_string());
    record.claimed_at_ms = Some(10_000);

    let action =
        recover_stale_redis_record(record, 45_000).expect("expired claim should be recovered");

    let RedisStaleRecovery::Requeue(record) = action else {
        panic!("stale nonterminal claim should requeue");
    };
    assert_eq!(record.attempt, 2);
    assert_eq!(record.claimed_by, None);
    assert_eq!(record.claimed_at_ms, None);
    assert!(
        record
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("visibility timeout expired")),
        "stale recovery should record a useful last_error"
    );
}

#[cfg(feature = "redis")]
#[test]
fn redis_stale_claim_recovery_dead_letters_exhausted_job() {
    let mut record = redis_test_record(1, 1);
    record.claimed_by = Some("worker-a".to_string());
    record.claimed_at_ms = Some(10_000);

    let action =
        recover_stale_redis_record(record, 45_000).expect("expired claim should be recovered");

    let RedisStaleRecovery::DeadLetter(record) = action else {
        panic!("stale terminal claim should dead-letter");
    };
    assert_eq!(record.attempt, 1);
    assert_eq!(record.claimed_by, None);
    assert_eq!(record.claimed_at_ms, None);
    assert!(
        record
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("visibility timeout expired")),
        "dead-lettered stale claims should retain the recovery reason"
    );
}

#[cfg(feature = "redis")]
#[test]
fn redis_dead_letter_scripts_delete_trimmed_dead_record_metadata() {
    assert!(
        CLAIMED_REDIS_TRANSITION_SCRIPT.contains(
            "trim_dead_history(KEYS[4], KEYS[6], tonumber(ARGV[12]), tonumber(ARGV[13]))"
        ),
        "claimed-job dead-letter trim should delete metadata for records beyond the history limit"
    );
    assert!(
        STALE_REDIS_RECOVERY_SCRIPT
            .contains("trim_dead_history(KEYS[4], KEYS[5], tonumber(ARGV[6]), tonumber(ARGV[11]))"),
        "stale-recovery dead-letter trim should delete metadata for records beyond the history limit"
    );
    assert!(
        CLAIMED_REDIS_TRANSITION_SCRIPT
            .matches("redis.call('DEL', dead_record_prefix .. trimmed['id'])")
            .count()
            >= 1,
        "claimed-job dead-letter script should remove trimmed per-id metadata"
    );
    assert!(
        STALE_REDIS_RECOVERY_SCRIPT
            .matches("redis.call('DEL', dead_record_prefix .. trimmed['id'])")
            .count()
            >= 1,
        "stale-recovery dead-letter script should remove trimmed per-id metadata"
    );
}

/// Issues #3051 and #3055: the caller decodes `{status, trimmed}`, so a
/// bare `return 0` (as the server-time check once had) fails to decode and
/// turns "the claim is still live" into a Redis error.
#[cfg(feature = "redis")]
#[test]
fn redis_stale_recovery_script_returns_a_pair_on_every_path() {
    let (_, body) = STALE_REDIS_RECOVERY_SCRIPT
        .split_once("-- Every return is {status, number of trimmed dead letters}.")
        .expect("the script marks where its own returns start");
    for line in body
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("return"))
    {
        assert!(
            line.starts_with("return {"),
            "stale-recovery returns must be a pair, found `{line}`"
        );
    }
}

/// Issue #3055: a limit of `0` (or less) must keep every dead record.
/// Without the guard, `LRANGE key 0 -1` selects the whole list and the
/// trim deletes the metadata of every dead job.
#[cfg(feature = "redis")]
#[test]
fn redis_dead_letter_scripts_treat_zero_limit_as_unbounded() {
    for script in [CLAIMED_REDIS_TRANSITION_SCRIPT, STALE_REDIS_RECOVERY_SCRIPT] {
        assert!(
            script.contains("if limit == nil or limit <= 0 then\n    return 0\n  end"),
            "the dead-letter trim must stop before LRANGE when the limit is 0"
        );
        assert!(
            script.contains("return #trimmed_records"),
            "the dead-letter trim must report how many entries it removed"
        );
    }
}

/// Issue #3055: the worker reads the limit from config. A Redis list holds
/// at most `u32::MAX` entries, so a larger limit is clamped. Without the
/// clamp, Lua sends a float to `LRANGE` and the script fails part way.
#[cfg(feature = "redis")]
#[test]
fn redis_dead_letter_limit_from_config_is_clamped_to_the_list_maximum() {
    let mut config = crate::config::JobRedisConfig::default();
    assert_eq!(redis_dead_letter_limit(&config), 10_000);
    config.dead_letter_limit = 0;
    assert_eq!(redis_dead_letter_limit(&config), 0);
    config.dead_letter_limit = usize::MAX;
    assert_eq!(redis_dead_letter_limit(&config) as u64, u64::from(u32::MAX));
}

/// Issue #3055: a trim logs at warn level and adds to the counter.
#[cfg(feature = "redis")]
#[test]
fn redis_dead_letter_trim_report_warns_and_counts() {
    use tracing_subscriber::layer::SubscriberExt as _;

    let logs =
        crate::log::capture::LogBuffer::new(16, crate::log::filter::ParameterFilter::default());
    let subscriber = tracing_subscriber::registry()
        .with(crate::log::capture::LogCaptureLayer::new(logs.clone()));
    let _guard = tracing::dispatcher::set_default(&tracing::Dispatch::new(subscriber));

    let registry = crate::actuator::JobRegistry::new();
    report_redis_dead_letter_trim(&registry, "app:jobs:dead", 3, 0);
    assert_eq!(registry.dead_letter_trimmed_total(), 0);
    assert!(logs.snapshot(Some(tracing::Level::WARN), None).is_empty());

    report_redis_dead_letter_trim(&registry, "app:jobs:dead", 3, 2);
    assert_eq!(registry.dead_letter_trimmed_total(), 2);
    let warns = logs.snapshot(Some(tracing::Level::WARN), None);
    assert_eq!(warns.len(), 1, "{warns:?}");
    assert_eq!(warns[0].level, "WARN");
    assert_eq!(warns[0].fields["trimmed"], serde_json::json!(2));
    assert_eq!(warns[0].fields["dead_letter_limit"], serde_json::json!(3));
    assert_eq!(
        warns[0].fields["dead_key"],
        serde_json::json!("app:jobs:dead")
    );
}

#[cfg(feature = "redis")]
fn redis_test_worker_config(
    prefix: &str,
    worker_id: &str,
    visibility_timeout_ms: u64,
) -> RedisWorkerConfig {
    RedisWorkerConfig {
        queue_key: format!("{prefix}:queue"),
        key_prefix: prefix.to_string(),
        schedule: QueueSchedule::from_config(&crate::config::JobQueuesConfig::single_default()),
        slots: QueueSlots::new(1, QueueLimits::default()),
        processing_key: format!("{prefix}:processing"),
        delayed_key: format!("{prefix}:delayed"),
        dead_key: format!("{prefix}:dead"),
        completed_key: format!("{prefix}:completed"),
        blocked_key: format!("{prefix}:blocked"),
        record_prefix: format!("{prefix}:record:"),
        dead_record_prefix: format!("{prefix}:dead-record:"),
        unique_prefix: format!("{prefix}:unique:"),
        concurrency_prefix: format!("{prefix}:concurrency:"),
        worker_id: worker_id.to_string(),
        visibility_timeout_ms,
        default_attempts: 3,
        default_backoff: 1,
        retry_promotion_interval: Duration::from_millis(1),
        dead_letter_limit: 10_000,
        clock: std::sync::Arc::new(crate::time::SystemClock),
    }
}

#[cfg(feature = "redis")]
async fn redis_test_client() -> (
    testcontainers::ContainerAsync<testcontainers_modules::redis::Redis>,
    redis::Client,
) {
    use testcontainers::runners::AsyncRunner as _;
    use testcontainers_modules::redis::Redis as RedisImage;

    let container = RedisImage::default().start().await.unwrap();
    let port = container.get_host_port_ipv4(6379).await.unwrap();
    let url = format!("redis://127.0.0.1:{port}");
    (container, crate::redis_tls::open_client(&url).unwrap())
}

#[cfg(feature = "redis")]
fn redis_jobs_by_name(
    handler: JobHandler,
    max_attempts: u32,
) -> Arc<RwLock<HashMap<String, JobInfo>>> {
    Arc::new(RwLock::new(HashMap::from([(
        "send_email".to_string(),
        JobInfo {
            version: 1,
            name: "send_email".to_string(),
            max_attempts,
            initial_backoff_ms: 1,
            queue: "default".to_string(),
            uniqueness: None,
            concurrency: None,
            handler,
            timeout: None,
        },
    )])))
}

#[cfg(feature = "redis")]
async fn redis_enqueue_test_job(
    client: &redis::Client,
    worker_config: &RedisWorkerConfig,
    max_attempts: u32,
) {
    let connection = new_redis_connection_manager(client, "test redis producer").unwrap();
    let producer = RedisClient {
        connection,
        key_prefix: worker_config.key_prefix.clone(),
        delayed_key: worker_config.delayed_key.clone(),
        record_prefix: worker_config.record_prefix.clone(),
        unique_prefix: worker_config.unique_prefix.clone(),
        clock: std::sync::Arc::new(crate::time::SystemClock),
    };
    producer
        .enqueue(
            uuid::Uuid::new_v4().to_string(),
            "send_email",
            "default",
            serde_json::json!({ "user_id": 42 }),
            max_attempts,
            1,
            None,
            &ResolvedJobConstraints::default(),
        )
        .await
        .unwrap();
}

#[cfg(feature = "redis")]
struct RedisAdminSeedRecords {
    enqueued: RedisJobRecord,
    running: RedisJobRecord,
    completed: RedisJobRecord,
    failed_retry: RedisJobRecord,
    failed_discard: RedisJobRecord,
}

#[cfg(feature = "redis")]
fn redis_admin_test_backend(
    client: &redis::Client,
    worker_config: &RedisWorkerConfig,
) -> RedisJobAdminBackend {
    redis_admin_test_backend_with_queues(
        client,
        worker_config,
        vec![worker_config.queue_key.clone()],
    )
}

/// Same backend with an explicit priority-ordered queue set, for the
/// multi-queue paging the single-queue helper cannot reach.
#[cfg(feature = "redis")]
fn redis_admin_test_backend_with_queues(
    client: &redis::Client,
    worker_config: &RedisWorkerConfig,
    queue_keys: Vec<String>,
) -> RedisJobAdminBackend {
    let admin_connection = new_redis_connection_manager(client, "test redis admin").unwrap();
    RedisJobAdminBackend::new(
        admin_connection,
        queue_keys,
        worker_config.key_prefix.clone(),
        worker_config.delayed_key.clone(),
        worker_config.processing_key.clone(),
        worker_config.dead_key.clone(),
        worker_config.completed_key.clone(),
        worker_config.blocked_key.clone(),
        worker_config.record_prefix.clone(),
        worker_config.dead_record_prefix.clone(),
        worker_config.unique_prefix.clone(),
        128,
        crate::actuator::JobRegistry::new(),
        std::sync::Arc::new(crate::time::SystemClock),
        std::sync::Arc::new(crate::entropy::OsEntropy),
    )
}

#[cfg(feature = "redis")]
#[allow(clippy::too_many_lines)]
fn redis_admin_seed_records(now: u64) -> RedisAdminSeedRecords {
    RedisAdminSeedRecords {
        enqueued: RedisJobRecord {
            id: "job-enqueued".to_string(),
            name: "send_email".to_string(),
            queue: "default".to_string(),
            payload: serde_json::json!({"user_id": 42, "correlation_id": "req-redis"}),
            attempt: 1,
            max_attempts: 5,
            initial_backoff_ms: 250,
            enqueued_at_ms: Some(now.saturating_sub(4_000)),
            started_at_ms: None,
            finished_at_ms: None,
            claimed_by: None,
            claimed_at_ms: None,
            last_error: None,
            unique_key: None,
            unique_window: None,
            concurrency_key: None,
            concurrency_limit: None,
            #[cfg(feature = "telemetry-otlp")]
            traceparent: None,
            #[cfg(feature = "telemetry-otlp")]
            tracestate: None,
        },
        running: RedisJobRecord {
            id: "job-running".to_string(),
            name: "reindex".to_string(),
            queue: "default".to_string(),
            payload: serde_json::json!({}),
            attempt: 1,
            max_attempts: 3,
            initial_backoff_ms: 250,
            enqueued_at_ms: Some(now.saturating_sub(3_000)),
            started_at_ms: Some(now.saturating_sub(2_000)),
            finished_at_ms: None,
            claimed_by: Some("worker-a".to_string()),
            claimed_at_ms: Some(now.saturating_sub(2_000)),
            last_error: None,
            unique_key: None,
            unique_window: None,
            concurrency_key: None,
            concurrency_limit: None,
            #[cfg(feature = "telemetry-otlp")]
            traceparent: None,
            #[cfg(feature = "telemetry-otlp")]
            tracestate: None,
        },
        completed: RedisJobRecord {
            id: "job-completed".to_string(),
            name: "digest".to_string(),
            queue: "default".to_string(),
            payload: serde_json::json!({}),
            attempt: 1,
            max_attempts: 3,
            initial_backoff_ms: 250,
            enqueued_at_ms: Some(now.saturating_sub(3_000)),
            started_at_ms: Some(now.saturating_sub(2_000)),
            finished_at_ms: Some(now.saturating_sub(1_000)),
            claimed_by: None,
            claimed_at_ms: None,
            last_error: None,
            unique_key: None,
            unique_window: None,
            concurrency_key: None,
            concurrency_limit: None,
            #[cfg(feature = "telemetry-otlp")]
            traceparent: None,
            #[cfg(feature = "telemetry-otlp")]
            tracestate: None,
        },
        failed_retry: RedisJobRecord {
            id: "job-failed-retry".to_string(),
            name: "send_email".to_string(),
            queue: "default".to_string(),
            payload: serde_json::json!({ "user_id": 7 }),
            attempt: 5,
            max_attempts: 5,
            initial_backoff_ms: 250,
            enqueued_at_ms: Some(now.saturating_sub(4_000)),
            started_at_ms: Some(now.saturating_sub(3_000)),
            finished_at_ms: Some(now.saturating_sub(500)),
            claimed_by: None,
            claimed_at_ms: None,
            last_error: Some("smtp refused recipient".to_string()),
            unique_key: None,
            unique_window: None,
            concurrency_key: None,
            concurrency_limit: None,
            #[cfg(feature = "telemetry-otlp")]
            traceparent: None,
            #[cfg(feature = "telemetry-otlp")]
            tracestate: None,
        },
        failed_discard: RedisJobRecord {
            id: "job-failed-discard".to_string(),
            name: "webhook".to_string(),
            queue: "default".to_string(),
            payload: serde_json::json!({}),
            attempt: 2,
            max_attempts: 2,
            initial_backoff_ms: 250,
            enqueued_at_ms: Some(now.saturating_sub(4_000)),
            started_at_ms: Some(now.saturating_sub(3_000)),
            finished_at_ms: Some(now.saturating_sub(250)),
            claimed_by: None,
            claimed_at_ms: None,
            last_error: Some("endpoint returned 410".to_string()),
            unique_key: None,
            unique_window: None,
            concurrency_key: None,
            concurrency_limit: None,
            #[cfg(feature = "telemetry-otlp")]
            traceparent: None,
            #[cfg(feature = "telemetry-otlp")]
            tracestate: None,
        },
    }
}

#[cfg(feature = "redis")]
async fn redis_store_active_admin_record(
    connection: &mut redis::aio::ConnectionManager,
    worker_config: &RedisWorkerConfig,
    record: &RedisJobRecord,
    now: u64,
) {
    use redis::AsyncCommands as _;

    connection
        .set::<_, _, ()>(
            redis_record_key(&worker_config.record_prefix, &record.id),
            encode_redis_record(record).unwrap(),
        )
        .await
        .unwrap();
    match record.started_at_ms {
        Some(_) => {
            connection
                .zadd::<_, _, _, ()>(
                    &worker_config.processing_key,
                    &record.id,
                    now.saturating_add(30_000),
                )
                .await
                .unwrap();
        }
        None => {
            connection
                .lpush::<_, _, ()>(&worker_config.queue_key, &record.id)
                .await
                .unwrap();
        }
    }
}

#[cfg(feature = "redis")]
async fn redis_store_history_admin_record(
    connection: &mut redis::aio::ConnectionManager,
    worker_config: &RedisWorkerConfig,
    record: &RedisJobRecord,
    failed: bool,
) {
    use redis::AsyncCommands as _;

    let encoded = encode_redis_record(record).unwrap();
    if failed {
        connection
            .lpush::<_, _, ()>(&worker_config.dead_key, &encoded)
            .await
            .unwrap();
        connection
            .set::<_, _, ()>(
                format!("{}{}", worker_config.dead_record_prefix, record.id),
                encoded,
            )
            .await
            .unwrap();
    } else {
        connection
            .lpush::<_, _, ()>(&worker_config.completed_key, encoded)
            .await
            .unwrap();
    }
}

#[cfg(feature = "redis")]
async fn seed_redis_admin_storage(
    connection: &mut redis::aio::ConnectionManager,
    worker_config: &RedisWorkerConfig,
    now: u64,
) -> RedisAdminSeedRecords {
    let records = redis_admin_seed_records(now);
    redis_store_active_admin_record(connection, worker_config, &records.enqueued, now).await;
    redis_store_active_admin_record(connection, worker_config, &records.running, now).await;
    redis_store_history_admin_record(connection, worker_config, &records.completed, false).await;
    redis_store_history_admin_record(connection, worker_config, &records.failed_retry, true).await;
    redis_store_history_admin_record(connection, worker_config, &records.failed_discard, true)
        .await;
    records
}

#[cfg(feature = "redis")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker (testcontainers)"]
async fn redis_job_admin_dashboard_reads_cluster_storage_and_operates() {
    use redis::AsyncCommands as _;

    let (_container, client) = redis_test_client().await;
    let worker_config = redis_test_worker_config("autumn:test:admin", "worker-a", 30_000);
    let backend = redis_admin_test_backend(&client, &worker_config);
    let mut connection = new_redis_connection_manager(&client, "test redis setup").unwrap();
    let records = seed_redis_admin_storage(
        &mut connection,
        &worker_config,
        now_unix_ms(&crate::time::SystemClock),
    )
    .await;

    let snapshot = backend
        .snapshot(JobAdminQuery {
            enqueued_page: 1,
            scheduled_page: 1,
            running_page: 1,
            completed_page: 1,
            failed_page: 1,
            per_page: 10,
        })
        .await
        .expect("redis dashboard snapshot");
    assert_eq!(snapshot.enqueued.records[0].id, records.enqueued.id);
    assert_eq!(
        snapshot.enqueued.records[0].correlation_id.as_deref(),
        Some("req-redis")
    );
    assert_eq!(snapshot.running.records[0].id, records.running.id);
    assert_eq!(snapshot.completed.records[0].id, records.completed.id);
    assert_eq!(snapshot.failed.total, 2);

    backend
        .cancel(&records.enqueued.id.as_str().into())
        .await
        .expect("enqueued redis job should be cancelable");
    backend
        .retry(&records.failed_retry.id.as_str().into())
        .await
        .expect("failed redis job should be retryable");
    backend
        .discard(&records.failed_discard.id.as_str().into())
        .await
        .expect("failed redis job should be discardable");

    let queue_len: usize = connection.llen(&worker_config.queue_key).await.unwrap();
    let dead_len: usize = connection.llen(&worker_config.dead_key).await.unwrap();
    assert_eq!(queue_len, 1, "retry should enqueue a replacement job");
    assert_eq!(dead_len, 0, "retry and discard should clear failed jobs");
}

#[cfg(feature = "redis")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker (testcontainers)"]
async fn redis_claim_drains_higher_priority_queue_first() {
    let (_container, client) = redis_test_client().await;
    let prefix = "autumn:test:prio";
    let worker_config = redis_test_worker_config(prefix, "worker-prio", 30_000);
    let mut connection = new_redis_connection_manager(&client, "test prio").unwrap();
    let producer = RedisClient {
        connection: connection.clone(),
        key_prefix: prefix.to_string(),
        delayed_key: worker_config.delayed_key.clone(),
        record_prefix: worker_config.record_prefix.clone(),
        unique_prefix: worker_config.unique_prefix.clone(),
        clock: std::sync::Arc::new(crate::time::SystemClock),
    };

    // Low enqueued first, then critical.
    producer
        .enqueue(
            "low-1".to_string(),
            "bulk",
            "low",
            serde_json::json!({}),
            5,
            1,
            None,
            &ResolvedJobConstraints::default(),
        )
        .await
        .expect("enqueue low");
    producer
        .enqueue(
            "crit-1".to_string(),
            "urgent",
            "critical",
            serde_json::json!({}),
            5,
            1,
            None,
            &ResolvedJobConstraints::default(),
        )
        .await
        .expect("enqueue critical");

    // Strict priority: critical's queue key is attempted first.
    let order_keys = vec![
        redis_queue_key(prefix, "critical"),
        redis_queue_key(prefix, "default"),
        redis_queue_key(prefix, "low"),
    ];
    let first = claim_next_redis_job(&mut connection, &worker_config, &order_keys)
        .await
        .unwrap()
        .expect("first claim");
    assert_eq!(first.id, "crit-1");
    assert_eq!(first.queue, "critical");
    let second = claim_next_redis_job(&mut connection, &worker_config, &order_keys)
        .await
        .unwrap()
        .expect("second claim");
    assert_eq!(second.id, "low-1");
    assert_eq!(second.queue, "low");
}

#[cfg(feature = "redis")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker (testcontainers)"]
async fn redis_claim_ack_deletes_record_only_after_success() {
    use redis::AsyncCommands as _;

    REDIS_HANDLER_CALLS.store(0, Ordering::SeqCst);
    let (_container, client) = redis_test_client().await;
    let worker_config = redis_test_worker_config("autumn:test:ack", "worker-a", 30_000);
    redis_enqueue_test_job(&client, &worker_config, 2).await;

    let mut connection = new_redis_connection_manager(&client, "test redis worker").unwrap();
    let record = claim_next_redis_job(
        &mut connection,
        &worker_config,
        std::slice::from_ref(&worker_config.queue_key),
    )
    .await
    .unwrap()
    .expect("job should be claimed");
    let record_key = redis_record_key(&worker_config.record_prefix, &record.id);
    let processing_count: usize = connection
        .zcard(&worker_config.processing_key)
        .await
        .unwrap();
    assert_eq!(processing_count, 1);

    let state = AppState::for_test().with_profile("dev");
    let job_admin = JobAdminMemoryBackend::new_for_test(32);
    state.job_registry().register("send_email");
    state.job_registry().record_enqueue("send_email");
    process_redis_job_record(
        &mut connection,
        record,
        tokio::time::Instant::now(),
        &redis_jobs_by_name(redis_counting_success_handler, 2),
        &state,
        &job_admin,
        &worker_config,
    )
    .await;

    let exists: bool = connection.exists(record_key).await.unwrap();
    let processing_count: usize = connection
        .zcard(&worker_config.processing_key)
        .await
        .unwrap();
    let dead_count: usize = connection.llen(&worker_config.dead_key).await.unwrap();
    assert!(!exists, "successful ack should delete the durable record");
    assert_eq!(processing_count, 0);
    assert_eq!(dead_count, 0);
    assert_eq!(REDIS_HANDLER_CALLS.load(Ordering::SeqCst), 1);
    let status = state.job_registry().snapshot()["send_email"].clone();
    assert_eq!(status.queued, 0);
    assert_eq!(status.in_flight, 0);
    assert_eq!(status.total_successes, 1);
}

#[cfg(feature = "redis")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker (testcontainers)"]
async fn redis_failure_retries_with_backoff_then_dead_letters() {
    use redis::AsyncCommands as _;

    REDIS_HANDLER_CALLS.store(0, Ordering::SeqCst);
    let (_container, client) = redis_test_client().await;
    let worker_config = redis_test_worker_config("autumn:test:retry", "worker-a", 30_000);
    redis_enqueue_test_job(&client, &worker_config, 2).await;

    let mut connection = new_redis_connection_manager(&client, "test redis worker").unwrap();
    let state = AppState::for_test().with_profile("dev");
    let job_admin = JobAdminMemoryBackend::new_for_test(32);
    state.job_registry().register("send_email");
    state.job_registry().record_enqueue("send_email");
    let jobs = redis_jobs_by_name(redis_counting_failure_handler, 2);

    let first = claim_next_redis_job(
        &mut connection,
        &worker_config,
        std::slice::from_ref(&worker_config.queue_key),
    )
    .await
    .unwrap()
    .expect("first attempt should be claimed");
    process_redis_job_record(
        &mut connection,
        first,
        tokio::time::Instant::now(),
        &jobs,
        &state,
        &job_admin,
        &worker_config,
    )
    .await;
    let delayed_count: usize = connection.zcard(&worker_config.delayed_key).await.unwrap();
    let processing_count: usize = connection
        .zcard(&worker_config.processing_key)
        .await
        .unwrap();
    assert_eq!(delayed_count, 1);
    assert_eq!(processing_count, 0);

    tokio::time::sleep(Duration::from_millis(5)).await;
    promote_due_redis_retries(&mut connection, &worker_config, &state, &job_admin)
        .await
        .unwrap();
    let queued_count: usize = connection.llen(&worker_config.queue_key).await.unwrap();
    assert_eq!(queued_count, 1);

    let second = claim_next_redis_job(
        &mut connection,
        &worker_config,
        std::slice::from_ref(&worker_config.queue_key),
    )
    .await
    .unwrap()
    .expect("retry attempt should be claimed");
    assert_eq!(second.attempt, 2);
    process_redis_job_record(
        &mut connection,
        second,
        tokio::time::Instant::now(),
        &jobs,
        &state,
        &job_admin,
        &worker_config,
    )
    .await;

    let dead_count: usize = connection.llen(&worker_config.dead_key).await.unwrap();
    let delayed_count: usize = connection.zcard(&worker_config.delayed_key).await.unwrap();
    assert_eq!(dead_count, 1);
    assert_eq!(delayed_count, 0);
    assert_eq!(REDIS_HANDLER_CALLS.load(Ordering::SeqCst), 2);
    let status = state.job_registry().snapshot()["send_email"].clone();
    assert_eq!(status.in_flight, 0);
    assert_eq!(status.total_failures, 1);
    assert_eq!(status.dead_letters, 1);
}

#[cfg(feature = "redis")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker (testcontainers)"]
async fn redis_panicking_handler_dead_letters_without_retry() {
    use redis::AsyncCommands as _;

    let (_container, client) = redis_test_client().await;
    let worker_config = redis_test_worker_config("autumn:test:panic", "worker-a", 30_000);
    redis_enqueue_test_job(&client, &worker_config, 3).await;

    let mut connection = new_redis_connection_manager(&client, "test redis worker").unwrap();
    let state = AppState::for_test().with_profile("dev");
    let job_admin = JobAdminMemoryBackend::new_for_test(32);
    state.job_registry().register("send_email");
    state.job_registry().record_enqueue("send_email");

    let record = claim_next_redis_job(
        &mut connection,
        &worker_config,
        std::slice::from_ref(&worker_config.queue_key),
    )
    .await
    .unwrap()
    .expect("panicking job should be claimed");
    process_redis_job_record(
        &mut connection,
        record,
        tokio::time::Instant::now(),
        &redis_jobs_by_name(panicking_handler, 3),
        &state,
        &job_admin,
        &worker_config,
    )
    .await;

    let queued_count: usize = connection.llen(&worker_config.queue_key).await.unwrap();
    let delayed_count: usize = connection.zcard(&worker_config.delayed_key).await.unwrap();
    let processing_count: usize = connection
        .zcard(&worker_config.processing_key)
        .await
        .unwrap();
    let dead_count: usize = connection.llen(&worker_config.dead_key).await.unwrap();
    assert_eq!(queued_count, 0);
    assert_eq!(delayed_count, 0);
    assert_eq!(processing_count, 0);
    assert_eq!(dead_count, 1);

    let status = state.job_registry().snapshot()["send_email"].clone();
    assert_eq!(status.in_flight, 0);
    assert_eq!(status.total_failures, 1);
    assert_eq!(status.dead_letters, 1);
}

/// Entropy whose draws are all 0, so every jittered retry delay is 0 ms.
/// IDs still come from the OS.
#[cfg(feature = "redis")]
#[derive(Debug)]
struct ZeroBackoffEntropy;

#[cfg(feature = "redis")]
impl crate::entropy::Entropy for ZeroBackoffEntropy {
    fn next_u64(&self) -> u64 {
        0
    }
    fn fill_bytes(&self, dest: &mut [u8]) {
        crate::entropy::OsEntropy.fill_bytes(dest);
    }
}

#[cfg(feature = "redis")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker (testcontainers)"]
async fn redis_stale_claim_recovery_requeues_for_another_worker() {
    use redis::AsyncCommands as _;

    let (_container, client) = redis_test_client().await;
    let worker_a = redis_test_worker_config("autumn:test:stale", "worker-a", 1);
    let worker_b = redis_test_worker_config("autumn:test:stale", "worker-b", 1);
    redis_enqueue_test_job(&client, &worker_a, 3).await;

    let mut connection = new_redis_connection_manager(&client, "test redis worker").unwrap();
    let claimed = claim_next_redis_job(
        &mut connection,
        &worker_a,
        std::slice::from_ref(&worker_a.queue_key),
    )
    .await
    .unwrap()
    .expect("first worker should claim the job");
    assert_eq!(claimed.claimed_by.as_deref(), Some("worker-a"));
    assert_eq!(claimed.attempt, 1);

    tokio::time::sleep(Duration::from_millis(5)).await;
    // A recovered claim waits a jittered delay (issue #3054). A draw of 0
    // makes that delay 0 ms, so the job goes straight back to the queue.
    let state = AppState::for_test()
        .with_profile("dev")
        .with_entropy(Arc::new(ZeroBackoffEntropy));
    let job_admin = JobAdminMemoryBackend::new_for_test(32);
    state.job_registry().register("send_email");
    recover_stale_redis_jobs(&mut connection, &worker_b, &state, &job_admin)
        .await
        .unwrap();

    let queued_count: usize = connection.llen(&worker_b.queue_key).await.unwrap();
    assert_eq!(queued_count, 1);
    let reclaimed = claim_next_redis_job(
        &mut connection,
        &worker_b,
        std::slice::from_ref(&worker_b.queue_key),
    )
    .await
    .unwrap()
    .expect("second worker should reclaim stale job");
    assert_eq!(reclaimed.claimed_by.as_deref(), Some("worker-b"));
    assert_eq!(reclaimed.attempt, 2);
    assert!(
        reclaimed
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("visibility timeout expired"))
    );
}

#[cfg(feature = "redis")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker (testcontainers)"]
async fn redis_stale_terminal_failure_keeps_retry_discard_metadata() {
    use redis::AsyncCommands as _;

    let (_container, client) = redis_test_client().await;
    let worker_a = redis_test_worker_config("autumn:test:stale-dead", "worker-a", 1);
    let worker_b = redis_test_worker_config("autumn:test:stale-dead", "worker-b", 1);
    redis_enqueue_test_job(&client, &worker_a, 1).await;

    let mut connection = new_redis_connection_manager(&client, "test redis worker").unwrap();
    let claimed = claim_next_redis_job(
        &mut connection,
        &worker_a,
        std::slice::from_ref(&worker_a.queue_key),
    )
    .await
    .unwrap()
    .expect("first worker should claim the final attempt");
    assert_eq!(claimed.claimed_by.as_deref(), Some("worker-a"));
    assert_eq!(claimed.attempt, 1);
    let failed_id = claimed.id.clone();

    tokio::time::sleep(Duration::from_millis(5)).await;
    let state = AppState::for_test().with_profile("dev");
    let job_admin = JobAdminMemoryBackend::new_for_test(32);
    state.job_registry().register("send_email");
    recover_stale_redis_jobs(&mut connection, &worker_b, &state, &job_admin)
        .await
        .unwrap();

    let dead_record_key = format!("{}{}", worker_b.dead_record_prefix, failed_id);
    let dead_record: Option<String> = connection.get(&dead_record_key).await.unwrap();
    assert!(
        dead_record.is_some(),
        "stale terminal failures need per-id metadata for admin actions"
    );
    let dead_count: usize = connection.llen(&worker_b.dead_key).await.unwrap();
    assert_eq!(dead_count, 1);

    let backend = redis_admin_test_backend(&client, &worker_b);
    backend
        .retry(&failed_id.as_str().into())
        .await
        .expect("stale terminal failure should be retryable from the dashboard");

    let queued_count: usize = connection.llen(&worker_b.queue_key).await.unwrap();
    let dead_count: usize = connection.llen(&worker_b.dead_key).await.unwrap();
    let dead_record_exists: bool = connection.exists(&dead_record_key).await.unwrap();
    assert_eq!(queued_count, 1);
    assert_eq!(dead_count, 0);
    assert!(!dead_record_exists);
}

/// Enqueue, claim and fail `count` single-attempt jobs one at a time.
/// Returns the job ids, oldest dead letter first.
#[cfg(feature = "redis")]
async fn redis_dead_letter_test_jobs(
    client: &redis::Client,
    worker_config: &RedisWorkerConfig,
    state: &AppState,
    count: usize,
) -> Vec<String> {
    let mut connection = new_redis_connection_manager(client, "test redis worker").unwrap();
    let job_admin = JobAdminMemoryBackend::new_for_test(32);
    let jobs = redis_jobs_by_name(always_fail_handler, 1);
    state.job_registry().register("send_email");
    let mut ids = Vec::with_capacity(count);
    for _ in 0..count {
        redis_enqueue_test_job(client, worker_config, 1).await;
        let record = claim_next_redis_job(
            &mut connection,
            worker_config,
            std::slice::from_ref(&worker_config.queue_key),
        )
        .await
        .unwrap()
        .expect("the single-attempt job should be claimed");
        ids.push(record.id.clone());
        process_redis_job_record(
            &mut connection,
            record,
            tokio::time::Instant::now(),
            &jobs,
            state,
            &job_admin,
            worker_config,
        )
        .await;
    }
    ids
}

/// Ids held by the dead-letter list, newest first.
#[cfg(feature = "redis")]
async fn redis_dead_letter_ids(
    connection: &mut redis::aio::ConnectionManager,
    worker_config: &RedisWorkerConfig,
) -> Vec<String> {
    use redis::AsyncCommands as _;

    let bodies: Vec<String> = connection
        .lrange(&worker_config.dead_key, 0, -1)
        .await
        .unwrap();
    bodies
        .iter()
        .map(|body| serde_json::from_str::<RedisJobRecord>(body).unwrap().id)
        .collect()
}

/// Issue #3055 AC1: dead-lettering `limit + N` jobs keeps the newest
/// `limit`, deletes the metadata of the `N` oldest, warns, and counts.
#[cfg(feature = "redis")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker (testcontainers)"]
async fn redis_dead_letter_limit_trims_beyond_limit_with_warning_and_metric() {
    use redis::AsyncCommands as _;
    use tracing_subscriber::layer::SubscriberExt as _;

    let logs =
        crate::log::capture::LogBuffer::new(64, crate::log::filter::ParameterFilter::default());
    let subscriber = tracing_subscriber::registry()
        .with(crate::log::capture::LogCaptureLayer::new(logs.clone()));
    let _guard = tracing::dispatcher::set_default(&tracing::Dispatch::new(subscriber));

    let (_container, client) = redis_test_client().await;
    let mut worker_config = redis_test_worker_config("autumn:test:dead-limit", "worker-a", 30_000);
    worker_config.dead_letter_limit = 3;
    let state = AppState::for_test().with_profile("dev");

    let ids = redis_dead_letter_test_jobs(&client, &worker_config, &state, 5).await;

    let mut connection = new_redis_connection_manager(&client, "test redis check").unwrap();
    let kept = redis_dead_letter_ids(&mut connection, &worker_config).await;
    let newest: Vec<String> = ids.iter().rev().take(3).cloned().collect();
    assert_eq!(kept, newest, "the newest `limit` dead letters stay");
    for (index, id) in ids.iter().enumerate() {
        let key = format!("{}{id}", worker_config.dead_record_prefix);
        let exists: bool = connection.exists(&key).await.unwrap();
        assert_eq!(exists, index >= 2, "dead-record metadata for job {index}");
    }

    assert_eq!(state.job_registry().dead_letter_trimmed_total(), 2);
    assert_eq!(
        state.job_registry().snapshot()["send_email"].dead_letters,
        5
    );
    let warns: Vec<_> = logs
        .snapshot(Some(tracing::Level::WARN), None)
        .into_iter()
        .filter(|entry| entry.fields.get("dead_letter_limit").is_some())
        .collect();
    assert_eq!(warns.len(), 2, "one warning per trim: {warns:?}");
    for warn in &warns {
        assert_eq!(warn.fields["trimmed"], serde_json::json!(1));
        assert_eq!(warn.fields["dead_letter_limit"], serde_json::json!(3));
    }
}

/// Issue #3055 AC2: `dead_letter_limit = 0` never trims, even past the
/// old hard-coded cap of 1,000.
#[cfg(feature = "redis")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker (testcontainers)"]
async fn redis_dead_letter_limit_zero_never_trims() {
    use redis::AsyncCommands as _;

    let (_container, client) = redis_test_client().await;
    // A short timeout lets the stale-recovery step below reclaim a claim.
    let mut worker_config = redis_test_worker_config("autumn:test:dead-unbounded", "worker-a", 1);
    worker_config.dead_letter_limit = 0;
    let state = AppState::for_test().with_profile("dev");
    let mut connection = new_redis_connection_manager(&client, "test redis seed").unwrap();

    // Seed a full default history of dead letters, each with its metadata.
    let seeded = DEFAULT_JOB_ADMIN_HISTORY_LIMIT;
    let mut pipe = redis::pipe();
    for index in 0..seeded {
        let id = format!("seeded-{index}");
        let body = serde_json::json!({ "id": id, "name": "send_email" }).to_string();
        pipe.lpush(&worker_config.dead_key, &body).ignore();
        pipe.set(format!("{}{id}", worker_config.dead_record_prefix), &body)
            .ignore();
    }
    pipe.query_async::<()>(&mut connection).await.unwrap();

    let ids = redis_dead_letter_test_jobs(&client, &worker_config, &state, 5).await;

    // The stale-recovery script must not trim either.
    redis_enqueue_test_job(&client, &worker_config, 1).await;
    let reclaimed = claim_next_redis_job(
        &mut connection,
        &worker_config,
        std::slice::from_ref(&worker_config.queue_key),
    )
    .await
    .unwrap()
    .expect("the final attempt should be claimed");
    tokio::time::sleep(Duration::from_millis(5)).await;
    let job_admin = JobAdminMemoryBackend::new_for_test(32);
    recover_stale_redis_jobs(&mut connection, &worker_config, &state, &job_admin)
        .await
        .unwrap();

    let dead_len: usize = connection.llen(&worker_config.dead_key).await.unwrap();
    assert_eq!(dead_len, seeded + 6);
    let stale_key = format!("{}{}", worker_config.dead_record_prefix, reclaimed.id);
    let stale_kept: bool = connection.exists(&stale_key).await.unwrap();
    assert!(stale_kept, "the stale dead letter keeps its metadata");
    let oldest_key = format!("{}seeded-0", worker_config.dead_record_prefix);
    let oldest_kept: bool = connection.exists(&oldest_key).await.unwrap();
    assert!(oldest_kept, "the oldest dead record keeps its metadata");
    for id in &ids {
        let key = format!("{}{id}", worker_config.dead_record_prefix);
        let exists: bool = connection.exists(&key).await.unwrap();
        assert!(exists, "dead-record metadata for {id}");
    }
    assert_eq!(state.job_registry().dead_letter_trimmed_total(), 0);
}

/// Issue #3055: one dead letter trims at most one batch. A backlog (for
/// example after `0` changes to a finite limit) shrinks over several
/// dead letters, so one script call never blocks Redis for long.
#[cfg(feature = "redis")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker (testcontainers)"]
async fn redis_dead_letter_limit_trims_a_bounded_batch_per_dead_letter() {
    use redis::AsyncCommands as _;

    let (_container, client) = redis_test_client().await;
    let mut worker_config = redis_test_worker_config("autumn:test:dead-batch", "worker-a", 30_000);
    worker_config.dead_letter_limit = 10;
    let state = AppState::for_test().with_profile("dev");
    let mut connection = new_redis_connection_manager(&client, "test redis seed").unwrap();

    let batch = REDIS_DEAD_LETTER_TRIM_BATCH;
    let seeded = batch + 500;
    let mut pipe = redis::pipe();
    for index in 0..seeded {
        let id = format!("seeded-{index}");
        let body = serde_json::json!({ "id": id, "name": "send_email" }).to_string();
        pipe.lpush(&worker_config.dead_key, &body).ignore();
        pipe.set(format!("{}{id}", worker_config.dead_record_prefix), &body)
            .ignore();
    }
    pipe.query_async::<()>(&mut connection).await.unwrap();

    redis_dead_letter_test_jobs(&client, &worker_config, &state, 1).await;
    let dead_len: usize = connection.llen(&worker_config.dead_key).await.unwrap();
    assert_eq!(
        dead_len,
        seeded + 1 - batch,
        "the first trim removes one batch"
    );
    let trimmed = u64::try_from(batch).unwrap();
    assert_eq!(state.job_registry().dead_letter_trimmed_total(), trimmed);
    for (index, kept) in [(0, false), (batch - 1, false), (batch, true)] {
        let key = format!("{}seeded-{index}", worker_config.dead_record_prefix);
        let exists: bool = connection.exists(&key).await.unwrap();
        assert_eq!(exists, kept, "metadata of seeded-{index}");
    }

    redis_dead_letter_test_jobs(&client, &worker_config, &state, 1).await;
    let dead_len: usize = connection.llen(&worker_config.dead_key).await.unwrap();
    assert_eq!(
        dead_len, 10,
        "the next trim removes the rest of the backlog"
    );
    assert_eq!(
        state.job_registry().dead_letter_trimmed_total(),
        u64::try_from(seeded + 2 - 10).unwrap()
    );
}

/// Issue #3055: stale-claim recovery obeys the same limit and counter.
#[cfg(feature = "redis")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker (testcontainers)"]
async fn redis_dead_letter_limit_applies_to_stale_recovery() {
    use redis::AsyncCommands as _;

    let (_container, client) = redis_test_client().await;
    let worker_a = redis_test_worker_config("autumn:test:dead-stale", "worker-a", 1);
    // Recovery uses the timeout of the worker that recovers, so keep it short.
    let mut worker_b = redis_test_worker_config("autumn:test:dead-stale", "worker-b", 1);
    worker_b.dead_letter_limit = 1;
    let state = AppState::for_test().with_profile("dev");

    // One dead letter already fills the list.
    let first = redis_dead_letter_test_jobs(&client, &worker_b, &state, 1).await;

    redis_enqueue_test_job(&client, &worker_a, 1).await;
    let mut connection = new_redis_connection_manager(&client, "test redis worker").unwrap();
    let claimed = claim_next_redis_job(
        &mut connection,
        &worker_a,
        std::slice::from_ref(&worker_a.queue_key),
    )
    .await
    .unwrap()
    .expect("the final attempt should be claimed");
    tokio::time::sleep(Duration::from_millis(5)).await;
    let job_admin = JobAdminMemoryBackend::new_for_test(32);
    recover_stale_redis_jobs(&mut connection, &worker_b, &state, &job_admin)
        .await
        .unwrap();

    let kept = redis_dead_letter_ids(&mut connection, &worker_b).await;
    assert_eq!(kept, vec![claimed.id.clone()]);
    let trimmed_key = format!("{}{}", worker_b.dead_record_prefix, first[0]);
    let trimmed_exists: bool = connection.exists(&trimmed_key).await.unwrap();
    assert!(!trimmed_exists, "the trimmed record loses its metadata");
    assert_eq!(state.job_registry().dead_letter_trimmed_total(), 1);
}

#[cfg(feature = "redis")]
#[test]
fn redis_release_unique_on_settle_applies_to_terminal_non_ttl_only() {
    let mut record = redis_test_record(1, 3);
    record.unique_key = Some("k".to_string());
    record.unique_window = Some("running".to_string());
    assert!(redis_release_unique_on_settle(&record, "success"));
    assert!(redis_release_unique_on_settle(&record, "dead"));
    assert!(!redis_release_unique_on_settle(&record, "retry"));

    record.unique_window = Some("ttl".to_string());
    assert!(
        !redis_release_unique_on_settle(&record, "success"),
        "TTL-window locks expire by time, never by settle"
    );

    record.unique_key = None;
    record.unique_window = None;
    assert!(!redis_release_unique_on_settle(&record, "success"));
}

#[cfg(feature = "redis")]
#[test]
fn redis_unique_lock_ttl_uses_window_ttl_or_crash_backstop() {
    assert_eq!(
        redis_unique_lock_ttl_ms(Some(JobUniquenessWindow::TtlMs(5_000))),
        5_000
    );
    assert_eq!(
        redis_unique_lock_ttl_ms(Some(JobUniquenessWindow::TtlMs(u64::MAX))),
        REDIS_MAX_UNIQUE_WINDOW_MS,
        "capped so SET PX accepts it"
    );
    assert_eq!(
        redis_unique_lock_ttl_ms(Some(JobUniquenessWindow::Running)),
        REDIS_UNIQUE_LOCK_TTL_BACKSTOP_MS
    );
    assert_eq!(
        redis_unique_lock_ttl_ms(None),
        REDIS_UNIQUE_LOCK_TTL_BACKSTOP_MS
    );
}

#[cfg(feature = "redis")]
#[test]
fn redis_running_lock_ttl_outlives_the_claim() {
    assert_eq!(
        redis_running_lock_ttl_ms(30_000),
        REDIS_UNIQUE_LOCK_TTL_BACKSTOP_MS
    );
    let four_days = 4 * 86_400_000;
    assert_eq!(redis_running_lock_ttl_ms(four_days), 2 * four_days);
    assert_eq!(
        redis_running_lock_ttl_ms(u64::MAX),
        10 * 365 * 86_400_000,
        "capped so PEXPIRE accepts it"
    );
}

#[cfg(feature = "redis")]
#[test]
fn redis_delayed_unique_lock_ttl_extends_for_long_delays() {
    // Helper mirroring the exact formula in RedisClient::enqueue so we
    // can test it without a live Redis connection.
    fn compute_lock_ttl(window: Option<JobUniquenessWindow>, due_at_ms: Option<u64>) -> u64 {
        let base = redis_unique_lock_ttl_ms(window);
        match due_at_ms {
            Some(due_ms) if !matches!(window, Some(JobUniquenessWindow::TtlMs(_))) => {
                let delay_ms = due_ms.saturating_sub(now_unix_ms(&crate::time::SystemClock));
                delay_ms
                    .saturating_add(REDIS_UNIQUE_LOCK_TTL_BACKSTOP_MS)
                    .max(base)
            }
            _ => base,
        }
    }

    let two_days_ms: u64 = 2 * 24 * 60 * 60 * 1_000;
    let due_ms = now_unix_ms(&crate::time::SystemClock) + two_days_ms;

    // Non-TTL window + long delay: lock must outlast the 24h backstop.
    let ttl_running = compute_lock_ttl(Some(JobUniquenessWindow::Running), Some(due_ms));
    assert!(
        ttl_running >= two_days_ms,
        "Running-window lock {ttl_running}ms must cover the 2-day delay"
    );

    // TTL-window: lock must stay at the user-specified value regardless.
    let user_ttl_ms: u64 = 3_600_000; // 1h
    let ttl_explicit =
        compute_lock_ttl(Some(JobUniquenessWindow::TtlMs(user_ttl_ms)), Some(due_ms));
    assert_eq!(
        ttl_explicit, user_ttl_ms,
        "TtlMs-window lock must not be extended for delayed jobs"
    );

    // No delay: lock stays at the 24h backstop.
    let ttl_immediate = compute_lock_ttl(Some(JobUniquenessWindow::Running), None);
    assert_eq!(ttl_immediate, REDIS_UNIQUE_LOCK_TTL_BACKSTOP_MS);
}

#[cfg(feature = "redis")]
#[test]
fn redis_record_without_constraint_fields_deserializes_as_none() {
    // Records written by pre-#829 producers have none of the new fields.
    let legacy = r#"{"id":"a","name":"send_email","payload":{},"attempt":1,
            "max_attempts":3,"initial_backoff_ms":10}"#;
    let record: RedisJobRecord = serde_json::from_str(legacy).unwrap();
    assert!(record.unique_key.is_none());
    assert!(record.unique_window.is_none());
    assert!(record.concurrency_key.is_none());
    assert!(record.concurrency_limit.is_none());

    // And None fields stay absent on the wire so Lua sees nil, not null.
    let encoded = encode_redis_record(&record).unwrap();
    assert!(!encoded.contains("unique_key"));
    assert!(!encoded.contains("concurrency_limit"));
}

#[cfg(feature = "redis")]
#[test]
fn redis_admin_retry_conflict_code_maps_to_actionable_error() {
    let error = redis_admin_operation_result(-3, "job-1", "retry failed job").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("an equivalent unique job is already pending or running"),
        "{error}"
    );
}

#[cfg(feature = "redis")]
#[test]
fn redis_admin_scheduled_cancel_code_is_success() {
    // The cancel script returns 2 for a job removed from the delayed zset and 1 for a ready
    // or blocked job. Both are successful cancels; rejecting 2 would surface a spurious 500.
    assert!(
        redis_admin_operation_result(2, "job-1", "cancel enqueued job").is_ok(),
        "a scheduled-job cancel (code 2) must be treated as success"
    );
    assert!(
        redis_admin_operation_result(1, "job-1", "cancel enqueued job").is_ok(),
        "a ready-job cancel (code 1) must be treated as success"
    );
}

#[cfg(feature = "redis")]
#[test]
fn redis_page_spans_walk_sources_in_order() {
    // One logical list: queue A (3 ids), queue B (2), blocked zset (2).
    let lens = [3_u64, 2, 2];

    // Page 1 of 4 takes all of A and the first id of B.
    assert_eq!(redis_page_spans(&lens, 0, 4), vec![(0, 0, 3), (1, 0, 1)]);

    // Page 2 starts inside B and spills into the blocked zset, so a parked
    // job is reachable by paging instead of being cut off (#1186).
    assert_eq!(redis_page_spans(&lens, 4, 4), vec![(1, 1, 1), (2, 0, 2)]);

    // A page past the end reads nothing.
    assert!(redis_page_spans(&lens, 7, 4).is_empty());
}

#[cfg(feature = "redis")]
#[test]
fn redis_page_spans_skip_empty_sources() {
    // Empty queues must consume no offset and issue no range read.
    let lens = [0_u64, 0, 5];
    assert_eq!(redis_page_spans(&lens, 0, 2), vec![(2, 0, 2)]);
    assert_eq!(redis_page_spans(&lens, 4, 2), vec![(2, 4, 1)]);

    // A zero-width page reads nothing.
    assert!(redis_page_spans(&lens, 0, 0).is_empty());
}

#[cfg(feature = "redis")]
#[test]
fn redis_requeue_unique_action_matches_window() {
    let mut record = redis_test_record(1, 3);
    assert_eq!(redis_requeue_unique_action(&record), "");

    record.unique_key = Some("k".to_string());
    record.unique_window = Some("pending".to_string());
    assert_eq!(redis_requeue_unique_action(&record), "pending");

    record.unique_window = Some("running".to_string());
    assert_eq!(redis_requeue_unique_action(&record), "running");

    // TTL locks expire by time; requeues neither re-acquire nor refresh.
    record.unique_window = Some("ttl".to_string());
    assert_eq!(redis_requeue_unique_action(&record), "");
}

/// The claim gives a `running`-window unique lock the 24 h backstop TTL.
/// The heartbeat keeps a claim alive past that, so each renewal must
/// refresh the lock too, or an equal job could start alongside it.
#[cfg(feature = "redis")]
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn redis_claim_renewal_refreshes_the_running_window_lock() {
    let (_container, client) = redis_test_client().await;
    let worker_config = redis_test_worker_config("renew-lock", "worker-1", 30_000);
    let mut connection = new_redis_connection_manager(&client, "test redis worker").unwrap();
    let constraints = ResolvedJobConstraints {
        unique_key: Some("invoice-7".to_string()),
        unique_window: Some(JobUniquenessWindow::Running),
        concurrency_limit: None,
        concurrency_scope: None,
    };
    assert_eq!(
        redis_enqueue_with_constraints(&client, &worker_config, "r1", "send_invoice", &constraints)
            .await,
        EnqueueOutcome::Queued
    );
    let record = claim_next_redis_job(
        &mut connection,
        &worker_config,
        std::slice::from_ref(&worker_config.queue_key),
    )
    .await
    .unwrap()
    .expect("claimed");
    let lock_key = worker_config.unique_lock_key_for(&record);
    let record_key = redis_record_key(&worker_config.record_prefix, &record.id);
    let renew = |connection: &mut redis::aio::ConnectionManager, visibility_timeout_ms: u64| {
        let mut connection = connection.clone();
        let (processing_key, record_key, lock_key, record) = (
            worker_config.processing_key.clone(),
            record_key.clone(),
            lock_key.clone(),
            record.clone(),
        );
        async move {
            renew_redis_claim(
                &mut connection,
                &processing_key,
                &record_key,
                &lock_key,
                &record,
                visibility_timeout_ms,
            )
            .await
        }
    };
    let pttl = |connection: &mut redis::aio::ConnectionManager| {
        let mut connection = connection.clone();
        let lock_key = lock_key.clone();
        async move {
            redis::cmd("PTTL")
                .arg(&lock_key)
                .query_async::<i64>(&mut connection)
                .await
                .unwrap()
        }
    };

    // The job has run almost 24 h: its lock is about to expire.
    let _: () = redis::cmd("PEXPIRE")
        .arg(&lock_key)
        .arg(1_000)
        .query_async(&mut connection)
        .await
        .unwrap();
    assert!(matches!(
        renew(&mut connection, 30_000).await,
        LeaseRenewal::Renewed
    ));
    let ttl = pttl(&mut connection).await;
    assert!(
        ttl > 1_000,
        "the renewal must refresh the running-window lock; PTTL {ttl}"
    );

    // A visibility timeout past the 24 h backstop: the first renewal
    // comes after a third of it, so the lock must outlive the claim.
    let long_visibility_ms: u64 = 4 * 86_400_000;
    assert!(matches!(
        renew(&mut connection, long_visibility_ms).await,
        LeaseRenewal::Renewed
    ));
    let ttl = pttl(&mut connection).await;
    assert!(
        u64::try_from(ttl).unwrap_or(0) > long_visibility_ms,
        "the lock must outlive a long claim; PTTL {ttl}"
    );

    // A lock that another job holds now is not this claim's to extend.
    let _: () = redis::cmd("SET")
        .arg(&lock_key)
        .arg("someone-else")
        .arg("PX")
        .arg(1_000)
        .query_async(&mut connection)
        .await
        .unwrap();
    assert!(matches!(
        renew(&mut connection, 30_000).await,
        LeaseRenewal::Renewed
    ));
    let ttl = pttl(&mut connection).await;
    assert!(ttl <= 1_000, "another job's lock is left alone; PTTL {ttl}");
}

#[cfg(feature = "redis")]
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn redis_admin_cancel_releases_unique_lock_and_covers_blocked_jobs() {
    let (_container, client) = redis_test_client().await;
    let worker_config = redis_test_worker_config("cancel", "worker-1", 30_000);
    let mut connection = new_redis_connection_manager(&client, "test redis worker").unwrap();
    let admin = redis_admin_test_backend(&client, &worker_config);

    let constraints = ResolvedJobConstraints {
        unique_key: Some("invoice-9".to_string()),
        unique_window: Some(JobUniquenessWindow::Running),
        concurrency_limit: None,
        concurrency_scope: None,
    };
    assert_eq!(
        redis_enqueue_with_constraints(&client, &worker_config, "k1", "send_invoice", &constraints)
            .await,
        EnqueueOutcome::Queued
    );

    // Canceling the queued job must hand the unique lock back so the next
    // enqueue is accepted instead of coalescing against canceled work.
    admin.cancel_enqueued_redis("k1").await.unwrap();
    let lock: Option<String> = redis::cmd("GET")
        .arg(redis_unique_lock_key(
            &worker_config.unique_prefix,
            "send_invoice",
            "invoice-9",
        ))
        .query_async(&mut connection)
        .await
        .unwrap();
    assert!(lock.is_none(), "cancel must release the unique lock");
    assert_eq!(
        redis_enqueue_with_constraints(&client, &worker_config, "k2", "send_invoice", &constraints)
            .await,
        EnqueueOutcome::Queued
    );

    // A concurrency-parked job (in the blocked zset, not the queue list)
    // must be cancelable too.
    let limited = ResolvedJobConstraints {
        unique_key: None,
        unique_window: None,
        concurrency_limit: Some(1),
        concurrency_scope: None,
    };
    for id in ["b1", "b2"] {
        redis_enqueue_with_constraints(&client, &worker_config, id, "recalculate", &limited).await;
    }
    // Claim k2 out of the way first, then claim b1 so b2 parks.
    let mut parked_target = None;
    while let Some(record) = claim_next_redis_job(
        &mut connection,
        &worker_config,
        std::slice::from_ref(&worker_config.queue_key),
    )
    .await
    .unwrap()
    {
        if record.name == "recalculate" {
            parked_target = Some(record);
        }
    }
    let _running = parked_target.expect("one recalculate claimed");
    let parked: i64 = redis::cmd("ZCARD")
        .arg(&worker_config.blocked_key)
        .query_async(&mut connection)
        .await
        .unwrap();
    assert_eq!(parked, 1, "second recalculate should be parked");
    let parked_id: Vec<String> = redis::cmd("ZRANGE")
        .arg(&worker_config.blocked_key)
        .arg(0)
        .arg(-1)
        .query_async(&mut connection)
        .await
        .unwrap();
    admin
        .cancel_enqueued_redis(&parked_id[0])
        .await
        .expect("parked jobs must be cancelable");
}

/// #1186: a job parked in the blocked zset must stay listed on the
/// enqueued tab instead of blinking out of it every promotion cycle.
/// Issue #1720: a deferred job is parked, not claimed. It keeps its
/// attempt, the next job on the queue runs, and the admin page lists it
/// as enqueued, not as blocked on concurrency. Only the low-signal
/// promotion puts it back.
#[cfg(feature = "redis")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker (testcontainers)"]
async fn redis_admin_lists_a_cost_parked_job_as_enqueued() {
    use redis::AsyncCommands as _;

    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let (_container, client) = redis_test_client().await;
    let prefix = "autumn:test:cost-parked";
    let worker_config = redis_test_worker_config(prefix, "worker-c", 30_000);
    let mut connection = new_redis_connection_manager(&client, "test redis cost parked").unwrap();
    let admin = redis_admin_test_backend_with_queues(
        &client,
        &worker_config,
        vec![worker_config.queue_key.clone()],
    );
    let plain = ResolvedJobConstraints::default();
    redis_enqueue_with_constraints(&client, &worker_config, "c1", "rebuild_index", &plain).await;
    redis_enqueue_with_constraints(&client, &worker_config, "c2", "send_email", &plain).await;

    let deferred = vec!["rebuild_index".to_owned()];
    let claimed = claim_next_redis_job_except(
        &mut connection,
        &worker_config,
        std::slice::from_ref(&worker_config.queue_key),
        &deferred,
    )
    .await
    .unwrap()
    .expect("the job behind the deferred one is claimed");
    assert_eq!(claimed.id, "c2");

    let parked: Vec<(String, u64)> = connection
        .zrange_withscores(&worker_config.blocked_key, 0, -1)
        .await
        .unwrap();
    assert_eq!(parked.len(), 1, "{parked:?}");
    assert_eq!(parked[0].0, "c1");
    assert!(
        parked[0].1 >= REDIS_DEFERRED_SCORE_BASE,
        "parked above the timed band"
    );
    promote_due_blocked_redis_jobs(&mut connection, &worker_config)
        .await
        .unwrap();
    let queued: u64 = connection.llen(&worker_config.queue_key).await.unwrap();
    assert_eq!(queued, 0, "the timed promotion does not move it");
    let body: String = connection
        .get(redis_record_key(&worker_config.record_prefix, "c1"))
        .await
        .unwrap();
    let record: RedisJobRecord = serde_json::from_str(&body).unwrap();
    assert_eq!(record.attempt, 1, "a parked job keeps its attempt");
    assert!(record.claimed_by.is_none(), "a parked job is not claimed");

    let snapshot = admin
        .snapshot(JobAdminQuery::default())
        .await
        .expect("snapshot");
    let listed = snapshot
        .enqueued
        .records
        .iter()
        .find(|r| r.id == "c1")
        .expect("the parked job is listed as enqueued");
    assert!(!listed.blocked_on_concurrency);

    // The backlog gauges still count it as queued.
    let state = AppState::for_test().with_profile("dev");
    state.job_registry().register("rebuild_index");
    update_redis_queue_depth_gauges(
        &mut connection,
        prefix,
        &["default".to_owned()],
        &worker_config.delayed_key,
        &worker_config.record_prefix,
        &state,
    )
    .await
    .unwrap();
    assert_eq!(state.job_registry().snapshot()["rebuild_index"].queued, 1);
    assert_eq!(
        state.job_registry().snapshot()["rebuild_index"].blocked_on_concurrency,
        0
    );

    // The signal is low: the job goes back to its queue.
    promote_deferred_redis_jobs(&mut connection, &worker_config)
        .await
        .unwrap();
    let queued: Vec<String> = connection
        .lrange(&worker_config.queue_key, 0, -1)
        .await
        .unwrap();
    assert_eq!(queued, vec!["c1".to_owned()]);
}

#[cfg(feature = "redis")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker (testcontainers)"]
#[allow(clippy::too_many_lines)]
async fn redis_admin_enqueued_page_merges_concurrency_parked_jobs() {
    use redis::AsyncCommands as _;

    // `admin.cancel` settles the process-global tracking store, as the
    // sibling cancel/retry tests do.
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let (_container, client) = redis_test_client().await;
    let prefix = "autumn:test:parked";
    let worker_config = redis_test_worker_config(prefix, "worker-p", 30_000);
    let mut connection = new_redis_connection_manager(&client, "test redis parked").unwrap();
    // Two queues, highest priority first, so the page proves the merge
    // lands after *every* queue rather than after a single one.
    let critical_key = redis_queue_key(prefix, "critical");
    let admin = redis_admin_test_backend_with_queues(
        &client,
        &worker_config,
        vec![critical_key.clone(), worker_config.queue_key.clone()],
    );

    let limited = ResolvedJobConstraints {
        unique_key: None,
        unique_window: None,
        concurrency_limit: Some(1),
        concurrency_scope: None,
    };
    for id in ["p1", "p2", "p3"] {
        redis_enqueue_with_constraints(&client, &worker_config, id, "recalculate", &limited).await;
    }
    let queue_keys = std::slice::from_ref(&worker_config.queue_key);
    // The first claim takes the single slot; the second walks the rest of
    // the queue and parks both remaining jobs in the blocked zset.
    claim_next_redis_job(&mut connection, &worker_config, queue_keys)
        .await
        .unwrap()
        .expect("first job claimed");
    assert!(
        claim_next_redis_job(&mut connection, &worker_config, queue_keys)
            .await
            .unwrap()
            .is_none(),
        "the cap must park the rest instead of claiming them"
    );
    let queue_len: u64 = connection.llen(&worker_config.queue_key).await.unwrap();
    assert_eq!(queue_len, 0, "parked jobs leave the queue list");

    // One ready job per queue, so the merge has to page both before the
    // parked pair.
    redis_enqueue_with_constraints(
        &client,
        &worker_config,
        "ready",
        "send_email",
        &ResolvedJobConstraints::default(),
    )
    .await;
    let mut urgent = redis_test_record(1, 3);
    urgent.id = "urgent".to_string();
    urgent.queue = "critical".to_string();
    connection
        .set::<_, _, ()>(
            redis_record_key(&worker_config.record_prefix, &urgent.id),
            encode_redis_record(&urgent).unwrap(),
        )
        .await
        .unwrap();
    connection
        .lpush::<_, _, ()>(&critical_key, &urgent.id)
        .await
        .unwrap();

    let query = |page: u64, per_page: u64| JobAdminQuery {
        enqueued_page: page,
        scheduled_page: 1,
        running_page: 1,
        completed_page: 1,
        failed_page: 1,
        per_page,
    };
    let snapshot = admin.snapshot(query(1, 10)).await.expect("snapshot");
    assert_eq!(
        snapshot.enqueued.total, 4,
        "total is LLEN per queue + ZCARD blocked"
    );
    let ids: Vec<&str> = snapshot
        .enqueued
        .records
        .iter()
        .map(|r| r.id.as_str())
        .collect();
    assert_eq!(
        &ids[..2],
        &["urgent", "ready"],
        "queue ids page ahead of parked ids, highest-priority queue first: {ids:?}"
    );
    assert_eq!(ids.len(), 4);
    assert!(ids.contains(&"p2") && ids.contains(&"p3"), "{ids:?}");

    // Parked rows are annotated; the ready rows are not.
    for record in &snapshot.enqueued.records {
        assert_eq!(record.status, JobAdminStatus::Enqueued);
        assert_eq!(
            record.blocked_on_concurrency,
            record.id != "urgent" && record.id != "ready",
            "wrong concurrency annotation for {}",
            record.id
        );
    }

    // Paging spans the concatenation: page 3 of 1 lands on the zset.
    let page_three = admin.snapshot(query(3, 1)).await.expect("page three");
    assert_eq!(page_three.enqueued.total, 4);
    assert_eq!(page_three.enqueued.records.len(), 1);
    let parked = page_three.enqueued.records[0].clone();
    assert!(parked.id == "p2" || parked.id == "p3", "{}", parked.id);
    assert!(parked.blocked_on_concurrency);

    // A job caught mid-park is in a queue and the zset at once (the claim
    // script RPOPs before it ZADDs). It must render once, as queued.
    connection
        .lpush::<_, _, ()>(&worker_config.queue_key, parked.id.as_str())
        .await
        .unwrap();
    let racing = admin.snapshot(query(1, 10)).await.expect("racing snapshot");
    let racing_ids: Vec<&str> = racing
        .enqueued
        .records
        .iter()
        .map(|r| r.id.as_str())
        .collect();
    assert_eq!(
        racing_ids.iter().filter(|id| **id == parked.id).count(),
        1,
        "a job in both slices must be listed once: {racing_ids:?}"
    );
    assert!(
        !racing
            .enqueued
            .records
            .iter()
            .find(|r| r.id == parked.id)
            .expect("the racing row")
            .blocked_on_concurrency,
        "the queue occurrence wins, so the row is not marked parked"
    );
    connection
        .lrem::<_, _, ()>(&worker_config.queue_key, 0, parked.id.as_str())
        .await
        .unwrap();

    // A parked row's Cancel button still works.
    admin
        .cancel(&parked.id.as_str().into())
        .await
        .expect("parked jobs stay cancelable");
    let after = admin.snapshot(query(1, 10)).await.expect("snapshot after");
    assert_eq!(after.enqueued.total, 3);
}

#[cfg(feature = "redis")]
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn redis_admin_cancel_enqueued_settles_the_tracked_record() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let (_container, client) = redis_test_client().await;
    let worker_config = redis_test_worker_config("cancel-tracked", "worker-1", 30_000);
    let admin = redis_admin_test_backend(&client, &worker_config);

    let state = AppState::for_test().with_profile("dev");
    let store: Arc<dyn crate::job_tracking::JobTrackingStore> =
        Arc::new(crate::job_tracking::InMemoryJobTrackingStore::new(60));
    crate::job_tracking::install_tracking_store(&state, store.clone());
    let key = "cancel-tracked-key";
    store
        .create(key, crate::job_tracking::TrackedJobOwner::Anonymous)
        .await
        .unwrap();
    let payload = crate::job_tracking::wrap_tracked_payload(key, &serde_json::json!({}));

    let connection = new_redis_connection_manager(&client, "test redis producer").unwrap();
    let producer = RedisClient {
        connection,
        key_prefix: worker_config.key_prefix.clone(),
        delayed_key: worker_config.delayed_key.clone(),
        record_prefix: worker_config.record_prefix.clone(),
        unique_prefix: worker_config.unique_prefix.clone(),
        clock: std::sync::Arc::new(crate::time::SystemClock),
    };
    let constraints = ResolvedJobConstraints {
        unique_key: None,
        unique_window: None,
        concurrency_limit: None,
        concurrency_scope: None,
    };
    assert_eq!(
        producer
            .enqueue(
                "k-tracked".to_string(),
                "cancel_tracked",
                "default",
                payload,
                3,
                1,
                None,
                &constraints,
            )
            .await
            .unwrap(),
        EnqueueOutcome::Queued
    );

    // Cancelling an enqueued-but-not-yet-claimed job never reaches
    // run_job_handler.
    admin.cancel_enqueued_redis("k-tracked").await.unwrap();

    let record = store.get(key).await.unwrap().expect("record");
    assert_eq!(
        record.status,
        crate::job_tracking::TrackedJobStatus::Failed,
        "an operator-cancelled enqueued tracked job must settle its status record instead \
             of staying pending until TTL expiry"
    );

    clear_global_job_client();
}

#[cfg(feature = "redis")]
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn redis_admin_retry_resets_tracked_record_off_its_stale_terminal_status() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let (_container, client) = redis_test_client().await;
    let worker_config = redis_test_worker_config("retry-tracked", "worker-1", 30_000);
    let admin = redis_admin_test_backend(&client, &worker_config);
    let mut connection = new_redis_connection_manager(&client, "test redis setup").unwrap();

    let state = AppState::for_test().with_profile("dev");
    let store: Arc<dyn crate::job_tracking::JobTrackingStore> =
        Arc::new(crate::job_tracking::InMemoryJobTrackingStore::new(60));
    crate::job_tracking::install_tracking_store(&state, store.clone());
    let key = "retry-tracked-key";
    store
        .create(key, crate::job_tracking::TrackedJobOwner::Anonymous)
        .await
        .unwrap();
    // The original attempt settled the record terminally, as `run_job_handler` does on a
    // final-attempt failure.
    store
        .fail(key, "smtp refused recipient".to_string())
        .await
        .unwrap();
    let payload = crate::job_tracking::wrap_tracked_payload(key, &serde_json::json!({}));

    let now = now_unix_ms(&crate::time::SystemClock);
    let record = RedisJobRecord {
        id: "job-failed-tracked".to_string(),
        name: "send_email".to_string(),
        queue: "default".to_string(),
        payload,
        attempt: 1,
        max_attempts: 1,
        initial_backoff_ms: 250,
        enqueued_at_ms: Some(now),
        started_at_ms: Some(now),
        finished_at_ms: Some(now),
        claimed_by: Some("worker-1".to_string()),
        claimed_at_ms: Some(now),
        last_error: Some("smtp refused recipient".to_string()),
        unique_key: None,
        unique_window: None,
        concurrency_key: None,
        concurrency_limit: None,
        #[cfg(feature = "telemetry-otlp")]
        traceparent: None,
        #[cfg(feature = "telemetry-otlp")]
        tracestate: None,
    };
    redis_store_history_admin_record(&mut connection, &worker_config, &record, true).await;

    admin
        .retry(&record.id.as_str().into())
        .await
        .expect("failed redis job should be retryable");

    let tracked = store.get(key).await.unwrap().expect("record");
    assert_eq!(
        tracked.status,
        crate::job_tracking::TrackedJobStatus::Pending,
        "an operator retry must reset the tracked record off its stale terminal status so \
             the retried attempt's mark_running/set_progress calls surface instead of no-op'ing \
             against a still-Failed record"
    );

    clear_global_job_client();
}

#[cfg(feature = "redis")]
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn redis_dropped_pending_window_retry_settles_the_tracked_record_instead_of_leaving_it_stuck()
{
    REDIS_HANDLER_CALLS.store(0, Ordering::SeqCst);
    let (_container, client) = redis_test_client().await;
    let worker_config = redis_test_worker_config("dropped-pending", "worker-a", 30_000);
    let mut connection = new_redis_connection_manager(&client, "test redis worker").unwrap();

    let state = AppState::for_test().with_profile("dev");
    let store: Arc<dyn crate::job_tracking::JobTrackingStore> =
        Arc::new(crate::job_tracking::InMemoryJobTrackingStore::new(60));
    crate::job_tracking::install_tracking_store(&state, store.clone());
    let key = "dropped-pending-key";
    store
        .create(key, crate::job_tracking::TrackedJobOwner::Anonymous)
        .await
        .unwrap();
    let payload = crate::job_tracking::wrap_tracked_payload(key, &serde_json::json!({}));

    let job_admin = JobAdminMemoryBackend::new_for_test(32);
    state.job_registry().register("send_email");
    state.job_registry().record_enqueue("send_email");

    let producer = RedisClient {
        connection: new_redis_connection_manager(&client, "test redis producer").unwrap(),
        key_prefix: worker_config.key_prefix.clone(),
        delayed_key: worker_config.delayed_key.clone(),
        record_prefix: worker_config.record_prefix.clone(),
        unique_prefix: worker_config.unique_prefix.clone(),
        clock: std::sync::Arc::new(crate::time::SystemClock),
    };
    let constraints = ResolvedJobConstraints {
        unique_key: Some("dropped-pending-lock".to_string()),
        unique_window: Some(JobUniquenessWindow::Pending),
        concurrency_limit: None,
        concurrency_scope: None,
    };
    assert_eq!(
        producer
            .enqueue(
                "job-original".to_string(),
                "send_email",
                "default",
                payload,
                2,
                1,
                None,
                &constraints,
            )
            .await
            .unwrap(),
        EnqueueOutcome::Queued
    );

    let jobs = redis_jobs_by_name(redis_counting_failure_handler, 2);
    let claimed = claim_next_redis_job(
        &mut connection,
        &worker_config,
        std::slice::from_ref(&worker_config.queue_key),
    )
    .await
    .unwrap()
    .expect("original job should be claimed");

    // Claiming released the pending-window unique lock (see
    // claim_next_redis_job); a duplicate now takes it over before the
    // original's retry gets a chance to re-acquire it.
    assert_eq!(
        producer
            .enqueue(
                "job-duplicate".to_string(),
                "send_email",
                "default",
                serde_json::json!({}),
                2,
                1,
                None,
                &constraints,
            )
            .await
            .unwrap(),
        EnqueueOutcome::Queued,
        "the lock must be free for the duplicate to acquire it"
    );

    process_redis_job_record(
        &mut connection,
        claimed,
        tokio::time::Instant::now(),
        &jobs,
        &state,
        &job_admin,
        &worker_config,
    )
    .await;

    let tracked = store.get(key).await.unwrap().expect("record");
    assert_eq!(
        tracked.status,
        crate::job_tracking::TrackedJobStatus::Failed,
        "a tracked job whose retry was dropped because a duplicate already claimed the \
             pending-window unique lock must settle its status record instead of staying \
             pending/running until TTL expiry"
    );
    assert_eq!(
        tracked.error.as_deref(),
        Some("An equivalent job is already in progress.")
    );

    let status = state.job_registry().snapshot()["send_email"].clone();
    assert_eq!(
        status.total_deduplicated, 1,
        "the dropped retry must be recorded as deduplicated, not as a normal retry"
    );
}

#[cfg(feature = "redis")]
async fn redis_enqueue_with_constraints(
    client: &redis::Client,
    worker_config: &RedisWorkerConfig,
    id: &str,
    name: &str,
    constraints: &ResolvedJobConstraints,
) -> EnqueueOutcome {
    let connection = new_redis_connection_manager(client, "test redis producer").unwrap();
    let producer = RedisClient {
        connection,
        key_prefix: worker_config.key_prefix.clone(),
        delayed_key: worker_config.delayed_key.clone(),
        record_prefix: worker_config.record_prefix.clone(),
        unique_prefix: worker_config.unique_prefix.clone(),
        clock: std::sync::Arc::new(crate::time::SystemClock),
    };
    producer
        .enqueue(
            id.to_string(),
            name,
            "default",
            serde_json::json!({ "marker": id }),
            3,
            1,
            None,
            constraints,
        )
        .await
        .unwrap()
}

#[cfg(feature = "redis")]
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn redis_unique_enqueue_coalesces_burst_and_releases_on_success() {
    let (_container, client) = redis_test_client().await;
    let worker_config = redis_test_worker_config("uniq", "worker-1", 30_000);
    let mut connection = new_redis_connection_manager(&client, "test redis worker").unwrap();

    let constraints = ResolvedJobConstraints {
        unique_key: Some("invoice-7".to_string()),
        unique_window: Some(JobUniquenessWindow::Running),
        concurrency_limit: None,
        concurrency_scope: None,
    };
    let first =
        redis_enqueue_with_constraints(&client, &worker_config, "u1", "send_invoice", &constraints)
            .await;
    let second =
        redis_enqueue_with_constraints(&client, &worker_config, "u2", "send_invoice", &constraints)
            .await;
    assert_eq!(first, EnqueueOutcome::Queued);
    assert_eq!(
        second,
        EnqueueOutcome::Deduplicated,
        "burst of two identical unique enqueues must coalesce"
    );
    let queued: i64 = redis::cmd("LLEN")
        .arg(&worker_config.queue_key)
        .query_async(&mut connection)
        .await
        .unwrap();
    assert_eq!(queued, 1, "exactly one queue entry for the burst");

    // While in flight, the key is still held.
    let record = claim_next_redis_job(
        &mut connection,
        &worker_config,
        std::slice::from_ref(&worker_config.queue_key),
    )
    .await
    .unwrap()
    .expect("claim the single job");
    let inflight =
        redis_enqueue_with_constraints(&client, &worker_config, "u3", "send_invoice", &constraints)
            .await;
    assert_eq!(inflight, EnqueueOutcome::Deduplicated);

    // Success releases the lock; a new enqueue is accepted.
    assert!(
        ack_redis_success(&mut connection, &worker_config, &record)
            .await
            .unwrap()
    );
    let after =
        redis_enqueue_with_constraints(&client, &worker_config, "u4", "send_invoice", &constraints)
            .await;
    assert_eq!(after, EnqueueOutcome::Queued);
}

#[cfg(feature = "redis")]
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn redis_concurrency_limit_blocks_claims_until_settle() {
    let (_container, client) = redis_test_client().await;
    let worker_config = redis_test_worker_config("cap", "worker-1", 30_000);
    let mut connection = new_redis_connection_manager(&client, "test redis worker").unwrap();

    let constraints = ResolvedJobConstraints {
        unique_key: None,
        unique_window: None,
        concurrency_limit: Some(1),
        concurrency_scope: Some("acct-9".to_string()),
    };
    for id in ["c1", "c2"] {
        assert_eq!(
            redis_enqueue_with_constraints(
                &client,
                &worker_config,
                id,
                "recalculate",
                &constraints
            )
            .await,
            EnqueueOutcome::Queued
        );
    }

    let first = claim_next_redis_job(
        &mut connection,
        &worker_config,
        std::slice::from_ref(&worker_config.queue_key),
    )
    .await
    .unwrap()
    .expect("first claim");
    assert!(
        claim_next_redis_job(
            &mut connection,
            &worker_config,
            std::slice::from_ref(&worker_config.queue_key)
        )
        .await
        .unwrap()
        .is_none(),
        "second claim must park behind the concurrency limit"
    );
    let parked: i64 = redis::cmd("ZCARD")
        .arg(&worker_config.blocked_key)
        .query_async(&mut connection)
        .await
        .unwrap();
    assert_eq!(parked, 1);

    // Settle the running job, wait out the requeue delay, promote, claim.
    assert!(
        ack_redis_success(&mut connection, &worker_config, &first)
            .await
            .unwrap()
    );
    tokio::time::sleep(Duration::from_millis(
        REDIS_CONCURRENCY_REQUEUE_DELAY_MS + 50,
    ))
    .await;
    promote_due_blocked_redis_jobs(&mut connection, &worker_config)
        .await
        .unwrap();
    let second = claim_next_redis_job(
        &mut connection,
        &worker_config,
        std::slice::from_ref(&worker_config.queue_key),
    )
    .await
    .unwrap()
    .expect("slot freed after settle");
    assert_ne!(second.id, first.id);
}

#[cfg(feature = "redis")]
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn redis_stale_recovery_frees_slot_and_dead_letter_releases_lock() {
    let (_container, client) = redis_test_client().await;
    // 10ms visibility timeout: an unsettled claim is immediately stale.
    let worker_config = redis_test_worker_config("crash", "dead-worker", 10);
    let mut connection = new_redis_connection_manager(&client, "test redis worker").unwrap();
    let state = AppState::for_test().with_profile("dev");
    state.job_registry().register("crashy");
    let job_admin = JobAdminMemoryBackend::new_for_test(32);

    let constraints = ResolvedJobConstraints {
        unique_key: Some("crash-key".to_string()),
        unique_window: Some(JobUniquenessWindow::Running),
        concurrency_limit: Some(1),
        concurrency_scope: None,
    };
    let connection_producer = new_redis_connection_manager(&client, "test redis producer").unwrap();
    let producer = RedisClient {
        connection: connection_producer,
        key_prefix: worker_config.key_prefix.clone(),
        delayed_key: worker_config.delayed_key.clone(),
        record_prefix: worker_config.record_prefix.clone(),
        unique_prefix: worker_config.unique_prefix.clone(),
        clock: std::sync::Arc::new(crate::time::SystemClock),
    };
    // max_attempts = 1 so stale recovery dead-letters instead of requeueing.
    assert_eq!(
        producer
            .enqueue(
                "x1".to_string(),
                "crashy",
                "default",
                serde_json::json!({}),
                1,
                1,
                None,
                &constraints,
            )
            .await
            .unwrap(),
        EnqueueOutcome::Queued
    );

    // Simulate a crashed worker: claim, never settle.
    let _claimed = claim_next_redis_job(
        &mut connection,
        &worker_config,
        std::slice::from_ref(&worker_config.queue_key),
    )
    .await
    .unwrap()
    .expect("claim");
    tokio::time::sleep(Duration::from_millis(30)).await;
    recover_stale_redis_jobs(&mut connection, &worker_config, &state, &job_admin)
        .await
        .unwrap();

    // The dead-letter released both the unique lock and the slot.
    let counter: Option<String> = redis::cmd("GET")
        .arg(redis_concurrency_counter_key(
            &worker_config.concurrency_prefix,
            "crashy",
            None,
        ))
        .query_async(&mut connection)
        .await
        .unwrap();
    assert!(counter.is_none(), "slot must be freed after stale recovery");
    assert_eq!(
        producer
            .enqueue(
                "x2".to_string(),
                "crashy",
                "default",
                serde_json::json!({}),
                1,
                1,
                None,
                &constraints,
            )
            .await
            .unwrap(),
        EnqueueOutcome::Queued,
        "a dead worker must not deadlock the unique key"
    );
}

#[cfg(feature = "redis")]
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn redis_stale_recovery_dead_letter_settles_the_tracked_record() {
    let (_container, client) = redis_test_client().await;
    // 10ms visibility timeout: an unsettled claim is immediately stale.
    let worker_config = redis_test_worker_config("crash-tracked", "dead-worker", 10);
    let mut connection = new_redis_connection_manager(&client, "test redis worker").unwrap();
    let state = AppState::for_test().with_profile("dev");
    state.job_registry().register("crashy_tracked");
    let job_admin = JobAdminMemoryBackend::new_for_test(32);

    let store: Arc<dyn crate::job_tracking::JobTrackingStore> =
        Arc::new(crate::job_tracking::InMemoryJobTrackingStore::new(60));
    crate::job_tracking::install_tracking_store(&state, store.clone());
    let key = "crash-tracking-key";
    store
        .create(key, crate::job_tracking::TrackedJobOwner::Anonymous)
        .await
        .unwrap();
    let payload = crate::job_tracking::wrap_tracked_payload(key, &serde_json::json!({}));

    let connection_producer = new_redis_connection_manager(&client, "test redis producer").unwrap();
    let producer = RedisClient {
        connection: connection_producer,
        key_prefix: worker_config.key_prefix.clone(),
        delayed_key: worker_config.delayed_key.clone(),
        record_prefix: worker_config.record_prefix.clone(),
        unique_prefix: worker_config.unique_prefix.clone(),
        clock: std::sync::Arc::new(crate::time::SystemClock),
    };
    let constraints = ResolvedJobConstraints {
        unique_key: None,
        unique_window: None,
        concurrency_limit: None,
        concurrency_scope: None,
    };
    // max_attempts = 1 so stale recovery dead-letters instead of requeueing.
    assert_eq!(
        producer
            .enqueue(
                "x1".to_string(),
                "crashy_tracked",
                "default",
                payload,
                1,
                1,
                None,
                &constraints,
            )
            .await
            .unwrap(),
        EnqueueOutcome::Queued
    );

    // Simulate a crashed worker: claim, never settle.
    let _claimed = claim_next_redis_job(
        &mut connection,
        &worker_config,
        std::slice::from_ref(&worker_config.queue_key),
    )
    .await
    .unwrap()
    .expect("claim");
    tokio::time::sleep(Duration::from_millis(30)).await;
    recover_stale_redis_jobs(&mut connection, &worker_config, &state, &job_admin)
        .await
        .unwrap();

    let record = store.get(key).await.unwrap().expect("record");
    assert_eq!(
        record.status,
        crate::job_tracking::TrackedJobStatus::Failed,
        "a stale-recovered, terminally dead-lettered tracked job must settle its status \
             record instead of leaving it pending/running until TTL expiry"
    );
}

// A delayed Redis enqueue (#1025) lands on the `:delayed` ZSET, is not claimable before its
// due time, survives a reconnect mid-delay, and is claimed exactly once after it.
#[cfg(feature = "redis")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker (testcontainers)"]
async fn redis_delayed_enqueue_waits_for_due_time_and_survives_restart() {
    use redis::AsyncCommands as _;

    let (_container, client) = redis_test_client().await;
    let worker_config = redis_test_worker_config("autumn:test:delayed", "worker-d", 30_000);
    let state = AppState::for_test().with_profile("dev");
    state.job_registry().register("send_email");
    let job_admin = JobAdminMemoryBackend::new_for_test(32);
    let mut connection = new_redis_connection_manager(&client, "test redis worker").unwrap();

    let producer = RedisClient {
        connection: new_redis_connection_manager(&client, "test redis producer").unwrap(),
        key_prefix: worker_config.key_prefix.clone(),
        delayed_key: worker_config.delayed_key.clone(),
        record_prefix: worker_config.record_prefix.clone(),
        unique_prefix: worker_config.unique_prefix.clone(),
        clock: std::sync::Arc::new(crate::time::SystemClock),
    };

    // Enqueue due ~2s in the future.
    let due_at_ms = now_unix_ms(&crate::time::SystemClock) + 2_000;
    assert_eq!(
        producer
            .enqueue(
                "d1".to_string(),
                "send_email",
                "default",
                serde_json::json!({ "user_id": 7 }),
                3,
                1,
                Some(due_at_ms),
                &ResolvedJobConstraints::default(),
            )
            .await
            .unwrap(),
        EnqueueOutcome::Queued
    );

    // It is parked on the delayed ZSET, not the work queue.
    let queue_len: usize = connection.llen(&worker_config.queue_key).await.unwrap();
    let delayed_len: usize = connection.zcard(&worker_config.delayed_key).await.unwrap();
    assert_eq!(
        queue_len, 0,
        "delayed job must not be on the work queue yet"
    );
    assert_eq!(delayed_len, 1, "delayed job must be on the delayed ZSET");

    // Promotion before the due time is a no-op; nothing becomes claimable.
    promote_due_redis_retries(&mut connection, &worker_config, &state, &job_admin)
        .await
        .unwrap();
    assert!(
        claim_next_redis_job(
            &mut connection,
            &worker_config,
            std::slice::from_ref(&worker_config.queue_key)
        )
        .await
        .unwrap()
        .is_none(),
        "delayed job must not be claimable before its due time"
    );

    // Simulate a worker restart mid-delay: reconnect. The ZSET entry persists.
    drop(connection);
    let mut connection = new_redis_connection_manager(&client, "test redis worker 2").unwrap();

    // After the due time: promotion moves it onto the queue and it claims once.
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    promote_due_redis_retries(&mut connection, &worker_config, &state, &job_admin)
        .await
        .unwrap();
    let claimed = claim_next_redis_job(
        &mut connection,
        &worker_config,
        std::slice::from_ref(&worker_config.queue_key),
    )
    .await
    .unwrap()
    .expect("due job should be claimable after its due time");
    assert_eq!(claimed.id, "d1");
    assert_eq!(claimed.attempt, 1);
    assert!(
        claim_next_redis_job(
            &mut connection,
            &worker_config,
            std::slice::from_ref(&worker_config.queue_key)
        )
        .await
        .unwrap()
        .is_none(),
        "a due job must be delivered to exactly one worker"
    );
}

#[tokio::test]
async fn enqueue_rejects_unregistered_job_name_before_queueing() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![JobInfo {
            version: 1,
            name: "known".to_string(),
            max_attempts: 3,
            initial_backoff_ms: 10,
            queue: "default".to_string(),
            uniqueness: None,
            concurrency: None,
            handler: |_state, _payload| Box::pin(async move { Ok(()) }),
            timeout: None,
        }],
        &state,
        &shutdown,
        1,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    let error = enqueue("typoed-job", serde_json::json!({}))
        .await
        .expect_err("unknown job names should be rejected before queueing");
    assert!(
        error
            .to_string()
            .contains("job 'typoed-job' is not registered"),
        "unexpected error: {error}"
    );

    let snapshot = state.job_registry().snapshot();
    assert!(
        !snapshot.contains_key("typoed-job"),
        "unknown jobs must not be recorded as queued"
    );
    let known = snapshot
        .get("known")
        .expect("registered job should remain in the registry");
    assert_eq!(known.queued, 0);
    assert_eq!(known.in_flight, 0);

    shutdown.cancel();
    clear_global_job_client();
}

#[tokio::test]
async fn start_runtime_rejects_duplicate_job_names() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    let error = start_runtime(
        vec![
            JobInfo {
                version: 1,
                name: "dupe".to_string(),
                max_attempts: 1,
                initial_backoff_ms: 1,
                queue: "default".to_string(),
                uniqueness: None,
                concurrency: None,
                handler: |_state, _payload| Box::pin(async move { Ok(()) }),
                timeout: None,
            },
            JobInfo {
                version: 1,
                name: "dupe".to_string(),
                max_attempts: 1,
                initial_backoff_ms: 1,
                queue: "default".to_string(),
                uniqueness: None,
                concurrency: None,
                handler: |_state, _payload| Box::pin(async move { Ok(()) }),
                timeout: None,
            },
        ],
        &state,
        &shutdown,
        &crate::config::JobConfig::default(),
        true,
    )
    .expect_err("duplicate job names should surface as init errors");

    assert!(
        error
            .to_string()
            .contains("invalid jobs configuration: duplicate job name 'dupe'"),
        "unexpected error: {error}"
    );
    assert!(global_job_client().is_none());
}

// ── Process role: worker gating (#1613) ─────────────────────────────────
//
// A web replica (run_workers = false) still installs the enqueue client but runs no worker
// loops; a worker or combined replica runs them. These use the in-process `local` backend.

static ROLE_GATING_JOB_RUNS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

fn role_gating_counting_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    ROLE_GATING_JOB_RUNS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    Box::pin(async move { Ok(()) })
}

// On the `local` backend the enqueue channel's receiver lives on the skipped ingress task, so
// a web-role enqueue fails with "channel closed". That is why split roles must use a durable
// backend (`split_role_requires_durable_backend`). The durable case is covered by the
// Docker-gated `web_role_does_not_execute_jobs_while_worker_role_does` test.
#[tokio::test]
async fn web_role_installs_enqueue_client_but_spawns_no_worker_loops() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();
    ROLE_GATING_JOB_RUNS.store(0, std::sync::atomic::Ordering::SeqCst);

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();

    // Web role: run_workers = false.
    start_runtime(
        vec![JobInfo::new(
            "role_gated",
            1,
            10,
            role_gating_counting_handler,
        )],
        &state,
        &shutdown,
        &crate::config::JobConfig::default(),
        false,
    )
    .expect("web-role job runtime should start");

    assert!(
        global_job_client().is_some(),
        "web role must install the enqueue client"
    );

    // No task holds the local channel receiver, so the enqueue fails.
    let result = crate::job::enqueue("role_gated", serde_json::json!({})).await;
    assert!(
        result.is_err(),
        "local backend cannot enqueue with zero workers (split roles must use \
             a durable backend); got {result:?}"
    );

    // And nothing ever executes.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        ROLE_GATING_JOB_RUNS.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "web role must not execute jobs"
    );

    shutdown.cancel();
    clear_global_job_client();
}

static PAYLOAD_SEEN: std::sync::Mutex<Option<Value>> = std::sync::Mutex::new(None);

fn payload_recording_handler(
    _state: AppState,
    payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    if let Ok(mut seen) = PAYLOAD_SEEN.lock() {
        *seen = Some(payload);
    }
    Box::pin(async move { Ok(()) })
}

// With no interceptor installed the enqueue and run paths move the payload
// instead of copying it. The handler and the admin record must still each
// see the whole payload.
#[tokio::test]
async fn local_job_without_interceptor_delivers_the_whole_payload() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();
    if let Ok(mut seen) = PAYLOAD_SEEN.lock() {
        *seen = None;
    }

    let state = AppState::for_test().with_profile("dev");
    assert!(
        state
            .extension::<Arc<dyn crate::interceptor::JobInterceptor>>()
            .is_none(),
        "this test covers the no-interceptor path"
    );
    let shutdown = tokio_util::sync::CancellationToken::new();
    start_runtime(
        vec![JobInfo::new(
            "payload_recording",
            1,
            10,
            payload_recording_handler,
        )],
        &state,
        &shutdown,
        &crate::config::JobConfig::default(),
        true,
    )
    .expect("job runtime should start");

    let payload = serde_json::json!({
        "user_id": "u-7",
        "email": "u7@example.com",
        "tags": ["a", "b"],
    });
    crate::job::enqueue("payload_recording", payload.clone())
        .await
        .expect("enqueue");

    let mut received = None;
    for _ in 0..200 {
        received = PAYLOAD_SEEN.lock().ok().and_then(|seen| seen.clone());
        if received.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        received.as_ref(),
        Some(&payload),
        "handler gets the payload it was enqueued with"
    );

    let admin = job_admin_backend(&state).expect("local runtime installs a job admin backend");
    let snapshot = admin
        .snapshot(JobAdminQuery::default())
        .await
        .expect("snapshot");
    let record = snapshot
        .completed
        .records
        .iter()
        .chain(snapshot.running.records.iter())
        .find(|record| record.name == "payload_recording")
        .expect("admin record for the job");
    assert_eq!(
        record
            .principal_id
            .as_ref()
            .map(crate::auth::PrincipalId::as_str),
        Some("u-7"),
        "admin record keeps the payload too"
    );

    shutdown.cancel();
    clear_global_job_client();
}

#[tokio::test]
async fn combined_role_runs_workers_and_executes_enqueued_jobs() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();
    ROLE_GATING_JOB_RUNS.store(0, std::sync::atomic::Ordering::SeqCst);

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();

    // Combined/worker role: run_workers = true.
    start_runtime(
        vec![JobInfo::new(
            "role_gated",
            1,
            10,
            role_gating_counting_handler,
        )],
        &state,
        &shutdown,
        &crate::config::JobConfig::default(),
        true,
    )
    .expect("combined-role job runtime should start");

    crate::job::enqueue("role_gated", serde_json::json!({}))
        .await
        .expect("combined role should be able to enqueue");

    // A worker loop drains and executes the job.
    let executed = timeout(Duration::from_secs(2), async {
        loop {
            if ROLE_GATING_JOB_RUNS.load(std::sync::atomic::Ordering::SeqCst) >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(executed.is_ok(), "combined role must execute enqueued jobs");

    shutdown.cancel();
    clear_global_job_client();
}

#[tokio::test]
#[cfg(not(feature = "redis"))]
async fn start_runtime_rejects_redis_backend_when_feature_disabled() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    let config = crate::config::JobConfig {
        backend: "redis".to_string(),
        ..Default::default()
    };

    let error = start_runtime(
        vec![JobInfo {
            version: 1,
            name: "known".to_string(),
            max_attempts: 1,
            initial_backoff_ms: 1,
            queue: "default".to_string(),
            uniqueness: None,
            concurrency: None,
            handler: |_state, _payload| Box::pin(async move { Ok(()) }),
            timeout: None,
        }],
        &state,
        &shutdown,
        &config,
        true,
    )
    .expect_err("redis backend must fail without the redis feature");

    assert!(
        error
            .to_string()
            .contains("jobs.backend=redis requested but redis feature is disabled"),
        "unexpected error: {error}"
    );
    assert!(global_job_client().is_none());
}

#[tokio::test]
#[cfg(feature = "redis")]
async fn start_runtime_rejects_redis_backend_without_url() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    let config = crate::config::JobConfig {
        backend: "redis".to_string(),
        redis: crate::config::JobRedisConfig {
            url: None,
            ..Default::default()
        },
        ..Default::default()
    };

    let error = start_runtime(
        vec![JobInfo {
            version: 1,
            name: "known".to_string(),
            max_attempts: 1,
            initial_backoff_ms: 1,
            queue: "default".to_string(),
            uniqueness: None,
            concurrency: None,
            handler: |_state, _payload| Box::pin(async move { Ok(()) }),
            timeout: None,
        }],
        &state,
        &shutdown,
        &config,
        true,
    )
    .expect_err("redis backend must fail when its url is missing");

    assert!(
        error
            .to_string()
            .contains("jobs.backend=redis requires jobs.redis.url"),
        "unexpected error: {error}"
    );
    assert!(global_job_client().is_none());
}

#[tokio::test]
async fn clear_global_job_client_resets_client() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();
    assert!(global_job_client().is_none());

    init_global_job_client(JobClient {
        local_sender: None,
        local_coordination: None,
        #[cfg(feature = "redis")]
        redis: None,
        #[cfg(feature = "postgres")]
        pg_pool: None,
        #[cfg(feature = "sqlite")]
        sqlite: None,
        registry: crate::actuator::JobRegistry::new(),
        job_admin: JobAdminMemoryBackend::new_for_test(32),
        default_max_attempts: 3,
        default_initial_backoff_ms: 250,
        per_job_settings: HashMap::new(),
        interceptor: None,
        entropy: std::sync::Arc::new(crate::entropy::OsEntropy),
        clock: std::sync::Arc::new(crate::time::SystemClock),
        resilience_config: None,
        #[cfg(feature = "postgres")]
        shard_local: false,
    });
    assert!(global_job_client().is_some());

    clear_global_job_client();
    assert!(global_job_client().is_none());
}

// ── Pure-logic unit tests (no infrastructure required) ───────────────────

#[test]
fn job_admin_status_label_is_stable() {
    assert_eq!(JobAdminStatus::Enqueued.label(), "enqueued");
    assert_eq!(JobAdminStatus::Running.label(), "running");
    assert_eq!(JobAdminStatus::Retrying.label(), "retrying");
    assert_eq!(JobAdminStatus::Completed.label(), "completed");
    assert_eq!(JobAdminStatus::Failed.label(), "failed");
    assert_eq!(JobAdminStatus::Discarded.label(), "discarded");
    assert_eq!(JobAdminStatus::Canceled.label(), "canceled");
    assert_eq!(JobAdminStatus::Retried.label(), "retried");
}

#[test]
fn job_admin_page_total_pages_rounds_up() {
    assert_eq!(JobAdminPage::new(Vec::new(), 11, 1, 5).total_pages(), 3);
    assert_eq!(JobAdminPage::new(Vec::new(), 10, 1, 5).total_pages(), 2);
    assert_eq!(JobAdminPage::new(Vec::new(), 0, 1, 5).total_pages(), 0);
    assert_eq!(JobAdminPage::new(Vec::new(), 1, 1, 5).total_pages(), 1);
}

#[test]
fn job_admin_page_total_pages_is_zero_when_per_page_is_zero() {
    assert_eq!(JobAdminPage::new(Vec::new(), 5, 1, 0).total_pages(), 0);
}

#[test]
fn job_admin_snapshot_empty_has_correct_shape() {
    let snap = JobAdminSnapshot::empty();
    assert_eq!(snap.enqueued.total, 0);
    assert_eq!(snap.running.total, 0);
    assert_eq!(snap.completed.total, 0);
    assert_eq!(snap.failed.total, 0);
    assert!(snap.schedules.is_empty());
    assert_eq!(snap.bounded_history_limit, DEFAULT_JOB_ADMIN_HISTORY_LIMIT);
    assert_eq!(snap.enqueued.per_page, DEFAULT_JOB_ADMIN_PER_PAGE);
}

#[test]
fn job_admin_query_default_starts_at_page_one() {
    let q = JobAdminQuery::default();
    assert_eq!(q.enqueued_page, 1);
    assert_eq!(q.running_page, 1);
    assert_eq!(q.completed_page, 1);
    assert_eq!(q.failed_page, 1);
    assert_eq!(q.per_page, DEFAULT_JOB_ADMIN_PER_PAGE);
}

#[test]
fn format_job_panic_extracts_owned_string_message() {
    let panic: Box<dyn std::any::Any + Send> = Box::new("stripe timed out".to_owned());
    assert_eq!(
        format_job_panic(panic.as_ref()),
        "job handler panicked: stripe timed out"
    );
}

#[test]
fn format_job_panic_extracts_static_str() {
    let s: &'static str = "static panic message";
    let panic: Box<dyn std::any::Any + Send> = Box::new(s);
    assert_eq!(
        format_job_panic(panic.as_ref()),
        "job handler panicked: static panic message"
    );
}

#[test]
fn format_job_panic_handles_non_string_payload() {
    let panic: Box<dyn std::any::Any + Send> = Box::new(42u32);
    assert_eq!(
        format_job_panic(panic.as_ref()),
        "job handler panicked: non-string panic payload"
    );
}

#[test]
fn job_payload_identity_prefers_principal_id_over_principal_and_user_id() {
    let (principal, _) = job_payload_identity(&serde_json::json!({
        "principal_id": "pid-1",
        "principal": "pid-2",
        "user_id": 3
    }));
    assert_eq!(
        principal.as_ref().map(crate::auth::PrincipalId::as_str),
        Some("pid-1")
    );
}

#[test]
fn job_payload_identity_falls_back_to_principal_then_user_id() {
    let (p1, _) = job_payload_identity(&serde_json::json!({"principal": "p-abc"}));
    assert_eq!(
        p1.as_ref().map(crate::auth::PrincipalId::as_str),
        Some("p-abc")
    );

    let (p2, _) = job_payload_identity(&serde_json::json!({"user_id": 42}));
    assert_eq!(
        p2.as_ref().map(crate::auth::PrincipalId::as_str),
        Some("42")
    );
}

#[test]
fn job_payload_identity_prefers_correlation_id_over_request_id() {
    let (_, correlation) = job_payload_identity(&serde_json::json!({
        "correlation_id": "cid-1",
        "request_id": "cid-2"
    }));
    assert_eq!(correlation.as_deref(), Some("cid-1"));
}

#[test]
fn job_payload_identity_falls_back_to_request_id() {
    let (_, correlation) = job_payload_identity(&serde_json::json!({"request_id": "req-abc"}));
    assert_eq!(correlation.as_deref(), Some("req-abc"));
}

#[test]
fn job_payload_identity_ignores_empty_string_values() {
    let (principal, correlation) = job_payload_identity(&serde_json::json!({
        "principal_id": "",
        "user_id": 99,
        "correlation_id": "",
        "request_id": "req-fallback"
    }));
    assert_eq!(
        principal.as_ref().map(crate::auth::PrincipalId::as_str),
        Some("99")
    );
    assert_eq!(correlation.as_deref(), Some("req-fallback"));
}

#[test]
fn job_payload_identity_stringifies_numeric_values() {
    let (principal, _) = job_payload_identity(&serde_json::json!({"user_id": 123}));
    assert_eq!(
        principal.as_ref().map(crate::auth::PrincipalId::as_str),
        Some("123")
    );
}

#[test]
fn job_payload_identity_stringifies_boolean_values() {
    let (principal, _) = job_payload_identity(&serde_json::json!({"user_id": true}));
    assert_eq!(
        principal.as_ref().map(crate::auth::PrincipalId::as_str),
        Some("true")
    );
}

#[test]
fn job_payload_identity_returns_none_for_non_object_payload() {
    let (principal, correlation) = job_payload_identity(&serde_json::json!("not an object"));
    assert!(principal.is_none());
    assert!(correlation.is_none());
}

#[test]
fn job_payload_identity_returns_none_when_no_matching_keys() {
    let (principal, correlation) = job_payload_identity(&serde_json::json!({"unrelated": "value"}));
    assert!(principal.is_none());
    assert!(correlation.is_none());
}

#[test]
fn job_admin_start_returns_missing_for_unknown_id() {
    let backend = JobAdminMemoryBackend::new_for_test(32);
    assert_eq!(
        backend.try_record_start("nonexistent", 1),
        JobAdminStartDecision::Missing
    );
}

#[test]
fn job_admin_start_returns_already_transitioned_for_non_enqueued_job() {
    let backend = JobAdminMemoryBackend::new_for_test(32);
    let id = backend.record_enqueue_for_test("work", serde_json::json!({}), 1, 3);
    backend.record_start_for_test(&id, 1);
    backend.record_success_for_test(&id);

    assert_eq!(
        backend.try_record_start(&id, 1),
        JobAdminStartDecision::AlreadyTransitioned
    );
}

#[tokio::test]
async fn job_admin_record_retrying_transitions_to_retrying_status() {
    let backend = JobAdminMemoryBackend::new_for_test(32);
    let id = backend.record_enqueue_for_test("work", serde_json::json!({}), 1, 3);
    backend.record_start_for_test(&id, 1);
    backend.record_retrying(&id, "temporary glitch");

    let snapshot = backend
        .snapshot(JobAdminQuery::default())
        .await
        .expect("snapshot");
    assert!(
        snapshot.running.records.is_empty(),
        "running should be empty after retrying"
    );
    assert!(
        snapshot.failed.records.is_empty(),
        "retrying is not terminal-failed"
    );
    assert!(
        snapshot.enqueued.records.is_empty(),
        "retrying is not enqueued"
    );
}

#[tokio::test]
async fn job_admin_record_requeued_transitions_back_to_enqueued() {
    let backend = JobAdminMemoryBackend::new_for_test(32);
    let id = backend.record_enqueue_for_test("work", serde_json::json!({}), 1, 3);
    backend.record_start_for_test(&id, 1);
    backend.record_retrying(&id, "glitch");
    backend.record_requeued(&id, 2);

    let snapshot = backend
        .snapshot(JobAdminQuery::default())
        .await
        .expect("snapshot after requeue");
    assert_eq!(snapshot.enqueued.total, 1);
    assert_eq!(snapshot.enqueued.records[0].attempt, 2);
}

#[tokio::test]
async fn job_admin_discard_rejects_non_failed_job() {
    let backend = JobAdminMemoryBackend::new_for_test(32);
    let id = backend.record_enqueue_for_test("work", serde_json::json!({}), 1, 3);

    let error = backend
        .discard(&id.as_str().into())
        .await
        .expect_err("enqueued job must not be discardable");
    assert!(
        error
            .to_string()
            .contains("only failed jobs can be discarded"),
        "unexpected error: {error}"
    );
}

#[tokio::test]
async fn job_admin_cancel_rejects_non_enqueued_job() {
    let backend = JobAdminMemoryBackend::new_for_test(32);
    let id = backend.record_enqueue_for_test("work", serde_json::json!({}), 1, 3);
    backend.record_start_for_test(&id, 1);

    let error = backend
        .cancel(&id.as_str().into())
        .await
        .expect_err("running job must not be cancelable");
    assert!(
        error
            .to_string()
            .contains("only enqueued or scheduled jobs can be canceled"),
        "unexpected error: {error}"
    );
}

#[tokio::test]
async fn job_admin_history_limit_evicts_finished_jobs_keeping_active() {
    let backend = JobAdminMemoryBackend::with_history_limit(3);
    for _ in 0..3 {
        let id = backend.record_enqueue_for_test("done", serde_json::json!({}), 1, 1);
        backend.record_start_for_test(&id, 1);
        backend.record_success_for_test(&id);
    }
    let active_id = backend.record_enqueue_for_test("active", serde_json::json!({}), 1, 3);
    let overflow_id = backend.record_enqueue_for_test("overflow", serde_json::json!({}), 1, 1);
    backend.record_start_for_test(&overflow_id, 1);
    backend.record_success_for_test(&overflow_id);

    let snapshot = backend
        .snapshot(JobAdminQuery::default())
        .await
        .expect("snapshot");
    assert_eq!(
        snapshot.enqueued.total, 1,
        "active job must survive eviction"
    );
    assert_eq!(snapshot.enqueued.records[0].id, active_id);
}

fn job_admin_record_ids(backend: &JobAdminMemoryBackend) -> std::collections::BTreeSet<String> {
    backend
        .inner
        .read()
        .expect("job admin lock")
        .records
        .keys()
        .cloned()
        .collect()
}

#[test]
fn job_admin_history_limit_keeps_an_active_backlog_larger_than_the_limit() {
    let backend = JobAdminMemoryBackend::new_for_test(3);
    let done = backend.record_enqueue_for_test("done", serde_json::json!({}), 1, 1);
    backend.record_start_for_test(&done, 1);
    let backlog: Vec<String> = (0..5)
        .map(|n| backend.record_enqueue_for_test("queued", serde_json::json!({ "n": n }), 1, 3))
        .collect();
    backend.record_success_for_test(&done);

    let query = JobAdminQuery {
        per_page: 100,
        ..JobAdminQuery::default()
    };
    let snapshot = backend.snapshot_sync(&query);
    assert_eq!(snapshot.enqueued.total, 5, "every queued job survives");
    assert_eq!(snapshot.completed.total, 0, "the finished job is evicted");

    // Once the backlog drains, the store keeps the newest finished jobs up to the limit.
    for id in &backlog {
        backend.record_start_for_test(id, 1);
        backend.record_success_for_test(id);
    }
    assert_eq!(
        job_admin_record_ids(&backend),
        backlog[2..].iter().cloned().collect(),
        "the three jobs that finished last are kept"
    );
}

#[test]
fn job_admin_history_limit_evicts_the_job_that_finished_first() {
    let backend = JobAdminMemoryBackend::new_for_test(3);
    let ids: Vec<String> = (0..3)
        .map(|n| backend.record_enqueue_for_test("work", serde_json::json!({ "n": n }), 1, 1))
        .collect();
    for id in &ids {
        backend.record_start_for_test(id, 1);
    }
    backend.record_success_for_test(&ids[2]);
    backend.record_success_for_test(&ids[0]);
    backend.record_success_for_test(&ids[1]);

    let next = backend.record_enqueue_for_test("work", serde_json::json!({ "n": 3 }), 1, 1);
    assert_eq!(
        job_admin_record_ids(&backend),
        [ids[0].clone(), ids[1].clone(), next].into_iter().collect(),
        "the job that finished first is the one evicted"
    );
}

#[test]
fn job_admin_history_limit_evicts_canceled_failed_and_deduplicated_jobs() {
    let backend = JobAdminMemoryBackend::new_for_test(1);
    let canceled = backend.record_enqueue_for_test("work", serde_json::json!({}), 1, 1);
    backend.cancel_enqueued(&canceled).expect("cancel");
    let failed = backend.record_enqueue_for_test("work", serde_json::json!({}), 1, 1);
    assert!(
        !job_admin_record_ids(&backend).contains(&canceled),
        "an operator-canceled job is evictable"
    );
    backend.record_start_for_test(&failed, 1);
    backend.record_failure_for_test(&failed, "boom");
    let deduplicated = backend.record_enqueue_for_test("work", serde_json::json!({}), 1, 1);
    assert!(
        !job_admin_record_ids(&backend).contains(&failed),
        "a failed job is evictable"
    );
    backend.record_deduplicated(&deduplicated);
    let runtime_canceled = backend.record_enqueue_for_test("work", serde_json::json!({}), 1, 1);
    assert!(
        !job_admin_record_ids(&backend).contains(&deduplicated),
        "a deduplicated job is evictable"
    );
    backend.record_cancelled(&runtime_canceled);
    let last = backend.record_enqueue_for_test("work", serde_json::json!({}), 1, 1);
    assert_eq!(
        job_admin_record_ids(&backend),
        std::iter::once(last).collect(),
        "a job canceled at runtime is evictable"
    );
}

#[test]
fn job_admin_history_limit_keeps_a_finished_job_that_was_requeued() {
    let backend = JobAdminMemoryBackend::new_for_test(1);
    let requeued = backend.record_enqueue_for_test("work", serde_json::json!({}), 1, 3);
    backend.record_start_for_test(&requeued, 1);
    backend.record_success_for_test(&requeued);
    let _ = backend.record_requeued(&requeued, 2);

    let other = backend.record_enqueue_for_test("work", serde_json::json!({}), 1, 3);
    assert_eq!(
        job_admin_record_ids(&backend),
        [requeued.clone(), other.clone()].into_iter().collect(),
        "a requeued job is active again and must not be evicted"
    );

    backend.record_start_for_test(&requeued, 2);
    backend.record_success_for_test(&requeued);
    assert_eq!(
        job_admin_record_ids(&backend),
        std::iter::once(other).collect(),
        "once it finishes again it is evictable again"
    );
}

#[derive(Debug, Clone, Copy)]
enum JobAdminHistoryOp {
    Enqueue,
    Start(usize),
    Succeed(usize),
    Fail(usize),
    Cancel(usize),
    Requeue(usize),
}

fn job_admin_history_op() -> impl proptest::strategy::Strategy<Value = JobAdminHistoryOp> {
    use proptest::prelude::*;
    prop_oneof![
        3 => Just(JobAdminHistoryOp::Enqueue),
        2 => any::<usize>().prop_map(JobAdminHistoryOp::Start),
        2 => any::<usize>().prop_map(JobAdminHistoryOp::Succeed),
        1 => any::<usize>().prop_map(JobAdminHistoryOp::Fail),
        1 => any::<usize>().prop_map(JobAdminHistoryOp::Cancel),
        1 => any::<usize>().prop_map(JobAdminHistoryOp::Requeue),
    ]
}

proptest::proptest! {
    /// After any sequence of lifecycle events, each prune leaves the store
    /// within its limit unless every record in it is active, and no active job
    /// is ever evicted.
    #[test]
    fn job_admin_history_limit_bounds_finished_records_and_keeps_active_ones(
        limit in 1_usize..6,
        ops in proptest::collection::vec(job_admin_history_op(), 0..80),
    ) {
        let backend = JobAdminMemoryBackend::new_for_test(limit);
        let mut ids: Vec<String> = Vec::new();
        for op in ops {
            let pick = |k: usize| (!ids.is_empty()).then(|| ids[k % ids.len()].clone());
            let before: std::collections::HashMap<String, JobAdminStatus> = backend
                .inner
                .read()
                .expect("job admin lock")
                .records
                .iter()
                .map(|(id, record)| (id.clone(), record.status))
                .collect();
            let target = match op {
                JobAdminHistoryOp::Enqueue => None,
                JobAdminHistoryOp::Start(k)
                | JobAdminHistoryOp::Succeed(k)
                | JobAdminHistoryOp::Fail(k)
                | JobAdminHistoryOp::Cancel(k)
                | JobAdminHistoryOp::Requeue(k) => pick(k),
            };
            match op {
                JobAdminHistoryOp::Enqueue => {
                    ids.push(backend.record_enqueue_for_test("work", serde_json::json!({}), 1, 3));
                }
                JobAdminHistoryOp::Start(k) => {
                    if let Some(id) = pick(k) {
                        let attempt = backend
                            .inner
                            .read()
                            .expect("job admin lock")
                            .records
                            .get(&id)
                            .map_or(1, |record| record.attempt);
                        backend.record_start_for_test(&id, attempt);
                    }
                }
                JobAdminHistoryOp::Succeed(k) => {
                    if let Some(id) = pick(k) {
                        backend.record_success_for_test(&id);
                    }
                }
                JobAdminHistoryOp::Fail(k) => {
                    if let Some(id) = pick(k) {
                        backend.record_failure_for_test(&id, "boom");
                    }
                }
                JobAdminHistoryOp::Cancel(k) => {
                    if let Some(id) = pick(k) {
                        let _ = backend.cancel_enqueued(&id);
                    }
                }
                JobAdminHistoryOp::Requeue(k) => {
                    if let Some(id) = pick(k) {
                        let attempt = backend
                            .inner
                            .read()
                            .expect("job admin lock")
                            .records
                            .get(&id)
                            .map_or(1, |record| record.attempt);
                        backend.record_requeued(&id, attempt + 1);
                    }
                }
            }

            let is_active = |status: JobAdminStatus| {
                matches!(
                    status,
                    JobAdminStatus::Enqueued
                        | JobAdminStatus::Scheduled
                        | JobAdminStatus::Running
                        | JobAdminStatus::Retrying
                )
            };
            let inner = backend.inner.read().expect("job admin lock");
            for (id, status) in &before {
                // The op's own target may finish and be evicted in the same call.
                proptest::prop_assert!(
                    inner.records.contains_key(id)
                        || !is_active(*status)
                        || target.as_ref() == Some(id),
                    "active job {id} ({status:?}) was evicted"
                );
            }
            let all_active = inner.records.values().all(|record| is_active(record.status));
            // Enqueue, success and failure prune; a cancel waits for the next one.
            let prunes = matches!(
                op,
                JobAdminHistoryOp::Enqueue
                    | JobAdminHistoryOp::Succeed(_)
                    | JobAdminHistoryOp::Fail(_)
            );
            proptest::prop_assert!(
                !prunes || inner.records.len() <= limit || all_active,
                "{} records over a limit of {limit} with a finished one left",
                inner.records.len()
            );
            drop(inner);
            // Every id still in `ids` that is gone was finished when evicted.
            ids.retain(|id| backend.inner.read().expect("job admin lock").records.contains_key(id));
        }
    }
}

#[tokio::test]
async fn job_admin_snapshot_pagination_second_page() {
    let backend = JobAdminMemoryBackend::new_for_test(100);
    for i in 0..5u32 {
        backend.record_enqueue_for_test("work", serde_json::json!({"n": i}), 1, 3);
    }

    let snapshot = backend
        .snapshot(JobAdminQuery {
            enqueued_page: 2,
            scheduled_page: 1,
            running_page: 1,
            completed_page: 1,
            failed_page: 1,
            per_page: 3,
        })
        .await
        .expect("snapshot page 2");

    assert_eq!(snapshot.enqueued.total, 5);
    assert_eq!(snapshot.enqueued.records.len(), 2);
    assert_eq!(snapshot.enqueued.page, 2);
    assert_eq!(snapshot.enqueued.total_pages(), 2);
}

#[tokio::test]
async fn run_job_handler_reports_async_panics() {
    let state = AppState::for_test().with_profile("dev");
    let outcome = run_job_handler(
        "test_job",
        panicking_handler,
        state,
        serde_json::json!({}),
        true,
        ExecutionBounds::default(),
        crate::cost::WorkRun::default(),
    )
    .await;
    assert_eq!(
        outcome,
        JobExecutionOutcome::Panicked("job handler panicked: forced panic".to_string())
    );
}

// ── Tracked-job choke-point behavior (#1373) ──────────────────────────────
//
// run_job_handler (local) and run_claimed_job_handler (sqlite, postgres, redis) share one
// handler path. These tests drive it through the real local backend and `enqueue_tracked`,
// so they also cover the envelope wrapping and the retry/dead-letter decisions end to end.

#[tokio::test]
async fn enqueue_tracked_token_is_a_64_char_hex_capability_distinct_from_job_ids() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![JobInfo::new("tracked_noop", 1, 10, |_state, _payload| {
            Box::pin(async move { Ok(()) })
        })],
        &state,
        &shutdown,
        1,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    let handle = crate::job_tracking::enqueue_tracked("tracked_noop", serde_json::json!({}))
        .await
        .unwrap();

    // Internal job ids are UUIDs (36 chars, hyphenated); the tracked
    // token is a distinct 256-bit hex capability with no hyphens.
    assert_eq!(handle.token.len(), 64, "token: {}", handle.token);
    assert!(
        handle.token.chars().all(|c| c.is_ascii_hexdigit()),
        "token: {}",
        handle.token
    );
    assert!(!handle.token.contains('-'), "token: {}", handle.token);

    shutdown.cancel();
    clear_global_job_client();
}

#[tokio::test]
async fn tracked_envelope_is_stripped_before_handler_sees_args() {
    static CAPTURED: std::sync::OnceLock<std::sync::Mutex<Option<Value>>> =
        std::sync::OnceLock::new();
    fn captured() -> &'static std::sync::Mutex<Option<Value>> {
        CAPTURED.get_or_init(|| std::sync::Mutex::new(None))
    }
    fn capturing_handler(
        _state: AppState,
        payload: Value,
    ) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
        Box::pin(async move {
            *captured().lock().unwrap() = Some(payload);
            Ok(())
        })
    }

    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();
    *captured().lock().unwrap() = None;

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![JobInfo::new("capture_args", 1, 10, capturing_handler)],
        &state,
        &shutdown,
        1,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    crate::job_tracking::enqueue_tracked("capture_args", serde_json::json!({"account_id": 7}))
        .await
        .unwrap();

    let payload = timeout(Duration::from_secs(1), async {
        loop {
            let seen = captured().lock().unwrap().clone();
            if let Some(payload) = seen {
                return payload;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("handler should have run within 1s");

    assert_eq!(payload, serde_json::json!({"account_id": 7}));
    assert!(payload.get("__autumn_tracked").is_none(), "{payload}");
    assert!(payload.get("args").is_none(), "{payload}");

    shutdown.cancel();
    clear_global_job_client();
}

/// Tenant lanes with per-queue slots on (#3072): every tenant's jobs run.
#[tokio::test]
async fn tenant_lanes_with_queue_slots_run_every_tenants_jobs() {
    static RAN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();
    RAN.store(0, std::sync::atomic::Ordering::SeqCst);

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    let mut queues = crate::config::JobQueuesConfig::default();
    queues.queues[0].concurrency = Some(2);
    start_local_runtime_inner(
        vec![JobInfo::new("lane_count", 1, 10, |_state, _payload| {
            Box::pin(async move {
                RAN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            })
        })],
        &state,
        &shutdown,
        2,
        5,
        250,
        &queues,
        &[],
        &crate::config::JobTenantsConfig {
            max_concurrent: 1,
            lanes: 2,
            lanes_per_tenant: 1,
        },
        true,
    );

    for tenant in ["a", "b", "c", "d"] {
        for _ in 0..2 {
            crate::tenancy::CURRENT_TENANT
                .scope(
                    Some(crate::tenancy::TenantId::new(tenant)),
                    enqueue("lane_count", serde_json::json!({})),
                )
                .await
                .unwrap();
        }
    }
    enqueue("lane_count", serde_json::json!({})).await.unwrap();

    timeout(Duration::from_secs(5), async {
        while RAN.load(std::sync::atomic::Ordering::SeqCst) < 9 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("every tenant's jobs ran, and the job without a tenant");

    shutdown.cancel();
    clear_global_job_client();
}

#[tokio::test]
async fn enqueue_rejects_a_payload_that_collides_with_the_tracked_envelope_shape() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![JobInfo::new(
            "colliding_payload_job",
            1,
            10,
            |_state, _payload| Box::pin(async move { Ok(()) }),
        )],
        &state,
        &shutdown,
        1,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    // An untracked payload that carries the reserved envelope marker is rejected, not
    // handed to the handler with the wrong args.
    let colliding = serde_json::json!({"__autumn_tracked": {"k": "abc"}, "other": 1});
    let err = enqueue("colliding_payload_job", colliding)
        .await
        .expect_err("a colliding payload must be rejected");
    assert!(
        err.to_string().contains("__autumn_tracked"),
        "unexpected error: {err}"
    );

    // enqueue_in/enqueue_at share the same guard via enqueue_due.
    let err = enqueue_in(
        "colliding_payload_job",
        serde_json::json!({"__autumn_tracked": {"k": "abc"}}),
        Duration::from_millis(1),
    )
    .await
    .expect_err("a colliding payload must be rejected");
    assert!(
        err.to_string().contains("__autumn_tracked"),
        "unexpected error: {err}"
    );

    shutdown.cancel();
    clear_global_job_client();
}

#[tokio::test]
async fn admin_cancel_before_local_execution_settles_the_tracked_record_instead_of_leaving_it_stuck()
 {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let store: Arc<dyn crate::job_tracking::JobTrackingStore> =
        Arc::new(crate::job_tracking::InMemoryJobTrackingStore::new(60));
    let state = AppState::for_test().with_profile("dev");
    crate::job_tracking::install_tracking_store(&state, store.clone());

    let key = "cancel-test-key";
    store
        .create(key, crate::job_tracking::TrackedJobOwner::Anonymous)
        .await
        .unwrap();
    let payload = crate::job_tracking::wrap_tracked_payload(key, &serde_json::json!({}));

    let job_admin = JobAdminMemoryBackend::new_for_test(32);
    let id = job_admin.record_enqueue_for_test("canceled_tracked", payload.clone(), 1, 3);
    job_admin
        .cancel_enqueued(&id)
        .expect("enqueued job should be cancelable");

    let jobs_by_name: Arc<RwLock<HashMap<String, JobInfo>>> =
        Arc::new(RwLock::new(HashMap::from([(
            "canceled_tracked".to_string(),
            JobInfo::new("canceled_tracked", 3, 10, |_state, _payload| {
                Box::pin(async move { Ok(()) })
            }),
        )])));
    let (tx, _rx) = tokio::sync::mpsc::channel::<QueuedJob>(1);
    let coordination = Arc::new(LocalJobCoordination::default());

    let job = QueuedJob {
        id: id.clone(),
        name: "canceled_tracked".to_string(),
        queue: "default".to_string(),
        payload,
        attempt: 1,
        max_attempts: 3,
        initial_backoff_ms: 10,
        tenant: None,
        cost_waited: false,
        #[cfg(feature = "telemetry-otlp")]
        traceparent: None,
        #[cfg(feature = "telemetry-otlp")]
        tracestate: None,
    };

    // The job was canceled before a worker took it, so `execute_local_job` returns before
    // `run_job_handler`. The tracking record must still settle to Failed, not stay Pending
    // until the TTL expires.
    execute_local_job(job, &jobs_by_name, &tx, &state, &job_admin, &coordination).await;

    let record = store.get(key).await.unwrap().expect("record");
    assert_eq!(record.status, crate::job_tracking::TrackedJobStatus::Failed);

    clear_global_job_client();
}

#[tokio::test]
async fn unregistered_job_name_at_local_dispatch_settles_the_tracked_record_instead_of_leaving_it_stuck()
 {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let store: Arc<dyn crate::job_tracking::JobTrackingStore> =
        Arc::new(crate::job_tracking::InMemoryJobTrackingStore::new(60));
    let state = AppState::for_test().with_profile("dev");
    crate::job_tracking::install_tracking_store(&state, store.clone());

    let key = "unregistered-test-key";
    store
        .create(key, crate::job_tracking::TrackedJobOwner::Anonymous)
        .await
        .unwrap();
    let payload = crate::job_tracking::wrap_tracked_payload(key, &serde_json::json!({}));

    let job_admin = JobAdminMemoryBackend::new_for_test(32);
    // Never inserted into `jobs_by_name`, so the dispatcher cannot find a
    // handler even though the tracking record was created for it.
    let id = job_admin.record_enqueue_for_test("no_such_job", payload.clone(), 1, 3);

    let jobs_by_name: Arc<RwLock<HashMap<String, JobInfo>>> = Arc::new(RwLock::new(HashMap::new()));
    let (tx, _rx) = tokio::sync::mpsc::channel::<QueuedJob>(1);
    let coordination = Arc::new(LocalJobCoordination::default());

    let job = QueuedJob {
        id,
        name: "no_such_job".to_string(),
        queue: "default".to_string(),
        payload,
        attempt: 1,
        max_attempts: 3,
        initial_backoff_ms: 10,
        tenant: None,
        cost_waited: false,
        #[cfg(feature = "telemetry-otlp")]
        traceparent: None,
        #[cfg(feature = "telemetry-otlp")]
        tracestate: None,
    };

    execute_local_job(job, &jobs_by_name, &tx, &state, &job_admin, &coordination).await;

    let record = store.get(key).await.unwrap().expect("record");
    assert_eq!(record.status, crate::job_tracking::TrackedJobStatus::Failed);

    clear_global_job_client();
}

#[test]
fn job_unique_key_and_identity_use_inner_args_for_tracked_payloads() {
    let inner = serde_json::json!({"account_id": 42, "principal_id": "user:7"});
    let wrapped = crate::job_tracking::wrap_tracked_payload("somehash", &inner);

    let uniqueness = JobUniqueness {
        by: vec!["account_id".to_string()],
        window: JobUniquenessWindow::Running,
    };
    assert_eq!(
        job_unique_key(&uniqueness, &wrapped),
        job_unique_key(&uniqueness, &inner),
        "the tracked envelope must not change the derived unique key"
    );

    let concurrency = JobConcurrency {
        limit: 1,
        key: Some("account_id".to_string()),
    };
    assert_eq!(
        job_concurrency_scope(&concurrency, &wrapped),
        job_concurrency_scope(&concurrency, &inner)
    );

    let (principal, _) = job_payload_identity(&wrapped);
    assert_eq!(
        principal.as_ref().map(crate::auth::PrincipalId::as_str),
        Some("user:7")
    );
}

#[test]
fn job_unique_key_and_identity_strip_the_version_envelope() {
    // A v1 job (raw args) and its versioned re-encoding must hash
    // identically so dedup still coalesces across a deploy that starts
    // wrapping payloads.
    let inner = serde_json::json!({"account_id": 42, "principal_id": "user:7"});
    let versioned = crate::payload_version::wrap(2, inner.clone());

    let uniqueness = JobUniqueness {
        by: Vec::new(),
        window: JobUniquenessWindow::Running,
    };
    assert_eq!(
        job_unique_key(&uniqueness, &versioned),
        job_unique_key(&uniqueness, &inner),
        "the version envelope must not change the derived unique key"
    );

    let by_field = JobUniqueness {
        by: vec!["account_id".to_string()],
        window: JobUniquenessWindow::Running,
    };
    assert_eq!(
        job_unique_key(&by_field, &versioned),
        job_unique_key(&by_field, &inner)
    );

    let concurrency = JobConcurrency {
        limit: 1,
        key: Some("account_id".to_string()),
    };
    assert_eq!(
        job_concurrency_scope(&concurrency, &versioned),
        job_concurrency_scope(&concurrency, &inner)
    );

    let (principal, _) = job_payload_identity(&versioned);
    assert_eq!(
        principal.as_ref().map(crate::auth::PrincipalId::as_str),
        Some("user:7")
    );

    // Composition: a tracked + versioned payload strips both envelopes.
    let tracked_versioned = crate::job_tracking::wrap_tracked_payload("h", &versioned);
    assert_eq!(
        job_unique_key(&uniqueness, &tracked_versioned),
        job_unique_key(&uniqueness, &inner),
        "tracked + versioned must strip both envelopes for key derivation"
    );
}

#[test]
fn job_unique_key_hashes_whole_payload_when_marker_field_is_not_an_envelope() {
    // A raw payload with a top-level `__autumn_schema_version` field is not a version
    // envelope (#1205). Key derivation hashes the whole object, so payloads that differ
    // only in a sibling field get distinct keys.
    let uniqueness = JobUniqueness {
        by: Vec::new(),
        window: JobUniquenessWindow::Running,
    };
    let a = serde_json::json!({"__autumn_schema_version": 5, "other": 1});
    let b = serde_json::json!({"__autumn_schema_version": 5, "other": 2});
    assert_ne!(
        job_unique_key(&uniqueness, &a),
        job_unique_key(&uniqueness, &b),
        "a marker field without the exact envelope shape must not be stripped"
    );
}

#[tokio::test]
async fn deduplicated_tracked_enqueue_fails_new_token_with_duplicate_message() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    let mut info = JobInfo::new("dedup_tracked", 1, 10, |_state, _payload| {
        Box::pin(async move { Ok(()) })
    });
    info.uniqueness = Some(JobUniqueness {
        by: Vec::new(),
        window: JobUniquenessWindow::Running,
    });
    start_local_runtime(
        vec![info],
        &state,
        &shutdown,
        1,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    let first = crate::job_tracking::enqueue_tracked("dedup_tracked", serde_json::json!({"x": 1}))
        .await
        .unwrap();
    let second = crate::job_tracking::enqueue_tracked("dedup_tracked", serde_json::json!({"x": 1}))
        .await
        .unwrap();
    assert_ne!(first.token, second.token);

    let store = crate::job_tracking::tracking_store_from_state(&state).expect("store installed");
    let key = crate::auth::hash_api_token(&second.token);
    let record = store.get(&key).await.unwrap().expect("record");
    assert_eq!(record.status, crate::job_tracking::TrackedJobStatus::Failed);
    assert_eq!(
        record.error.as_deref(),
        Some("An equivalent job is already in progress.")
    );

    shutdown.cancel();
    clear_global_job_client();
}

#[tokio::test]
async fn retryable_failure_leaves_tracked_record_running_final_attempt_settles_it() {
    static ATTEMPTS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    fn flaky_handler(
        _state: AppState,
        _payload: Value,
    ) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
        Box::pin(async move {
            let attempt = ATTEMPTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            let ctx = crate::job_tracking::JobContext::current();
            let _ = ctx.set_progress(10, None).await;
            if attempt < 2 {
                Err(AutumnError::internal_server_error(std::io::Error::other(
                    "transient",
                )))
            } else {
                Ok(())
            }
        })
    }

    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();
    ATTEMPTS.store(0, std::sync::atomic::Ordering::SeqCst);

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![JobInfo::new("flaky_tracked", 2, 10, flaky_handler)],
        &state,
        &shutdown,
        1,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    let handle = crate::job_tracking::enqueue_tracked("flaky_tracked", serde_json::json!({}))
        .await
        .unwrap();
    let store = crate::job_tracking::tracking_store_from_state(&state).unwrap();
    let key = crate::auth::hash_api_token(&handle.token);

    // Wait for attempt 1 to fail and its settle logic to run.
    timeout(Duration::from_secs(2), async {
        while ATTEMPTS.load(std::sync::atomic::Ordering::SeqCst) < 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("attempt 1 should run within 2s");
    tokio::time::sleep(Duration::from_millis(30)).await;

    let record = store.get(&key).await.unwrap().expect("record");
    assert_ne!(
        record.status,
        crate::job_tracking::TrackedJobStatus::Failed,
        "a retryable failure with attempts remaining must not settle the record"
    );

    // Wait for the retry (attempt 2) to succeed and settle the record.
    let record = timeout(Duration::from_secs(2), async {
        loop {
            if let Some(record) = store.get(&key).await.unwrap()
                && record.status == crate::job_tracking::TrackedJobStatus::Succeeded
            {
                return record;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("retry should succeed within 2s");
    assert_eq!(
        record.status,
        crate::job_tracking::TrackedJobStatus::Succeeded
    );

    shutdown.cancel();
    clear_global_job_client();
}

#[tokio::test]
async fn panic_marks_tracked_record_failed_with_generic_message_not_panic_detail() {
    fn panicking_handler(
        _state: AppState,
        _payload: Value,
    ) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
        Box::pin(async move { panic!("sensitive internal detail") })
    }

    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        // max_attempts = 3: proves a panic dead-letters immediately
        // regardless of remaining attempts, not just when it's the last one.
        vec![JobInfo::new("panicking_tracked", 3, 10, panicking_handler)],
        &state,
        &shutdown,
        1,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    let handle = crate::job_tracking::enqueue_tracked("panicking_tracked", serde_json::json!({}))
        .await
        .unwrap();
    let store = crate::job_tracking::tracking_store_from_state(&state).unwrap();
    let key = crate::auth::hash_api_token(&handle.token);

    let record = timeout(Duration::from_secs(2), async {
        loop {
            if let Some(record) = store.get(&key).await.unwrap()
                && record.status == crate::job_tracking::TrackedJobStatus::Failed
            {
                return record;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a panic should settle the record to failed within 2s");

    assert_eq!(
        record.error.as_deref(),
        Some(crate::job_tracking::GENERIC_FAILURE_MESSAGE)
    );
    assert!(
        !record
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("sensitive internal detail"),
        "the raw panic message must never reach the tracked record: {:?}",
        record.error
    );

    shutdown.cancel();
    clear_global_job_client();
}

#[tokio::test]
async fn local_unknown_job_name_records_failure_and_does_not_requeue() {
    let state = AppState::for_test().with_profile("dev");
    let jobs_by_name: Arc<RwLock<HashMap<String, JobInfo>>> = Arc::new(RwLock::new(HashMap::new()));
    let (tx, mut rx) = mpsc::channel(1);
    let job_admin = JobAdminMemoryBackend::new_for_test(32);
    let job_id = job_admin.record_enqueue_for_test("ghost", serde_json::json!({}), 1, 1);

    execute_local_job(
        QueuedJob {
            id: job_id.clone(),
            name: "ghost".to_string(),
            queue: "default".to_string(),
            payload: serde_json::json!({}),
            attempt: 1,
            max_attempts: 1,
            initial_backoff_ms: 1,
            tenant: None,
            cost_waited: false,
            #[cfg(feature = "telemetry-otlp")]
            traceparent: None,
            #[cfg(feature = "telemetry-otlp")]
            tracestate: None,
        },
        &jobs_by_name,
        &tx,
        &state,
        &job_admin,
        &Arc::new(LocalJobCoordination::default()),
    )
    .await;

    assert!(timeout(Duration::from_millis(25), rx.recv()).await.is_err());
    let snapshot = job_admin
        .snapshot(JobAdminQuery::default())
        .await
        .expect("snapshot");
    assert_eq!(snapshot.failed.total, 1);
    assert!(
        snapshot.failed.records[0]
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("unknown job")),
        "unknown job error message expected"
    );
}

// ── Postgres backend ──────────────────────────────────────────────────────

// Excluded under `sqlite`: the runtime pool is then a SQLite pool, `start_postgres_runtime`
// is a refusal stub, and these fixtures use hard-coded `postgres://` URLs. The refusal is
// covered by `sqlite_jobs_scheduler_e2e`.
#[cfg(all(feature = "db", not(feature = "sqlite")))]
mod pg {
    use super::*;
    use diesel_async::RunQueryDsl as _;

    // ── Pure-logic unit tests (no Postgres required) ──────────────────

    #[test]
    fn pg_config_default_visibility_timeout_is_thirty_seconds() {
        let config = crate::config::JobPostgresConfig::default();
        assert_eq!(config.visibility_timeout_ms, 30_000);
    }

    #[test]
    fn sql_row_retry_delay_is_capped_and_safe_for_bad_columns() {
        let state = AppState::for_test();
        for attempt in [i32::MIN, -1, 0, 1, 4, i32::MAX] {
            let delay = sql_row_retry_delay_ms(&state, 250, attempt);
            assert!(delay <= crate::backoff::DEFAULT_JOB_MAX_BACKOFF_MS);
        }
        assert_eq!(sql_row_retry_delay_ms(&state, -5, 3), 0);
    }

    /// `enqueue_in` (a relative delay) must reach the INSERT as
    /// `RelativeMs`, never as a Rust-computed absolute instant, so the
    /// database — not this host's clock — measures the deadline
    /// (issue #2111 follow-up). `enqueue_at` (an explicit instant) must
    /// pass through unchanged. A relative delay wins when both are given:
    /// `due_at` alongside it is only the future-filter/admin/replay
    /// bookkeeping instant, never the source of truth for the INSERT.
    #[test]
    fn pg_due_from_prefers_a_relative_delay_over_an_absolute_due_at() {
        let at = "2020-01-01T00:00:00Z".parse::<Timestamp>().unwrap();

        assert_eq!(pg_due_from(None, None), PgDueAt::Immediate);
        assert_eq!(pg_due_from(None, Some(at)), PgDueAt::Absolute(at));
        assert_eq!(
            pg_due_from(Some(Duration::from_secs(2)), None),
            PgDueAt::RelativeMs(2_000)
        );
        assert_eq!(
            pg_due_from(Some(Duration::from_secs(2)), Some(at)),
            PgDueAt::RelativeMs(2_000)
        );
    }

    /// A pathological delay must clamp the same way `due_at_from` already
    /// does, rather than let Postgres overflow computing
    /// `NOW() + delay INTERVAL` (its own `INTERVAL` is microseconds in an
    /// `i64`, a tighter bound than `i64::MAX` milliseconds).
    #[test]
    fn pg_due_from_clamps_an_overflowing_delay_instead_of_overflowing_postgres() {
        assert_eq!(
            pg_due_from(Some(Duration::from_secs(u64::MAX)), None),
            PgDueAt::Absolute(Timestamp::MAX)
        );
    }

    #[test]
    fn pg_interval_ms_caps_a_count_postgres_cannot_store() {
        assert_eq!(pg_interval_ms(60_000), 60_000);
        for huge in [213_000_000_000_000, u64::MAX] {
            assert_eq!(pg_interval_ms(huge), PG_MAX_RELATIVE_DELAY_MS);
        }
    }

    /// A sub-millisecond remainder must round up, never down: truncating
    /// (as `Duration::as_millis` does) could make `run_at` claimable
    /// before the caller's requested delay actually elapsed.
    #[test]
    fn pg_due_from_rounds_a_fractional_millisecond_delay_up_not_down() {
        assert_eq!(
            pg_due_from(Some(Duration::from_micros(1_900)), None),
            PgDueAt::RelativeMs(2),
            "1.9ms must round up to 2ms, not truncate down to 1ms"
        );
        assert_eq!(
            pg_due_from(Some(Duration::from_nanos(1)), None),
            PgDueAt::RelativeMs(1),
            "any positive sub-millisecond delay must round up to 1ms, never down to 0"
        );
        assert_eq!(
            pg_due_from(Some(Duration::from_secs(2)), None),
            PgDueAt::RelativeMs(2_000),
            "an exact millisecond value must round-trip unchanged"
        );
    }

    fn pg_test_row(id: &str, name: &str, attempt: i32, max_attempts: i32) -> PgJobRow {
        PgJobRow {
            id: id.to_owned(),
            name: name.to_owned(),
            queue: "default".to_owned(),
            payload: "{}".to_owned(),
            status: PG_STATUS_RUNNING.to_owned(),
            attempt,
            max_attempts,
            initial_backoff_ms: 1,
            enqueued_at: None,
            run_at: None,
            started_at: None,
            finished_at: None,
            claimed_by: Some("worker".to_owned()),
            claimed_at: None,
            last_error: None,
            #[cfg(feature = "telemetry-otlp")]
            traceparent: None,
            #[cfg(feature = "telemetry-otlp")]
            tracestate: None,
        }
    }

    #[test]
    fn pg_claim_transition_requires_affected_row() {
        assert!(!pg_claim_transition_applied(0));
        assert!(pg_claim_transition_applied(1));
    }

    #[test]
    fn pg_success_lifecycle_is_skipped_when_ack_does_not_apply() {
        let state = AppState::for_test().with_profile("dev");
        state.job_registry().register("slow_success");
        state.job_registry().record_enqueue("slow_success");
        state.job_registry().record_start("slow_success");
        let job_admin = JobAdminMemoryBackend::new_for_test(32);
        let job_id = job_admin.record_enqueue_for_test("slow_success", serde_json::json!({}), 1, 3);
        job_admin.record_start_for_test(&job_id, 1);

        assert!(!record_pg_lifecycle_ack_result(
            Ok(false),
            "slow_success",
            &job_id,
            1,
            "success",
            PgLifecycleRecord::Success,
            &state,
            &job_admin
        ));

        let status = state.job_registry().snapshot()["slow_success"].clone();
        assert_eq!(status.in_flight, 0);
        assert_eq!(status.total_successes, 0);
        let snapshot = job_admin.snapshot_sync(&JobAdminQuery::default());
        assert_eq!(snapshot.completed.total, 0);
        assert_eq!(snapshot.running.total, 0);
    }

    #[test]
    fn pg_success_lifecycle_is_recorded_after_ack_applies() {
        let state = AppState::for_test().with_profile("dev");
        state.job_registry().register("slow_success");
        state.job_registry().record_enqueue("slow_success");
        state.job_registry().record_start("slow_success");
        let job_admin = JobAdminMemoryBackend::new_for_test(32);
        let job_id = job_admin.record_enqueue_for_test("slow_success", serde_json::json!({}), 1, 3);
        job_admin.record_start_for_test(&job_id, 1);

        assert!(record_pg_lifecycle_ack_result(
            Ok(true),
            "slow_success",
            &job_id,
            1,
            "success",
            PgLifecycleRecord::Success,
            &state,
            &job_admin
        ));

        let status = state.job_registry().snapshot()["slow_success"].clone();
        assert_eq!(status.in_flight, 0);
        assert_eq!(status.total_successes, 1);
        let snapshot = job_admin.snapshot_sync(&JobAdminQuery::default());
        assert_eq!(snapshot.completed.total, 1);
        assert_eq!(snapshot.running.total, 0);
    }

    #[test]
    fn pg_terminal_failure_stale_eviction_defers_dead_letter_to_recovery() {
        // An Ok(false) ack on a final attempt means `pg_recover_stale_claims` already
        // dead-lettered the row and recorded the failure, dead letter and alert. The resuming
        // worker only balances in_flight and settles the admin record to Failed; recording
        // again would double-count one row on /actuator/jobs.
        let state = AppState::for_test().with_profile("dev");
        state.job_registry().register("slow_failure");
        state.job_registry().record_enqueue("slow_failure");
        state.job_registry().record_start("slow_failure");
        let job_admin = JobAdminMemoryBackend::new_for_test(32);
        let job_id = job_admin.record_enqueue_for_test("slow_failure", serde_json::json!({}), 1, 1);
        job_admin.record_start_for_test(&job_id, 1);

        assert!(!record_pg_lifecycle_ack_result(
            Ok(false),
            "slow_failure",
            &job_id,
            1,
            "failure",
            PgLifecycleRecord::Failure {
                error: "visibility timeout expired"
            },
            &state,
            &job_admin
        ));

        let status = state.job_registry().snapshot()["slow_failure"].clone();
        assert_eq!(status.in_flight, 0, "in_flight must be balanced");
        assert_eq!(
            status.total_failures, 0,
            "resuming worker must not re-record the failure stale recovery already counted"
        );
        assert_eq!(
            status.dead_letters, 0,
            "resuming worker must not re-record the dead-letter stale recovery already counted"
        );
        let snapshot = job_admin.snapshot_sync(&JobAdminQuery::default());
        assert_eq!(
            snapshot.failed.total, 1,
            "admin state (keyed per job_id, untouched by recovery) still moves to Failed"
        );
        assert_eq!(snapshot.running.total, 0);
    }

    #[test]
    fn pg_maintenance_stale_recovery_records_dead_letter_in_registry() {
        // Stale recovery can run on a replica that never started the job (the claiming
        // worker crashed elsewhere), so `in_flight` is 0 here. The maintenance loop still
        // records the dead letter so it shows on `/actuator/jobs`, where the alert points.
        // The real UPDATE ... RETURNING needs Postgres, so this replays the registry calls
        // the loop makes per recovered `failed` row.
        let state = AppState::for_test().with_profile("dev");
        state.job_registry().register("crashed_elsewhere");

        // What the maintenance loop runs per failed row.
        state.job_registry().record_failure(
            "crashed_elsewhere",
            "visibility timeout expired".to_owned(),
            true,
        );
        crate::alerts::notify_dead_lettered_job(
            &state,
            "crashed_elsewhere",
            "job-crashed-elsewhere-1",
            "visibility timeout expired",
        );

        let status = state.job_registry().snapshot()["crashed_elsewhere"].clone();
        assert_eq!(
            status.in_flight, 0,
            "recording a dead-letter for a job this process never started must not underflow in_flight"
        );
        assert_eq!(
            status.total_failures, 1,
            "stale-recovered dead-letter must increment total_failures"
        );
        assert_eq!(
            status.dead_letters, 1,
            "stale-recovered dead-letter must appear in the /actuator/jobs dead-letter count"
        );
        assert_eq!(
            status.last_error.as_deref(),
            Some("visibility timeout expired"),
            "snapshot must carry the stale-recovery reason as the last error"
        );
    }

    #[test]
    fn pg_failure_lifecycle_is_recorded_after_ack_applies() {
        let state = AppState::for_test().with_profile("dev");
        state.job_registry().register("slow_failure");
        state.job_registry().record_enqueue("slow_failure");
        state.job_registry().record_start("slow_failure");
        let job_admin = JobAdminMemoryBackend::new_for_test(32);
        let job_id = job_admin.record_enqueue_for_test("slow_failure", serde_json::json!({}), 1, 1);
        job_admin.record_start_for_test(&job_id, 1);

        assert!(record_pg_lifecycle_ack_result(
            Ok(true),
            "slow_failure",
            &job_id,
            1,
            "failure",
            PgLifecycleRecord::Failure {
                error: "worker failed"
            },
            &state,
            &job_admin
        ));

        let status = state.job_registry().snapshot()["slow_failure"].clone();
        assert_eq!(status.in_flight, 0);
        assert_eq!(status.total_failures, 1);
        assert_eq!(status.dead_letters, 1);
        let snapshot = job_admin.snapshot_sync(&JobAdminQuery::default());
        assert_eq!(snapshot.failed.total, 1);
        assert_eq!(
            snapshot.failed.records[0].last_error.as_deref(),
            Some("worker failed")
        );
    }

    #[test]
    fn pg_retry_lifecycle_is_recorded_after_ack_applies() {
        let state = AppState::for_test().with_profile("dev");
        state.job_registry().register("slow_retry");
        state.job_registry().record_enqueue("slow_retry");
        state.job_registry().record_start("slow_retry");
        let job_admin = JobAdminMemoryBackend::new_for_test(32);
        let job_id = job_admin.record_enqueue_for_test("slow_retry", serde_json::json!({}), 1, 3);
        job_admin.record_start_for_test(&job_id, 1);

        assert!(record_pg_lifecycle_ack_result(
            Ok(true),
            "slow_retry",
            &job_id,
            1,
            "failure",
            PgLifecycleRecord::Retry {
                error: "try again",
                attempt: 1,
                ready_at_ms: None,
            },
            &state,
            &job_admin
        ));

        let status = state.job_registry().snapshot()["slow_retry"].clone();
        assert_eq!(status.in_flight, 0);
        assert_eq!(status.total_failures, 0);
        assert_eq!(status.last_error.as_deref(), Some("try again"));
        let admin_status = job_admin
            .inner
            .read()
            .expect("job admin lock")
            .records
            .get(&job_id)
            .expect("admin record")
            .status;
        assert_eq!(admin_status, JobAdminStatus::Enqueued);
    }

    #[test]
    fn pg_retry_with_backoff_records_scheduled_not_ready_depth() {
        // A retry whose nack set `run_at = NOW() + backoff` is scheduled, not ready: no worker
        // can claim it until the backoff expires, so it must not count toward ready depth or
        // oldest-waiting age (same rule as enqueue, #965).
        let state = AppState::for_test().with_profile("dev");
        state.job_registry().register_on_queue("slow_retry", "work");
        state.job_registry().record_enqueue("slow_retry");
        state.job_registry().record_start("slow_retry");
        let job_admin = JobAdminMemoryBackend::new_for_test(32);
        let job_id = job_admin.record_enqueue_for_test("slow_retry", serde_json::json!({}), 1, 3);
        job_admin.record_start_for_test(&job_id, 1);

        // The nack UPDATE would set run_at ~60s out; carry that ready time.
        let ready_at_ms = u64::try_from(Timestamp::now().as_millisecond()).unwrap_or(0) + 60_000;
        assert!(record_pg_lifecycle_ack_result(
            Ok(true),
            "slow_retry",
            &job_id,
            1,
            "failure",
            PgLifecycleRecord::Retry {
                error: "try again",
                attempt: 1,
                ready_at_ms: Some(ready_at_ms),
            },
            &state,
            &job_admin
        ));

        let status = state.job_registry().snapshot()["slow_retry"].clone();
        assert_eq!(status.queued, 1, "the retry is tracked as queued");
        let snapshot = state.job_registry().queue_snapshot();
        let work = snapshot.get("work").expect("work queue tracked");
        assert_eq!(
            work.depth, 0,
            "a backed-off retry is not ready backlog until its run_at"
        );
        assert_eq!(
            work.oldest_waiting_age_ms, 0,
            "a backed-off retry must not age the ready queue"
        );
    }

    #[test]
    fn pg_retry_without_backoff_counts_as_ready_depth() {
        // A retry with no backoff (`ready_at_ms: None`) is due now and counts as ready depth.
        let state = AppState::for_test().with_profile("dev");
        state.job_registry().register_on_queue("fast_retry", "work");
        state.job_registry().record_enqueue("fast_retry");
        state.job_registry().record_start("fast_retry");
        let job_admin = JobAdminMemoryBackend::new_for_test(32);
        let job_id = job_admin.record_enqueue_for_test("fast_retry", serde_json::json!({}), 1, 3);
        job_admin.record_start_for_test(&job_id, 1);

        assert!(record_pg_lifecycle_ack_result(
            Ok(true),
            "fast_retry",
            &job_id,
            1,
            "failure",
            PgLifecycleRecord::Retry {
                error: "try again",
                attempt: 1,
                ready_at_ms: None,
            },
            &state,
            &job_admin
        ));

        let snapshot = state.job_registry().queue_snapshot();
        let work = snapshot.get("work").expect("work queue tracked");
        assert_eq!(
            work.depth, 1,
            "an immediate retry is due now and counts as ready backlog"
        );
    }

    #[test]
    fn pg_retry_refreshes_the_exact_mark_so_a_racing_cancel_does_not_hit_a_coincidental_collision()
    {
        // The Retry arm must refresh the job's `pg_marks_by_job_id` entry. With a stale entry
        // (the mark `record_start` already consumed), a cancel racing the retry removes
        // another job's mark that shares that millisecond and leaves the retry's mark behind.
        const SHARED_MARK: u64 = 5_000;
        const RETRY_MARK: u64 = 9_000;

        let state = AppState::for_test().with_profile("dev");
        state.job_registry().register_on_queue("racer", "work");

        let job_admin = JobAdminMemoryBackend::new_for_test(32);
        let job_id = job_admin.record_enqueue_for_test("racer", serde_json::json!({}), 1, 3);
        job_admin.record_start_for_test(&job_id, 1);

        // Two jobs happen to share one due millisecond.
        state.job_registry().record_pg_enqueue(
            "racer",
            &job_id,
            Some(SHARED_MARK),
            crate::actuator::PgMarkTimeline::Real,
        );
        state.job_registry().record_pg_enqueue(
            "racer",
            "job-b",
            Some(SHARED_MARK),
            crate::actuator::PgMarkTimeline::Real,
        );
        state.job_registry().record_pg_start("racer", &job_id);

        assert!(record_pg_lifecycle_ack_result(
            Ok(true),
            "racer",
            &job_id,
            1,
            "failure",
            PgLifecycleRecord::Retry {
                error: "try again",
                attempt: 1,
                ready_at_ms: Some(RETRY_MARK),
            },
            &state,
            &job_admin
        ));

        state
            .job_registry()
            .record_cancel_at_backend_offset("racer", &job_id, None, RETRY_MARK, 0);

        assert_eq!(
            state.job_registry().waiting_marks_for_test("racer"),
            vec![SHARED_MARK],
            "canceling the retried job must remove only its own refreshed retry \
                 mark, leaving the co-queued job's coincidentally-identical mark \
                 untouched"
        );
    }

    /// Regression for the Codex P2 raised on commit f3ef2ad: a backed-off
    /// retry's `ready_at_ms` (when `Some`) is `state.clock().now() + backoff`
    /// — this registry's own clock, only mirroring the nack UPDATE's real
    /// `NOW() + backoff` — not a real-time instant like an `enqueue_at`/
    /// `enqueue_in` mark. Tagging it [`crate::actuator::PgMarkTimeline::Real`]
    /// (as `record_pg_enqueue`'s old `Some`-implies-real-time heuristic did)
    /// makes eviction judge it against real time instead of the clock that
    /// actually governs it: with the registry clock pinned behind real time,
    /// enough real time can pass for a still-in-its-own-backoff-window retry
    /// mark to look "due" and become evictable, when the clock that actually
    /// measures it has not moved at all.
    #[test]
    fn pg_retry_with_backoff_mark_is_judged_on_the_registry_clock_not_real_time() {
        let state = AppState::for_test()
            .with_profile("dev")
            .with_clock(std::sync::Arc::new(crate::time::FixedClock::at(
                "2000-01-01T00:00:00Z".parse::<Timestamp>().unwrap(),
            )));
        state.job_registry().register_on_queue("slow_retry", "work");
        state.job_registry().record_enqueue("slow_retry");
        state.job_registry().record_start("slow_retry");
        let job_admin = JobAdminMemoryBackend::new_for_test(32);
        let job_id = job_admin.record_enqueue_for_test("slow_retry", serde_json::json!({}), 1, 3);
        job_admin.record_start_for_test(&job_id, 1);

        // `state.clock().now() + backoff`, as the retry site computes it: long past in real
        // time, but still inside its backoff on the frozen registry clock.
        let registry_now_ms = u64::try_from(state.clock().now().as_millisecond()).unwrap_or(0);
        let retry_mark = registry_now_ms + 60_000;

        assert!(record_pg_lifecycle_ack_result(
            Ok(true),
            "slow_retry",
            &job_id,
            1,
            "failure",
            PgLifecycleRecord::Retry {
                error: "try again",
                attempt: 1,
                ready_at_ms: Some(retry_mark),
            },
            &state,
            &job_admin
        ));

        // Force cap eviction with immediate fillers, which are due under either timeline.
        for i in 0..crate::actuator::JobRegistry::pg_marks_cap_for_test() {
            state.job_registry().record_pg_enqueue(
                "slow_retry",
                &format!("filler-{i}"),
                None,
                crate::actuator::PgMarkTimeline::Registry,
            );
        }

        assert!(
            state.job_registry().pg_mark_contains_id_for_test(&job_id),
            "a backed-off retry mark must never be evicted as 'due' just because \
                 real time has passed it, when the clock that actually governs it \
                 (the registry's own, frozen here) has not"
        );
    }

    #[test]
    fn pg_lifecycle_is_skipped_when_ack_errors() {
        let state = AppState::for_test().with_profile("dev");
        state.job_registry().register("slow_success");
        state.job_registry().record_enqueue("slow_success");
        state.job_registry().record_start("slow_success");
        let job_admin = JobAdminMemoryBackend::new_for_test(32);
        let job_id = job_admin.record_enqueue_for_test("slow_success", serde_json::json!({}), 1, 3);
        job_admin.record_start_for_test(&job_id, 1);

        assert!(!record_pg_lifecycle_ack_result(
            Err(AutumnError::internal_server_error_msg("ack failed")),
            "slow_success",
            &job_id,
            1,
            "success",
            PgLifecycleRecord::Success,
            &state,
            &job_admin
        ));

        let status = state.job_registry().snapshot()["slow_success"].clone();
        assert_eq!(status.in_flight, 1);
        assert_eq!(status.total_successes, 0);
    }

    #[test]
    fn pg_lifecycle_balances_inflight_on_stale_eviction() {
        // Ok(false) means stale recovery evicted the claim; in_flight must still drop.
        let state = AppState::for_test().with_profile("dev");
        state.job_registry().register("evicted_job");
        state.job_registry().record_enqueue("evicted_job");
        state.job_registry().record_start("evicted_job");
        let job_admin = JobAdminMemoryBackend::new_for_test(32);
        let job_id = job_admin.record_enqueue_for_test("evicted_job", serde_json::json!({}), 1, 3);
        job_admin.record_start_for_test(&job_id, 1);

        assert!(!record_pg_lifecycle_ack_result(
            Ok(false),
            "evicted_job",
            &job_id,
            1,
            "success",
            PgLifecycleRecord::Success,
            &state,
            &job_admin
        ));

        let status = state.job_registry().snapshot()["evicted_job"].clone();
        assert_eq!(
            status.in_flight, 0,
            "in_flight must be balanced after stale eviction"
        );
        assert_eq!(status.total_successes, 0);
        assert_eq!(
            status.last_error.as_deref(),
            Some("visibility timeout expired")
        );
        let admin_status = job_admin
            .inner
            .read()
            .expect("job admin lock")
            .records
            .get(&job_id)
            .expect("admin record")
            .status;
        assert_eq!(admin_status, JobAdminStatus::Retrying);
    }

    #[test]
    fn pg_terminal_stale_eviction_balances_inflight_without_double_recording() {
        // Ok(false) on a final attempt: stale recovery already dead-lettered the row and
        // recorded it. The worker only balances in_flight and settles admin to Failed (not
        // Retrying); recording again would double-count the row on /actuator/jobs.
        let state = AppState::for_test().with_profile("dev");
        state.job_registry().register("terminal_job");
        state.job_registry().record_enqueue("terminal_job");
        state.job_registry().record_start("terminal_job");
        let job_admin = JobAdminMemoryBackend::new_for_test(32);
        let job_id = job_admin.record_enqueue_for_test("terminal_job", serde_json::json!({}), 1, 1);
        job_admin.record_start_for_test(&job_id, 1);

        assert!(!record_pg_lifecycle_ack_result(
            Ok(false),
            "terminal_job",
            &job_id,
            1,
            "failure",
            PgLifecycleRecord::Failure {
                error: "handler timed out"
            },
            &state,
            &job_admin
        ));

        let status = state.job_registry().snapshot()["terminal_job"].clone();
        assert_eq!(status.in_flight, 0, "in_flight must be balanced");
        assert_eq!(
            status.total_failures, 0,
            "resuming worker must not re-record a failure stale recovery already counted"
        );
        assert_eq!(
            status.dead_letters, 0,
            "resuming worker must not re-record a dead-letter stale recovery already counted"
        );
        let admin_status = job_admin
            .inner
            .read()
            .expect("job admin lock")
            .records
            .get(&job_id)
            .expect("admin record")
            .status;
        assert_eq!(
            admin_status,
            JobAdminStatus::Failed,
            "admin must show Failed, not Retrying, after terminal stale eviction"
        );
    }

    #[test]
    fn pg_slow_worker_resume_after_stale_recovery_counts_dead_letter_once() {
        // One process runs both the maintenance loop and a worker. A final-attempt job runs
        // past the visibility timeout (slow, not crashed): recovery dead-letters it, then the
        // worker resumes and its ack returns Ok(false). The dead letter counts exactly once.
        let state = AppState::for_test().with_profile("dev");
        state.job_registry().register("slow_resumer");
        state.job_registry().record_enqueue("slow_resumer");
        // The worker started the job: in_flight == 1.
        state.job_registry().record_start("slow_resumer");
        let job_admin = JobAdminMemoryBackend::new_for_test(32);
        let job_id = job_admin.record_enqueue_for_test("slow_resumer", serde_json::json!({}), 1, 1);
        job_admin.record_start_for_test(&job_id, 1);

        // 1) Recovery dead-letters the row, as `pg_recover_stale_claims` does per failed row.
        record_recovered_failure(
            "slow_resumer",
            &job_id,
            1,
            "visibility timeout expired",
            &state,
            &job_admin,
        );
        crate::alerts::notify_dead_lettered_job(
            &state,
            "slow_resumer",
            &job_id,
            "visibility timeout expired",
        );

        // 2) The worker resumes; its ack finds the row already moved.
        assert!(!record_pg_lifecycle_ack_result(
            Ok(false),
            "slow_resumer",
            &job_id,
            1,
            "failure",
            PgLifecycleRecord::Failure {
                error: "handler returned error"
            },
            &state,
            &job_admin
        ));

        let status = state.job_registry().snapshot()["slow_resumer"].clone();
        assert_eq!(
            status.in_flight, 0,
            "in_flight must settle to 0 with no underflow after the worker resumes"
        );
        assert_eq!(
            status.total_failures, 1,
            "one DB row must count as exactly one failure, not two"
        );
        assert_eq!(
            status.dead_letters, 1,
            "one DB row must count as exactly one dead-letter, not two"
        );
        let admin_status = job_admin
            .inner
            .read()
            .expect("job admin lock")
            .records
            .get(&job_id)
            .expect("admin record")
            .status;
        assert_eq!(
            admin_status,
            JobAdminStatus::Failed,
            "the resuming worker still settles the admin record to Failed"
        );
    }

    #[test]
    fn pg_cancel_lifecycle_waits_for_ack() {
        let state = AppState::for_test().with_profile("dev");
        state.job_registry().register("cancel_me");
        state.job_registry().record_enqueue("cancel_me");

        assert!(!record_pg_cancel_after_ack(
            Ok(false),
            "cancel_me",
            "job-1",
            &state
        ));
        assert_eq!(state.job_registry().snapshot()["cancel_me"].queued, 1);

        assert!(record_pg_cancel_after_ack(
            Ok(true),
            "cancel_me",
            "job-1",
            &state
        ));
        assert_eq!(state.job_registry().snapshot()["cancel_me"].queued, 0);
    }

    #[test]
    fn pg_cancel_lifecycle_is_skipped_when_ack_errors() {
        let state = AppState::for_test().with_profile("dev");
        state.job_registry().register("cancel_me");
        state.job_registry().record_enqueue("cancel_me");

        assert!(!record_pg_cancel_after_ack(
            Err(AutumnError::internal_server_error_msg("ack failed")),
            "cancel_me",
            "job-1",
            &state
        ));
        assert_eq!(state.job_registry().snapshot()["cancel_me"].queued, 1);
    }

    #[test]
    fn pg_row_lifecycle_uses_row_identity_after_ack_applies() {
        let state = AppState::for_test().with_profile("dev");
        state.job_registry().register("row_success");
        state.job_registry().record_enqueue("row_success");
        state.job_registry().record_start("row_success");
        let job_admin = JobAdminMemoryBackend::new_for_test(32);
        let job_id = job_admin.record_enqueue_for_test("row_success", serde_json::json!({}), 1, 3);
        job_admin.record_start_for_test(&job_id, 1);
        let row = pg_test_row(&job_id, "row_success", 1, 3);

        assert!(record_pg_row_lifecycle_ack_result(
            Ok(true),
            &row,
            "success",
            PgLifecycleRecord::Success,
            &state,
            &job_admin
        ));

        let status = state.job_registry().snapshot()["row_success"].clone();
        assert_eq!(status.total_successes, 1);
        let snapshot = job_admin.snapshot_sync(&JobAdminQuery::default());
        assert_eq!(snapshot.completed.records[0].id, job_id);
    }

    #[test]
    fn pg_row_cancel_uses_row_identity_after_ack_applies() {
        let state = AppState::for_test().with_profile("dev");
        state.job_registry().register("row_cancel");
        state.job_registry().record_enqueue("row_cancel");
        let row = pg_test_row("row-cancel-1", "row_cancel", 1, 3);

        assert!(record_pg_row_cancel_after_ack(Ok(true), &row, &state));

        assert_eq!(state.job_registry().snapshot()["row_cancel"].queued, 0);
    }

    // Under `sqlite`, `start_postgres_runtime` refuses before it looks at the pool, so a
    // missing pool is only reachable here.
    #[cfg(not(feature = "sqlite"))]
    #[tokio::test]
    async fn pg_start_runtime_without_pool_fails_with_actionable_error() {
        let _guard = global_job_runtime_test_lock().lock().await;
        clear_global_job_client();

        let state = crate::AppState::for_test().with_profile("dev");
        let shutdown = tokio_util::sync::CancellationToken::new();
        let config = crate::config::JobConfig {
            backend: "postgres".to_string(),
            ..Default::default()
        };

        let error = start_runtime(
            vec![JobInfo {
                version: 1,
                name: "test_job".to_string(),
                max_attempts: 1,
                initial_backoff_ms: 1,
                queue: "default".to_string(),
                uniqueness: None,
                concurrency: None,
                handler: |_state, _payload| Box::pin(async move { Ok(()) }),
                timeout: None,
            }],
            &state,
            &shutdown,
            &config,
            true,
        )
        .expect_err("postgres backend must fail when no db pool is configured");

        assert!(
            error
                .to_string()
                .contains("jobs.backend=postgres requires a configured database"),
            "unexpected error: {error}"
        );
        assert!(global_job_client().is_none());
        clear_global_job_client();
    }

    // The sqlite arm of the same call. The enclosing `pg` module is excluded under `sqlite`,
    // so this never compiles; `sqlite_jobs_scheduler_e2e` covers the refusal.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_build_refuses_the_postgres_job_backend() {
        let _guard = global_job_runtime_test_lock().lock().await;
        clear_global_job_client();

        let state = crate::AppState::for_test().with_profile("dev");
        let shutdown = tokio_util::sync::CancellationToken::new();
        let config = crate::config::JobConfig {
            backend: "postgres".to_string(),
            ..Default::default()
        };

        let error = start_runtime(Vec::new(), &state, &shutdown, &config, true)
            .expect_err("the postgres job backend must refuse under the sqlite feature");

        assert!(
            error
                .to_string()
                .contains("jobs.backend=postgres is unsupported under the sqlite feature"),
            "unexpected error: {error}"
        );
        assert!(global_job_client().is_none());
        clear_global_job_client();
    }

    /// Issue #3995: only an error about one row or one transaction is kept
    /// out of the breaker's failures.
    #[test]
    fn only_row_and_transaction_sqlstates_are_not_an_outage() {
        #[derive(Debug)]
        struct Info(Option<&'static str>);
        impl diesel::result::DatabaseErrorInformation for Info {
            fn message(&self) -> &'static str {
                "22P05"
            }
            fn details(&self) -> Option<&str> {
                None
            }
            fn hint(&self) -> Option<&str> {
                None
            }
            fn table_name(&self) -> Option<&str> {
                None
            }
            fn column_name(&self) -> Option<&str> {
                None
            }
            fn constraint_name(&self) -> Option<&str> {
                None
            }
            fn statement_position(&self) -> Option<i32> {
                None
            }
            fn sqlstate(&self) -> Option<diesel::result::SqlState> {
                self.0.map(|code| code.parse().unwrap())
            }
        }
        let refused = |code| {
            pg_refused_the_row(&AutumnError::internal_server_error(
                diesel::result::Error::DatabaseError(
                    diesel::result::DatabaseErrorKind::Unknown,
                    Box::new(Info(code)),
                ),
            ))
        };
        for code in [
            "22P05", "22021", "22008", "23505", "23514", "54000", "25P02",
        ] {
            assert!(refused(Some(code)), "{code}");
        }
        // Shutdown, timeout, too many connections, disk full, read-only
        // server, missing table, lost connection.
        for code in [
            "57P01", "57014", "53300", "53100", "25006", "42P01", "08006",
        ] {
            assert!(!refused(Some(code)), "{code}");
        }
        assert!(!refused(None));
        assert!(!pg_refused_the_row(
            &AutumnError::internal_server_error_msg("pg job pool error: 22P05")
        ));
    }

    // ── Integration tests (Docker required) ───────────────────────────

    fn pg_test_pool(url: &str) -> PgPool {
        use diesel_async::pooled_connection::AsyncDieselConnectionManager;
        use diesel_async::pooled_connection::deadpool::Pool;
        let manager = AsyncDieselConnectionManager::<diesel_async::AsyncPgConnection>::new(url);
        Pool::builder(manager).max_size(4).build().unwrap()
    }

    async fn pg_run_migration(pool: &PgPool) {
        use diesel_async::SimpleAsyncConnection as _;

        let mut conn = pool.get().await.unwrap();

        // `batch_execute`, not `.split(';')`: the `add_queue_to_jobs` migration has a `;`
        // inside a `--` comment, and splitting there sends the rest of the comment as SQL.
        let sql1 = include_str!("../../migrations/20260513000000_create_job_queue/up.sql");
        conn.batch_execute(sql1).await.unwrap();

        let sql_trace =
            include_str!("../../migrations/20260519000000_add_trace_context_to_jobs/up.sql");
        conn.batch_execute(sql_trace).await.unwrap();

        let sql2 =
            include_str!("../../migrations/20260610000000_add_job_uniqueness_concurrency/up.sql");
        conn.batch_execute(sql2).await.unwrap();

        let sql_pending =
            include_str!("../../migrations/20260611000000_add_pending_unique_key_to_jobs/up.sql");
        conn.batch_execute(sql_pending).await.unwrap();

        let sql3 = include_str!("../../migrations/20260628000000_add_queue_to_jobs/up.sql");
        conn.batch_execute(sql3).await.unwrap();
    }

    fn unique_constraints(key: &str, window: JobUniquenessWindow) -> ResolvedJobConstraints {
        ResolvedJobConstraints {
            unique_key: Some(key.to_string()),
            unique_window: Some(window),
            ..ResolvedJobConstraints::default()
        }
    }

    fn limited_constraints(limit: u32, scope: Option<&str>) -> ResolvedJobConstraints {
        ResolvedJobConstraints {
            concurrency_limit: Some(limit),
            concurrency_scope: scope.map(str::to_owned),
            ..ResolvedJobConstraints::default()
        }
    }

    async fn pg_exec(pool: &PgPool, sql: &str) {
        let mut conn = pool.get().await.unwrap();
        diesel::sql_query(sql).execute(&mut *conn).await.unwrap();
    }

    #[test]
    fn pg_deferred_claim_sql_binds_the_same_three_parameters_as_the_plain_claim() {
        let plain = pg_claim_sql_single_queue();
        let deferred = pg_claim_sql_single_queue_deferred();
        for param in ["$1", "$2", "$3"] {
            assert!(plain.contains(param), "plain claim binds {param}");
            assert!(deferred.contains(param), "deferred claim binds {param}");
        }
        assert!(
            !deferred.contains("$4"),
            "diesel binds exactly three values"
        );
        // The skip scan must not filter parked names out of the run_at scan.
        assert!(deferred.contains("WITH RECURSIVE names"));
        assert!(deferred.contains("FOR UPDATE SKIP LOCKED"));
        assert!(deferred.contains("RETURNING id, name, queue"));
        assert_eq!(pg_single_queue_claim_sql(&[]), plain);
        assert_eq!(pg_single_queue_claim_sql(&["parked".to_owned()]), deferred);
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_deferred_claim_skips_parked_names_and_keeps_run_at_order() {
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");

        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;
        {
            use diesel_async::SimpleAsyncConnection as _;
            let mut conn = pool.get().await.unwrap();
            conn.batch_execute(include_str!(
                "../../migrations/20261026170000_add_jobs_queue_name_ready_index/up.sql"
            ))
            .await
            .unwrap();
        }

        // Parked backlog is the oldest work; `other` is later; `lim` is
        // capped at one running job and one is already running.
        pg_exec(
                &pool,
                "INSERT INTO autumn_jobs (id, name, status, run_at, queue, payload, \
                 concurrency_limit) VALUES \
                 ('p1', 'parked', 'enqueued', NOW() - interval '10 minutes', 'default', '{}', NULL), \
                 ('p2', 'parked', 'enqueued', NOW() - interval '9 minutes', 'default', '{}', NULL), \
                 ('l1', 'lim', 'enqueued', NOW() - interval '8 minutes', 'default', '{}', 1), \
                 ('o2', 'other', 'enqueued', NOW() - interval '6 minutes', 'default', '{}', NULL), \
                 ('o1', 'other', 'enqueued', NOW() - interval '7 minutes', 'default', '{}', NULL), \
                 ('f1', 'other', 'enqueued', NOW() + interval '1 hour', 'default', '{}', NULL)",
            )
            .await;
        pg_exec(
            &pool,
            "INSERT INTO autumn_jobs (id, name, status, run_at, queue, payload, claimed_at) \
                 VALUES ('r1', 'lim', 'running', NOW(), 'default', '{}', NOW())",
        )
        .await;

        let queues = ["default".to_string()];
        let parked = vec!["parked".to_string()];
        let first = pg_claim_next_job_except(&pool, &"w".into(), false, &queues, &parked)
            .await
            .expect("a runnable job exists behind the parked ones");
        assert_eq!(
            first.id, "o1",
            "earliest runnable job; parked and capped skipped"
        );
        let second = pg_claim_next_job_except(&pool, &"w".into(), false, &queues, &parked)
            .await
            .expect("the next runnable job");
        assert_eq!(second.id, "o2");
        assert!(
            pg_claim_next_job_except(&pool, &"w".into(), false, &queues, &parked)
                .await
                .is_none(),
            "parked, concurrency-capped and future jobs are not claimable"
        );

        // With nothing deferred the plain claim still takes the oldest job.
        let oldest = pg_claim_next_job(&pool, &"w".into(), false, &queues)
            .await
            .expect("parked job claimable once not deferred");
        assert_eq!(oldest.id, "p1");
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_enqueue_claim_ack_roundtrip() {
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");

        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;

        let job_id = uuid::Uuid::new_v4().to_string();
        pg_enqueue_job(
            &pool,
            job_id.clone(),
            "send_email",
            "default",
            serde_json::json!({ "user_id": 42 }),
            5,
            250,
            &ResolvedJobConstraints::default(),
        )
        .await
        .expect("enqueue should succeed");

        let claimed = pg_claim_next_job(
            &pool,
            &"test-worker".into(),
            false,
            &["default".to_string()],
        )
        .await
        .expect("claim should return a job");

        assert_eq!(claimed.id, job_id);
        assert_eq!(claimed.name, "send_email");
        assert_eq!(claimed.status, PG_STATUS_RUNNING);
        assert_eq!(claimed.attempt, 1);
        assert_eq!(claimed.claimed_by.as_deref(), Some("test-worker"));

        pg_ack_success(&pool, &job_id, &"test-worker".into())
            .await
            .expect("ack should succeed");

        let finished = pg_fetch_by_id(&pool, &job_id)
            .await
            .expect("job should exist after ack");
        assert_eq!(finished.status, PG_STATUS_COMPLETED);
        assert!(finished.finished_at.is_some());
        assert!(finished.claimed_by.is_none());
    }

    // #1025: a job with a future `run_at` is not delivered before it is due and is delivered
    // once after. A restart is modeled by dropping and reconnecting the pool mid-delay.
    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_delayed_enqueue_is_not_claimable_until_due_and_survives_restart() {
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");

        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;

        // An absolute due time (the `enqueue_at` shape), ~2s out.
        let job_id = uuid::Uuid::new_v4().to_string();
        let due = Timestamp::now() + SignedDuration::from_secs(2);
        pg_enqueue_job_at(
            &pool,
            job_id.clone(),
            "send_email",
            "default",
            serde_json::json!({ "user_id": 7 }),
            5,
            250,
            Some(due),
            None,
            &ResolvedJobConstraints::default(),
        )
        .await
        .expect("delayed enqueue should succeed");

        assert!(
            pg_claim_next_job(&pool, &"worker-1".into(), false, &["default".to_string()])
                .await
                .is_none(),
            "delayed job must not be claimable before its due time"
        );

        // Restart mid-delay.
        drop(pool);
        let pool = pg_test_pool(&url);
        assert!(
            pg_claim_next_job(&pool, &"worker-2".into(), false, &["default".to_string()])
                .await
                .is_none(),
            "delayed job must still be invisible right after a restart"
        );

        tokio::time::sleep(Duration::from_millis(2_500)).await;
        let claimed = pg_claim_next_job(&pool, &"worker-2".into(), false, &["default".to_string()])
            .await
            .expect("delayed job should be claimable once due");
        assert_eq!(claimed.id, job_id);
        assert_eq!(claimed.attempt, 1);
        assert!(
            pg_claim_next_job(&pool, &"worker-2".into(), false, &["default".to_string()])
                .await
                .is_none(),
            "a due job must be delivered to exactly one worker"
        );

        pg_ack_success(&pool, &job_id, &"worker-2".into())
            .await
            .expect("ack should succeed");
        let finished = pg_fetch_by_id(&pool, &job_id).await.expect("row exists");
        assert_eq!(finished.status, PG_STATUS_COMPLETED);
    }

    // #2111: a relative delay (`enqueue_in`) computes `run_at` on the database clock. `run_at`
    // reads `clock_timestamp()` and `enqueued_at` reads `NOW()`, so they differ slightly, and
    // `pg_insert_job` subtracts the time spent before the INSERT (see `RelativeDelay`). Hence
    // a tolerance below 2s rather than exact equality.
    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_relative_delay_computes_run_at_on_the_database_clock() {
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");

        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;

        let job_id = uuid::Uuid::new_v4().to_string();
        let relative_delay =
            RelativeDelay::new(Duration::from_secs(2), crate::time::monotonic_now());
        pg_enqueue_job_at(
            &pool,
            job_id.clone(),
            "send_email",
            "default",
            serde_json::json!({ "user_id": 7 }),
            5,
            250,
            None,
            Some(relative_delay),
            &ResolvedJobConstraints::default(),
        )
        .await
        .expect("relative-delay enqueue should succeed");

        let row = pg_fetch_by_id(&pool, &job_id).await.expect("row exists");
        let enqueued_at = row.enqueued_at.expect("enqueued_at is set");
        let run_at = row.run_at.expect("run_at is set for a delayed enqueue");
        let bound_delay = run_at.duration_since(enqueued_at);
        assert!(
            bound_delay >= SignedDuration::from_millis(1_000)
                && bound_delay < SignedDuration::from_millis(2_500),
            "run_at must be ~2s after enqueued_at, minus at most the pool-checkout/eviction \
                 gap before the INSERT (got {bound_delay}), computed by the database, not \
                 stamped from a Rust-side clock read"
        );
    }

    // `pg_enqueue_on_conn_at` runs inside the caller's transaction, where `NOW()` is fixed at
    // transaction start. `run_at` must measure the delay from this call, not from there.
    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_on_conn_relative_delay_ignores_how_long_the_transaction_was_already_open() {
        use diesel_async::AsyncConnection as _;
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");

        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;

        let job_id = uuid::Uuid::new_v4().to_string();
        let job_id_for_insert = job_id.clone();
        let mut conn = pool.get().await.unwrap();
        // `enqueued_at` is `NOW()`, fixed at transaction start, so it would include the 3s
        // sleep. Anchor on a clock read taken right before the call instead; a read after
        // `pg_fetch_by_id` would add commit and fetch latency.
        let call_time = conn
            .transaction::<Timestamp, diesel::result::Error, _>(async move |conn| {
                // Long enough that a `NOW()`-based 2s delay would already be due.
                tokio::time::sleep(Duration::from_secs(3)).await;
                let call_time = Timestamp::now();
                let relative_delay =
                    RelativeDelay::new(Duration::from_secs(2), crate::time::monotonic_now());
                pg_enqueue_on_conn_at(
                    conn,
                    job_id_for_insert,
                    "send_email",
                    "default",
                    serde_json::json!({ "user_id": 7 }),
                    5,
                    250,
                    None,
                    Some(relative_delay),
                    &ResolvedJobConstraints::default(),
                )
                .await
                .expect("relative-delay on-conn enqueue should succeed");
                Ok(call_time)
            })
            .await
            .expect("transaction should commit");

        let row = pg_fetch_by_id(&pool, &job_id).await.expect("row exists");
        let run_at = row.run_at.expect("run_at is set for a delayed enqueue");
        let bound_delay = run_at.duration_since(call_time);
        assert!(
            bound_delay >= SignedDuration::from_millis(1_000)
                && bound_delay < SignedDuration::from_millis(2_500),
            "run_at must be ~2s after the enqueue call (got {bound_delay}), not shrunk by \
                 the 3s the transaction was already open before that call"
        );
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_claim_drains_higher_priority_queue_first() {
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;

        // Low-priority work enqueued first, the critical job after it.
        pg_enqueue_job(
            &pool,
            "low-1".to_string(),
            "bulk",
            "low",
            serde_json::json!({}),
            5,
            250,
            &ResolvedJobConstraints::default(),
        )
        .await
        .expect("enqueue low");
        pg_enqueue_job(
            &pool,
            "crit-1".to_string(),
            "urgent",
            "critical",
            serde_json::json!({}),
            5,
            250,
            &ResolvedJobConstraints::default(),
        )
        .await
        .expect("enqueue critical");

        // Strict priority: critical drains before low despite enqueue order,
        // and each row carries (round-trips) its queue.
        let order = [
            "critical".to_string(),
            "default".to_string(),
            "low".to_string(),
        ];
        let first = pg_claim_next_job(&pool, &"w1".into(), false, &order)
            .await
            .expect("first claim");
        assert_eq!(first.id, "crit-1");
        assert_eq!(first.queue, "critical");
        let second = pg_claim_next_job(&pool, &"w1".into(), false, &order)
            .await
            .expect("second claim");
        assert_eq!(second.id, "low-1");
        assert_eq!(second.queue, "low");
    }

    /// Queue order for the multi-queue claim tests (issue #3182).
    fn pg_three_queues() -> Vec<String> {
        ["critical", "default", "low"].map(str::to_owned).to_vec()
    }

    /// Returns the URL of a Postgres 16 server that loads
    /// `pg_stat_statements`.
    ///
    /// Set `JOB_CLAIM_TEST_DATABASE_URL` to use a different server. That
    /// server must load `pg_stat_statements`. The claim tests drop
    /// `autumn_jobs` on that server.
    async fn pg_claim_test_url() -> (
        String,
        Option<testcontainers::ContainerAsync<testcontainers_modules::postgres::Postgres>>,
    ) {
        use testcontainers::ImageExt as _;
        use testcontainers::runners::AsyncRunner as _;

        if let Ok(url) = std::env::var("JOB_CLAIM_TEST_DATABASE_URL") {
            return (url, None);
        }
        let container = testcontainers_modules::postgres::Postgres::default()
            .with_tag("16-alpine")
            .with_cmd([
                "-c",
                "fsync=off",
                "-c",
                "shared_preload_libraries=pg_stat_statements",
            ])
            .start()
            .await
            .unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
        (url, Some(container))
    }

    /// Drop `autumn_jobs` and create it again from the migrations, with
    /// all of its indexes.
    async fn pg_reset_jobs_table(pool: &PgPool) {
        pg_exec(pool, "DROP TABLE IF EXISTS autumn_jobs").await;
        pg_run_migration(pool).await;
        pg_exec(
            pool,
            include_str!("../../migrations/20261026170000_add_jobs_queue_name_ready_index/up.sql"),
        )
        .await;
    }

    /// The generic plan of the multi-queue claim. Diesel binds parameters,
    /// so Postgres can use this plan.
    async fn pg_multi_queue_claim_generic_plan(pool: &PgPool) -> String {
        use diesel_async::SimpleAsyncConnection as _;

        #[derive(diesel::QueryableByName)]
        struct Line {
            #[diesel(sql_type = diesel::sql_types::Text, column_name = "QUERY PLAN")]
            line: String,
        }

        let mut conn = pool.get().await.unwrap();
        conn.batch_execute(&format!(
            "SET plan_cache_mode = force_generic_plan; \
                 PREPARE claim(text, text[], text[]) AS {}",
            pg_claim_sql()
        ))
        .await
        .unwrap();
        let plan = diesel::sql_query(
            "EXPLAIN (COSTS OFF) EXECUTE claim('w', '{critical,default,low}', '{}')",
        )
        .load::<Line>(&mut *conn)
        .await
        .unwrap()
        .into_iter()
        .map(|l| l.line)
        .collect::<Vec<_>>()
        .join("\n");
        conn.batch_execute("DEALLOCATE claim; RESET plan_cache_mode")
            .await
            .unwrap();
        plan
    }

    #[test]
    fn pg_multi_queue_claim_orders_only_by_queue_position() {
        // Each probe returns one row at most. A second sort key makes
        // Postgres run (and lock) the probe of the next queue too.
        assert!(
            pg_claim_sql().contains("ORDER BY q.ord LIMIT 1"),
            "the claim must stop at the first queue that has a row"
        );
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_multi_queue_claim_does_not_lock_lower_queue_heads() {
        use diesel_async::SimpleAsyncConnection as _;

        let (url, _container) = pg_claim_test_url().await;
        let pool = pg_test_pool(&url);
        pg_reset_jobs_table(&pool).await;
        pg_exec(
            &pool,
            "INSERT INTO autumn_jobs (id, name, queue) VALUES \
                 ('c1', 'j', 'critical'), ('d1', 'j', 'default'), ('l1', 'j', 'low')",
        )
        .await;

        // Worker 1 claims and keeps its transaction open.
        let mut held = pool.get().await.unwrap();
        held.batch_execute("BEGIN").await.unwrap();
        let first = diesel::sql_query(pg_claim_sql())
            .bind::<diesel::sql_types::Text, _>("w1")
            .bind::<diesel::sql_types::Array<diesel::sql_types::Text>, _>(pg_three_queues())
            .bind::<diesel::sql_types::Array<diesel::sql_types::Text>, _>(Vec::<String>::new())
            .get_result::<PgJobRow>(&mut *held)
            .await
            .unwrap();
        assert_eq!(first.id, "c1");

        // Worker 2 must get the default head, not skip it for `low`.
        let second = pg_claim_next_job(&pool, &"w2".into(), false, &pg_three_queues())
            .await
            .expect("a job is claimable");
        assert_eq!(
            second.id, "d1",
            "the claim locked the head of a queue it did not claim from"
        );
        held.batch_execute("ROLLBACK").await.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    #[allow(clippy::cast_precision_loss)]
    async fn pg_multi_queue_claim_cost_stays_flat_as_the_backlog_grows() {
        #[derive(diesel::QueryableByName)]
        struct Stats {
            #[diesel(sql_type = diesel::sql_types::BigInt)]
            calls: i64,
            #[diesel(sql_type = diesel::sql_types::BigInt)]
            buffers: i64,
            #[diesel(sql_type = diesel::sql_types::BigInt)]
            temp_written: i64,
        }
        const CLAIMS: i64 = 20;
        let (url, _container) = pg_claim_test_url().await;
        let pool = pg_test_pool(&url);
        pg_exec(&pool, "CREATE EXTENSION IF NOT EXISTS pg_stat_statements").await;

        // `critical` is empty, so each claim must fall through to `default`.
        let mut per_claim = Vec::new();
        for backlog in [2_000, 20_000, 100_000] {
            pg_reset_jobs_table(&pool).await;
            pg_exec(
                &pool,
                &format!(
                    "INSERT INTO autumn_jobs (id, name, queue, run_at) \
                         SELECT 'j' || g, 'n' || (g % 7), \
                                CASE WHEN g % 50 = 0 THEN 'low' ELSE 'default' END, \
                                NOW() - g * interval '1 second' \
                         FROM generate_series(1, {backlog}) g"
                ),
            )
            .await;
            pg_exec(&pool, "ANALYZE autumn_jobs").await;

            let plan = pg_multi_queue_claim_generic_plan(&pool).await;
            assert!(
                plan.contains("idx_autumn_jobs_queue_ready"),
                "backlog {backlog}: each queue probe must use the queue index:\n{plan}"
            );
            assert!(
                !plan.contains("Sort"),
                "backlog {backlog}: the claim must not sort:\n{plan}"
            );

            pg_exec(&pool, "SELECT pg_stat_statements_reset()").await;
            let mut previous = None;
            for _ in 0..CLAIMS {
                let job = pg_claim_next_job(&pool, &"w".into(), false, &pg_three_queues())
                    .await
                    .expect("the backlog has ready jobs");
                assert_eq!(job.queue, "default");
                let run_at = job.run_at.expect("a claimed row has run_at");
                assert!(previous <= Some(run_at), "oldest job first");
                previous = Some(run_at);
            }

            let mut conn = pool.get().await.unwrap();
            let stats = diesel::sql_query(
                "SELECT calls, (shared_blks_hit + shared_blks_read) AS buffers, \
                            temp_blks_written AS temp_written \
                     FROM pg_stat_statements \
                     WHERE dbid = (SELECT oid FROM pg_database WHERE datname = current_database()) \
                       AND query LIKE 'UPDATE autumn_jobs%' AND query LIKE '%claimed_by%'",
            )
            .get_result::<Stats>(&mut *conn)
            .await
            .unwrap();
            assert_eq!(stats.calls, CLAIMS);
            assert_eq!(
                stats.temp_written, 0,
                "backlog {backlog}: the claim spilled"
            );
            per_claim.push((backlog, stats.buffers as f64 / CLAIMS as f64));
        }

        let small = per_claim[0].1;
        for (backlog, buffers) in &per_claim {
            assert!(
                *buffers <= small.mul_add(2.0, 16.0),
                "buffers per claim grow with the backlog: {per_claim:?} \
                     (backlog {backlog})"
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    #[allow(clippy::await_holding_lock)]
    async fn pg_enqueue_on_conn_circuit_breaker() {
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        let _lock = crate::circuit_breaker::TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::circuit_breaker::global_registry().clear();

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");

        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;

        let policy = crate::circuit_breaker::CircuitBreakerPolicy {
            failure_ratio_threshold: 0.5,
            sample_window: Duration::from_secs(10),
            minimum_sample_count: 3,
            open_duration: Duration::from_secs(60),
            half_open_trial_count: 2,
            ..crate::circuit_breaker::CircuitBreakerPolicy::default()
        };
        let breaker = crate::circuit_breaker::global_registry().get_or_create("job_queue", policy);

        let mut settings = std::collections::HashMap::new();
        settings.insert("send_email".to_string(), JobRuntimeSettings::basic(5, 250));

        let client = JobClient {
            local_sender: None,
            local_coordination: None,
            #[cfg(feature = "redis")]
            redis: None,
            #[cfg(feature = "postgres")]
            pg_pool: Some(pool.clone()),
            #[cfg(feature = "sqlite")]
            sqlite: None,
            registry: crate::actuator::JobRegistry::new(),
            job_admin: JobAdminMemoryBackend::new_for_test(32),
            default_max_attempts: 1,
            default_initial_backoff_ms: 1000,
            per_job_settings: settings,
            interceptor: None,
            entropy: std::sync::Arc::new(crate::entropy::OsEntropy),
            clock: std::sync::Arc::new(crate::time::SystemClock),
            resilience_config: None,
            #[cfg(feature = "postgres")]
            shard_local: false,
        };

        let mut conn = pool.get().await.unwrap();

        let res = client
            .enqueue_on_conn(
                "send_email",
                serde_json::json!({ "user_id": 42 }),
                &mut conn,
            )
            .await;
        assert!(res.is_ok());
        assert_eq!(
            breaker.state(),
            crate::circuit_breaker::CircuitState::Closed
        );

        // Kill the backend so three enqueues fail and trip the breaker.
        for _ in 0..3 {
            let mut conn_fail = pool.get().await.unwrap();
            let _ = diesel::sql_query("SELECT pg_terminate_backend(pg_backend_pid())")
                .execute(&mut conn_fail)
                .await;
            let res = client
                .enqueue_on_conn(
                    "send_email",
                    serde_json::json!({ "user_id": 42 }),
                    &mut conn_fail,
                )
                .await;
            assert!(res.is_err());
        }

        assert_eq!(breaker.state(), crate::circuit_breaker::CircuitState::Open);

        // Fails fast on the open breaker, without touching the connection.
        let res = client
            .enqueue_on_conn(
                "send_email",
                serde_json::json!({ "user_id": 42 }),
                &mut conn,
            )
            .await;
        assert!(res.is_err());
        assert!(res.err().unwrap().to_string().contains("circuit breaker"));

        crate::circuit_breaker::global_registry().clear();
    }

    /// Issue #3995: a row that Postgres refuses is not an outage. It fails
    /// its own enqueue and leaves the shared `job_queue` breaker closed, on
    /// the single, batched and transactional paths. A dead queue table still
    /// opens the breaker.
    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    #[allow(clippy::await_holding_lock, clippy::too_many_lines)]
    async fn pg_refused_rows_do_not_open_the_job_queue_breaker() {
        use crate::circuit_breaker::{CircuitBreakerPolicy, CircuitState, global_registry};
        use diesel_async::SimpleAsyncConnection as _;

        let _lock = crate::circuit_breaker::TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        global_registry().clear();

        let (url, _container) = pg_claim_test_url().await;
        let pool = pg_test_pool(&url);
        pool.get()
            .await
            .unwrap()
            .batch_execute("DROP TABLE IF EXISTS autumn_jobs")
            .await
            .unwrap();
        pg_run_migration(&pool).await;

        let policy = CircuitBreakerPolicy {
            failure_ratio_threshold: 0.5,
            minimum_sample_count: 3,
            ..CircuitBreakerPolicy::default()
        };
        let breaker = global_registry().get_or_create("job_queue", policy);

        let mut unique = JobRuntimeSettings::basic(5, 250);
        unique.uniqueness = Some(JobUniqueness {
            by: vec!["text".to_owned()],
            window: JobUniquenessWindow::Running,
        });
        let client = JobClient {
            local_sender: None,
            local_coordination: None,
            #[cfg(feature = "redis")]
            redis: None,
            pg_pool: Some(pool.clone()),
            #[cfg(feature = "sqlite")]
            sqlite: None,
            registry: crate::actuator::JobRegistry::new(),
            job_admin: JobAdminMemoryBackend::new_for_test(32),
            default_max_attempts: 1,
            default_initial_backoff_ms: 1000,
            per_job_settings: std::collections::HashMap::from([
                ("note".to_owned(), JobRuntimeSettings::basic(5, 250)),
                ("unique_note".to_owned(), unique),
            ]),
            interceptor: None,
            entropy: std::sync::Arc::new(crate::entropy::OsEntropy),
            clock: std::sync::Arc::new(crate::time::SystemClock),
            resilience_config: None,
            shard_local: false,
        };

        let nul = serde_json::json!({ "text": "a\u{0}b" });
        // Too large for a btree index row (SQLSTATE 54000). Postgres
        // compresses a repeated string, so the text must not repeat.
        let long_text: String = (0..400).map(|_| uuid::Uuid::new_v4().to_string()).collect();
        let long_key = serde_json::json!({ "text": long_text });

        for _ in 0..5 {
            let error = client.enqueue("note", nul.clone()).await.unwrap_err();
            assert!(
                error.to_string().contains("pg job enqueue failed"),
                "{error}"
            );
        }
        assert_eq!(breaker.state(), CircuitState::Closed, "single row");

        for _ in 0..5 {
            let error = client
                .enqueue("unique_note", long_key.clone())
                .await
                .unwrap_err();
            assert!(error.to_string().contains("index row"), "{error}");
        }
        assert_eq!(breaker.state(), CircuitState::Closed, "long unique key");

        for _ in 0..5 {
            let results = client
                .enqueue_many_due("note", vec![(nul.clone(), None)])
                .await;
            assert!(results.iter().all(Result::is_err));
        }
        assert_eq!(breaker.state(), CircuitState::Closed, "batch");

        let mut conn = pool.get().await.unwrap();
        for _ in 0..5 {
            assert!(
                client
                    .enqueue_on_conn("note", nul.clone(), &mut conn)
                    .await
                    .is_err()
            );
        }
        assert_eq!(breaker.state(), CircuitState::Closed, "on conn");

        // An aborted transaction refuses each statement (SQLSTATE 25P02).
        conn.batch_execute("BEGIN").await.unwrap();
        assert!(conn.batch_execute("SELECT 1/0").await.is_err());
        for _ in 0..5 {
            assert!(
                client
                    .enqueue_on_conn("note", serde_json::json!({}), &mut conn)
                    .await
                    .is_err()
            );
        }
        conn.batch_execute("ROLLBACK").await.unwrap();
        assert_eq!(breaker.state(), CircuitState::Closed, "aborted transaction");

        let healthy = serde_json::json!({ "text": "ok" });
        client.enqueue("note", healthy.clone()).await.unwrap();
        // The second one is a duplicate. It is a success too.
        for _ in 0..2 {
            client
                .enqueue_on_conn("unique_note", healthy.clone(), &mut conn)
                .await
                .unwrap();
        }

        // A queue table that is gone is an outage. Each refused row counted
        // as a success, so start from a clean window.
        global_registry().clear();
        let breaker = global_registry().get_or_create("job_queue", breaker.config());
        conn.batch_execute("DROP TABLE autumn_jobs").await.unwrap();
        for _ in 0..3 {
            assert!(client.enqueue("note", healthy.clone()).await.is_err());
        }
        assert_eq!(breaker.state(), CircuitState::Open, "missing table");
        global_registry().clear();
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_skip_locked_prevents_double_claim_of_same_job() {
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");

        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;

        pg_enqueue_job(
            &pool,
            uuid::Uuid::new_v4().to_string(),
            "send_email",
            "default",
            serde_json::json!({}),
            5,
            250,
            &ResolvedJobConstraints::default(),
        )
        .await
        .unwrap();

        let order = ["default".to_string()];
        let (worker_a, worker_b) = (
            crate::job::WorkerId::from("worker-a"),
            crate::job::WorkerId::from("worker-b"),
        );
        let (claim_a, claim_b) = tokio::join!(
            pg_claim_next_job(&pool, &worker_a, false, &order),
            pg_claim_next_job(&pool, &worker_b, false, &order)
        );

        let both = claim_a.is_some() && claim_b.is_some();
        assert!(!both, "two workers must not claim the same job");
        let one = claim_a.is_some() || claim_b.is_some();
        assert!(one, "at least one worker should claim the job");
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_failure_retries_with_backoff_then_dead_letters() {
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");

        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;

        let job_id = uuid::Uuid::new_v4().to_string();
        pg_enqueue_job(
            &pool,
            job_id.clone(),
            "flaky",
            "default",
            serde_json::json!({}),
            2,
            1,
            &ResolvedJobConstraints::default(),
        )
        .await
        .unwrap();

        // Attempt 1: claim and fail
        let job = pg_claim_next_job(&pool, &"worker-1".into(), false, &["default".to_string()])
            .await
            .expect("first claim should succeed");
        assert_eq!(job.attempt, 1);
        pg_nack_failure(
            &pool,
            &job_id,
            &"worker-1".into(),
            "first failure",
            &job,
            None,
            u64::try_from(job.initial_backoff_ms).unwrap_or(0),
        )
        .await
        .unwrap();

        let after_first = pg_fetch_by_id(&pool, &job_id).await.unwrap();
        assert_eq!(after_first.status, PG_STATUS_ENQUEUED);
        assert_eq!(after_first.attempt, 2);

        // Skip the backoff.
        pg_exec(
            &pool,
            &format!("UPDATE autumn_jobs SET run_at = NOW() WHERE id = '{job_id}'"),
        )
        .await;

        // Attempt 2: claim and fail again (max_attempts = 2 → dead-letter)
        let job2 = pg_claim_next_job(&pool, &"worker-1".into(), false, &["default".to_string()])
            .await
            .expect("second claim should succeed");
        assert_eq!(job2.attempt, 2);
        pg_nack_failure(
            &pool,
            &job_id,
            &"worker-1".into(),
            "second failure",
            &job2,
            None,
            u64::try_from(job2.initial_backoff_ms).unwrap_or(0),
        )
        .await
        .unwrap();

        let final_row = pg_fetch_by_id(&pool, &job_id).await.unwrap();
        assert_eq!(final_row.status, PG_STATUS_FAILED);
        assert_eq!(final_row.last_error.as_deref(), Some("second failure"));
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_stale_claim_requeues_within_visibility_timeout() {
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");

        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;

        let job_id = uuid::Uuid::new_v4().to_string();
        pg_enqueue_job(
            &pool,
            job_id.clone(),
            "crashy",
            "default",
            serde_json::json!({}),
            3,
            1,
            &ResolvedJobConstraints::default(),
        )
        .await
        .unwrap();

        let _ = pg_claim_next_job(
            &pool,
            &"crashed-worker".into(),
            false,
            &["default".to_string()],
        )
        .await
        .unwrap();

        // Expire the claim.
        pg_exec(&pool, &format!(
                "UPDATE autumn_jobs SET claimed_at = NOW() - INTERVAL '1 hour' WHERE id = '{job_id}'"
            )).await;

        // 1s visibility timeout.
        pg_recover_stale_claims(
            &pool,
            1_000,
            &AppState::for_test(),
            &JobAdminMemoryBackend::new(),
        )
        .await;

        let row = pg_fetch_by_id(&pool, &job_id).await.unwrap();
        assert_eq!(
            row.status, PG_STATUS_ENQUEUED,
            "stale job should be re-enqueued"
        );
        assert_eq!(row.attempt, 2, "attempt should be incremented");
        assert!(row.claimed_by.is_none(), "claim should be cleared");
        assert!(
            row.claimed_at.is_none(),
            "claim timestamp should be cleared"
        );
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    #[allow(clippy::too_many_lines)] // One setup per status group.
    async fn pg_job_admin_snapshot_returns_all_status_groups() {
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;
        let w1 = crate::job::WorkerId::from("w1");

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");

        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;

        // Enqueued
        pg_enqueue_job(
            &pool,
            "enq-1".to_string(),
            "digest",
            "default",
            serde_json::json!({}),
            5,
            250,
            &ResolvedJobConstraints::default(),
        )
        .await
        .unwrap();

        // Running: enqueue then claim (don't ack)
        pg_enqueue_job(
            &pool,
            "run-1".to_string(),
            "reindex",
            "default",
            serde_json::json!({}),
            5,
            250,
            &ResolvedJobConstraints::default(),
        )
        .await
        .unwrap();
        let _ = pg_claim_next_job(&pool, &w1, false, &["default".to_string()]).await;

        // Completed
        pg_enqueue_job(
            &pool,
            "cmp-1".to_string(),
            "send_email",
            "default",
            serde_json::json!({}),
            5,
            250,
            &ResolvedJobConstraints::default(),
        )
        .await
        .unwrap();
        // Backdate so this claim takes cmp-1 rather than enq-1.
        pg_exec(
            &pool,
            "UPDATE autumn_jobs SET run_at = NOW() - INTERVAL '1 second' WHERE id = 'cmp-1'",
        )
        .await;
        let job_c = pg_claim_next_job(&pool, &w1, false, &["default".to_string()])
            .await
            .expect("completed job to claim");
        pg_ack_success(&pool, &job_c.id, &w1).await.unwrap();

        // Failed
        pg_enqueue_job(
            &pool,
            "fail-1".to_string(),
            "webhook",
            "default",
            serde_json::json!({}),
            1,
            1,
            &ResolvedJobConstraints::default(),
        )
        .await
        .unwrap();
        pg_exec(
            &pool,
            "UPDATE autumn_jobs SET run_at = NOW() - INTERVAL '1 second' WHERE id = 'fail-1'",
        )
        .await;
        let job_f = pg_claim_next_job(&pool, &w1, false, &["default".to_string()])
            .await
            .expect("failed job to claim");
        pg_nack_failure(
            &pool,
            &job_f.id,
            &w1,
            "server down",
            &job_f,
            None,
            u64::try_from(job_f.initial_backoff_ms).unwrap_or(0),
        )
        .await
        .unwrap();

        let backend = PgJobAdminBackend {
            pool: pool.clone(),
            registry: crate::actuator::JobRegistry::new(),
            clock: std::sync::Arc::new(crate::time::SystemClock),
        };
        let snapshot = backend.snapshot(JobAdminQuery::default()).await.unwrap();

        assert!(
            snapshot.enqueued.total >= 1,
            "expected at least one enqueued"
        );
        assert!(snapshot.running.total >= 1, "expected at least one running");
        assert!(
            snapshot.completed.total >= 1,
            "expected at least one completed"
        );
        assert!(snapshot.failed.total >= 1, "expected at least one failed");
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_admin_retry_discard_cancel_operate_correctly() {
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");

        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;
        let backend = PgJobAdminBackend {
            pool: pool.clone(),
            registry: crate::actuator::JobRegistry::new(),
            clock: std::sync::Arc::new(crate::time::SystemClock),
        };

        // --- Retry ---
        pg_enqueue_job(
            &pool,
            "fail-r".to_string(),
            "job",
            "default",
            serde_json::json!({}),
            1,
            1,
            &ResolvedJobConstraints::default(),
        )
        .await
        .unwrap();
        let jf = pg_claim_next_job(&pool, &"w".into(), false, &["default".to_string()])
            .await
            .unwrap();
        pg_nack_failure(
            &pool,
            &jf.id,
            &"w".into(),
            "boom",
            &jf,
            None,
            u64::try_from(jf.initial_backoff_ms).unwrap_or(0),
        )
        .await
        .unwrap();

        backend
            .retry(&"fail-r".into())
            .await
            .expect("retry should succeed");
        let row = pg_fetch_by_id(&pool, "fail-r").await.unwrap();
        assert_eq!(row.status, PG_STATUS_ENQUEUED);
        assert_eq!(row.attempt, 1);

        // --- Discard ---
        pg_enqueue_job(
            &pool,
            "fail-d".to_string(),
            "job",
            "default",
            serde_json::json!({}),
            1,
            1,
            &ResolvedJobConstraints::default(),
        )
        .await
        .unwrap();
        pg_exec(
            &pool,
            "UPDATE autumn_jobs SET run_at = NOW() - INTERVAL '1 second' WHERE id = 'fail-d'",
        )
        .await;
        let jd = pg_claim_next_job(&pool, &"w".into(), false, &["default".to_string()])
            .await
            .unwrap();
        pg_nack_failure(
            &pool,
            &jd.id,
            &"w".into(),
            "boom",
            &jd,
            None,
            u64::try_from(jd.initial_backoff_ms).unwrap_or(0),
        )
        .await
        .unwrap();

        backend
            .discard(&"fail-d".into())
            .await
            .expect("discard should succeed");
        let row = pg_fetch_by_id(&pool, "fail-d").await.unwrap();
        assert_eq!(row.status, "discarded");

        // --- Cancel ---
        pg_enqueue_job(
            &pool,
            "cancel-c".to_string(),
            "job",
            "default",
            serde_json::json!({}),
            5,
            1,
            &ResolvedJobConstraints::default(),
        )
        .await
        .unwrap();
        backend
            .cancel(&"cancel-c".into())
            .await
            .expect("cancel should succeed");
        let row = pg_fetch_by_id(&pool, "cancel-c").await.unwrap();
        assert_eq!(row.status, "discarded");
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_admin_cancel_enqueued_settles_the_tracked_record() {
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;
        let backend = PgJobAdminBackend {
            pool: pool.clone(),
            registry: crate::actuator::JobRegistry::new(),
            clock: std::sync::Arc::new(crate::time::SystemClock),
        };

        let _guard = global_job_runtime_test_lock().lock().await;
        clear_global_job_client();
        let store: Arc<dyn crate::job_tracking::JobTrackingStore> =
            Arc::new(crate::job_tracking::InMemoryJobTrackingStore::new(60));
        crate::job_tracking::install_tracking_store(&AppState::for_test(), store.clone());
        let key = "pg-cancel-tracked-key";
        store
            .create(key, crate::job_tracking::TrackedJobOwner::Anonymous)
            .await
            .unwrap();
        let payload = crate::job_tracking::wrap_tracked_payload(key, &serde_json::json!({}));

        pg_enqueue_job(
            &pool,
            "pg-cancel-tracked".to_string(),
            "job",
            "default",
            payload,
            5,
            1,
            &ResolvedJobConstraints::default(),
        )
        .await
        .unwrap();

        // An unclaimed job never reaches run_job_handler, so cancel must settle the record.
        backend
            .cancel(&"pg-cancel-tracked".into())
            .await
            .expect("cancel should succeed");

        let record = store.get(key).await.unwrap().expect("record");
        assert_eq!(
            record.status,
            crate::job_tracking::TrackedJobStatus::Failed,
            "an operator-cancelled enqueued tracked job must settle its status record \
                 instead of staying pending until TTL expiry"
        );

        clear_global_job_client();
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    #[allow(clippy::too_many_lines)]
    async fn pg_cancel_classification_uses_the_database_clock_not_the_app_clock() {
        // `pg_cancel_enqueued` must find the job's waiting mark on whichever timeline it uses:
        //   - immediate enqueue: the registry's injected clock;
        //   - relative delay: real time, via `JobClient::due_origin` (#2111);
        //   - absolute `enqueue_at`: the caller's instant, matched exactly against `run_at`.
        // The registry clock is pinned far from real time so a wrong timeline shows.
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;

        let registry = crate::actuator::JobRegistry::new().with_clock(std::sync::Arc::new(
            crate::time::FixedClock::at("2100-01-01T00:00:00Z".parse::<Timestamp>().unwrap()),
        ));
        registry.register_on_queue("send_email", "mail");
        registry.register_on_queue("nightly_report", "mail");
        registry.register_on_queue("midnight_digest", "mail");
        // Seeded with `record_pg_enqueue`, as `enqueue_with_outcome_due_inner` does for
        // Postgres: it also keys each mark by job id, so the cancel exercises the by-id lookup
        // and not only its fallback.
        //
        // Immediate: on the registry clock.
        registry.record_pg_enqueue(
            "send_email",
            "ready-job",
            None,
            crate::actuator::PgMarkTimeline::Registry,
        );
        // Relative delay: on real time.
        let real_now_ms = u64::try_from(Timestamp::now().as_millisecond()).unwrap();
        let real_far_future_ms = real_now_ms + 3_600_000;
        registry.record_pg_enqueue(
            "nightly_report",
            "scheduled-job",
            Some(real_far_future_ms),
            crate::actuator::PgMarkTimeline::Real,
        );
        // Absolute `enqueue_at`: the caller's instant, unrelated to either clock.
        let absolute_due_ms = real_now_ms + 7_200_000;
        registry.record_pg_enqueue(
            "midnight_digest",
            "absolute-job",
            Some(absolute_due_ms),
            crate::actuator::PgMarkTimeline::Real,
        );

        pg_enqueue_job(
            &pool,
            "ready-job".to_string(),
            "send_email",
            "default",
            serde_json::json!({}),
            5,
            1,
            &ResolvedJobConstraints::default(),
        )
        .await
        .unwrap();
        pg_enqueue_job(
            &pool,
            "scheduled-job".to_string(),
            "nightly_report",
            "default",
            serde_json::json!({}),
            5,
            1,
            &ResolvedJobConstraints::default(),
        )
        .await
        .unwrap();
        pg_exec(
            &pool,
            "UPDATE autumn_jobs SET run_at = clock_timestamp() + INTERVAL '1 hour' \
                 WHERE id = 'scheduled-job'",
        )
        .await;
        pg_enqueue_job(
            &pool,
            "absolute-job".to_string(),
            "midnight_digest",
            "default",
            serde_json::json!({}),
            5,
            1,
            &ResolvedJobConstraints::default(),
        )
        .await
        .unwrap();
        let absolute_due_at =
            Timestamp::from_millisecond(i64::try_from(absolute_due_ms).unwrap()).unwrap();
        pg_exec(
            &pool,
            &format!(
                "UPDATE autumn_jobs SET run_at = '{}' WHERE id = 'absolute-job'",
                crate::time::compat::rfc3339(absolute_due_at)
            ),
        )
        .await;

        let backend = PgJobAdminBackend {
            pool: pool.clone(),
            registry: registry.clone(),
            clock: std::sync::Arc::new(crate::time::SystemClock),
        };

        // Postgres reports "scheduled-job" ~1h out; that offset on real time must match
        // nightly_report's mark. Asserted on raw marks: with the registry pinned to 2100,
        // `queue_snapshot` counts every real-time mark as ready, so depth cannot tell
        // the right removal from a wrong one.
        backend
            .cancel(&"scheduled-job".into())
            .await
            .expect("cancel should succeed");
        let registry_now_ms = u64::try_from(
            "2100-01-01T00:00:00Z"
                .parse::<Timestamp>()
                .unwrap()
                .as_millisecond(),
        )
        .unwrap();
        assert_eq!(
            registry.waiting_marks_for_test("send_email"),
            vec![registry_now_ms, absolute_due_ms],
            "canceling the scheduled job must remove nightly_report's mark and leave the \
                 other two intact, even with the registry's clock pinned to 2100 while \
                 Postgres runs on real time"
        );

        // "ready-job" is already due, so only the registry-clock mark can match.
        backend
            .cancel(&"ready-job".into())
            .await
            .expect("cancel should succeed");
        assert_eq!(
            registry.waiting_marks_for_test("send_email"),
            vec![absolute_due_ms],
            "canceling the ready job must remove send_email's registry-clock mark and \
                 leave midnight_digest's absolute mark intact"
        );

        // "absolute-job"'s `run_at` matches absolute_due_ms exactly.
        backend
            .cancel(&"absolute-job".into())
            .await
            .expect("cancel should succeed");
        assert_eq!(
            registry.waiting_marks_for_test("send_email"),
            Vec::<u64>::new(),
            "canceling the absolute job must remove midnight_digest's mark via the exact \
                 run_at match and drain the queue to zero"
        );
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_admin_retry_resets_tracked_record_off_its_stale_terminal_status() {
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;
        let backend = PgJobAdminBackend {
            pool: pool.clone(),
            registry: crate::actuator::JobRegistry::new(),
            clock: std::sync::Arc::new(crate::time::SystemClock),
        };

        let _guard = global_job_runtime_test_lock().lock().await;
        clear_global_job_client();
        let store: Arc<dyn crate::job_tracking::JobTrackingStore> =
            Arc::new(crate::job_tracking::InMemoryJobTrackingStore::new(60));
        crate::job_tracking::install_tracking_store(&AppState::for_test(), store.clone());
        let key = "pg-retry-tracked-key";
        store
            .create(key, crate::job_tracking::TrackedJobOwner::Anonymous)
            .await
            .unwrap();
        // Settled as `run_job_handler` would after a final-attempt failure.
        store.fail(key, "boom".to_string()).await.unwrap();
        let payload = crate::job_tracking::wrap_tracked_payload(key, &serde_json::json!({}));

        pg_enqueue_job(
            &pool,
            "pg-retry-tracked".to_string(),
            "job",
            "default",
            payload,
            1,
            1,
            &ResolvedJobConstraints::default(),
        )
        .await
        .unwrap();
        let claimed = pg_claim_next_job(&pool, &"w".into(), false, &["default".to_string()])
            .await
            .unwrap();
        pg_nack_failure(
            &pool,
            &claimed.id,
            &"w".into(),
            "boom",
            &claimed,
            None,
            u64::try_from(claimed.initial_backoff_ms).unwrap_or(0),
        )
        .await
        .unwrap();

        backend
            .retry(&"pg-retry-tracked".into())
            .await
            .expect("retry should succeed");

        let tracked = store.get(key).await.unwrap().expect("record");
        assert_eq!(
            tracked.status,
            crate::job_tracking::TrackedJobStatus::Pending,
            "an operator retry must reset the tracked record off its stale terminal status \
                 so the retried attempt's mark_running/set_progress calls surface instead of \
                 no-op'ing against a still-Failed record"
        );

        clear_global_job_client();
    }

    /// Row type for the raw tracking-row count in
    /// [`pg_tracking_cleanup_deletes_expired_rows_and_keeps_live_ones`].
    #[derive(diesel::QueryableByName)]
    struct HeldCount {
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        count: i64,
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_tracking_cleanup_deletes_expired_rows_and_keeps_live_ones() {
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
        let pool = pg_test_pool(&url);

        let mut conn = pool.get().await.unwrap();
        let tracking_sql =
            include_str!("../../migrations/20260702000000_create_job_tracking/up.sql");
        let version_sql =
            include_str!("../../migrations/20261022120000_add_version_to_job_tracking/up.sql");
        for stmt in tracking_sql.split(';').chain(version_sql.split(';')) {
            let stmt = stmt.trim();
            if !stmt.is_empty() {
                diesel::sql_query(stmt).execute(&mut *conn).await.unwrap();
            }
        }
        drop(conn);

        // A zero TTL sets `expires_at` to the write's `NOW()`. The next
        // read sees the row as expired.
        let expired_store = crate::job_tracking::PgJobTrackingStore::new(pool.clone(), 0);
        expired_store
            .create(
                "expired-key",
                crate::job_tracking::TrackedJobOwner::Anonymous,
            )
            .await
            .unwrap();

        let live_store = crate::job_tracking::PgJobTrackingStore::new(pool.clone(), 86_400);
        live_store
            .create("live-key", crate::job_tracking::TrackedJobOwner::Anonymous)
            .await
            .unwrap();

        // A GDPR legal hold on this table suppresses the cleanup (#1605): the retention
        // report says the rows are preserved, so deleting them would contradict it.
        let held = AppState::for_test();
        held.insert_extension(crate::gdpr::GdprRegistry::new().register(
            crate::gdpr::ModelRegistration::retain(
                "autumn_job_tracking",
                "litigation hold 2026-CV-1",
            ),
        ));
        pg_cleanup_expired_tracking_rows(&pool, &held).await;
        // Counted in raw SQL: `PgJobTrackingStore::get` hides expired rows, so it cannot tell
        // an expired row that is still present from a deleted one.
        let mut conn = pool.get().await.unwrap();
        let remaining = diesel::sql_query(
            "SELECT COUNT(*) AS count FROM autumn_job_tracking WHERE key = 'expired-key'",
        )
        .get_result::<HeldCount>(&mut *conn)
        .await
        .unwrap()
        .count;
        drop(conn);
        assert_eq!(
            remaining, 1,
            "a legal hold on autumn_job_tracking must suppress this cleanup entirely"
        );

        pg_cleanup_expired_tracking_rows(&pool, &AppState::for_test()).await;

        let verify_store = crate::job_tracking::PgJobTrackingStore::new(pool.clone(), 86_400);
        assert!(
            verify_store.get("expired-key").await.unwrap().is_none(),
            "an expired tracking row must be swept instead of accumulating forever"
        );
        assert!(
            verify_store.get("live-key").await.unwrap().is_some(),
            "the cleanup sweep must not touch rows that haven't expired yet"
        );
    }

    /// Helper: fetch a single job row by id for test assertions.
    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_unique_enqueue_coalesces_burst_then_releases_on_completion() {
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;

        let constraints = unique_constraints("invoice-7", JobUniquenessWindow::Running);
        let first = pg_enqueue_job(
            &pool,
            "uniq-1".to_string(),
            "send_invoice",
            "default",
            serde_json::json!({"invoice": 7}),
            3,
            10,
            &constraints,
        )
        .await
        .unwrap();
        let second = pg_enqueue_job(
            &pool,
            "uniq-2".to_string(),
            "send_invoice",
            "default",
            serde_json::json!({"invoice": 7}),
            3,
            10,
            &constraints,
        )
        .await
        .unwrap();
        assert_eq!(first, EnqueueOutcome::Queued);
        assert_eq!(
            second,
            EnqueueOutcome::Deduplicated,
            "a burst of two identical unique enqueues must coalesce"
        );

        // Exactly one row exists and exactly one execution happens.
        let row = pg_claim_next_job(&pool, &"w1".into(), false, &["default".to_string()])
            .await
            .expect("one job");
        assert!(
            pg_claim_next_job(&pool, &"w1".into(), false, &["default".to_string()])
                .await
                .is_none()
        );

        // While running, the key is still held.
        let blocked = pg_enqueue_job(
            &pool,
            "uniq-3".to_string(),
            "send_invoice",
            "default",
            serde_json::json!({"invoice": 7}),
            3,
            10,
            &constraints,
        )
        .await
        .unwrap();
        assert_eq!(blocked, EnqueueOutcome::Deduplicated);

        // Success releases the key; the next enqueue is accepted.
        assert!(pg_ack_success(&pool, &row.id, &"w1".into()).await.unwrap());
        let after = pg_enqueue_job(
            &pool,
            "uniq-4".to_string(),
            "send_invoice",
            "default",
            serde_json::json!({"invoice": 7}),
            3,
            10,
            &constraints,
        )
        .await
        .unwrap();
        assert_eq!(after, EnqueueOutcome::Queued);
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_unique_pending_window_releases_key_when_claimed() {
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;

        let constraints = unique_constraints("acct-1", JobUniquenessWindow::Pending);
        pg_enqueue_job(
            &pool,
            "pend-1".to_string(),
            "sync_account",
            "default",
            serde_json::json!({}),
            3,
            10,
            &constraints,
        )
        .await
        .unwrap();

        // While pending the key is held.
        let dup = pg_enqueue_job(
            &pool,
            "pend-2".to_string(),
            "sync_account",
            "default",
            serde_json::json!({}),
            3,
            10,
            &constraints,
        )
        .await
        .unwrap();
        assert_eq!(dup, EnqueueOutcome::Deduplicated);

        // Claiming clears the key, so a new enqueue is accepted while the
        // original is still running.
        let claimed = pg_claim_next_job(&pool, &"w1".into(), false, &["default".to_string()])
            .await
            .expect("claim");
        assert_eq!(claimed.id, "pend-1");
        let while_running = pg_enqueue_job(
            &pool,
            "pend-3".to_string(),
            "sync_account",
            "default",
            serde_json::json!({}),
            3,
            10,
            &constraints,
        )
        .await
        .unwrap();
        assert_eq!(while_running, EnqueueOutcome::Queued);
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_unique_ttl_window_dedupes_past_completion_until_expiry() {
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;

        let constraints = unique_constraints("hourly", JobUniquenessWindow::TtlMs(400));
        pg_enqueue_job(
            &pool,
            "ttl-1".to_string(),
            "rebuild_index",
            "default",
            serde_json::json!({}),
            3,
            10,
            &constraints,
        )
        .await
        .unwrap();
        let row = pg_claim_next_job(&pool, &"w1".into(), false, &["default".to_string()])
            .await
            .expect("claim");
        assert!(pg_ack_success(&pool, &row.id, &"w1".into()).await.unwrap());

        // Completed, but still inside the TTL window: coalesced.
        let inside = pg_enqueue_job(
            &pool,
            "ttl-2".to_string(),
            "rebuild_index",
            "default",
            serde_json::json!({}),
            3,
            10,
            &constraints,
        )
        .await
        .unwrap();
        assert_eq!(inside, EnqueueOutcome::Deduplicated);

        tokio::time::sleep(Duration::from_millis(500)).await;
        let outside = pg_enqueue_job(
            &pool,
            "ttl-3".to_string(),
            "rebuild_index",
            "default",
            serde_json::json!({}),
            3,
            10,
            &constraints,
        )
        .await
        .unwrap();
        assert_eq!(outside, EnqueueOutcome::Queued);
    }

    /// `EXPLAIN` of each cached enqueue INSERT on `conn`, with `true` for the
    /// in-flight-window text and `false` for the TTL-window one.
    async fn pg_cached_insert_generic_plans(
        conn: &mut diesel_async::AsyncPgConnection,
    ) -> Vec<(bool, String)> {
        #[derive(diesel::QueryableByName)]
        struct Prepared {
            #[diesel(sql_type = diesel::sql_types::Text)]
            name: String,
            #[diesel(sql_type = diesel::sql_types::Text)]
            statement: String,
        }
        #[derive(diesel::QueryableByName)]
        struct Line {
            #[diesel(sql_type = diesel::sql_types::Text, column_name = "QUERY PLAN")]
            line: String,
        }

        let inserts = diesel::sql_query(
            "SELECT name, statement FROM pg_prepared_statements \
             WHERE statement LIKE 'INSERT INTO autumn_jobs%' ORDER BY name",
        )
        .load::<Prepared>(&mut *conn)
        .await
        .unwrap();
        let mut plans = Vec::new();
        for insert in &inserts {
            let ttl = if insert.statement.contains("enqueued_at > NOW()") {
                "3600000"
            } else {
                "NULL"
            };
            // `telemetry-otlp` adds the two trace-context binds after `$10`.
            let trace = if cfg!(feature = "telemetry-otlp") {
                "NULL, NULL, "
            } else {
                ""
            };
            let plan = diesel::sql_query(format!(
                "EXPLAIN (COSTS OFF) EXECUTE {}('probe', 'digest', '{{}}', 3, 10, 'k', NULL, \
                 {ttl}, NULL, NULL, {trace}NULL, 'default', NULL)",
                insert.name
            ))
            .load::<Line>(&mut *conn)
            .await
            .unwrap()
            .into_iter()
            .map(|l| l.line)
            .collect::<Vec<_>>()
            .join("\n");
            plans.push((ttl == "NULL", plan));
        }
        plans
    }

    /// The blocked-on-concurrency survey counts the waiting rows of each full
    /// group, and reads the running jobs once, not once per waiting row.
    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_blocked_survey_counts_full_groups_and_reads_running_jobs_once() {
        #[derive(diesel::QueryableByName)]
        struct Stats {
            #[diesel(sql_type = diesel::sql_types::BigInt)]
            calls: i64,
            #[diesel(sql_type = diesel::sql_types::BigInt)]
            buffers: i64,
        }
        let (url, _container) = pg_claim_test_url().await;
        let pool = pg_test_pool(&url);
        pg_exec(&pool, "CREATE EXTENSION IF NOT EXISTS pg_stat_statements").await;
        pg_reset_jobs_table(&pool).await;
        // `bulk`: one shared pool (NULL key), full, 5,000 waiting rows.
        pg_exec(
            &pool,
            "INSERT INTO autumn_jobs (id, name, status, run_at, concurrency_limit) \
             SELECT 'b' || g, 'bulk', CASE WHEN g <= 2 THEN 'running' ELSE 'enqueued' END, \
                    NOW() - interval '1 minute', 2 \
             FROM generate_series(1, 5002) g",
        )
        .await;
        pg_exec(
            &pool,
            "INSERT INTO autumn_jobs \
                 (id, name, status, run_at, concurrency_key, concurrency_limit) VALUES \
             ('k1', 'keyed', 'running',  NOW(), NULL, 1), \
             ('k2', 'keyed', 'enqueued', NOW(), NULL, 1), \
             ('k3', 'keyed', 'enqueued', NOW(), '', 1), \
             ('k4', 'keyed', 'enqueued', NOW(), 'null', 1), \
             ('k5', 'keyed', 'enqueued', NOW() + interval '1 hour', NULL, 1), \
             ('m1', 'mixed', 'running',  NOW(), 'a', NULL), \
             ('m2', 'mixed', 'enqueued', NOW(), 'a', 1), \
             ('m3', 'mixed', 'enqueued', NOW(), 'a', 1), \
             ('m4', 'mixed', 'enqueued', NOW(), 'a', 2), \
             ('m5', 'mixed', 'enqueued', NOW(), 'a', NULL), \
             ('f1', 'free',  'enqueued', NOW(), 'a', 1)",
        )
        .await;
        pg_exec(&pool, "ANALYZE autumn_jobs").await;

        let state = AppState::for_test().with_profile("dev");
        for name in ["bulk", "keyed", "mixed", "free"] {
            state.job_registry().register(name);
        }
        pg_exec(&pool, "SELECT pg_stat_statements_reset()").await;
        super::super::pg_worker::pg_update_concurrency_blocked_gauges(&pool, &state).await;

        let snapshot = state.job_registry().snapshot();
        let blocked = |name: &str| snapshot[name].blocked_on_concurrency;
        assert_eq!(blocked("bulk"), 5_000);
        assert_eq!(
            blocked("keyed"),
            1,
            "a NULL key is not the key '' or 'null'"
        );
        assert_eq!(
            blocked("mixed"),
            2,
            "a running row without a limit counts, and each row has its own limit"
        );
        assert_eq!(blocked("free"), 0);

        let mut conn = pool.get().await.unwrap();
        let survey = diesel::sql_query(
            "SELECT calls, (shared_blks_hit + shared_blks_read) AS buffers \
             FROM pg_stat_statements \
             WHERE dbid = (SELECT oid FROM pg_database WHERE datname = current_database()) \
               AND query LIKE 'SELECT blocked.name%'",
        )
        .get_result::<Stats>(&mut *conn)
        .await
        .unwrap();
        assert_eq!(survey.calls, 1);
        assert!(
            survey.buffers < 1_000,
            "5,000 waiting rows must not each probe the running jobs: {} buffers",
            survey.buffers
        );
    }

    /// An open dashboard polls the totals every 2 s. They equal the totals of
    /// the snapshot, and no statement reads the listed jobs.
    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_admin_counts_equal_the_snapshot_totals_and_read_no_job() {
        use crate::job::JobAdminCounts;

        #[derive(diesel::QueryableByName)]
        struct Statement {
            #[diesel(sql_type = diesel::sql_types::Text)]
            query: String,
        }
        let (url, _container) = pg_claim_test_url().await;
        let pool = pg_test_pool(&url);
        pg_exec(&pool, "CREATE EXTENSION IF NOT EXISTS pg_stat_statements").await;
        pg_reset_jobs_table(&pool).await;
        let backend = PgJobAdminBackend {
            pool: pool.clone(),
            registry: crate::actuator::JobRegistry::new(),
            clock: std::sync::Arc::new(crate::time::SystemClock),
        };
        assert_eq!(
            backend.counts().await.unwrap(),
            JobAdminCounts::default(),
            "an empty table"
        );

        // More ready jobs than one page holds, and rows on both sides of each window.
        pg_exec(
            &pool,
            "INSERT INTO autumn_jobs (id, name, status, run_at, started_at, finished_at) \
             SELECT 'r' || g, 'x', 'enqueued', NOW(), NULL::timestamptz, NULL::timestamptz \
               FROM generate_series(1, 40) g \
             UNION ALL SELECT 's' || g, 'x', 'enqueued', NOW() + interval '1 hour', NULL, NULL \
               FROM generate_series(1, 7) g \
             UNION ALL SELECT 'w' || g, 'x', 'running', NOW(), NOW(), NULL \
               FROM generate_series(1, 3) g \
             UNION ALL SELECT st || h, 'x', st, NOW(), NOW(), NOW() - h * interval '1 hour' \
               FROM unnest(ARRAY['completed', 'failed', 'discarded']) st, \
                    unnest(ARRAY[1, 23, 25, 167, 169]) h",
        )
        .await;
        pg_exec(&pool, "SELECT pg_stat_statements_reset()").await;
        let counts = backend.counts().await.unwrap();
        let mut conn = pool.get().await.unwrap();
        let statements = diesel::sql_query(
            "SELECT query FROM pg_stat_statements \
             WHERE dbid = (SELECT oid FROM pg_database WHERE datname = current_database()) \
               AND query LIKE '%FROM autumn_jobs%'",
        )
        .load::<Statement>(&mut *conn)
        .await
        .unwrap();
        drop(conn);

        assert_eq!(
            counts,
            JobAdminCounts {
                enqueued: 40,
                scheduled: 7,
                running: 3,
                completed: 2,
                failed: 4,
            }
        );
        let snapshot = backend.snapshot(JobAdminQuery::default()).await.unwrap();
        assert_eq!(counts, JobAdminCounts::from(&snapshot));
        assert_eq!(statements.len(), 3, "completed and failed share a text");
        for statement in statements {
            assert!(
                !statement.query.contains("payload"),
                "the totals read job rows: {}",
                statement.query
            );
        }
    }

    /// The enqueue INSERT is a cached statement, so Postgres may plan it once
    /// for every bind. Each uniqueness window's generic plan must still probe
    /// its own index: the in-flight windows `idx_autumn_jobs_unique_inflight`
    /// (in-flight rows only), the TTL window `idx_autumn_jobs_unique_key_enqueued`.
    /// A `CASE` on the TTL bind cannot fold in a generic plan, so one shared
    /// text sent every in-flight check through the key's finished history.
    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_enqueue_generic_plan_probes_each_windows_index() {
        use diesel_async::SimpleAsyncConnection as _;

        let (url, _container) = pg_claim_test_url().await;
        let pool = pg_test_pool(&url);
        pg_reset_jobs_table(&pool).await;
        pg_exec(
            &pool,
            include_str!(
                "../../migrations/20261112170000_add_jobs_unique_key_enqueued_index/up.sql"
            ),
        )
        .await;

        let mut conn = pool.get().await.unwrap();
        // Plan every statement generically from its first run, as the plan cache may from the
        // sixth. Without seq scans the small test table still shows which index each plan uses.
        conn.batch_execute(
            "DEALLOCATE ALL; SET plan_cache_mode = force_generic_plan; SET enable_seqscan = off",
        )
        .await
        .unwrap();
        for (id, constraints) in [
            (
                "inflight",
                unique_constraints("k", JobUniquenessWindow::Running),
            ),
            (
                "ttl",
                unique_constraints("t", JobUniquenessWindow::TtlMs(3_600_000)),
            ),
        ] {
            let outcome = super::super::postgres::pg_insert_job(
                &mut conn,
                id.to_owned(),
                "digest",
                "default",
                serde_json::json!({}),
                3,
                10,
                None,
                None,
                &constraints,
            )
            .await
            .unwrap();
            assert_eq!(outcome, EnqueueOutcome::Queued, "{id}");
        }

        let plans = pg_cached_insert_generic_plans(&mut conn).await;
        conn.batch_execute("DEALLOCATE ALL; RESET plan_cache_mode; RESET enable_seqscan")
            .await
            .unwrap();

        let inflight: Vec<_> = plans.iter().filter(|(i, _)| *i).collect();
        let ttl: Vec<_> = plans.iter().filter(|(i, _)| !*i).collect();
        assert_eq!(
            (inflight.len(), ttl.len()),
            (1, 1),
            "one cached INSERT text per window kind: {plans:#?}"
        );
        let inflight = &inflight[0].1;
        assert!(
            inflight.contains("idx_autumn_jobs_unique_inflight on autumn_jobs dup")
                && !inflight.contains("unique_key_enqueued"),
            "the in-flight window's generic plan must probe in-flight rows only:\n{inflight}"
        );
        let ttl = &ttl[0].1;
        assert!(
            ttl.contains("idx_autumn_jobs_unique_key_enqueued on autumn_jobs dup"),
            "the TTL window's generic plan must probe the key's enqueue history:\n{ttl}"
        );
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_claim_enforces_concurrency_limit_and_frees_slot_on_settle() {
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;

        let constraints = limited_constraints(1, Some("acct-9"));
        for id in ["cap-1", "cap-2", "cap-3"] {
            pg_enqueue_job(
                &pool,
                id.to_string(),
                "recalculate",
                "default",
                serde_json::json!({}),
                3,
                10,
                &constraints,
            )
            .await
            .unwrap();
        }

        // Limit 1: only one claim succeeds even with serialized claims on.
        let first = pg_claim_next_job(&pool, &"w1".into(), true, &["default".to_string()])
            .await
            .expect("claim one");
        assert!(
            pg_claim_next_job(&pool, &"w2".into(), true, &["default".to_string()])
                .await
                .is_none(),
            "second claim must wait for the concurrency slot"
        );

        // Settling the running job frees the slot for the next claim.
        assert!(
            pg_ack_success(&pool, &first.id, &"w1".into())
                .await
                .unwrap()
        );
        let second = pg_claim_next_job(&pool, &"w2".into(), true, &["default".to_string()])
            .await
            .expect("next claim");
        assert_ne!(second.id, first.id);
        assert!(
            pg_claim_next_job(&pool, &"w3".into(), true, &["default".to_string()])
                .await
                .is_none()
        );

        // A different scope is not blocked by this group.
        let other_scope = limited_constraints(1, Some("acct-10"));
        pg_enqueue_job(
            &pool,
            "cap-other".to_string(),
            "recalculate",
            "default",
            serde_json::json!({}),
            3,
            10,
            &other_scope,
        )
        .await
        .unwrap();
        let other = pg_claim_next_job(&pool, &"w3".into(), true, &["default".to_string()])
            .await
            .expect("other scope");
        assert_eq!(other.id, "cap-other");
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_stale_claim_recovery_frees_unique_key_and_concurrency_slot() {
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;

        let constraints = ResolvedJobConstraints {
            unique_key: Some("crash-key".to_string()),
            unique_window: Some(JobUniquenessWindow::Running),
            concurrency_limit: Some(1),
            concurrency_scope: None,
        };
        pg_enqueue_job(
            &pool,
            "crash-1".to_string(),
            "crashy",
            "default",
            serde_json::json!({}),
            1,
            10,
            &constraints,
        )
        .await
        .unwrap();

        // Simulate a worker crash: claim and never settle.
        let row = pg_claim_next_job(&pool, &"dead-worker".into(), true, &["default".to_string()])
            .await
            .expect("claim");
        assert_eq!(row.id, "crash-1");
        tokio::time::sleep(Duration::from_millis(50)).await;

        // Stale recovery dead-letters the final attempt, which must free
        // both the unique key and the concurrency slot.
        pg_recover_stale_claims(
            &pool,
            10,
            &AppState::for_test(),
            &JobAdminMemoryBackend::new(),
        )
        .await;
        let recovered = pg_fetch_by_id(&pool, "crash-1").await.unwrap();
        assert_eq!(recovered.status, "failed");

        let constraints_again = ResolvedJobConstraints {
            unique_key: Some("crash-key".to_string()),
            unique_window: Some(JobUniquenessWindow::Running),
            concurrency_limit: Some(1),
            concurrency_scope: None,
        };
        let outcome = pg_enqueue_job(
            &pool,
            "crash-2".to_string(),
            "crashy",
            "default",
            serde_json::json!({}),
            1,
            10,
            &constraints_again,
        )
        .await
        .unwrap();
        assert_eq!(
            outcome,
            EnqueueOutcome::Queued,
            "a dead worker must not deadlock the unique key"
        );
        assert!(
            pg_claim_next_job(&pool, &"w2".into(), true, &["default".to_string()])
                .await
                .is_some(),
            "the concurrency slot must be free after stale recovery"
        );
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_stale_claim_recovery_dead_letter_settles_the_tracked_record() {
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;

        let state = AppState::for_test().with_profile("dev");
        let store: Arc<dyn crate::job_tracking::JobTrackingStore> =
            Arc::new(crate::job_tracking::InMemoryJobTrackingStore::new(60));
        crate::job_tracking::install_tracking_store(&state, store.clone());
        let key = "pg-crash-tracking-key";
        store
            .create(key, crate::job_tracking::TrackedJobOwner::Anonymous)
            .await
            .unwrap();
        let payload = crate::job_tracking::wrap_tracked_payload(key, &serde_json::json!({}));

        // max_attempts = 1 so stale recovery dead-letters instead of requeueing.
        pg_enqueue_job(
            &pool,
            "pg-crash-1".to_string(),
            "crashy_tracked",
            "default",
            payload,
            1,
            10,
            &ResolvedJobConstraints {
                unique_key: None,
                unique_window: None,
                concurrency_limit: None,
                concurrency_scope: None,
            },
        )
        .await
        .unwrap();

        // Simulate a crashed worker: claim, never settle.
        let row = pg_claim_next_job(
            &pool,
            &"dead-worker".into(),
            false,
            &["default".to_string()],
        )
        .await
        .expect("claim");
        assert_eq!(row.id, "pg-crash-1");
        tokio::time::sleep(Duration::from_millis(50)).await;

        pg_recover_stale_claims(&pool, 10, &state, &JobAdminMemoryBackend::new()).await;
        let recovered = pg_fetch_by_id(&pool, "pg-crash-1").await.unwrap();
        assert_eq!(recovered.status, "failed");

        let record = store.get(key).await.unwrap().expect("record");
        assert_eq!(
            record.status,
            crate::job_tracking::TrackedJobStatus::Failed,
            "a stale-recovered, terminally dead-lettered tracked job must settle its \
                 status record instead of leaving it running until TTL expiry"
        );
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_admin_retry_keeps_unique_key_and_conflicts_with_inflight_twin() {
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;
        let backend = PgJobAdminBackend {
            pool: pool.clone(),
            registry: crate::actuator::JobRegistry::new(),
            clock: std::sync::Arc::new(crate::time::SystemClock),
        };

        let constraints = unique_constraints("invoice-3", JobUniquenessWindow::Running);
        pg_enqueue_job(
            &pool,
            "fail-uq".to_string(),
            "send_invoice",
            "default",
            serde_json::json!({}),
            1,
            10,
            &constraints,
        )
        .await
        .unwrap();
        // Dead-letter it: claim, then terminal nack (attempt == max).
        let row = pg_claim_next_job(&pool, &"w1".into(), false, &["default".to_string()])
            .await
            .expect("claim");
        assert!(
            pg_nack_failure(
                &pool,
                &row.id,
                &"w1".into(),
                "boom",
                &row,
                None,
                u64::try_from(row.initial_backoff_ms).unwrap_or(0),
            )
            .await
            .unwrap()
        );

        // The key is free after dead-letter, so a twin can be enqueued.
        assert_eq!(
            pg_enqueue_job(
                &pool,
                "twin".to_string(),
                "send_invoice",
                "default",
                serde_json::json!({}),
                1,
                10,
                &constraints,
            )
            .await
            .unwrap(),
            EnqueueOutcome::Queued
        );

        // Retrying the failed job while the twin is in flight must be
        // refused — uniqueness is preserved, not silently dropped.
        let error = backend.pg_retry_failed("fail-uq").await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("an equivalent unique job is already pending or running"),
            "{error}"
        );

        // Once the twin settles, the retry goes through and the retried
        // row still carries its unique key.
        let twin = pg_claim_next_job(&pool, &"w1".into(), false, &["default".to_string()])
            .await
            .expect("claim twin");
        assert!(pg_ack_success(&pool, &twin.id, &"w1".into()).await.unwrap());
        backend.pg_retry_failed("fail-uq").await.unwrap();
        let retried = pg_fetch_by_id(&pool, "fail-uq").await.unwrap();
        assert_eq!(retried.status, "enqueued");
        // And duplicates coalesce against the retried job again.
        assert_eq!(
            pg_enqueue_job(
                &pool,
                "dup".to_string(),
                "send_invoice",
                "default",
                serde_json::json!({}),
                1,
                10,
                &constraints,
            )
            .await
            .unwrap(),
            EnqueueOutcome::Deduplicated
        );
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_admin_retry_restores_pending_window_unique_key() {
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;
        let backend = PgJobAdminBackend {
            pool: pool.clone(),
            registry: crate::actuator::JobRegistry::new(),
            clock: std::sync::Arc::new(crate::time::SystemClock),
        };

        let constraints = unique_constraints("acct-9", JobUniquenessWindow::Pending);
        let enqueue = |id: &'static str| {
            let pool = pool.clone();
            let constraints = constraints.clone();
            async move {
                pg_enqueue_job(
                    &pool,
                    id.to_string(),
                    "sync_account",
                    "default",
                    serde_json::json!({}),
                    1,
                    10,
                    &constraints,
                )
                .await
                .unwrap()
            }
        };
        assert_eq!(enqueue("pend-fail").await, EnqueueOutcome::Queued);
        // Claim moves the key to `pending_unique_key`; a final nack fails the row.
        let row = pg_claim_next_job(&pool, &"w1".into(), false, &["default".to_string()])
            .await
            .expect("claim");
        assert!(
            pg_nack_failure(
                &pool,
                &row.id,
                &"w1".into(),
                "boom",
                &row,
                Some("acct-9"),
                0
            )
            .await
            .unwrap()
        );

        backend.pg_retry_failed("pend-fail").await.unwrap();

        // The retried row holds its key again, so a twin is deduplicated.
        assert_eq!(enqueue("pend-twin").await, EnqueueOutcome::Deduplicated);
        // The claim moves the key back, so the key is not lost.
        let claimed = pg_claim_next_job(&pool, &"w1".into(), false, &["default".to_string()])
            .await
            .expect("claim retried");
        assert_eq!(claimed.id, "pend-fail");
        assert_eq!(enqueue("pend-after-claim").await, EnqueueOutcome::Queued);
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_admin_retry_leaves_pending_key_when_a_live_twin_holds_it() {
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;
        let backend = PgJobAdminBackend {
            pool: pool.clone(),
            registry: crate::actuator::JobRegistry::new(),
            clock: std::sync::Arc::new(crate::time::SystemClock),
        };

        let constraints = unique_constraints("acct-10", JobUniquenessWindow::Pending);
        let enqueue = |id: &'static str| {
            let pool = pool.clone();
            let constraints = constraints.clone();
            async move {
                pg_enqueue_job(
                    &pool,
                    id.to_string(),
                    "sync_account",
                    "default",
                    serde_json::json!({}),
                    1,
                    10,
                    &constraints,
                )
                .await
                .unwrap()
            }
        };
        assert_eq!(enqueue("held-fail").await, EnqueueOutcome::Queued);
        let row = pg_claim_next_job(&pool, &"w1".into(), false, &["default".to_string()])
            .await
            .expect("claim");
        assert!(
            pg_nack_failure(
                &pool,
                &row.id,
                &"w1".into(),
                "boom",
                &row,
                Some("acct-10"),
                0
            )
            .await
            .unwrap()
        );
        // The claim freed the key, so a twin takes it while the row is failed.
        assert_eq!(enqueue("held-twin").await, EnqueueOutcome::Queued);

        // The retry succeeds. The twin keeps the key; the retried row has none.
        backend.pg_retry_failed("held-fail").await.unwrap();
        let retried = pg_fetch_by_id(&pool, "held-fail").await.unwrap();
        assert_eq!(retried.status, "enqueued");
        assert!(pg_unique_keys(&pool, "held-fail").await.0.is_none());
        assert!(pg_unique_keys(&pool, "held-fail").await.1.is_none());
    }

    async fn pg_unique_keys(pool: &PgPool, id: &str) -> (Option<String>, Option<String>) {
        use diesel_async::RunQueryDsl as _;

        #[derive(diesel::QueryableByName)]
        struct Keys {
            #[diesel(sql_type = diesel::sql_types::Nullable<diesel::sql_types::Text>)]
            unique_key: Option<String>,
            #[diesel(sql_type = diesel::sql_types::Nullable<diesel::sql_types::Text>)]
            pending_unique_key: Option<String>,
        }
        let mut conn = pool.get().await.unwrap();
        let keys = diesel::sql_query(
            "SELECT unique_key, pending_unique_key FROM autumn_jobs WHERE id = $1",
        )
        .bind::<diesel::sql_types::Text, _>(id)
        .get_result::<Keys>(&mut *conn)
        .await
        .unwrap();
        (keys.unique_key, keys.pending_unique_key)
    }

    /// Every claim and settle statement the worker caches (`db::cached_sql`)
    /// runs against a real table with the cache on: single- and multi-queue
    /// claims with and without the advisory lock, a deferred-name claim, lease
    /// renewal, a retry and a final-attempt nack, and the panic dead-letter.
    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn pg_cached_statements_cover_every_claim_and_settle_path() {
        use testcontainers::runners::AsyncRunner as _;
        use testcontainers_modules::postgres::Postgres;

        async fn enqueue(pool: &PgPool, name: &str, queue: &str, max_attempts: u32) -> String {
            let id = uuid::Uuid::new_v4().to_string();
            pg_enqueue_job(
                pool,
                id.clone(),
                name,
                queue,
                serde_json::json!({}),
                max_attempts,
                0,
                &ResolvedJobConstraints::default(),
            )
            .await
            .expect("enqueue");
            id
        }

        let container = Postgres::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
        let pool = pg_test_pool(&url);
        pg_run_migration(&pool).await;

        let one = |q: &str| vec![q.to_owned()];
        let both = vec!["critical".to_owned(), "default".to_owned()];

        // Twice each, so the second run of every claim text is a cache hit.
        for serialize in [false, true, false, true] {
            let id = enqueue(&pool, "single", "default", 3).await;
            let row = pg_claim_next_job_except(&pool, &"w".into(), serialize, &one("default"), &[])
                .await
                .expect("single-queue claim");
            assert_eq!(row.id, id);
            assert!(pg_ack_success(&pool, &id, &"w".into()).await.unwrap());

            let id = enqueue(&pool, "kept", "default", 3).await;
            let row = pg_claim_next_job_except(
                &pool,
                &"w".into(),
                serialize,
                &one("default"),
                &["parked".to_owned()],
            )
            .await
            .expect("deferred claim");
            assert_eq!(row.id, id);
            assert!(pg_ack_success(&pool, &id, &"w".into()).await.unwrap());

            let id = enqueue(&pool, "multi", "default", 3).await;
            let row = pg_claim_next_job_except(&pool, &"w".into(), serialize, &both, &[])
                .await
                .expect("multi-queue claim");
            assert_eq!(row.id, id);
            assert!(pg_ack_success(&pool, &id, &"w".into()).await.unwrap());
        }

        // Lease renewal, then a retry, then the final-attempt dead-letter.
        let id = enqueue(&pool, "flaky", "default", 2).await;
        let row = pg_claim_next_job_except(&pool, &"w".into(), false, &one("default"), &[])
            .await
            .expect("claim flaky");
        assert!(matches!(
            crate::job::pg_worker::pg_renew_claim(&pool, &id, &"w".into()).await,
            crate::job::execution::LeaseRenewal::Renewed
        ));
        assert!(matches!(
            crate::job::pg_worker::pg_renew_claim(&pool, &id, &"other".into()).await,
            crate::job::execution::LeaseRenewal::Lost
        ));
        assert!(
            pg_nack_failure(&pool, &id, &"w".into(), "boom", &row, None, 0)
                .await
                .unwrap()
        );
        assert_eq!(
            pg_fetch_by_id(&pool, &id).await.unwrap().status,
            PG_STATUS_ENQUEUED
        );
        let row = pg_claim_next_job_except(&pool, &"w".into(), false, &one("default"), &[])
            .await
            .expect("claim the retry");
        assert_eq!(row.attempt, 2);
        assert!(
            pg_nack_failure(&pool, &id, &"w".into(), "boom again", &row, None, 0)
                .await
                .unwrap()
        );
        assert_eq!(
            pg_fetch_by_id(&pool, &id).await.unwrap().status,
            PG_STATUS_FAILED
        );

        // A panic dead-letters on its first attempt.
        let id = enqueue(&pool, "panics", "default", 3).await;
        pg_claim_next_job_except(&pool, &"w".into(), false, &one("default"), &[])
            .await
            .expect("claim panics");
        assert!(
            crate::job::pg_worker::pg_ack_dead_letter(&pool, &id, &"w".into(), "panicked")
                .await
                .unwrap()
        );
        let dead = pg_fetch_by_id(&pool, &id).await.unwrap();
        assert_eq!(dead.status, PG_STATUS_FAILED);
        assert_eq!(dead.last_error.as_deref(), Some("panicked"));
    }

    async fn pg_fetch_by_id(pool: &PgPool, id: &str) -> Option<PgJobRow> {
        use diesel::OptionalExtension as _;
        let mut conn = pool.get().await.unwrap();
        diesel::sql_query(format!(
            "SELECT {PG_JOB_SELECT_COLS} FROM autumn_jobs WHERE id = $1"
        ))
        .bind::<diesel::sql_types::Text, _>(id)
        .get_result::<PgJobRow>(&mut *conn)
        .await
        .optional()
        .unwrap_or(None)
    }
}

// ── enqueue_after_commit tests ────────────────────────────────

fn make_test_client() -> (JobClient, tokio::sync::mpsc::Receiver<QueuedJob>) {
    let (tx, rx) = mpsc::channel(16);
    let client = JobClient {
        local_sender: Some(tx),
        local_coordination: None,
        #[cfg(feature = "redis")]
        redis: None,
        #[cfg(feature = "postgres")]
        pg_pool: None,
        #[cfg(feature = "sqlite")]
        sqlite: None,
        registry: crate::actuator::JobRegistry::new(),
        job_admin: JobAdminMemoryBackend::new_for_test(32),
        default_max_attempts: 3,
        default_initial_backoff_ms: 100,
        per_job_settings: HashMap::from([(
            "test_job".to_string(),
            JobRuntimeSettings::basic(3, 100),
        )]),
        interceptor: None,
        entropy: std::sync::Arc::new(crate::entropy::OsEntropy),
        clock: std::sync::Arc::new(crate::time::SystemClock),
        resilience_config: None,
        #[cfg(feature = "postgres")]
        shard_local: false,
    };
    (client, rx)
}

#[tokio::test]
async fn enqueue_after_commit_outside_tx_enqueues_immediately() {
    use std::time::Duration;
    let (client, mut rx) = make_test_client();

    client
        .enqueue_after_commit("test_job", serde_json::json!({"x": 1}))
        .await
        .expect("enqueue_after_commit should succeed outside tx");

    // Outside a transaction the job is not deferred. The timeout only catches a hang; it
    // is not a latency budget.
    let received = timeout(Duration::from_secs(5), rx.recv()).await;
    assert!(
        received.is_ok(),
        "job should be received immediately outside tx"
    );
    let job = received.unwrap().expect("channel should not be closed");
    assert_eq!(job.name, "test_job");
}

/// Codex review on #3473: the outbox relay runs in its own task, so it
/// enqueues under the tenant the message stored, and a row from before
/// the tenant was stored enqueues with none.
#[cfg(feature = "db")]
#[tokio::test]
async fn outbox_job_dispatch_restores_the_stored_tenant() {
    let (client, mut rx) = make_test_client();
    let state = AppState::for_test();
    state.insert_extension(client);
    for (body, tenant) in [
        (
            serde_json::json!({ "name": "test_job", "args": {}, "tenant": "acme" }),
            Some("acme"),
        ),
        (serde_json::json!({ "name": "test_job", "args": {} }), None),
    ] {
        let message = crate::outbox::OutboxMessage::new(
            "m",
            "",
            "autumn.job",
            body,
            crate::time::ambient_now(),
        );
        crate::outbox::run_job_enqueue(state.clone(), message)
            .await
            .expect("relay enqueue");
        let job = rx.recv().await.expect("queued job");
        assert_eq!(job.tenant.as_deref(), tenant);
    }
}

#[tokio::test]
async fn enqueue_after_commit_inside_scope_defers_enqueue() {
    use crate::db::{AFTER_COMMIT_REGISTRY, CommitCallback};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    let (client, mut rx) = make_test_client();
    let registry = Arc::new(Mutex::new(Vec::<CommitCallback>::new()));

    AFTER_COMMIT_REGISTRY
        .scope(registry.clone(), async {
            client
                .enqueue_after_commit("test_job", serde_json::json!({"x": 2}))
                .await
                .expect("enqueue_after_commit should succeed inside scope");
        })
        .await;

    let not_received = timeout(Duration::from_millis(50), rx.recv()).await;
    assert!(
        not_received.is_err(),
        "job must not be enqueued before commit"
    );

    // Simulate the commit.
    let callbacks: Vec<CommitCallback> = {
        let mut reg = registry.lock().unwrap();
        std::mem::take(&mut *reg)
    };
    for cb in callbacks {
        cb().await.unwrap();
    }

    // The timeout only catches a hang.
    let received = timeout(Duration::from_secs(5), rx.recv()).await;
    assert!(
        received.is_ok(),
        "job should be enqueued after commit callbacks run"
    );
    let job = received.unwrap().expect("channel should not be closed");
    assert_eq!(job.name, "test_job");
}

// ── W3C Trace Context propagation tests ─────────────────────────────────

/// Tests in this module verify the trace-context data model and helper
/// functions introduced to propagate W3C `traceparent` / `tracestate`
/// across job queue boundaries.  They are gated on `telemetry-otlp`
/// because the propagation helpers and struct fields are only compiled in
/// when that feature is enabled.
#[cfg(feature = "telemetry-otlp")]
mod trace_propagation {
    use super::*;

    /// Compile-time structural check: `QueuedJob` must expose
    /// `traceparent` and `tracestate` fields when `telemetry-otlp` is
    /// enabled so the in-process queue can carry the W3C context.
    #[test]
    fn queued_job_has_trace_context_fields() {
        let _job = QueuedJob {
            id: "t".to_string(),
            name: "t".to_string(),
            queue: "default".to_string(),
            payload: serde_json::json!({}),
            attempt: 1,
            max_attempts: 1,
            initial_backoff_ms: 0,
            tenant: None,
            cost_waited: false,
            traceparent: Some(
                "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01".to_string(),
            ),
            tracestate: None,
        };
    }

    #[test]
    fn restore_job_trace_context_parses_valid_traceparent() {
        use opentelemetry::trace::TraceContextExt as _;
        use opentelemetry_sdk::propagation::TraceContextPropagator;

        opentelemetry::global::set_text_map_propagator(TraceContextPropagator::new());
        let cx = restore_job_trace_context(
            Some("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"),
            None,
        )
        .expect("valid traceparent should parse into an OTel context");

        let span = cx.span();
        let sc = span.span_context();
        assert!(sc.is_valid(), "restored span context must be valid");
        assert_eq!(
            sc.trace_id().to_string(),
            "0af7651916cd43dd8448eb211c80319c",
        );
        assert_eq!(sc.span_id().to_string(), "b7ad6b7169203331");
    }

    #[test]
    fn restore_job_trace_context_returns_none_when_traceparent_absent() {
        use opentelemetry_sdk::propagation::TraceContextPropagator;
        opentelemetry::global::set_text_map_propagator(TraceContextPropagator::new());
        assert!(
            restore_job_trace_context(None, None).is_none(),
            "absent traceparent must yield None"
        );
    }

    #[test]
    fn restore_job_trace_context_returns_none_for_invalid_traceparent() {
        use opentelemetry_sdk::propagation::TraceContextPropagator;
        opentelemetry::global::set_text_map_propagator(TraceContextPropagator::new());
        assert!(
            restore_job_trace_context(Some("not-a-real-traceparent"), None).is_none(),
            "malformed traceparent must yield None"
        );
    }

    #[cfg(feature = "redis")]
    #[test]
    fn redis_record_has_trace_context_fields() {
        let _record = RedisJobRecord {
            id: "r".to_string(),
            name: "j".to_string(),
            queue: "default".to_string(),
            payload: serde_json::json!({}),
            attempt: 1,
            max_attempts: 1,
            initial_backoff_ms: 0,
            enqueued_at_ms: None,
            started_at_ms: None,
            finished_at_ms: None,
            claimed_by: None,
            claimed_at_ms: None,
            last_error: None,
            unique_key: None,
            unique_window: None,
            concurrency_key: None,
            concurrency_limit: None,
            traceparent: Some(
                "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01".to_string(),
            ),
            tracestate: None,
        };
    }

    #[cfg(feature = "redis")]
    #[test]
    fn redis_record_missing_trace_context_deserializes_as_none() {
        let old_json = r#"{"id":"x","name":"y","payload":{},"attempt":1,"max_attempts":3,"initial_backoff_ms":250}"#;
        let record: RedisJobRecord = serde_json::from_str(old_json)
            .expect("old-format record without traceparent must deserialize");
        assert!(
            record.traceparent.is_none(),
            "missing field must default to None"
        );
        assert!(
            record.tracestate.is_none(),
            "missing field must default to None"
        );
    }

    #[cfg(feature = "telemetry-otlp")]
    #[test]
    fn job_map_injector_set_inserts_key_value() {
        use opentelemetry::propagation::Injector as _;
        let mut map = std::collections::HashMap::new();
        let mut injector = JobMapInjector(&mut map);
        injector.set(
            "traceparent",
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01".to_owned(),
        );
        assert_eq!(
            map.get("traceparent").map(String::as_str),
            Some("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"),
        );
    }

    #[cfg(feature = "telemetry-otlp")]
    #[test]
    fn capture_job_trace_context_returns_none_when_no_active_span() {
        use opentelemetry_sdk::propagation::TraceContextPropagator;
        opentelemetry::global::set_text_map_propagator(TraceContextPropagator::new());
        let (tp, ts) = capture_job_trace_context();
        assert!(tp.is_none(), "no traceparent expected without active span");
        assert!(ts.is_none(), "no tracestate expected without active span");
    }

    #[cfg(feature = "telemetry-otlp")]
    #[tokio::test]
    async fn execute_local_job_with_traceparent_restores_context() {
        use opentelemetry_sdk::propagation::TraceContextPropagator;
        opentelemetry::global::set_text_map_propagator(TraceContextPropagator::new());

        let state = AppState::for_test().with_profile("dev");
        state.job_registry().register("noop");
        state.job_registry().record_enqueue("noop");

        let mut jobs = HashMap::new();
        jobs.insert(
            "noop".to_string(),
            JobInfo {
                version: 1,
                name: "noop".to_string(),
                max_attempts: 1,
                initial_backoff_ms: 0,
                queue: "default".to_string(),
                uniqueness: None,
                concurrency: None,
                handler: |_state, _payload| Box::pin(async { Ok(()) }),
                timeout: None,
            },
        );
        let jobs_by_name = Arc::new(RwLock::new(jobs));
        let (tx, _rx) = mpsc::channel(1);
        let job_admin = JobAdminMemoryBackend::new_for_test(32);
        let job_id = job_admin.record_enqueue_for_test("noop", serde_json::json!({}), 1, 1);

        execute_local_job(
            QueuedJob {
                id: job_id,
                name: "noop".to_string(),
                queue: "default".to_string(),
                payload: serde_json::json!({}),
                attempt: 1,
                max_attempts: 1,
                initial_backoff_ms: 0,
                tenant: None,
                cost_waited: false,
                traceparent: Some(
                    "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01".to_string(),
                ),
                tracestate: None,
            },
            &jobs_by_name,
            &tx,
            &state,
            &job_admin,
            &Arc::new(LocalJobCoordination::default()),
        )
        .await;

        let snapshot = state.job_registry().snapshot();
        assert_eq!(
            snapshot.get("noop").map(|s| s.total_successes),
            Some(1),
            "job with traceparent must execute successfully"
        );
    }

    #[cfg(feature = "redis")]
    #[test]
    fn redis_record_trace_context_survives_json_roundtrip() {
        use opentelemetry::trace::TraceContextExt as _;
        use opentelemetry_sdk::propagation::TraceContextPropagator;

        opentelemetry::global::set_text_map_propagator(TraceContextPropagator::new());
        let original = RedisJobRecord {
            id: "r".to_string(),
            name: "j".to_string(),
            queue: "default".to_string(),
            payload: serde_json::json!({}),
            attempt: 1,
            max_attempts: 1,
            initial_backoff_ms: 0,
            enqueued_at_ms: None,
            started_at_ms: None,
            finished_at_ms: None,
            claimed_by: None,
            claimed_at_ms: None,
            last_error: None,
            unique_key: None,
            unique_window: None,
            concurrency_key: None,
            concurrency_limit: None,
            traceparent: Some(
                "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01".to_string(),
            ),
            tracestate: None,
        };
        let encoded = serde_json::to_string(&original).expect("encode");
        let decoded: RedisJobRecord = serde_json::from_str(&encoded).expect("decode");
        let cx = restore_job_trace_context(
            decoded.traceparent.as_deref(),
            decoded.tracestate.as_deref(),
        )
        .expect("roundtrip traceparent must restore to a valid context");
        assert_eq!(
            cx.span().span_context().trace_id().to_string(),
            "0af7651916cd43dd8448eb211c80319c",
        );
    }

    #[test]
    fn job_map_extractor_keys_returns_all_keys() {
        use opentelemetry::propagation::Extractor as _;
        let mut map = std::collections::HashMap::new();
        map.insert("traceparent".to_owned(), "00-abc-def-01".to_owned());
        map.insert("tracestate".to_owned(), "vendor=val".to_owned());
        let extractor = JobMapExtractor(&map);
        let mut keys = extractor.keys();
        keys.sort_unstable();
        assert_eq!(keys, vec!["traceparent", "tracestate"]);
    }

    #[test]
    fn restore_job_trace_context_with_tracestate_parses_correctly() {
        use opentelemetry::trace::TraceContextExt as _;
        use opentelemetry_sdk::propagation::TraceContextPropagator;
        opentelemetry::global::set_text_map_propagator(TraceContextPropagator::new());
        let cx = restore_job_trace_context(
            Some("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"),
            Some("vendor=value"),
        )
        .expect("valid traceparent with tracestate should parse");
        assert!(cx.span().span_context().is_valid());
    }

    #[test]
    fn capture_job_trace_context_returns_some_when_active_otel_span() {
        use opentelemetry::trace::TracerProvider as _;
        use opentelemetry_sdk::propagation::TraceContextPropagator;
        use opentelemetry_sdk::trace::SdkTracerProvider;
        use tracing_subscriber::prelude::*;

        opentelemetry::global::set_text_map_propagator(TraceContextPropagator::new());
        let provider = SdkTracerProvider::builder().build();
        let tracer = provider.tracer("test");
        let sub =
            tracing_subscriber::registry().with(tracing_opentelemetry::layer().with_tracer(tracer));

        tracing::subscriber::with_default(sub, || {
            let span = tracing::info_span!("capture_test");
            let _guard = span.enter();
            let (tp, _ts) = capture_job_trace_context();
            assert!(
                tp.is_some(),
                "traceparent must be Some when an OTel-linked span is active"
            );
        });
    }

    #[test]
    fn enqueue_after_commit_span_is_included_in_queued_job() {
        use opentelemetry_sdk::propagation::TraceContextPropagator;
        opentelemetry::global::set_text_map_propagator(TraceContextPropagator::new());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let (tx, mut rx) = mpsc::channel(16);
        let client = JobClient {
            local_sender: Some(tx),
            local_coordination: None,
            #[cfg(feature = "redis")]
            redis: None,
            #[cfg(feature = "postgres")]
            pg_pool: None,
            #[cfg(feature = "sqlite")]
            sqlite: None,
            registry: crate::actuator::JobRegistry::new(),
            job_admin: JobAdminMemoryBackend::new_for_test(32),
            default_max_attempts: 3,
            default_initial_backoff_ms: 100,
            per_job_settings: HashMap::from([(
                "test_job".to_string(),
                JobRuntimeSettings::basic(3, 100),
            )]),
            interceptor: None,
            entropy: std::sync::Arc::new(crate::entropy::OsEntropy),
            clock: std::sync::Arc::new(crate::time::SystemClock),
            resilience_config: None,
            #[cfg(feature = "postgres")]
            shard_local: false,
        };
        rt.block_on(async {
            client
                .enqueue_after_commit("test_job", serde_json::json!({}))
                .await
                .expect("outside tx enqueues immediately");
            // The bound only catches a hang; it is not a latency budget.
            let job = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
                .await
                .expect("job should arrive")
                .expect("channel open");
            assert_eq!(job.name, "test_job");
        });
    }
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn test_job_enqueue_durable_circuit_breaker() {
    let _lock = crate::circuit_breaker::TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::circuit_breaker::global_registry().clear();
    let policy = crate::circuit_breaker::CircuitBreakerPolicy {
        failure_ratio_threshold: 0.5,
        sample_window: Duration::from_secs(10),
        minimum_sample_count: 3,
        open_duration: Duration::from_secs(60),
        half_open_trial_count: 2,
        ..crate::circuit_breaker::CircuitBreakerPolicy::default()
    };
    let breaker = crate::circuit_breaker::global_registry().get_or_create("job_queue", policy);

    assert_eq!(
        breaker.state(),
        crate::circuit_breaker::CircuitState::Closed
    );

    let client = JobClient {
        local_sender: None,
        local_coordination: None,
        #[cfg(feature = "redis")]
        redis: None,
        #[cfg(feature = "postgres")]
        pg_pool: None,
        #[cfg(feature = "sqlite")]
        sqlite: None,
        registry: crate::actuator::JobRegistry::new(),
        job_admin: JobAdminMemoryBackend::new_for_test(32),
        default_max_attempts: 1,
        default_initial_backoff_ms: 1000,
        per_job_settings: std::collections::HashMap::new(),
        interceptor: None,
        entropy: std::sync::Arc::new(crate::entropy::OsEntropy),
        clock: std::sync::Arc::new(crate::time::SystemClock),
        resilience_config: None,
        #[cfg(feature = "postgres")]
        shard_local: false,
    };

    for _ in 0..3 {
        let res = client
            .enqueue_durable(
                "job_id".to_string(),
                "job_name",
                "default",
                serde_json::Value::Null,
                1,
                1000,
                None,
                None,
                &ResolvedJobConstraints::default(),
            )
            .await;
        assert!(res.is_err());
    }

    assert_eq!(breaker.state(), crate::circuit_breaker::CircuitState::Open);

    let res = client
        .enqueue_durable(
            "job_id".to_string(),
            "job_name",
            "default",
            serde_json::Value::Null,
            1,
            1000,
            None,
            None,
            &ResolvedJobConstraints::default(),
        )
        .await;

    assert!(res.is_err());
    let err_str = res.err().unwrap().to_string();
    assert!(
        err_str.contains("circuit breaker") || err_str.contains("open") || err_str.contains("Open")
    );
    crate::circuit_breaker::global_registry().clear();
}

// ── due-time math unit tests ──────────────────────────────────────────────
//
// `due_at_from` holds the overflow clamp for every relative-delay enqueue. These pass an
// explicit `now`, so they assert exact values.

/// `RelativeDelay::remaining` must subtract exactly the elapsed time
/// between capture and the read passed in, saturating at zero rather
/// than going negative once that elapsed time exceeds the delay —
/// otherwise time spent between capturing the delay and binding it to
/// Postgres (a saturated pool, a slow enqueue interceptor) would
/// silently extend the caller's requested delay instead of being
/// subtracted from it.
#[test]
fn relative_delay_remaining_subtracts_elapsed_time() {
    use crate::time::MonotonicInstant;
    use std::time::Duration;

    let captured_at = MonotonicInstant::from_origin_elapsed(Duration::from_secs(10));
    let delay = RelativeDelay {
        duration: Duration::from_secs(5),
        captured_at,
    };

    assert_eq!(
        delay.remaining(captured_at),
        Duration::from_secs(5),
        "no elapsed time means the full delay is still owed"
    );
    assert_eq!(
        delay.remaining(MonotonicInstant::from_origin_elapsed(Duration::from_secs(
            12
        ))),
        Duration::from_secs(3),
        "2s elapsed must reduce the remaining delay by exactly 2s"
    );
    assert_eq!(
        delay.remaining(MonotonicInstant::from_origin_elapsed(Duration::from_secs(
            20
        ))),
        Duration::ZERO,
        "elapsed time past the delay must saturate at zero, never go negative"
    );
}

/// A clock that records the order `now()`/`monotonic()` are called in,
/// for asserting on read order rather than on the (fixed, arbitrary)
/// values it returns.
struct OrderSpyClock {
    calls: std::sync::Mutex<Vec<&'static str>>,
}

impl crate::time::ClockSource for OrderSpyClock {
    fn now(&self) -> crate::time::Timestamp {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push("now");
        crate::time::Timestamp::now()
    }

    fn monotonic(&self) -> crate::time::MonotonicInstant {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push("monotonic");
        crate::time::monotonic_now()
    }
}

/// Regression for the Codex P2 raised on commit 870af15: a relative
/// delay's elapsed pre-INSERT wait is measured as `monotonic_now() -
/// monotonic_origin`, so a pause between capturing the monotonic origin
/// and capturing `due_origin`/`now` only still counts against the delay
/// when the monotonic origin is the one captured *first* — reading
/// `due_origin` first (as `enqueue_relative`/`enqueue_on_conn_relative_due`
/// both originally did) lets such a pause slip between the two reads
/// uncounted by either, silently adding its length on top of the
/// requested delay. `relative_delay_origins` exists specifically to fix
/// the order in one place; this proves it actually reads them in that
/// order rather than just documenting it.
#[test]
fn relative_delay_origins_reads_the_monotonic_origin_before_due_origin() {
    let spy = std::sync::Arc::new(OrderSpyClock {
        calls: std::sync::Mutex::new(Vec::new()),
    });
    let client = JobClient {
        local_sender: None,
        local_coordination: None,
        #[cfg(feature = "redis")]
        redis: None,
        #[cfg(feature = "postgres")]
        pg_pool: None,
        #[cfg(feature = "sqlite")]
        sqlite: None,
        registry: crate::actuator::JobRegistry::new(),
        job_admin: JobAdminMemoryBackend::new_for_test(32),
        default_max_attempts: 3,
        default_initial_backoff_ms: 250,
        per_job_settings: HashMap::new(),
        interceptor: None,
        entropy: std::sync::Arc::new(crate::entropy::OsEntropy),
        clock: spy.clone(),
        resilience_config: None,
        #[cfg(feature = "postgres")]
        shard_local: false,
    };

    let _ = client.relative_delay_origins();

    assert_eq!(
        *spy.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        vec!["monotonic", "now"],
        "the monotonic origin must be captured before due_origin's wall-clock \
             read, so a pause between the two is still counted as elapsed time \
             against the delay instead of silently added on top of it"
    );
}

#[test]
fn due_at_from_zero_delay_is_now() {
    let now = Timestamp::now();
    assert_eq!(
        due_at_from(now, std::time::Duration::ZERO),
        now,
        "a zero delay must resolve to exactly the instant passed in"
    );
}

#[test]
fn due_at_from_overflow_returns_max() {
    // u64::MAX seconds does not fit the i64 seconds of a SignedDuration.
    let huge = std::time::Duration::from_secs(u64::MAX);
    assert_eq!(
        due_at_from(Timestamp::now(), huge),
        Timestamp::MAX,
        "overflow duration must return Timestamp::MAX rather than panic"
    );
}

#[test]
fn due_at_from_saturates_rather_than_wrapping_near_max() {
    // The other overflow door: the delta converts fine, but adding it to a
    // near-MAX `now` does not fit.
    let near_max = Timestamp::MAX - SignedDuration::from_secs(1);
    assert_eq!(
        due_at_from(near_max, std::time::Duration::from_secs(3600)),
        Timestamp::MAX,
        "adding past MAX must clamp, not wrap"
    );
}

#[test]
fn due_at_from_small_delay_is_exactly_offset() {
    let now = Timestamp::now();
    assert_eq!(
        due_at_from(now, std::time::Duration::from_secs(60)),
        now + SignedDuration::from_secs(60),
        "a positive delay must land exactly `delay` after the given instant"
    );
}

/// Issue #1907: `jobs.backend = "sqlite"` is refused on a build with no
/// `SQLite` backend, rather than started on the non-durable local queue.
#[cfg(not(feature = "sqlite"))]
#[tokio::test]
async fn sqlite_jobs_backend_is_refused_without_the_sqlite_feature() {
    let _guard = global_job_runtime_test_lock().lock().await;
    let state = AppState::for_test();
    let shutdown = tokio_util::sync::CancellationToken::new();
    let config = crate::config::JobConfig {
        backend: "sqlite".to_owned(),
        ..crate::config::JobConfig::default()
    };
    let message = start_runtime(Vec::new(), &state, &shutdown, &config, true)
        .expect_err("the sqlite queue needs a build with the sqlite feature")
        .to_string();
    assert!(
        message.contains("--features sqlite"),
        "the refusal names the missing feature; got: {message}"
    );
    assert!(
        message.contains("jobs.backend=postgres"),
        "the refusal names the Postgres alternative; got: {message}"
    );
    assert!(
        global_job_client().is_none(),
        "a refused backend must not install an enqueue client"
    );
}

/// Issue #4199: an unknown name never starts the non-durable local queue.
#[tokio::test]
async fn an_unknown_jobs_backend_is_refused() {
    let _guard = global_job_runtime_test_lock().lock().await;
    for backend in ["postgresql", "Postgres", ""] {
        clear_global_job_client();
        let state = AppState::for_test();
        let shutdown = tokio_util::sync::CancellationToken::new();
        let config = crate::config::JobConfig {
            backend: backend.to_owned(),
            ..crate::config::JobConfig::default()
        };
        let result = start_runtime(Vec::new(), &state, &shutdown, &config, true);
        shutdown.cancel();
        let message = result
            .expect_err("an unknown backend must not start")
            .to_string();
        assert!(
            message.contains(&format!("`{backend}`")) && message.contains("`postgres`"),
            "the refusal names the value and the valid names; got: {message}"
        );
        assert!(global_job_client().is_none(), "{backend:?}");
    }
}

// ── JobAdminMemoryBackend unit tests ──────────────────────────────────────

#[test]
fn record_requeued_returns_true_for_scheduled_job() {
    let backend = JobAdminMemoryBackend::new_for_test(32);
    let future_due = Timestamp::now() + SignedDuration::from_hours(1);
    let id = uuid::Uuid::new_v4().to_string();
    backend.record_enqueue_due(
        id.clone(),
        "myjob",
        DEFAULT_QUEUE,
        serde_json::json!({}),
        1,
        3,
        Some(future_due),
        Timestamp::now(),
    );

    let snap = backend.snapshot_sync(&JobAdminQuery::default());
    assert_eq!(snap.scheduled.total, 1, "job should start as Scheduled");

    // As when the delayed ZSET promotes the job.
    let was_scheduled = backend.record_requeued(&id, 1);
    assert!(
        was_scheduled,
        "record_requeued must return true for a Scheduled job"
    );

    let snap2 = backend.snapshot_sync(&JobAdminQuery::default());
    assert_eq!(
        snap2.scheduled.total, 0,
        "job should no longer be Scheduled"
    );
    assert_eq!(snap2.enqueued.total, 1, "job should now be Enqueued");
}

#[test]
fn record_requeued_returns_false_for_already_enqueued_job() {
    let backend = JobAdminMemoryBackend::new_for_test(32);
    let id = backend.record_enqueue_for_test("myjob", serde_json::json!({}), 1, 3);

    let was_scheduled = backend.record_requeued(&id, 1);
    assert!(
        !was_scheduled,
        "record_requeued must return false for an Enqueued (not Scheduled) job"
    );
}

#[test]
fn record_requeued_returns_false_for_missing_id() {
    let backend = JobAdminMemoryBackend::new_for_test(32);
    let was_scheduled = backend.record_requeued("nonexistent-id", 1);
    assert!(
        !was_scheduled,
        "record_requeued must return false for a missing id"
    );
}

#[test]
fn cancel_enqueued_fires_cancellation_token() {
    let backend = JobAdminMemoryBackend::new_for_test(32);
    let id = backend.record_enqueue_for_test("myjob", serde_json::json!({}), 1, 3);

    let token = tokio_util::sync::CancellationToken::new();
    let child = token.child_token();
    backend.register_delay_canceler(id.clone(), token);

    assert!(
        !child.is_cancelled(),
        "token must not be cancelled before cancel_enqueued"
    );
    backend.cancel_enqueued(&id).expect("cancel should succeed");
    assert!(
        child.is_cancelled(),
        "cancel_enqueued must fire the cancellation token"
    );
}

#[test]
fn cancel_enqueued_removes_canceler_from_map() {
    let backend = JobAdminMemoryBackend::new_for_test(32);
    let id = backend.record_enqueue_for_test("myjob", serde_json::json!({}), 1, 3);

    let token = tokio_util::sync::CancellationToken::new();
    backend.register_delay_canceler(id.clone(), token);

    assert!(
        backend
            .inner
            .read()
            .unwrap()
            .delay_cancelers
            .contains_key(&id),
        "canceler must be registered before cancel"
    );

    backend.cancel_enqueued(&id).expect("cancel should succeed");

    assert!(
        !backend
            .inner
            .read()
            .unwrap()
            .delay_cancelers
            .contains_key(&id),
        "cancel_enqueued must remove the delay canceler from the map"
    );
}

fn deferred_test_job(id: &str) -> QueuedJob {
    QueuedJob {
        id: id.to_string(),
        name: "deferred_test".to_string(),
        queue: "default".to_string(),
        payload: serde_json::json!({}),
        attempt: 1,
        max_attempts: 3,
        initial_backoff_ms: 10,
        tenant: None,
        cost_waited: false,
        #[cfg(feature = "telemetry-otlp")]
        traceparent: None,
        #[cfg(feature = "telemetry-otlp")]
        tracestate: None,
    }
}

/// One task checks all deferred jobs, however many there are (#1720).
#[test]
fn deferred_jobs_share_one_waiter() {
    let coordination = LocalJobCoordination::default();
    assert!(
        coordination.defer(deferred_test_job("a")),
        "the first job starts the waiter"
    );
    assert!(
        !coordination.defer(deferred_test_job("b")),
        "later jobs use it"
    );
    assert!(!coordination.defer(deferred_test_job("c")));

    let (ready, more) = coordination.take_deferred(|job| job.id == "b");
    assert_eq!(
        ready.iter().map(|j| j.id.as_str()).collect::<Vec<_>>(),
        ["b"]
    );
    assert!(more, "two jobs still wait");

    let (ready, more) = coordination.take_deferred(|_| true);
    assert_eq!(ready.len(), 2);
    assert!(!more, "the waiter stops when no job is left");
    assert!(
        coordination.defer(deferred_test_job("d")),
        "a new job starts a new waiter"
    );
}

#[test]
fn try_record_start_removes_canceler() {
    let backend = JobAdminMemoryBackend::new_for_test(32);
    let id = backend.record_enqueue_for_test("myjob", serde_json::json!({}), 1, 3);

    let token = tokio_util::sync::CancellationToken::new();
    backend.register_delay_canceler(id.clone(), token);

    assert!(
        backend
            .inner
            .read()
            .unwrap()
            .delay_cancelers
            .contains_key(&id),
        "canceler should be registered"
    );

    let decision = backend.try_record_start(&id, 1);
    assert!(
        matches!(decision, JobAdminStartDecision::Started),
        "try_record_start must succeed for an Enqueued job"
    );

    assert!(
        !backend
            .inner
            .read()
            .unwrap()
            .delay_cancelers
            .contains_key(&id),
        "try_record_start must remove the delay canceler"
    );
}

#[test]
fn try_record_start_accepts_scheduled_job() {
    let backend = JobAdminMemoryBackend::new_for_test(32);
    let future_due = Timestamp::now() + SignedDuration::from_hours(1);
    let id = uuid::Uuid::new_v4().to_string();
    backend.record_enqueue_due(
        id.clone(),
        "myjob",
        DEFAULT_QUEUE,
        serde_json::json!({}),
        1,
        3,
        Some(future_due),
        Timestamp::now(),
    );

    let snap = backend.snapshot_sync(&JobAdminQuery::default());
    assert_eq!(
        snap.scheduled.total, 1,
        "job must be Scheduled before start"
    );

    let decision = backend.try_record_start(&id, 1);
    assert!(
        matches!(decision, JobAdminStartDecision::Started),
        "try_record_start must accept a Scheduled job (timer fired)"
    );
}

#[test]
fn prune_job_admin_history_preserves_scheduled_jobs() {
    let backend = JobAdminMemoryBackend::new_for_test(3);

    // Overfill the history limit of 3.
    for _ in 0..5 {
        let id = backend.record_enqueue_for_test("done", serde_json::json!({}), 1, 1);
        backend.record_start_for_test(&id, 1);
        backend.record_success_for_test(&id);
    }

    let future_due = Timestamp::now() + SignedDuration::from_hours(1);
    let sched_id = uuid::Uuid::new_v4().to_string();
    backend.record_enqueue_due(
        sched_id.clone(),
        "delayed_job",
        DEFAULT_QUEUE,
        serde_json::json!({}),
        1,
        3,
        Some(future_due),
        Timestamp::now(),
    );

    // Completing another job triggers a prune.
    let id2 = backend.record_enqueue_for_test("done2", serde_json::json!({}), 1, 1);
    backend.record_start_for_test(&id2, 1);
    backend.record_success_for_test(&id2);

    let snap = backend.snapshot_sync(&JobAdminQuery::default());
    assert_eq!(
        snap.scheduled.total, 1,
        "prune_job_admin_history must not evict Scheduled (active) jobs"
    );
    assert!(
        snap.scheduled.records.iter().any(|r| r.id == sched_id),
        "the specific Scheduled job must still be present after pruning"
    );
}

#[test]
fn cancel_enqueued_rejects_running_job() {
    let backend = JobAdminMemoryBackend::new_for_test(32);
    let id = backend.record_enqueue_for_test("myjob", serde_json::json!({}), 1, 3);
    backend.record_start_for_test(&id, 1);

    let result = backend.cancel_enqueued(&id);
    assert!(result.is_err(), "canceling a Running job must fail");
}

#[test]
fn register_delay_canceler_returns_true_when_already_canceled() {
    // The admin cancels between record_enqueue_due and register_delay_canceler.
    let backend = JobAdminMemoryBackend::new_for_test(32);
    let future_due = Timestamp::now() + SignedDuration::from_hours(1);
    let id = uuid::Uuid::new_v4().to_string();
    backend.record_enqueue_due(
        id.clone(),
        "myjob",
        DEFAULT_QUEUE,
        serde_json::json!({}),
        1,
        3,
        Some(future_due),
        Timestamp::now(),
    );

    backend
        .cancel_enqueued(&id)
        .expect("cancel before token registration must succeed");

    let token = tokio_util::sync::CancellationToken::new();
    let already_canceled = backend.register_delay_canceler(id.clone(), token);
    assert!(
        already_canceled,
        "register_delay_canceler must return true when record is already Canceled"
    );
    assert!(
        !backend
            .inner
            .read()
            .unwrap()
            .delay_cancelers
            .contains_key(&id),
        "token must not be stored for an already-canceled job"
    );
}

#[test]
fn cancel_enqueued_scheduled_job_succeeds() {
    let backend = JobAdminMemoryBackend::new_for_test(32);
    let future_due = Timestamp::now() + SignedDuration::from_hours(1);
    let id = uuid::Uuid::new_v4().to_string();
    backend.record_enqueue_due(
        id.clone(),
        "myjob",
        DEFAULT_QUEUE,
        serde_json::json!({}),
        1,
        3,
        Some(future_due),
        Timestamp::now(),
    );

    backend
        .cancel_enqueued(&id)
        .expect("canceling a Scheduled job must succeed");

    let snap = backend.snapshot_sync(&JobAdminQuery::default());
    assert_eq!(
        snap.scheduled.total, 0,
        "job must leave Scheduled after cancel"
    );
}

// ── enqueue_after_commit_delay tests ─────────────────────────────────────

#[tokio::test]
async fn enqueue_after_commit_delay_outside_tx_enqueues_with_delay() {
    use std::time::Duration;
    let (client, mut rx) = make_test_client();

    client
        .enqueue_after_commit_delay("test_job", serde_json::json!({"x": 42}), Duration::ZERO)
        .await
        .expect("enqueue_after_commit_delay should succeed outside tx");

    let received = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await;
    assert!(
        received.is_ok(),
        "job should be delivered when delay is zero and outside tx"
    );
    let job = received.unwrap().expect("channel must not be closed");
    assert_eq!(job.name, "test_job");
}

#[tokio::test]
async fn enqueue_after_commit_delay_inside_scope_defers_and_resolves_at_commit_time() {
    use crate::db::{AFTER_COMMIT_REGISTRY, CommitCallback};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    let (client, mut rx) = make_test_client();
    let registry = Arc::new(Mutex::new(Vec::<CommitCallback>::new()));

    AFTER_COMMIT_REGISTRY
        .scope(registry.clone(), async {
            client
                .enqueue_after_commit_delay(
                    "test_job",
                    serde_json::json!({"x": 99}),
                    Duration::ZERO,
                )
                .await
                .expect("enqueue_after_commit_delay should succeed inside scope");
        })
        .await;

    let not_received = tokio::time::timeout(Duration::from_millis(50), rx.recv()).await;
    assert!(
        not_received.is_err(),
        "job must not be delivered before commit callbacks run"
    );

    // Simulate the commit.
    let callbacks: Vec<CommitCallback> = {
        let mut reg = registry.lock().unwrap();
        std::mem::take(&mut *reg)
    };
    for cb in callbacks {
        cb().await.unwrap();
    }

    let received = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await;
    assert!(
        received.is_ok(),
        "job should be delivered after commit callbacks run"
    );
    let job = received.unwrap().expect("channel must not be closed");
    assert_eq!(job.name, "test_job");
}

// ── local cancel releases unique lock via CancellationToken ─────────────

#[tokio::test]
async fn local_scheduled_cancel_releases_unique_lock_immediately() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![JobInfo {
            version: 1,
            name: "unique_cancelable".to_string(),
            max_attempts: 1,
            initial_backoff_ms: 10,
            queue: "default".to_string(),
            uniqueness: Some(JobUniqueness {
                by: vec![],
                window: JobUniquenessWindow::Running,
            }),
            concurrency: None,
            handler: |_state, _payload| Box::pin(async move { Ok(()) }),
            timeout: None,
        }],
        &state,
        &shutdown,
        1,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    // A long delay keeps the unique lock held.
    enqueue_in(
        "unique_cancelable",
        serde_json::json!({}),
        Duration::from_secs(3600),
    )
    .await
    .unwrap();

    let admin = job_admin_backend(&state).unwrap();
    let snap = admin.snapshot(JobAdminQuery::default()).await.unwrap();
    assert_eq!(snap.scheduled.total, 1, "first job should be Scheduled");
    let id = snap.scheduled.records[0].id.clone();

    // Cancel fires the CancellationToken, which releases the unique lock.
    admin
        .cancel(&id.as_str().into())
        .await
        .expect("cancel must succeed");

    // Let the timer task observe the cancellation.
    tokio::time::sleep(Duration::from_millis(50)).await;

    let result = enqueue_in(
        "unique_cancelable",
        serde_json::json!({}),
        Duration::from_secs(3600),
    )
    .await;
    assert!(
        result.is_ok(),
        "second enqueue must succeed after unique lock is released by cancel"
    );

    let snap2 = admin.snapshot(JobAdminQuery::default()).await.unwrap();
    assert_eq!(
        snap2.scheduled.total, 1,
        "second delayed job should be Scheduled"
    );

    shutdown.cancel();
    clear_global_job_client();
}

// ── record_enqueue_due: None/past due → Enqueued status ─────────────────

#[test]
fn record_enqueue_due_with_none_due_at_produces_enqueued_status() {
    let backend = JobAdminMemoryBackend::new_for_test(32);
    let id = uuid::Uuid::new_v4().to_string();
    backend.record_enqueue_due(
        id,
        "myjob",
        DEFAULT_QUEUE,
        serde_json::json!({}),
        1,
        3,
        None,
        Timestamp::now(),
    );
    let snap = backend.snapshot_sync(&JobAdminQuery::default());
    assert_eq!(
        snap.enqueued.total, 1,
        "None due_at must produce Enqueued status"
    );
    assert_eq!(
        snap.scheduled.total, 0,
        "None due_at must not produce Scheduled status"
    );
}

#[test]
fn record_enqueue_due_with_past_due_at_produces_enqueued_status() {
    let backend = JobAdminMemoryBackend::new_for_test(32);
    let id = uuid::Uuid::new_v4().to_string();
    let past = Timestamp::now() - SignedDuration::from_hours(1);
    backend.record_enqueue_due(
        id,
        "myjob",
        DEFAULT_QUEUE,
        serde_json::json!({}),
        1,
        3,
        Some(past),
        Timestamp::now(),
    );
    let snap = backend.snapshot_sync(&JobAdminQuery::default());
    assert_eq!(
        snap.enqueued.total, 1,
        "past due_at must produce Enqueued status"
    );
    assert_eq!(
        snap.scheduled.total, 0,
        "past due_at must not produce Scheduled status"
    );
}

// ── enqueue_after_commit_due: None / past / deferred / error ────────────

#[tokio::test]
async fn enqueue_after_commit_due_with_none_enqueues_immediately() {
    use std::time::Duration;
    let (client, mut rx) = make_test_client();

    client
        .enqueue_after_commit_due("test_job", serde_json::json!({"x": 10}), None)
        .await
        .expect("enqueue_after_commit_due(None) should succeed outside tx");

    let received = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await;
    assert!(
        received.is_ok(),
        "job should be delivered immediately when due_at is None"
    );
    assert_eq!(received.unwrap().unwrap().name, "test_job");
}

#[tokio::test]
async fn enqueue_after_commit_due_with_past_enqueues_immediately() {
    use std::time::Duration;
    let (client, mut rx) = make_test_client();

    let past = Timestamp::now() - SignedDuration::from_hours(1);
    client
        .enqueue_after_commit_due("test_job", serde_json::json!({"x": 20}), Some(past))
        .await
        .expect("enqueue_after_commit_due(Some(past)) should succeed outside tx");

    let received = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await;
    assert!(
        received.is_ok(),
        "job should be delivered immediately when due_at is in the past"
    );
    assert_eq!(received.unwrap().unwrap().name, "test_job");
}

#[tokio::test]
async fn enqueue_after_commit_due_inside_scope_defers_and_fires() {
    use crate::db::{AFTER_COMMIT_REGISTRY, CommitCallback};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    let (client, mut rx) = make_test_client();
    let registry = Arc::new(Mutex::new(Vec::<CommitCallback>::new()));
    let past = Timestamp::now() - SignedDuration::from_hours(1);

    AFTER_COMMIT_REGISTRY
        .scope(registry.clone(), async {
            client
                .enqueue_after_commit_due("test_job", serde_json::json!({"x": 30}), Some(past))
                .await
                .expect("enqueue_after_commit_due should succeed inside scope");
        })
        .await;

    let not_received = tokio::time::timeout(Duration::from_millis(50), rx.recv()).await;
    assert!(
        not_received.is_err(),
        "job must not be delivered before commit callbacks run"
    );

    let callbacks: Vec<CommitCallback> = {
        let mut reg = registry.lock().unwrap();
        std::mem::take(&mut *reg)
    };
    for cb in callbacks {
        cb().await.unwrap();
    }

    let received = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await;
    assert!(
        received.is_ok(),
        "job should be delivered after commit callbacks run"
    );
    assert_eq!(received.unwrap().unwrap().name, "test_job");
}

#[tokio::test]
async fn enqueue_after_commit_due_rejects_unregistered_job() {
    let (client, _rx) = make_test_client();
    let result = client
        .enqueue_after_commit_due("unregistered_job", serde_json::json!({}), None)
        .await;
    assert!(result.is_err(), "unregistered job must fail eagerly");
    let msg = result.unwrap_err().to_string();
    assert!(
        msg.contains("not registered"),
        "error must mention 'not registered', got: {msg}"
    );
}

// ── module-level enqueue_in_after_commit / enqueue_at_after_commit ───────

#[tokio::test]
async fn module_enqueue_in_after_commit_fails_without_global_client() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let result =
        enqueue_in_after_commit("some_job", serde_json::json!({}), std::time::Duration::ZERO).await;
    assert!(
        result.is_err(),
        "enqueue_in_after_commit without global client must fail"
    );

    clear_global_job_client();
}

#[tokio::test]
async fn module_enqueue_at_after_commit_fails_without_global_client() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let when = Timestamp::now();
    let result = enqueue_at_after_commit("some_job", serde_json::json!({}), when).await;
    assert!(
        result.is_err(),
        "enqueue_at_after_commit without global client must fail"
    );

    clear_global_job_client();
}

#[tokio::test]
async fn module_enqueue_in_after_commit_delivers_job_outside_tx() {
    use std::time::Duration;
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let (tx, mut rx) = mpsc::channel(16);
    init_global_job_client(JobClient {
        local_sender: Some(tx),
        local_coordination: None,
        #[cfg(feature = "redis")]
        redis: None,
        #[cfg(feature = "postgres")]
        pg_pool: None,
        #[cfg(feature = "sqlite")]
        sqlite: None,
        registry: crate::actuator::JobRegistry::new(),
        job_admin: JobAdminMemoryBackend::new_for_test(32),
        default_max_attempts: 3,
        default_initial_backoff_ms: 100,
        per_job_settings: HashMap::from([(
            "test_job".to_string(),
            JobRuntimeSettings::basic(3, 100),
        )]),
        interceptor: None,
        entropy: std::sync::Arc::new(crate::entropy::OsEntropy),
        clock: std::sync::Arc::new(crate::time::SystemClock),
        resilience_config: None,
        #[cfg(feature = "postgres")]
        shard_local: false,
    });

    enqueue_in_after_commit("test_job", serde_json::json!({"x": 1}), Duration::ZERO)
        .await
        .expect("enqueue_in_after_commit should succeed outside tx");

    let received = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await;
    assert!(
        received.is_ok(),
        "job should be delivered immediately with zero delay outside tx"
    );
    assert_eq!(received.unwrap().unwrap().name, "test_job");

    clear_global_job_client();
}

#[tokio::test]
async fn module_enqueue_at_after_commit_delivers_job_outside_tx() {
    use std::time::Duration;
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let (tx, mut rx) = mpsc::channel(16);
    init_global_job_client(JobClient {
        local_sender: Some(tx),
        local_coordination: None,
        #[cfg(feature = "redis")]
        redis: None,
        #[cfg(feature = "postgres")]
        pg_pool: None,
        #[cfg(feature = "sqlite")]
        sqlite: None,
        registry: crate::actuator::JobRegistry::new(),
        job_admin: JobAdminMemoryBackend::new_for_test(32),
        default_max_attempts: 3,
        default_initial_backoff_ms: 100,
        per_job_settings: HashMap::from([(
            "test_job".to_string(),
            JobRuntimeSettings::basic(3, 100),
        )]),
        interceptor: None,
        entropy: std::sync::Arc::new(crate::entropy::OsEntropy),
        clock: std::sync::Arc::new(crate::time::SystemClock),
        resilience_config: None,
        #[cfg(feature = "postgres")]
        shard_local: false,
    });

    let past = Timestamp::now() - SignedDuration::from_hours(1);
    enqueue_at_after_commit("test_job", serde_json::json!({"x": 2}), past)
        .await
        .expect("enqueue_at_after_commit should succeed outside tx");

    let received = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await;
    assert!(
        received.is_ok(),
        "job should be delivered immediately for past due time outside tx"
    );
    assert_eq!(received.unwrap().unwrap().name, "test_job");

    clear_global_job_client();
}

struct SilentlySkippingInterceptor;
impl crate::interceptor::JobInterceptor for SilentlySkippingInterceptor {
    fn intercept_enqueue<'a>(
        &'a self,
        _name: &'a str,
        _payload: &'a serde_json::Value,
        _next: std::pin::Pin<
            Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>,
        >,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>>
    {
        // Never awaits `next`: skips delivery without an error, as a feature flag or rate
        // limiter might.
        Box::pin(async move { Ok(()) })
    }

    fn intercept_execute<'a>(
        &'a self,
        _name: &'a str,
        _payload: &'a serde_json::Value,
        next: std::pin::Pin<
            Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>,
        >,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'a>>
    {
        next
    }
}

#[tokio::test]
async fn enqueue_tracked_settles_failed_when_an_interceptor_skips_delivery() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let state = AppState::for_test().with_profile("dev");
    state.insert_extension(
        Arc::new(SilentlySkippingInterceptor) as Arc<dyn crate::interceptor::JobInterceptor>
    );

    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![JobInfo::new(
            "skipped_tracked",
            1,
            10,
            |_state, _payload| Box::pin(async move { Ok(()) }),
        )],
        &state,
        &shutdown,
        1,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    let handle = crate::job_tracking::enqueue_tracked("skipped_tracked", serde_json::json!({}))
        .await
        .expect("enqueue_tracked itself should still succeed and return a handle");

    let store = crate::job_tracking::tracking_store_from_state(&state).expect("store installed");
    let key = crate::auth::hash_api_token(&handle.token);
    let record = store.get(&key).await.unwrap().expect("record");
    assert_eq!(
        record.status,
        crate::job_tracking::TrackedJobStatus::Failed,
        "a job an interceptor silently skipped must settle its tracked status instead of \
             staying pending forever"
    );

    shutdown.cancel();
    clear_global_job_client();
}

#[tokio::test]
async fn plain_enqueue_still_succeeds_when_an_interceptor_skips_delivery() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let state = AppState::for_test().with_profile("dev");
    state.insert_extension(
        Arc::new(SilentlySkippingInterceptor) as Arc<dyn crate::interceptor::JobInterceptor>
    );

    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![JobInfo::new("skipped_plain", 1, 10, |_state, _payload| {
            Box::pin(async move { Ok(()) })
        })],
        &state,
        &shutdown,
        1,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    // A plain enqueue still returns Ok(()). Only enqueue_tracked distinguishes
    // EnqueueOutcome::Skipped, to settle its status record.
    enqueue("skipped_plain", serde_json::json!({}))
        .await
        .expect("plain enqueue must still return Ok even when an interceptor skips delivery");

    shutdown.cancel();
    clear_global_job_client();
}

#[tokio::test]
async fn enqueue_after_commit_rejects_a_colliding_payload_eagerly_not_in_the_deferred_callback() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let (tx, mut rx) = mpsc::channel(16);
    init_global_job_client(JobClient {
        local_sender: Some(tx),
        local_coordination: None,
        #[cfg(feature = "redis")]
        redis: None,
        #[cfg(feature = "postgres")]
        pg_pool: None,
        #[cfg(feature = "sqlite")]
        sqlite: None,
        registry: crate::actuator::JobRegistry::new(),
        job_admin: JobAdminMemoryBackend::new_for_test(32),
        default_max_attempts: 3,
        default_initial_backoff_ms: 100,
        per_job_settings: HashMap::from([(
            "test_job".to_string(),
            JobRuntimeSettings::basic(3, 100),
        )]),
        interceptor: None,
        entropy: std::sync::Arc::new(crate::entropy::OsEntropy),
        clock: std::sync::Arc::new(crate::time::SystemClock),
        resilience_config: None,
        #[cfg(feature = "postgres")]
        shard_local: false,
    });

    // The marker check runs before the after-commit deferral. Inside a transaction,
    // leaving it to enqueue_due would only reject the payload after the commit.
    let err = enqueue_after_commit(
        "test_job",
        serde_json::json!({"__autumn_tracked": {"k": "abc"}}),
    )
    .await
    .expect_err("a colliding payload must be rejected before any commit/delivery");
    assert!(
        err.to_string().contains("__autumn_tracked"),
        "unexpected error: {err}"
    );

    let received = tokio::time::timeout(Duration::from_millis(50), rx.recv()).await;
    assert!(
        received.is_err(),
        "a rejected payload must never reach the queue"
    );

    clear_global_job_client();
}
