use super::admin::{JobAdminQuery, JobAdminStatus, job_admin_backend, job_unique_key};
use super::enqueue::{clear_global_job_client, enqueue, global_job_runtime_test_lock};
use super::info::{JobConcurrency, JobInfo, JobUniqueness, JobUniquenessWindow};
use super::local::LocalJobCoordination;
#[cfg(test)]
use super::local::start_local_runtime;
#[cfg(feature = "db")]
use super::pg_worker::aggregate_surveyed_job_gauges;
#[cfg(feature = "redis")]
use super::redis_queue::{REDIS_QUEUE_DEPTH_SAMPLE, fold_due_delayed_records};

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::time::Duration;

/// Poll `cond` every few milliseconds until it holds or `deadline_ms` passes.
async fn wait_for(deadline_ms: u64, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_millis(deadline_ms);
    while std::time::Instant::now() < deadline {
        if cond() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    cond()
}

fn unique_job(name: &str, window: JobUniquenessWindow, handler: JobHandler) -> JobInfo {
    JobInfo {
        version: 1,
        name: name.to_string(),
        max_attempts: 1,
        initial_backoff_ms: 1,
        queue: "default".to_string(),
        uniqueness: Some(JobUniqueness {
            by: Vec::new(),
            window,
        }),
        concurrency: None,
        handler,
        timeout: None,
    }
}

fn successes(state: &AppState, name: &str) -> u64 {
    state
        .job_registry()
        .snapshot()
        .get(name)
        .map_or(0, |s| s.total_successes)
}

fn deduplicated(state: &AppState, name: &str) -> u64 {
    state
        .job_registry()
        .snapshot()
        .get(name)
        .map_or(0, |s| s.total_deduplicated)
}

// ── unique key derivation ────────────────────────────────────────────────

#[test]
fn extreme_ttl_uniqueness_window_does_not_panic() {
    // #1611: `#[job(unique_for = ...)]` sets an app-controlled `TtlMs(u64)`, and
    // `Instant + Duration::from_millis(ms)` panics on overflow. A huge window clamps to a
    // far-future expiry instead.
    let coordination = LocalJobCoordination::default();

    for ms in [u64::MAX, u64::MAX / 2] {
        let key = format!("k-{ms}");
        assert!(
            coordination.try_acquire_unique("job", &key, "job-1", JobUniquenessWindow::TtlMs(ms)),
            "the first holder always acquires the key"
        );
        assert!(
            !coordination.try_acquire_unique("job", &key, "job-2", JobUniquenessWindow::TtlMs(ms)),
            "a clamped TTL hold must still be unexpired, so duplicates coalesce"
        );
    }
}

#[test]
fn default_unique_key_is_stable_for_equal_args_regardless_of_field_order() {
    let uniqueness = JobUniqueness {
        by: Vec::new(),
        window: JobUniquenessWindow::Running,
    };
    let a = serde_json::json!({"x": 1, "y": {"b": 2, "a": [1, 2]}});
    let b = serde_json::json!({"y": {"a": [1, 2], "b": 2}, "x": 1});
    let c = serde_json::json!({"x": 1, "y": {"b": 2, "a": [2, 1]}});
    assert_eq!(
        job_unique_key(&uniqueness, &a),
        job_unique_key(&uniqueness, &b)
    );
    assert_ne!(
        job_unique_key(&uniqueness, &a),
        job_unique_key(&uniqueness, &c)
    );
}

#[test]
fn unique_by_key_uses_selected_fields_only() {
    let uniqueness = JobUniqueness {
        by: vec!["account_id".to_string()],
        window: JobUniquenessWindow::Running,
    };
    let a = serde_json::json!({"account_id": 7, "attempt_marker": "first"});
    let b = serde_json::json!({"account_id": 7, "attempt_marker": "second"});
    let c = serde_json::json!({"account_id": 8, "attempt_marker": "first"});
    assert_eq!(
        job_unique_key(&uniqueness, &a),
        job_unique_key(&uniqueness, &b)
    );
    assert_ne!(
        job_unique_key(&uniqueness, &a),
        job_unique_key(&uniqueness, &c)
    );
}

#[test]
fn unique_by_key_treats_missing_fields_as_null() {
    let uniqueness = JobUniqueness {
        by: vec!["account_id".to_string()],
        window: JobUniquenessWindow::Running,
    };
    let a = serde_json::json!({});
    let b = serde_json::json!({"other": true});
    assert_eq!(
        job_unique_key(&uniqueness, &a),
        job_unique_key(&uniqueness, &b)
    );
}

// ── registry counters ────────────────────────────────────────────────────

#[test]
fn registry_records_deduplicated_enqueues() {
    let registry = crate::actuator::JobRegistry::new();
    registry.register("dedup_job");
    registry.record_enqueue("dedup_job");
    registry.record_deduplicated("dedup_job", crate::actuator::WaitingMark::Ready);
    let snapshot = registry.snapshot();
    let status = &snapshot["dedup_job"];
    assert_eq!(status.queued, 0);
    assert_eq!(status.total_deduplicated, 1);
}

#[test]
fn registry_tracks_blocked_on_concurrency_gauge() {
    let registry = crate::actuator::JobRegistry::new();
    registry.register("limited");
    registry.record_concurrency_blocked("limited");
    registry.record_concurrency_blocked("limited");
    assert_eq!(registry.snapshot()["limited"].blocked_on_concurrency, 2);
    registry.record_concurrency_unblocked("limited");
    assert_eq!(registry.snapshot()["limited"].blocked_on_concurrency, 1);

    let mut counts = HashMap::new();
    counts.insert("limited".to_string(), 5_u64);
    registry.set_concurrency_blocked_counts(&counts);
    assert_eq!(registry.snapshot()["limited"].blocked_on_concurrency, 5);
    registry.set_concurrency_blocked_counts(&HashMap::new());
    assert_eq!(registry.snapshot()["limited"].blocked_on_concurrency, 0);
}

#[test]
fn deduplicated_admin_status_label_is_stable() {
    assert_eq!(JobAdminStatus::Deduplicated.label(), "deduplicated");
}

#[cfg(feature = "postgres")]
#[test]
fn aggregate_surveyed_job_gauges_maps_rows_to_both_families() {
    // A drained backend reports nothing; the setters then reset every known queue and
    // name to 0.
    let empty = aggregate_surveyed_job_gauges(std::iter::empty());
    assert!(empty.per_queue.is_empty());
    assert!(empty.per_name.is_empty());

    let single = aggregate_surveyed_job_gauges([(
        "critical".to_string(),
        "reset_email".to_string(),
        3_u64,
        Some(1_000_u64),
    )]);
    assert_eq!(single.per_queue["critical"], (3, Some(1_000)));
    assert_eq!(single.per_name["reset_email"], 3);

    // Queue depth sums every name on the queue; the oldest ready-at is the minimum.
    let multi = aggregate_surveyed_job_gauges([
        (
            "critical".to_string(),
            "reset_email".to_string(),
            2_u64,
            Some(5_000_u64),
        ),
        (
            "critical".to_string(),
            "send_sms".to_string(),
            4_u64,
            Some(2_000_u64),
        ),
        (
            "bulk".to_string(),
            "reindex".to_string(),
            1_u64,
            Some(9_000_u64),
        ),
    ]);
    assert_eq!(
        multi.per_queue["critical"],
        (6, Some(2_000)),
        "queue depth sums both names; oldest ready-at is the earliest group"
    );
    assert_eq!(multi.per_queue["bulk"], (1, Some(9_000)));
    assert_eq!(multi.per_name["reset_email"], 2);
    assert_eq!(multi.per_name["send_sms"], 4);
    assert_eq!(multi.per_name["reindex"], 1);

    // A None ready-at does not override a present one.
    let none_age = aggregate_surveyed_job_gauges([
        ("q".to_string(), "a".to_string(), 1_u64, None),
        ("q".to_string(), "b".to_string(), 2_u64, Some(7_000_u64)),
        ("q".to_string(), "c".to_string(), 1_u64, None),
    ]);
    assert_eq!(none_age.per_queue["q"], (4, Some(7_000)));
}

#[cfg(feature = "redis")]
#[test]
fn fold_due_delayed_records_counts_all_pages_across_queues() {
    // A backlog over several pages (REDIS_QUEUE_DEPTH_SAMPLE = 1024), folded page by page
    // as the survey loop does: the totals must not be capped at the first page.
    const TOTAL: usize = 2500;
    let queues = ["alpha", "beta", "gamma"];
    let mut records: Vec<(String, String, Option<u64>)> = Vec::with_capacity(TOTAL);
    let mut expected_depth: HashMap<String, u64> = HashMap::new();
    let mut expected_oldest: HashMap<String, u64> = HashMap::new();
    let mut expected_name: HashMap<String, u64> = HashMap::new();
    for i in 0..TOTAL {
        let queue = queues[i % queues.len()];
        let name = format!("job_{}", i % 5);
        // Descending, so each queue's minimum lands in a later page.
        let ready_at = (TOTAL - i) as u64;
        records.push((queue.to_string(), name.clone(), Some(ready_at)));
        *expected_depth.entry(queue.to_string()).or_insert(0) += 1;
        let slot = expected_oldest.entry(queue.to_string()).or_insert(ready_at);
        *slot = (*slot).min(ready_at);
        *expected_name.entry(name).or_insert(0) += 1;
    }

    let mut per_queue: HashMap<String, (u64, Option<u64>)> = HashMap::new();
    let mut per_name: HashMap<String, u64> = HashMap::new();

    let page_size = REDIS_QUEUE_DEPTH_SAMPLE.max(1).cast_unsigned();
    assert!(TOTAL > page_size, "test must span multiple pages");
    for page in records.chunks(page_size) {
        fold_due_delayed_records(page.iter().cloned(), &mut per_queue, &mut per_name);
    }

    for queue in queues {
        let (depth, oldest) = per_queue[queue];
        assert_eq!(depth, expected_depth[queue], "exact depth for {queue}");
        assert_eq!(
            oldest,
            Some(expected_oldest[queue]),
            "exact oldest ready-at for {queue}"
        );
    }
    assert_eq!(
        per_queue.values().map(|(d, _)| *d).sum::<u64>(),
        TOTAL as u64,
        "every due record counted exactly once across all pages"
    );
    for (name, count) in &expected_name {
        assert_eq!(per_name[name], *count, "exact per-name count for {name}");
    }
}

// ── local backend: uniqueness ────────────────────────────────────────────

static UNIQUE_BURST_CALLS: AtomicUsize = AtomicUsize::new(0);
fn unique_burst_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        UNIQUE_BURST_CALLS.fetch_add(1, Ordering::SeqCst);
        Ok(())
    })
}

#[tokio::test]
async fn local_unique_job_coalesces_duplicate_burst_enqueues() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();
    UNIQUE_BURST_CALLS.store(0, Ordering::SeqCst);

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![unique_job(
            "unique_burst",
            JobUniquenessWindow::Running,
            unique_burst_handler,
        )],
        &state,
        &shutdown,
        2,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    let payload = serde_json::json!({"invoice_id": 42});
    enqueue("unique_burst", payload.clone()).await.unwrap();
    enqueue("unique_burst", payload.clone()).await.unwrap();

    assert!(
        wait_for(2_000, || successes(&state, "unique_burst") >= 1).await,
        "first execution should complete"
    );
    // Give a would-be duplicate ample time to run.
    tokio::time::sleep(Duration::from_millis(150)).await;

    assert_eq!(
        UNIQUE_BURST_CALLS.load(Ordering::SeqCst),
        1,
        "burst of two identical enqueues must execute exactly once"
    );
    assert_eq!(deduplicated(&state, "unique_burst"), 1);
    assert_eq!(successes(&state, "unique_burst"), 1);

    shutdown.cancel();
    clear_global_job_client();
}

static UNIQUE_RELEASE_CALLS: AtomicUsize = AtomicUsize::new(0);
fn unique_release_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(async move {
        UNIQUE_RELEASE_CALLS.fetch_add(1, Ordering::SeqCst);
        Ok(())
    })
}

#[tokio::test]
async fn local_unique_key_is_released_on_success() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();
    UNIQUE_RELEASE_CALLS.store(0, Ordering::SeqCst);

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![unique_job(
            "unique_release",
            JobUniquenessWindow::Running,
            unique_release_handler,
        )],
        &state,
        &shutdown,
        1,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    let payload = serde_json::json!({"invoice_id": 1});
    enqueue("unique_release", payload.clone()).await.unwrap();
    assert!(wait_for(2_000, || successes(&state, "unique_release") == 1).await);

    enqueue("unique_release", payload).await.unwrap();
    assert!(
        wait_for(2_000, || successes(&state, "unique_release") == 2).await,
        "key must be released after success so the job can run again"
    );
    assert_eq!(UNIQUE_RELEASE_CALLS.load(Ordering::SeqCst), 2);
    assert_eq!(deduplicated(&state, "unique_release"), 0);

    shutdown.cancel();
    clear_global_job_client();
}

static UNIQUE_FAIL_CALLS: AtomicUsize = AtomicUsize::new(0);
fn unique_fail_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(async move {
        UNIQUE_FAIL_CALLS.fetch_add(1, Ordering::SeqCst);
        Err(AutumnError::internal_server_error(std::io::Error::other(
            "forced failure",
        )))
    })
}

#[tokio::test]
async fn local_unique_key_is_released_on_terminal_failure() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();
    UNIQUE_FAIL_CALLS.store(0, Ordering::SeqCst);

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![unique_job(
            "unique_terminal",
            JobUniquenessWindow::Running,
            unique_fail_handler,
        )],
        &state,
        &shutdown,
        1,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    let failures = |state: &AppState| {
        state
            .job_registry()
            .snapshot()
            .get("unique_terminal")
            .map_or(0, |s| s.total_failures)
    };

    let payload = serde_json::json!({"invoice_id": 2});
    enqueue("unique_terminal", payload.clone()).await.unwrap();
    assert!(wait_for(2_000, || failures(&state) == 1).await);

    enqueue("unique_terminal", payload).await.unwrap();
    assert!(
        wait_for(2_000, || failures(&state) == 2).await,
        "key must be released after terminal failure"
    );
    assert_eq!(UNIQUE_FAIL_CALLS.load(Ordering::SeqCst), 2);

    shutdown.cancel();
    clear_global_job_client();
}

static UNIQUE_PENDING_CALLS: AtomicUsize = AtomicUsize::new(0);
fn unique_pending_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(async move {
        UNIQUE_PENDING_CALLS.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(300)).await;
        Ok(())
    })
}

#[tokio::test]
async fn local_unique_pending_window_releases_key_when_execution_starts() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();
    UNIQUE_PENDING_CALLS.store(0, Ordering::SeqCst);

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![unique_job(
            "unique_pending",
            JobUniquenessWindow::Pending,
            unique_pending_handler,
        )],
        &state,
        &shutdown,
        2,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    let payload = serde_json::json!({"invoice_id": 3});
    enqueue("unique_pending", payload.clone()).await.unwrap();
    assert!(
        wait_for(2_000, || UNIQUE_PENDING_CALLS.load(Ordering::SeqCst) >= 1).await,
        "first job should start"
    );

    // The original is still running, but the pending window released the
    // key when execution started, so a second enqueue is allowed.
    enqueue("unique_pending", payload).await.unwrap();
    assert!(
        wait_for(2_000, || successes(&state, "unique_pending") == 2).await,
        "second enqueue should run while the first is mid-flight"
    );
    assert_eq!(UNIQUE_PENDING_CALLS.load(Ordering::SeqCst), 2);
    assert_eq!(deduplicated(&state, "unique_pending"), 0);

    shutdown.cancel();
    clear_global_job_client();
}

static UNIQUE_TTL_CALLS: AtomicUsize = AtomicUsize::new(0);
fn unique_ttl_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(async move {
        UNIQUE_TTL_CALLS.fetch_add(1, Ordering::SeqCst);
        Ok(())
    })
}

#[tokio::test]
async fn local_unique_ttl_window_dedupes_after_completion_until_expiry() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();
    UNIQUE_TTL_CALLS.store(0, Ordering::SeqCst);

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![unique_job(
            "unique_ttl",
            JobUniquenessWindow::TtlMs(250),
            unique_ttl_handler,
        )],
        &state,
        &shutdown,
        1,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    let payload = serde_json::json!({"invoice_id": 4});
    enqueue("unique_ttl", payload.clone()).await.unwrap();
    assert!(wait_for(2_000, || successes(&state, "unique_ttl") == 1).await);

    // Inside the TTL window: coalesced even though the first run finished.
    enqueue("unique_ttl", payload.clone()).await.unwrap();
    assert!(wait_for(2_000, || deduplicated(&state, "unique_ttl") == 1).await);

    // After expiry: a fresh enqueue runs.
    tokio::time::sleep(Duration::from_millis(300)).await;
    enqueue("unique_ttl", payload).await.unwrap();
    assert!(wait_for(2_000, || successes(&state, "unique_ttl") == 2).await);
    assert_eq!(UNIQUE_TTL_CALLS.load(Ordering::SeqCst), 2);

    shutdown.cancel();
    clear_global_job_client();
}

static UNIQUE_BY_CALLS: AtomicUsize = AtomicUsize::new(0);
fn unique_by_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        UNIQUE_BY_CALLS.fetch_add(1, Ordering::SeqCst);
        Ok(())
    })
}

#[tokio::test]
async fn local_unique_by_scopes_dedup_to_selected_fields() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();
    UNIQUE_BY_CALLS.store(0, Ordering::SeqCst);

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![JobInfo {
            version: 1,
            name: "unique_by_field".to_string(),
            max_attempts: 1,
            initial_backoff_ms: 1,
            queue: "default".to_string(),
            uniqueness: Some(JobUniqueness {
                by: vec!["account_id".to_string()],
                window: JobUniquenessWindow::Running,
            }),
            concurrency: None,
            handler: unique_by_handler,
            timeout: None,
        }],
        &state,
        &shutdown,
        2,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    enqueue(
        "unique_by_field",
        serde_json::json!({"account_id": 1, "note": "a"}),
    )
    .await
    .unwrap();
    // Same account, different other fields: coalesced.
    enqueue(
        "unique_by_field",
        serde_json::json!({"account_id": 1, "note": "b"}),
    )
    .await
    .unwrap();
    // Different account: runs.
    enqueue(
        "unique_by_field",
        serde_json::json!({"account_id": 2, "note": "a"}),
    )
    .await
    .unwrap();

    assert!(wait_for(2_000, || successes(&state, "unique_by_field") == 2).await);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(UNIQUE_BY_CALLS.load(Ordering::SeqCst), 2);
    assert_eq!(deduplicated(&state, "unique_by_field"), 1);

    shutdown.cancel();
    clear_global_job_client();
}

// ── local backend: concurrency limits ────────────────────────────────────

static CONC_CURRENT: AtomicUsize = AtomicUsize::new(0);
static CONC_MAX: AtomicUsize = AtomicUsize::new(0);
static CONC_DONE: AtomicUsize = AtomicUsize::new(0);
fn concurrency_probe_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(async move {
        let current = CONC_CURRENT.fetch_add(1, Ordering::SeqCst) + 1;
        CONC_MAX.fetch_max(current, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(40)).await;
        CONC_CURRENT.fetch_sub(1, Ordering::SeqCst);
        CONC_DONE.fetch_add(1, Ordering::SeqCst);
        Ok(())
    })
}

#[tokio::test]
async fn local_concurrency_limit_caps_simultaneous_executions() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();
    CONC_CURRENT.store(0, Ordering::SeqCst);
    CONC_MAX.store(0, Ordering::SeqCst);
    CONC_DONE.store(0, Ordering::SeqCst);

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![JobInfo {
            version: 1,
            name: "recalculate".to_string(),
            max_attempts: 1,
            initial_backoff_ms: 1,
            queue: "default".to_string(),
            uniqueness: None,
            concurrency: Some(JobConcurrency {
                limit: 2,
                key: None,
            }),
            handler: concurrency_probe_handler,
            timeout: None,
        }],
        &state,
        &shutdown,
        4,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    for marker in 0..6 {
        enqueue("recalculate", serde_json::json!({"marker": marker}))
            .await
            .unwrap();
    }

    assert!(
        wait_for(5_000, || CONC_DONE.load(Ordering::SeqCst) == 6).await,
        "all K > limit jobs must eventually complete; got {}",
        CONC_DONE.load(Ordering::SeqCst)
    );
    assert!(
        CONC_MAX.load(Ordering::SeqCst) <= 2,
        "observed {} simultaneous executions for limit 2",
        CONC_MAX.load(Ordering::SeqCst)
    );
    assert_eq!(successes(&state, "recalculate"), 6);

    shutdown.cancel();
    clear_global_job_client();
}

static KEYED_CURRENT_A: AtomicUsize = AtomicUsize::new(0);
static KEYED_CURRENT_B: AtomicUsize = AtomicUsize::new(0);
static KEYED_MAX_A: AtomicUsize = AtomicUsize::new(0);
static KEYED_MAX_B: AtomicUsize = AtomicUsize::new(0);
static KEYED_DONE: AtomicUsize = AtomicUsize::new(0);
fn keyed_concurrency_handler(
    _state: AppState,
    payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(async move {
        let account = payload["account_id"].as_str().unwrap_or("a").to_string();
        let (current, max) = if account == "a" {
            (&KEYED_CURRENT_A, &KEYED_MAX_A)
        } else {
            (&KEYED_CURRENT_B, &KEYED_MAX_B)
        };
        let now = current.fetch_add(1, Ordering::SeqCst) + 1;
        max.fetch_max(now, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(40)).await;
        current.fetch_sub(1, Ordering::SeqCst);
        KEYED_DONE.fetch_add(1, Ordering::SeqCst);
        Ok(())
    })
}

#[tokio::test]
async fn local_concurrency_key_scopes_limit_per_key_value() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();
    for counter in [
        &KEYED_CURRENT_A,
        &KEYED_CURRENT_B,
        &KEYED_MAX_A,
        &KEYED_MAX_B,
        &KEYED_DONE,
    ] {
        counter.store(0, Ordering::SeqCst);
    }

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![JobInfo {
            version: 1,
            name: "per_account".to_string(),
            max_attempts: 1,
            initial_backoff_ms: 1,
            queue: "default".to_string(),
            uniqueness: None,
            concurrency: Some(JobConcurrency {
                limit: 1,
                key: Some("account_id".to_string()),
            }),
            handler: keyed_concurrency_handler,
            timeout: None,
        }],
        &state,
        &shutdown,
        4,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    for marker in 0..2 {
        enqueue(
            "per_account",
            serde_json::json!({"account_id": "a", "marker": marker}),
        )
        .await
        .unwrap();
        enqueue(
            "per_account",
            serde_json::json!({"account_id": "b", "marker": marker}),
        )
        .await
        .unwrap();
    }

    assert!(
        wait_for(5_000, || KEYED_DONE.load(Ordering::SeqCst) == 4).await,
        "all keyed jobs must complete; got {}",
        KEYED_DONE.load(Ordering::SeqCst)
    );
    assert!(KEYED_MAX_A.load(Ordering::SeqCst) <= 1);
    assert!(KEYED_MAX_B.load(Ordering::SeqCst) <= 1);

    shutdown.cancel();
    clear_global_job_client();
}

fn keyed_fail_or_slow_handler(
    _state: AppState,
    payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(async move {
        if payload["mode"] == "fail" {
            return Err(AutumnError::internal_server_error(std::io::Error::other(
                "forced failure",
            )));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        Ok(())
    })
}

#[tokio::test]
async fn local_admin_retry_reports_conflict_when_equivalent_unique_job_is_held() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![JobInfo {
            version: 1,
            name: "retry_conflict".to_string(),
            max_attempts: 1,
            initial_backoff_ms: 1,
            queue: "default".to_string(),
            uniqueness: Some(JobUniqueness {
                by: vec!["k".to_string()],
                window: JobUniquenessWindow::Running,
            }),
            concurrency: None,
            handler: keyed_fail_or_slow_handler,
            timeout: None,
        }],
        &state,
        &shutdown,
        2,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    // First instance fails terminally, releasing the key.
    enqueue(
        "retry_conflict",
        serde_json::json!({"k": 1, "mode": "fail"}),
    )
    .await
    .unwrap();
    let failures = |state: &AppState| {
        state
            .job_registry()
            .snapshot()
            .get("retry_conflict")
            .map_or(0, |s| s.total_failures)
    };
    assert!(wait_for(2_000, || failures(&state) == 1).await);

    // An equivalent job takes the key and holds it while running slowly.
    enqueue(
        "retry_conflict",
        serde_json::json!({"k": 1, "mode": "slow"}),
    )
    .await
    .unwrap();
    let in_flight = |state: &AppState| {
        state
            .job_registry()
            .snapshot()
            .get("retry_conflict")
            .map_or(0, |s| s.in_flight)
    };
    assert!(wait_for(2_000, || in_flight(&state) == 1).await);

    // Retrying the failed record must report a conflict, not a silent
    // success that queued nothing.
    let admin = job_admin_backend(&state).expect("admin backend");
    let snapshot = admin.snapshot(JobAdminQuery::default()).await.unwrap();
    let failed_id = snapshot.failed.records[0].id.clone();
    let error = admin.retry(&failed_id).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("an equivalent unique job is already pending or running"),
        "{error}"
    );

    // The record is restored to failed so the operator can retry later.
    let snapshot = admin.snapshot(JobAdminQuery::default()).await.unwrap();
    assert_eq!(snapshot.failed.records[0].id, failed_id);

    shutdown.cancel();
    clear_global_job_client();
}

static PENDING_RETRY_CALLS: AtomicUsize = AtomicUsize::new(0);
fn pending_retry_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(async move {
        if PENDING_RETRY_CALLS.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(AutumnError::internal_server_error(std::io::Error::other(
                "first attempt fails",
            )));
        }
        Ok(())
    })
}

/// Entropy that makes every retry wait its full 400 ms backoff (the
/// largest full-jitter draw), so the test can act during the wait. IDs
/// still come from the OS.
#[derive(Debug)]
struct FullBackoffEntropy;

impl crate::entropy::Entropy for FullBackoffEntropy {
    fn next_u64(&self) -> u64 {
        400
    }
    fn fill_bytes(&self, dest: &mut [u8]) {
        crate::entropy::OsEntropy.fill_bytes(dest);
    }
}

#[tokio::test]
async fn local_pending_window_key_is_reacquired_while_retry_waits_out_backoff() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();
    PENDING_RETRY_CALLS.store(0, Ordering::SeqCst);

    // Full jitter can draw a 0 ms wait (issue #3054). Pin the full wait.
    let state = AppState::for_test()
        .with_profile("dev")
        .with_entropy(Arc::new(FullBackoffEntropy));
    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![JobInfo {
            version: 1,
            name: "pending_retry".to_string(),
            max_attempts: 2,
            initial_backoff_ms: 400,
            queue: "default".to_string(),
            uniqueness: Some(JobUniqueness {
                by: Vec::new(),
                window: JobUniquenessWindow::Pending,
            }),
            concurrency: None,
            handler: pending_retry_handler,
            timeout: None,
        }],
        &state,
        &shutdown,
        2,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    let payload = serde_json::json!({"invoice_id": 11});
    enqueue("pending_retry", payload.clone()).await.unwrap();

    // Wait until the first attempt has failed and the retry is scheduled:
    // record_retry stores the error after the pending key is re-acquired.
    let retry_scheduled = |state: &AppState| {
        state
            .job_registry()
            .snapshot()
            .get("pending_retry")
            .is_some_and(|status| status.last_error.is_some())
    };
    assert!(wait_for(2_000, || retry_scheduled(&state)).await);

    // While the retry waits out its backoff the job is pending again, so
    // a duplicate enqueue must coalesce against the re-acquired key.
    enqueue("pending_retry", payload).await.unwrap();
    assert!(
        wait_for(2_000, || deduplicated(&state, "pending_retry") == 1).await,
        "duplicate enqueued during retry backoff must coalesce"
    );

    assert!(wait_for(3_000, || successes(&state, "pending_retry") == 1).await);
    assert_eq!(
        PENDING_RETRY_CALLS.load(Ordering::SeqCst),
        2,
        "exactly the original two attempts run; the duplicate never does"
    );

    shutdown.cancel();
    clear_global_job_client();
}

static DROPPED_RETRY_CALLS: AtomicUsize = AtomicUsize::new(0);
static DROPPED_RETRY_STARTED: OnceLock<tokio::sync::Notify> = OnceLock::new();
static DROPPED_RETRY_RELEASE: OnceLock<tokio::sync::Notify> = OnceLock::new();
fn dropped_pending_retry_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(async move {
        if DROPPED_RETRY_CALLS.fetch_add(1, Ordering::SeqCst) == 0 {
            // First call: execution has started, so the pending key is free. Hold until a
            // duplicate has taken it, then fail.
            DROPPED_RETRY_STARTED
                .get_or_init(tokio::sync::Notify::new)
                .notify_one();
            DROPPED_RETRY_RELEASE
                .get_or_init(tokio::sync::Notify::new)
                .notified()
                .await;
            Err(AutumnError::internal_server_error(std::io::Error::other(
                "forced failure",
            )))
        } else {
            // The duplicate's run.
            Ok(())
        }
    })
}

#[tokio::test]
async fn local_dropped_pending_window_retry_settles_the_tracked_record_instead_of_leaving_it_stuck()
{
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();
    DROPPED_RETRY_CALLS.store(0, Ordering::SeqCst);

    let store: Arc<dyn crate::job_tracking::JobTrackingStore> =
        Arc::new(crate::job_tracking::InMemoryJobTrackingStore::new(60));
    let state = AppState::for_test().with_profile("dev");
    crate::job_tracking::install_tracking_store(&state, store.clone());

    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![JobInfo {
            version: 1,
            name: "dropped_pending_retry".to_string(),
            max_attempts: 2,
            initial_backoff_ms: 1,
            queue: "default".to_string(),
            uniqueness: Some(JobUniqueness {
                by: Vec::new(),
                window: JobUniquenessWindow::Pending,
            }),
            concurrency: None,
            handler: dropped_pending_retry_handler,
            timeout: None,
        }],
        &state,
        &shutdown,
        2,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    let payload = serde_json::json!({"invoice_id": 22});
    let handle = enqueue_tracked("dropped_pending_retry", payload.clone())
        .await
        .unwrap();
    let key = crate::auth::hash_api_token(&handle.token);

    // `execute_queued_job` releases the pending key when execution starts.
    DROPPED_RETRY_STARTED
        .get_or_init(tokio::sync::Notify::new)
        .notified()
        .await;

    // A duplicate lands while the key is free and takes it over.
    enqueue("dropped_pending_retry", payload).await.unwrap();

    // The original fails; its retry cannot re-acquire the key the duplicate holds, so it
    // is dropped and coalesced into the duplicate.
    DROPPED_RETRY_RELEASE
        .get_or_init(tokio::sync::Notify::new)
        .notify_one();

    assert!(
        wait_for(2_000, || deduplicated(&state, "dropped_pending_retry") == 1).await,
        "the dropped retry must be recorded as deduplicated"
    );

    let record = store.get(&key).await.unwrap().expect("record");
    assert_eq!(
        record.status,
        TrackedJobStatus::Failed,
        "a tracked job whose retry was dropped because a duplicate already claimed the \
             pending-window unique lock must settle its status record instead of staying \
             pending/running until TTL expiry"
    );
    assert_eq!(
        record.error.as_deref(),
        Some("An equivalent job is already in progress.")
    );

    // The duplicate itself still runs independently.
    assert!(wait_for(2_000, || successes(&state, "dropped_pending_retry") == 1).await);

    shutdown.cancel();
    clear_global_job_client();
}

static SLOT_RELEASE_CALLS: AtomicUsize = AtomicUsize::new(0);
fn slot_release_failing_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(async move {
        SLOT_RELEASE_CALLS.fetch_add(1, Ordering::SeqCst);
        Err(AutumnError::internal_server_error(std::io::Error::other(
            "forced failure",
        )))
    })
}

#[tokio::test]
async fn local_concurrency_slot_is_released_on_failure() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();
    SLOT_RELEASE_CALLS.store(0, Ordering::SeqCst);

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![JobInfo {
            version: 1,
            name: "limited_failing".to_string(),
            max_attempts: 1,
            initial_backoff_ms: 1,
            queue: "default".to_string(),
            uniqueness: None,
            concurrency: Some(JobConcurrency {
                limit: 1,
                key: None,
            }),
            handler: slot_release_failing_handler,
            timeout: None,
        }],
        &state,
        &shutdown,
        2,
        5,
        250,
        &crate::config::JobQueuesConfig::default(),
    );

    enqueue("limited_failing", serde_json::json!({"marker": 1}))
        .await
        .unwrap();
    enqueue("limited_failing", serde_json::json!({"marker": 2}))
        .await
        .unwrap();

    assert!(
        wait_for(5_000, || SLOT_RELEASE_CALLS.load(Ordering::SeqCst) == 2).await,
        "slot must be released after a failure so the next job runs; got {}",
        SLOT_RELEASE_CALLS.load(Ordering::SeqCst)
    );

    shutdown.cancel();
    clear_global_job_client();
}

static PRIO_URGENT_STARTED: AtomicUsize = AtomicUsize::new(0);
static PRIO_LOW_BEFORE_URGENT: AtomicUsize = AtomicUsize::new(0);
static PRIO_URGENT_DONE: AtomicUsize = AtomicUsize::new(0);

fn priority_low_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(async move {
        if PRIO_URGENT_STARTED.load(Ordering::SeqCst) == 0 {
            PRIO_LOW_BEFORE_URGENT.fetch_add(1, Ordering::SeqCst);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        Ok(())
    })
}

fn priority_urgent_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(async move {
        PRIO_URGENT_STARTED.store(1, Ordering::SeqCst);
        PRIO_URGENT_DONE.store(1, Ordering::SeqCst);
        Ok(())
    })
}

#[tokio::test]
async fn local_strict_priority_runs_critical_before_backlog_of_low() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();
    PRIO_URGENT_STARTED.store(0, Ordering::SeqCst);
    PRIO_LOW_BEFORE_URGENT.store(0, Ordering::SeqCst);
    PRIO_URGENT_DONE.store(0, Ordering::SeqCst);

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    start_local_runtime(
        vec![
            JobInfo {
                version: 1,
                name: "bulk".to_string(),
                max_attempts: 1,
                initial_backoff_ms: 1,
                queue: "low".to_string(),
                uniqueness: None,
                concurrency: None,
                handler: priority_low_handler,
                timeout: None,
            },
            JobInfo {
                version: 1,
                name: "urgent".to_string(),
                max_attempts: 1,
                initial_backoff_ms: 1,
                queue: "critical".to_string(),
                uniqueness: None,
                concurrency: None,
                handler: priority_urgent_handler,
                timeout: None,
            },
        ],
        &state,
        &shutdown,
        1,
        5,
        250,
        &crate::config::JobQueuesConfig::strict_list(["critical", "default", "low"]),
    );

    // A flood of low-priority work, then a single critical job behind it.
    for marker in 0..200 {
        enqueue("bulk", serde_json::json!({ "marker": marker }))
            .await
            .unwrap();
    }
    enqueue("urgent", serde_json::json!({})).await.unwrap();

    assert!(
        wait_for(5_000, || PRIO_URGENT_DONE.load(Ordering::SeqCst) == 1).await,
        "critical job must run while low backlog remains"
    );
    // Under strict priority a single worker runs at most the one in-flight
    // low job before the critical one — never the whole backlog (FIFO ≈ 200).
    let low_before = PRIO_LOW_BEFORE_URGENT.load(Ordering::SeqCst);
    assert!(
        low_before <= 5,
        "critical job should jump the low backlog; {low_before} low jobs ran first"
    );

    // The admin view surfaces which queue each job is on.
    let admin = job_admin_backend(&state).unwrap();
    let snap = admin.snapshot(JobAdminQuery::default()).await.unwrap();
    let urgent_record = snap
        .completed
        .records
        .iter()
        .find(|r| r.name == "urgent")
        .expect("urgent job present in admin snapshot");
    assert_eq!(urgent_record.queue, "critical");

    shutdown.cancel();
    clear_global_job_client();
}
