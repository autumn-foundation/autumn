use super::admin::{JobAdminMemoryBackend, JobAdminStartDecision, JobAdminStatus};
use super::enqueue::{clear_global_job_client, enqueue, global_job_runtime_test_lock};
#[cfg(feature = "db")]
use super::execution::record_recovered_requeue;
use super::execution::{BoundedRun, ExecutionBounds, JobExecutionOutcome, bound_run};
#[cfg(any(feature = "db", feature = "redis"))]
use super::execution::{
    LeaseHeartbeat, LeaseRenewal, MIN_VISIBILITY_TIMEOUT_MS, effective_visibility_timeout_ms,
    lease_heartbeat_interval, record_attempt_start, record_lease_lost, record_recovered_failure,
};
#[cfg(feature = "redis")]
use super::execution::{record_redis_recovered_requeue, settle_redis_claim};
#[cfg(feature = "reporting")]
use super::handler::job_capsule_outcome;
use super::handler::run_job_handler;
use super::info::JobInfo;
use super::local::{apply_default_timeout, start_runtime};
#[cfg(feature = "db")]
use super::postgres::{PgLifecycleRecord, record_pg_lifecycle_ack_result};

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

#[cfg(any(feature = "db", feature = "redis"))]
#[test]
fn heartbeat_interval_is_a_third_of_the_visibility_timeout() {
    assert_eq!(lease_heartbeat_interval(30_000), Duration::from_secs(10));
    assert_eq!(lease_heartbeat_interval(300), Duration::from_millis(100));
}

#[cfg(any(feature = "db", feature = "redis"))]
#[test]
fn effective_visibility_timeout_keeps_three_renewals_inside_the_lease() {
    assert_eq!(effective_visibility_timeout_ms(30_000), 30_000);
    assert_eq!(
        effective_visibility_timeout_ms(MIN_VISIBILITY_TIMEOUT_MS),
        30
    );
    for configured in [0, 1, 5, 29] {
        assert_eq!(
            effective_visibility_timeout_ms(configured),
            MIN_VISIBILITY_TIMEOUT_MS
        );
    }
    for configured in [0, 1, 5, 29, 30, 31, 100, 30_000] {
        let lease = effective_visibility_timeout_ms(configured);
        let interval = lease_heartbeat_interval(lease);
        assert!(
            interval >= Duration::from_millis(10),
            "no hot loop at {configured}"
        );
        assert!(
            interval * 3 <= Duration::from_millis(lease),
            "first renewal inside the lease at {configured}"
        );
    }
}

/// A heartbeat whose renewals return `results` in order, then `Renewed`.
#[cfg(any(feature = "db", feature = "redis"))]
fn scripted_heartbeat(
    results: Vec<fn() -> LeaseRenewal>,
    calls: Arc<AtomicUsize>,
) -> LeaseHeartbeat {
    let results = Arc::new(results);
    // 300ms visibility: renew every 100ms, give up after 200ms of failures.
    LeaseHeartbeat::spawn(tokio::time::Instant::now(), 300, move || {
        let n = calls.fetch_add(1, Ordering::SeqCst);
        let result = results.get(n).map_or(LeaseRenewal::Renewed, |f| f());
        async move { result }
    })
}

#[cfg(any(feature = "db", feature = "redis"))]
#[tokio::test(start_paused = true)]
async fn heartbeat_renews_on_its_interval_until_stopped() {
    let calls = Arc::new(AtomicUsize::new(0));
    let heartbeat = scripted_heartbeat(Vec::new(), Arc::clone(&calls));
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 3, "one renewal per interval");
    let lost = heartbeat.lost_token();
    heartbeat.stop().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 3, "no renewal after stop");
    assert!(!lost.is_cancelled(), "a stop is not a lost lease");
}

#[cfg(any(feature = "db", feature = "redis"))]
#[tokio::test(start_paused = true)]
async fn heartbeat_cancels_the_lost_token_when_the_claim_is_gone() {
    let calls = Arc::new(AtomicUsize::new(0));
    let heartbeat = scripted_heartbeat(
        vec![|| LeaseRenewal::Renewed, || LeaseRenewal::Lost],
        Arc::clone(&calls),
    );
    let lost = heartbeat.lost_token();
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        lost.is_cancelled(),
        "the second renewal found the claim gone"
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "the heartbeat ends on loss"
    );
    heartbeat.stop().await;
}

#[cfg(any(feature = "db", feature = "redis"))]
#[tokio::test(start_paused = true)]
async fn heartbeat_retries_a_failed_renewal_without_losing_the_lease() {
    let calls = Arc::new(AtomicUsize::new(0));
    let heartbeat = scripted_heartbeat(
        vec![|| LeaseRenewal::Failed("db down".to_owned())],
        Arc::clone(&calls),
    );
    let lost = heartbeat.lost_token();
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert!(
        !lost.is_cancelled(),
        "one failed renewal is not a lost lease"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        3,
        "the heartbeat keeps trying"
    );
    heartbeat.stop().await;
}

#[cfg(any(feature = "db", feature = "redis"))]
#[tokio::test(start_paused = true)]
async fn heartbeat_gives_up_when_renewals_fail_for_two_thirds_of_the_timeout() {
    let calls = Arc::new(AtomicUsize::new(0));
    let heartbeat = scripted_heartbeat(
        vec![|| LeaseRenewal::Failed("db down".to_owned()), || {
            LeaseRenewal::Failed("db down".to_owned())
        }],
        Arc::clone(&calls),
    );
    let lost = heartbeat.lost_token();
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        lost.is_cancelled(),
        "no renewal for 200ms of a 300ms timeout: another worker can take the job"
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 2, "the heartbeat ends");
    heartbeat.stop().await;
}

#[cfg(any(feature = "db", feature = "redis"))]
#[tokio::test(start_paused = true)]
async fn heartbeat_keeps_renewing_until_the_settle_finishes() {
    // A settle (ack/nack) that stalls past the lease, as on a reconnect
    // or an exhausted pool. Stale recovery must not see the claim expire
    // while the worker is still writing the result.
    let calls = Arc::new(AtomicUsize::new(0));
    let heartbeat = scripted_heartbeat(Vec::new(), Arc::clone(&calls));
    let lost = heartbeat.lost_token();
    let settled = heartbeat
        .stop_after(async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            "settled"
        })
        .await;
    assert_eq!(settled, "settled");
    assert!(
        calls.load(Ordering::SeqCst) >= 9,
        "renewals continue through a 1s settle on a 300ms lease, got {}",
        calls.load(Ordering::SeqCst)
    );
    assert!(!lost.is_cancelled());
    let after = calls.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        after,
        "no renewal after the settle"
    );
}

#[cfg(any(feature = "db", feature = "redis"))]
#[tokio::test(start_paused = true)]
async fn heartbeat_keeps_a_lease_whose_renewals_are_slow_but_succeed() {
    // Each renewal takes 90ms of the 100ms interval. Attempts must start
    // one interval apart, not one interval after the last one finished,
    // or the give-up time (two thirds of 300ms from the last renewal's
    // start) passes while the next renewal is in flight.
    let heartbeat = LeaseHeartbeat::spawn(tokio::time::Instant::now(), 300, || async {
        tokio::time::sleep(Duration::from_millis(90)).await;
        LeaseRenewal::Renewed
    });
    let lost = heartbeat.lost_token();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        !lost.is_cancelled(),
        "slow renewals that all succeed must not stop the job"
    );
    heartbeat.stop().await;
}

#[cfg(any(feature = "db", feature = "redis"))]
#[tokio::test(start_paused = true)]
async fn heartbeat_gives_up_while_a_renewal_stalls() {
    // A renewal that never returns, as on a pool wait or a reconnect.
    let heartbeat = LeaseHeartbeat::spawn(
        tokio::time::Instant::now(),
        300,
        std::future::pending::<LeaseRenewal>,
    );
    let lost = heartbeat.lost_token();
    tokio::time::sleep(Duration::from_millis(190)).await;
    assert!(!lost.is_cancelled(), "inside two thirds of the timeout");
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(
        lost.is_cancelled(),
        "a stalled renewal must not keep the run alive past the give-up time"
    );
    heartbeat.stop().await;
}

/// A renewal that records a drop before it finishes. diesel-async panics
/// when it drops a `SQLite` query in flight on a current-thread runtime.
#[cfg(any(feature = "db", feature = "redis"))]
fn renewal_that_records_a_drop(
    dropped: &Arc<std::sync::atomic::AtomicBool>,
) -> impl FnMut() -> std::pin::Pin<Box<dyn Future<Output = LeaseRenewal> + Send>> + Send + 'static {
    struct InFlight(Arc<std::sync::atomic::AtomicBool>, bool);
    impl Drop for InFlight {
        fn drop(&mut self) {
            if !self.1 {
                self.0.store(true, Ordering::SeqCst);
            }
        }
    }
    let dropped = Arc::clone(dropped);
    move || {
        let dropped = Arc::clone(&dropped);
        Box::pin(async move {
            let mut query = InFlight(dropped, false);
            tokio::time::sleep(Duration::from_secs(1)).await;
            query.1 = true;
            LeaseRenewal::Failed("slow".to_owned())
        })
    }
}

/// The heartbeat must not drop a renewal in flight at the give-up time.
/// `select!` drops the losing futures before it runs a branch. On a
/// `SQLite` renewal, the drop panicked before `lost.cancel()`. The run
/// continued without a claim, and a peer ran the job again (#3067 sweep).
#[cfg(any(feature = "db", feature = "redis"))]
#[tokio::test(start_paused = true)]
async fn heartbeat_gives_up_without_dropping_a_renewal_in_flight() {
    let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let heartbeat = LeaseHeartbeat::spawn(
        tokio::time::Instant::now(),
        300,
        renewal_that_records_a_drop(&dropped),
    );
    let lost = heartbeat.lost_token();
    tokio::time::sleep(Duration::from_millis(210)).await;
    assert!(
        lost.is_cancelled(),
        "the heartbeat stops the run at the give-up time"
    );
    assert!(!dropped.load(Ordering::SeqCst), "the renewal was dropped");
    // Let the renewal finish on its own.
    tokio::time::sleep(Duration::from_secs(1)).await;
    heartbeat.stop().await;
    assert!(!dropped.load(Ordering::SeqCst), "the renewal was dropped");
}

/// A stop must not drop a renewal in flight either.
#[cfg(any(feature = "db", feature = "redis"))]
#[tokio::test(start_paused = true)]
async fn heartbeat_stops_without_dropping_a_renewal_in_flight() {
    let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let heartbeat = LeaseHeartbeat::spawn(
        tokio::time::Instant::now(),
        300,
        renewal_that_records_a_drop(&dropped),
    );
    // The first renewal starts at 100ms and runs for 1s.
    tokio::time::sleep(Duration::from_millis(150)).await;
    heartbeat.stop().await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!dropped.load(Ordering::SeqCst), "the renewal was dropped");
}

/// An overdue first renewal in `start` must not be dropped at the give-up
/// time.
#[cfg(any(feature = "db", feature = "redis"))]
#[tokio::test(start_paused = true)]
async fn an_overdue_first_renewal_is_not_dropped_at_the_give_up_time() {
    let claimed_at = tokio::time::Instant::now();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let heartbeat =
        LeaseHeartbeat::start(claimed_at, 300, renewal_that_records_a_drop(&dropped)).await;
    assert!(
        heartbeat.lost_token().is_cancelled(),
        "no renewal before the give-up time: the handler must not run"
    );
    assert!(!dropped.load(Ordering::SeqCst), "the renewal was dropped");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!dropped.load(Ordering::SeqCst), "the renewal was dropped");
}

/// The claim's deadline starts when the backend writes the claim, before
/// the heartbeat starts. The renewals and the give-up time must count from
/// the claim, not from the spawn, or a slow claim round trip lets the
/// lease expire before the first renewal.
#[cfg(any(feature = "db", feature = "redis"))]
#[tokio::test(start_paused = true)]
async fn heartbeat_counts_from_the_claim_not_from_its_start() {
    let claimed_at = tokio::time::Instant::now();
    tokio::time::sleep(Duration::from_millis(90)).await;

    // 300ms visibility: first renewal 100ms after the claim, give up
    // 200ms after it.
    let calls = Arc::new(AtomicUsize::new(0));
    let heartbeat = LeaseHeartbeat::spawn(claimed_at, 300, {
        let calls = Arc::clone(&calls);
        move || {
            calls.fetch_add(1, Ordering::SeqCst);
            std::future::pending::<LeaseRenewal>()
        }
    });
    let lost = heartbeat.lost_token();
    tokio::time::sleep(Duration::from_millis(15)).await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the first renewal comes one interval after the claim"
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        lost.is_cancelled(),
        "the give-up time counts from the claim"
    );
    heartbeat.stop().await;
}

/// The claim and the run setup took longer than a third of the lease, so
/// the first renewal is already due when the heartbeat starts. If the
/// claim is gone, the handler must not run at all: another worker may
/// already run the job.
#[cfg(any(feature = "db", feature = "redis"))]
#[tokio::test(start_paused = true)]
async fn an_overdue_lost_claim_stops_the_handler_before_it_runs() {
    let claimed_at = tokio::time::Instant::now();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let heartbeat = LeaseHeartbeat::start(claimed_at, 300, {
        let calls = Arc::clone(&calls);
        move || {
            calls.fetch_add(1, Ordering::SeqCst);
            async { LeaseRenewal::Lost }
        }
    })
    .await;
    assert_eq!(calls.load(Ordering::SeqCst), 1, "renewed before returning");
    assert!(heartbeat.lost_token().is_cancelled());

    let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let bounds = ExecutionBounds {
        timeout: None,
        lease_lost: Some(heartbeat.lost_token()),
    };
    let signals = crate::job_tracking::RunSignals::default();
    let handler = {
        let ran = Arc::clone(&ran);
        async move {
            ran.store(true, Ordering::SeqCst);
        }
    };
    let ended = bound_run(handler, &bounds, &signals).await;
    assert!(matches!(ended, BoundedRun::LeaseLost));
    assert!(!ran.load(Ordering::SeqCst), "the handler never ran");
    heartbeat.stop().await;
}

/// An overdue renewal that succeeds lets the run go ahead and anchors the
/// next renewal at its own start.
#[cfg(any(feature = "db", feature = "redis"))]
#[tokio::test(start_paused = true)]
async fn an_overdue_claim_is_renewed_before_the_handler_runs() {
    let claimed_at = tokio::time::Instant::now();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let heartbeat = LeaseHeartbeat::start(claimed_at, 300, {
        let calls = Arc::clone(&calls);
        move || {
            calls.fetch_add(1, Ordering::SeqCst);
            async { LeaseRenewal::Renewed }
        }
    })
    .await;
    assert_eq!(calls.load(Ordering::SeqCst), 1, "renewed before returning");
    assert!(!heartbeat.lost_token().is_cancelled());
    tokio::time::sleep(Duration::from_millis(90)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "next one an interval later"
    );
    heartbeat.stop().await;
}

/// A claim that is not yet due for renewal costs no round trip at start.
#[cfg(any(feature = "db", feature = "redis"))]
#[tokio::test(start_paused = true)]
async fn a_fresh_claim_starts_without_a_renewal() {
    let calls = Arc::new(AtomicUsize::new(0));
    let heartbeat = LeaseHeartbeat::start(tokio::time::Instant::now(), 300, {
        let calls = Arc::clone(&calls);
        move || {
            calls.fetch_add(1, Ordering::SeqCst);
            async { LeaseRenewal::Renewed }
        }
    })
    .await;
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    heartbeat.stop().await;
}

fn admin_with_running_job(attempt: u32) -> (JobAdminMemoryBackend, String) {
    let admin = JobAdminMemoryBackend::new_for_test(16);
    let id = admin.record_enqueue_for_test("leased", serde_json::json!({}), attempt, 3);
    admin.record_start_for_test(&id, attempt);
    (admin, id)
}

fn in_flight(state: &AppState) -> u64 {
    state
        .job_registry
        .snapshot()
        .get("leased")
        .map_or(0, |status| status.in_flight)
}

#[cfg(feature = "redis")]
fn queued(state: &AppState) -> u64 {
    state
        .job_registry
        .snapshot()
        .get("leased")
        .map_or(0, |status| status.queued)
}

#[cfg(any(feature = "db", feature = "redis"))]
#[test]
fn lease_loss_settles_accounting_once_when_this_attempt_still_runs() {
    let state = AppState::for_test();
    state.job_registry.register("leased");
    state.job_registry.record_start("leased");
    let (admin, id) = admin_with_running_job(1);

    record_lease_lost("leased", &id, 1, &state, &admin);

    assert_eq!(in_flight(&state), 0, "balances this worker's start");
    let record = admin.snapshot_record_for_test(&id).expect("record");
    assert_eq!(record.status, JobAdminStatus::Retrying);
}

#[cfg(any(feature = "db", feature = "redis"))]
#[test]
fn lease_loss_does_not_repeat_what_recovery_already_recorded() {
    // Recovery in this process already moved the job on: a requeue to
    // attempt 2 that a sibling worker then started.
    let state = AppState::for_test();
    state.job_registry.register("leased");
    state.job_registry.record_start("leased"); // the old attempt
    let (admin, id) = admin_with_running_job(1);
    state
        .job_registry
        .record_retry("leased", "visibility timeout expired", 1);
    assert!(admin.take_local_claim(&id, 1), "recovery took the note");
    admin.record_retrying(&id, "visibility timeout expired");
    admin.record_requeued(&id, 2);
    state.job_registry.record_start("leased"); // the replacement
    admin.record_start_for_test(&id, 2);

    record_lease_lost("leased", &id, 1, &state, &admin);

    assert_eq!(in_flight(&state), 1, "the replacement is still in flight");
    let record = admin.snapshot_record_for_test(&id).expect("record");
    assert_eq!(
        record.status,
        JobAdminStatus::Running,
        "replacement keeps its status"
    );
    assert_eq!(record.attempt, 2);

    // A dead letter recorded by recovery is not overwritten either.
    let (admin, id) = admin_with_running_job(1);
    assert!(admin.take_local_claim(&id, 1), "recovery took the note");
    admin.record_failure_for_test(&id, "visibility timeout expired");
    record_lease_lost("leased", &id, 1, &state, &admin);
    let record = admin.snapshot_record_for_test(&id).expect("record");
    assert_eq!(record.status, JobAdminStatus::Failed);
}

/// Stale recovery requeues a job this process was running; the old
/// worker then loses its lease; the replacement starts here and also
/// loses its lease. Each start must be balanced exactly once.
#[cfg(feature = "db")]
#[test]
fn requeue_recovery_then_two_lease_losses_balance_in_flight() {
    let state = AppState::for_test();
    state.job_registry.register("leased");
    state.job_registry.record_start("leased"); // attempt 1
    let (admin, id) = admin_with_running_job(1);

    record_recovered_requeue("leased", &id, 2, &state, &admin);
    let record = admin.snapshot_record_for_test(&id).expect("record");
    assert_eq!(record.status, JobAdminStatus::Enqueued);
    assert_eq!(record.attempt, 2);
    assert_eq!(in_flight(&state), 0, "recovery balanced attempt 1");

    record_lease_lost("leased", &id, 1, &state, &admin);
    assert_eq!(in_flight(&state), 0, "the old worker does not count again");

    assert_eq!(
        record_attempt_start("leased", &id, 2, &state, &admin),
        JobAdminStartDecision::Started
    );
    state.job_registry.record_start("leased"); // attempt 2
    admin.note_local_claim(&id, 2);
    record_lease_lost("leased", &id, 2, &state, &admin);
    assert_eq!(in_flight(&state), 0, "the replacement's start is balanced");
}

/// The replacement attempt starts after recovery's database requeue but
/// before its bookkeeping, or recovery ran in another process. Each start
/// must still be balanced exactly once.
#[cfg(any(feature = "db", feature = "redis"))]
#[test]
fn replacement_start_before_recovery_bookkeeping_balances_both_starts() {
    let state = AppState::for_test();
    state.job_registry.register("leased");
    state.job_registry.record_start("leased"); // attempt 1
    let (admin, id) = admin_with_running_job(1);

    let decision = record_attempt_start("leased", &id, 2, &state, &admin);
    assert_eq!(decision, JobAdminStartDecision::Superseded);
    state.job_registry.record_start("leased"); // attempt 2
    admin.note_local_claim(&id, 2);
    let record = admin.snapshot_record_for_test(&id).expect("record");
    assert_eq!(record.status, JobAdminStatus::Running);
    assert_eq!(record.attempt, 2);
    assert_eq!(
        in_flight(&state),
        1,
        "attempt 1 is balanced, attempt 2 runs"
    );

    #[cfg(feature = "db")]
    record_recovered_requeue("leased", &id, 2, &state, &admin);
    record_lease_lost("leased", &id, 1, &state, &admin);
    assert_eq!(
        in_flight(&state),
        1,
        "late bookkeeping for attempt 1 counts nothing"
    );

    record_lease_lost("leased", &id, 2, &state, &admin);
    assert_eq!(in_flight(&state), 0, "the replacement's start is balanced");
}

#[cfg(any(feature = "db", feature = "redis"))]
#[test]
fn replacement_start_after_an_old_lease_loss_is_recorded() {
    let state = AppState::for_test();
    state.job_registry.register("leased");
    state.job_registry.record_start("leased"); // attempt 1
    let (admin, id) = admin_with_running_job(1);
    record_lease_lost("leased", &id, 1, &state, &admin);
    assert_eq!(in_flight(&state), 0);

    let decision = record_attempt_start("leased", &id, 2, &state, &admin);
    assert_eq!(decision, JobAdminStartDecision::Started);
    state.job_registry.record_start("leased"); // attempt 2
    admin.note_local_claim(&id, 2);
    record_lease_lost("leased", &id, 2, &state, &admin);
    assert_eq!(in_flight(&state), 0, "the replacement's start is balanced");
}

/// The handler finished, but stale recovery took the claim first, so the
/// ack or nack applies to nothing. Recovery in this process already moved
/// the record on; the old worker must not count its start again.
#[cfg(feature = "db")]
#[test]
fn a_lost_ack_after_recovery_counts_nothing_again() {
    let state = AppState::for_test();
    state.job_registry.register("leased");
    state.job_registry.record_start("leased"); // attempt 1
    let (admin, id) = admin_with_running_job(1);
    record_recovered_requeue("leased", &id, 2, &state, &admin);
    assert_eq!(in_flight(&state), 0);

    record_pg_lifecycle_ack_result(
        Ok(false),
        "leased",
        &id,
        1,
        "success",
        PgLifecycleRecord::Success,
        &state,
        &admin,
    );
    assert_eq!(in_flight(&state), 0, "attempt 1 is not balanced twice");
    let record = admin.snapshot_record_for_test(&id).expect("record");
    assert_eq!(record.status, JobAdminStatus::Enqueued);
    assert_eq!(record.attempt, 2);

    // The replacement started here: a late terminal nack for attempt 1
    // leaves it alone.
    state.job_registry.record_start("leased");
    record_attempt_start("leased", &id, 2, &state, &admin);
    admin.note_local_claim(&id, 2);
    record_pg_lifecycle_ack_result(
        Ok(false),
        "leased",
        &id,
        1,
        "failure",
        PgLifecycleRecord::Failure { error: "boom" },
        &state,
        &admin,
    );
    assert_eq!(in_flight(&state), 1, "the replacement is still in flight");
    let record = admin.snapshot_record_for_test(&id).expect("record");
    assert_eq!(record.status, JobAdminStatus::Running);
    assert_eq!(record.attempt, 2);
}

/// `tokio::time::sleep` clamps a deadline past `Instant`'s range to its
/// far future, so an enormous timeout must not panic.
#[tokio::test(start_paused = true)]
async fn an_oversized_timeout_acts_as_a_distant_deadline() {
    let bounds = ExecutionBounds {
        timeout: Some(Duration::from_millis(u64::MAX)),
        lease_lost: None,
    };
    let signals = crate::job_tracking::RunSignals::default();
    let ended = bound_run(async { 7 }, &bounds, &signals).await;
    assert!(
        matches!(ended, BoundedRun::Finished(7)),
        "no overflow panic"
    );
}

#[test]
fn a_start_for_the_same_or_an_older_attempt_changes_nothing() {
    let admin = JobAdminMemoryBackend::new_for_test(16);
    let id = admin.record_enqueue_for_test("leased", serde_json::json!({}), 2, 3);
    admin.record_start_for_test(&id, 2);
    assert_eq!(
        admin.try_record_start(&id, 2),
        JobAdminStartDecision::AlreadyTransitioned
    );
    assert_eq!(
        admin.try_record_start(&id, 1),
        JobAdminStartDecision::AlreadyTransitioned
    );
    let record = admin.snapshot_record_for_test(&id).expect("record");
    assert_eq!(record.attempt, 2);
}

/// Redis stale recovery requeued attempt 1 due at once, and a worker in
/// this process claimed attempt 2 before recovery's bookkeeping ran. The
/// bookkeeping must not balance attempt 1 again or touch attempt 2.
#[cfg(feature = "redis")]
#[test]
fn redis_recovery_bookkeeping_after_the_replacement_started_counts_nothing() {
    let state = AppState::for_test();
    state.job_registry.register("leased");
    state.job_registry.record_start("leased"); // attempt 1
    let (admin, id) = admin_with_running_job(1);

    let decision = record_attempt_start("leased", &id, 2, &state, &admin);
    assert_eq!(decision, JobAdminStartDecision::Superseded);
    state.job_registry.record_start("leased"); // attempt 2
    admin.note_local_claim(&id, 2);
    assert_eq!(in_flight(&state), 1);
    let queued_before = queued(&state);

    record_redis_recovered_requeue("leased", &id, 2, "expired", true, &state, &admin);
    assert_eq!(in_flight(&state), 1, "attempt 1 is not balanced twice");
    assert_eq!(
        queued(&state),
        queued_before,
        "the replacement already left the queue: no enqueue is recorded"
    );
    let record = admin.snapshot_record_for_test(&id).expect("record");
    assert_eq!(
        record.status,
        JobAdminStatus::Running,
        "attempt 2 still runs"
    );
    assert_eq!(record.attempt, 2);

    record_lease_lost("leased", &id, 2, &state, &admin);
    assert_eq!(in_flight(&state), 0, "the replacement's lease loss matches");
}

/// Redis stale recovery of an attempt this process was running balances
/// its start once, whether the retry is due at once or later.
#[cfg(feature = "redis")]
#[test]
fn redis_recovery_of_a_local_attempt_balances_it_once() {
    for immediate in [true, false] {
        let state = AppState::for_test();
        state.job_registry.register("leased");
        state.job_registry.record_start("leased"); // attempt 1
        let (admin, id) = admin_with_running_job(1);

        let queued_before = queued(&state);
        record_redis_recovered_requeue("leased", &id, 2, "expired", immediate, &state, &admin);
        assert_eq!(in_flight(&state), 0, "recovery balanced attempt 1");
        assert_eq!(
            queued(&state),
            queued_before + u64::from(immediate),
            "an immediate requeue is queued; a delayed one waits for promotion"
        );
        let record = admin.snapshot_record_for_test(&id).expect("record");
        if immediate {
            assert_eq!(record.status, JobAdminStatus::Enqueued);
            assert_eq!(record.attempt, 2);
        } else {
            assert_eq!(record.status, JobAdminStatus::Retrying);
        }

        record_lease_lost("leased", &id, 1, &state, &admin);
        assert_eq!(in_flight(&state), 0, "the old worker does not count again");
    }
}

/// Redis stale recovery of a job this process did not start, or whose
/// lease loss it already recorded, leaves `in_flight` alone.
#[cfg(feature = "redis")]
#[test]
fn redis_recovery_leaves_counts_alone_for_a_job_not_running_here() {
    let state = AppState::for_test();
    state.job_registry.register("leased");
    state.job_registry.record_start("leased"); // some other job of this name
    let (admin, id) = admin_with_running_job(1);
    admin.record_retrying(&id, "lease lost"); // already balanced here
    assert!(admin.take_local_claim(&id, 1));

    record_redis_recovered_requeue("leased", &id, 2, "expired", true, &state, &admin);
    assert_eq!(in_flight(&state), 1);
    let record = admin.snapshot_record_for_test(&id).expect("record");
    assert_eq!(record.status, JobAdminStatus::Enqueued, "the requeue shows");
    assert_eq!(record.attempt, 2);

    record_redis_recovered_requeue("leased", "unknown-id", 2, "expired", true, &state, &admin);
    assert_eq!(in_flight(&state), 1);
}

#[cfg(feature = "db")]
#[test]
fn requeue_recovery_leaves_counts_alone_for_a_job_started_elsewhere() {
    let state = AppState::for_test();
    state.job_registry.register("leased");
    state.job_registry.record_start("leased"); // some other job of this name
    let (admin, id) = admin_with_running_job(1);
    admin.record_retrying(&id, "earlier failure"); // not running here
    assert!(admin.take_local_claim(&id, 1));

    record_recovered_requeue("leased", &id, 2, &state, &admin);
    assert_eq!(in_flight(&state), 1);
    record_recovered_requeue("leased", "unknown-id", 2, &state, &admin);
    assert_eq!(in_flight(&state), 1);
}

/// Start `attempt` of `id` here, as a durable worker does, for a job with
/// no admin record in this process.
#[cfg(any(feature = "db", feature = "redis"))]
fn start_elsewhere_enqueued(
    state: &AppState,
    admin: &JobAdminMemoryBackend,
    id: &str,
    attempt: u32,
) {
    record_attempt_start("leased", id, attempt, state, admin);
    state.job_registry.record_start("leased");
    admin.note_local_claim(id, attempt);
}

#[cfg(any(feature = "db", feature = "redis"))]
#[test]
fn lease_loss_balances_in_flight_when_this_process_has_no_admin_record() {
    let state = AppState::for_test();
    state.job_registry.register("leased");
    let admin = JobAdminMemoryBackend::new_for_test(16);
    start_elsewhere_enqueued(&state, &admin, "enqueued-elsewhere", 1);

    record_lease_lost("leased", "enqueued-elsewhere", 1, &state, &admin);

    assert_eq!(in_flight(&state), 0);
}

#[cfg(any(feature = "db", feature = "redis"))]
#[test]
fn lease_loss_of_a_claim_started_elsewhere_leaves_in_flight_alone() {
    let state = AppState::for_test();
    state.job_registry.register("leased");
    state.job_registry.record_start("leased"); // a run of this type
    let admin = JobAdminMemoryBackend::new_for_test(16);

    record_lease_lost("leased", "never-started-here", 1, &state, &admin);

    assert_eq!(in_flight(&state), 1);
}

/// Issue #3166: terminal recovery, then the old worker loses its lease.
#[cfg(any(feature = "db", feature = "redis"))]
#[test]
fn terminal_recovery_then_lease_loss_balances_once_without_a_record() {
    let state = AppState::for_test();
    state.job_registry.register("leased");
    state.job_registry.record_start("leased"); // another run, same type
    let admin = JobAdminMemoryBackend::new_for_test(16);
    start_elsewhere_enqueued(&state, &admin, "enqueued-elsewhere", 3);
    assert_eq!(in_flight(&state), 2);

    record_recovered_failure("leased", "enqueued-elsewhere", 3, "expired", &state, &admin);
    assert_eq!(in_flight(&state), 1, "recovery balanced attempt 3");

    record_lease_lost("leased", "enqueued-elsewhere", 3, &state, &admin);
    assert_eq!(in_flight(&state), 1, "the old worker does not count again");
}

/// Issue #3166: terminal recovery, then the old worker's ack applies to
/// nothing.
#[cfg(feature = "db")]
#[test]
fn terminal_recovery_then_lost_ack_balances_once_without_a_record() {
    let state = AppState::for_test();
    state.job_registry.register("leased");
    state.job_registry.record_start("leased"); // another run, same type
    let admin = JobAdminMemoryBackend::new_for_test(16);
    start_elsewhere_enqueued(&state, &admin, "enqueued-elsewhere", 3);

    record_recovered_failure("leased", "enqueued-elsewhere", 3, "expired", &state, &admin);
    record_pg_lifecycle_ack_result(
        Ok(false),
        "leased",
        "enqueued-elsewhere",
        3,
        "failure",
        PgLifecycleRecord::Failure { error: "boom" },
        &state,
        &admin,
    );

    assert_eq!(in_flight(&state), 1, "attempt 3 is balanced once");
}

/// A lost ack for a claim that recovery in another process took still
/// balances this process's start.
#[cfg(feature = "db")]
#[test]
fn lost_ack_after_recovery_elsewhere_balances_the_start_once() {
    let state = AppState::for_test();
    state.job_registry.register("leased");
    state.job_registry.record_start("leased"); // another run, same type
    let admin = JobAdminMemoryBackend::new_for_test(16);
    start_elsewhere_enqueued(&state, &admin, "enqueued-elsewhere", 1);

    for _ in 0..2 {
        record_pg_lifecycle_ack_result(
            Ok(false),
            "leased",
            "enqueued-elsewhere",
            1,
            "success",
            PgLifecycleRecord::Success,
            &state,
            &admin,
        );
    }

    assert_eq!(in_flight(&state), 1, "only the other run remains");
}

/// Recovery of a claim another process started changes no gauge here
/// except the failure counters.
#[cfg(any(feature = "db", feature = "redis"))]
#[test]
fn terminal_recovery_of_a_claim_started_elsewhere_leaves_in_flight_alone() {
    let state = AppState::for_test();
    state.job_registry.register("leased");
    state.job_registry.record_start("leased"); // a run of this type
    let admin = JobAdminMemoryBackend::new_for_test(16);

    record_recovered_failure("leased", "started-elsewhere", 3, "expired", &state, &admin);

    let status = state.job_registry.snapshot()["leased"].clone();
    assert_eq!(status.in_flight, 1);
    assert_eq!(status.total_failures, 1, "the dead letter still counts");
    assert_eq!(status.dead_letters, 1);
}

#[cfg(feature = "db")]
#[test]
fn requeue_recovery_of_a_claim_started_here_balances_it_once_without_a_record() {
    let state = AppState::for_test();
    state.job_registry.register("leased");
    state.job_registry.record_start("leased"); // another run, same type
    let admin = JobAdminMemoryBackend::new_for_test(16);
    start_elsewhere_enqueued(&state, &admin, "enqueued-elsewhere", 1);

    record_recovered_requeue("leased", "enqueued-elsewhere", 2, &state, &admin);
    assert_eq!(in_flight(&state), 1, "recovery balanced attempt 1");

    record_lease_lost("leased", "enqueued-elsewhere", 1, &state, &admin);
    assert_eq!(in_flight(&state), 1, "the old worker does not count again");
}

/// A newer attempt starts here while an older one still counts, and this
/// process has no admin record for the job.
#[cfg(any(feature = "db", feature = "redis"))]
#[test]
fn a_superseded_start_is_balanced_without_an_admin_record() {
    let state = AppState::for_test();
    state.job_registry.register("leased");
    let admin = JobAdminMemoryBackend::new_for_test(16);
    start_elsewhere_enqueued(&state, &admin, "enqueued-elsewhere", 1);
    start_elsewhere_enqueued(&state, &admin, "enqueued-elsewhere", 2);
    assert_eq!(in_flight(&state), 1, "attempt 1 is balanced");

    record_lease_lost("leased", "enqueued-elsewhere", 1, &state, &admin);
    assert_eq!(in_flight(&state), 1, "late lease loss counts nothing");
    record_lease_lost("leased", "enqueued-elsewhere", 2, &state, &admin);
    assert_eq!(in_flight(&state), 0);
}

/// A settled claim leaves no note behind.
#[cfg(feature = "db")]
#[test]
fn an_applied_ack_drops_the_claim_note() {
    let state = AppState::for_test();
    state.job_registry.register("leased");
    let admin = JobAdminMemoryBackend::new_for_test(16);
    start_elsewhere_enqueued(&state, &admin, "enqueued-elsewhere", 1);

    record_pg_lifecycle_ack_result(
        Ok(true),
        "leased",
        "enqueued-elsewhere",
        1,
        "success",
        PgLifecycleRecord::Success,
        &state,
        &admin,
    );

    assert_eq!(in_flight(&state), 0);
    assert!(!admin.take_local_claim("enqueued-elsewhere", 1));
}

/// The note decides, not the record: a record that no longer shows the
/// attempt as running does not stop recovery from balancing a start this
/// process made.
#[cfg(feature = "db")]
#[test]
fn requeue_recovery_balances_a_noted_start_whatever_the_record_shows() {
    let state = AppState::for_test();
    state.job_registry.register("leased");
    state.job_registry.record_start("leased"); // another run, same type
    let (admin, id) = admin_with_running_job(1);
    state.job_registry.record_start("leased"); // attempt 1
    admin.record_retrying(&id, "earlier failure");

    record_recovered_requeue("leased", &id, 2, &state, &admin);

    assert_eq!(in_flight(&state), 1, "attempt 1 is balanced");
}

/// The worker settled first, so recovery finds no note.
#[cfg(feature = "db")]
#[test]
fn recovery_after_the_worker_settled_balances_nothing() {
    let state = AppState::for_test();
    state.job_registry.register("leased");
    state.job_registry.record_start("leased"); // another run, same type
    let admin = JobAdminMemoryBackend::new_for_test(16);
    start_elsewhere_enqueued(&state, &admin, "elsewhere", 1);
    record_pg_lifecycle_ack_result(
        Ok(true),
        "leased",
        "elsewhere",
        1,
        "success",
        PgLifecycleRecord::Success,
        &state,
        &admin,
    );
    assert_eq!(in_flight(&state), 1);

    record_recovered_requeue("leased", "elsewhere", 2, &state, &admin);
    record_recovered_failure("leased", "elsewhere", 1, "expired", &state, &admin);

    assert_eq!(in_flight(&state), 1);
}

/// The retry of attempt 1 commits and a sibling worker here claims attempt
/// 2 before attempt 1 finishes its bookkeeping. The start of attempt 2
/// balanced attempt 1. The late applied ack must not balance it again.
#[cfg(feature = "db")]
#[test]
fn a_late_applied_ack_does_not_balance_a_successor_attempt() {
    let state = AppState::for_test();
    state.job_registry.register("leased");
    let admin = JobAdminMemoryBackend::new_for_test(16);
    start_elsewhere_enqueued(&state, &admin, "enqueued-elsewhere", 1);
    start_elsewhere_enqueued(&state, &admin, "enqueued-elsewhere", 2);
    assert_eq!(in_flight(&state), 1, "attempt 2 runs");

    record_pg_lifecycle_ack_result(
        Ok(true),
        "leased",
        "enqueued-elsewhere",
        1,
        "failure",
        PgLifecycleRecord::Retry {
            error: "boom",
            attempt: 1,
            ready_at_ms: None,
        },
        &state,
        &admin,
    );

    assert_eq!(in_flight(&state), 1, "attempt 2 still runs");
}

#[cfg(feature = "redis")]
#[test]
fn a_late_applied_redis_ack_does_not_balance_a_successor_attempt() {
    let state = AppState::for_test();
    state.job_registry.register("leased");
    let admin = JobAdminMemoryBackend::new_for_test(16);
    start_elsewhere_enqueued(&state, &admin, "elsewhere", 1);
    start_elsewhere_enqueued(&state, &admin, "elsewhere", 2);

    settle_redis_claim(&state, &admin, "leased", "elsewhere", 1, true);
    state.job_registry.record_success("leased");

    assert_eq!(in_flight(&state), 1, "attempt 2 still runs");
}

/// A Redis ack that applied to nothing balances the start once, whether
/// recovery ran here or elsewhere.
#[cfg(feature = "redis")]
#[test]
fn a_lost_redis_ack_balances_the_start_once() {
    let state = AppState::for_test();
    state.job_registry.register("leased");
    state.job_registry.record_start("leased"); // another run, same type
    let admin = JobAdminMemoryBackend::new_for_test(16);
    start_elsewhere_enqueued(&state, &admin, "elsewhere", 1);
    // Recovery elsewhere: both acks apply to nothing.
    settle_redis_claim(&state, &admin, "leased", "elsewhere", 1, false);
    settle_redis_claim(&state, &admin, "leased", "elsewhere", 1, false);
    assert_eq!(in_flight(&state), 1, "only the other run remains");

    // Recovery here took the claim first.
    start_elsewhere_enqueued(&state, &admin, "here", 3);
    record_recovered_failure("leased", "here", 3, "expired", &state, &admin);
    settle_redis_claim(&state, &admin, "leased", "here", 3, false);
    assert_eq!(in_flight(&state), 1);
}

#[cfg(feature = "redis")]
#[test]
fn an_applied_redis_ack_drops_the_claim_note() {
    let state = AppState::for_test();
    state.job_registry.register("leased");
    let admin = JobAdminMemoryBackend::new_for_test(16);
    start_elsewhere_enqueued(&state, &admin, "elsewhere", 1);
    state.job_registry.record_success("leased");

    settle_redis_claim(&state, &admin, "leased", "elsewhere", 1, true);

    assert_eq!(in_flight(&state), 0, "an applied ack balances nothing");
    assert!(!admin.take_local_claim("elsewhere", 1));
}

#[cfg(any(feature = "db", feature = "redis"))]
#[tokio::test(start_paused = true)]
async fn dropping_a_heartbeat_stops_it() {
    let calls = Arc::new(AtomicUsize::new(0));
    drop(scripted_heartbeat(Vec::new(), Arc::clone(&calls)));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "a dropped heartbeat never renews"
    );
}

static TIMEOUT_SEEN: AtomicUsize = AtomicUsize::new(0);
static LEASE_SEEN: AtomicUsize = AtomicUsize::new(0);
/// Owned by `a_stalled_failure_settle_is_capped`: sharing `TIMEOUT_SEEN`
/// made the count read 2 when both timeout tests ran in parallel.
static STALLED_SETTLE_SEEN: AtomicUsize = AtomicUsize::new(0);

/// Spawn work that records how the run was stopped in `seen`: 1 for a
/// timeout, 10 for a lost lease. Then hang.
async fn hang_and_watch(seen: &'static AtomicUsize) -> AutumnResult<()> {
    let ctx = crate::job_tracking::JobContext::current();
    assert!(!ctx.is_cancelled() && !ctx.lease_lost());
    // Work the handler spawned outlives the handler future.
    tokio::spawn(async move {
        ctx.cancelled().await;
        seen.fetch_add(if ctx.lease_lost() { 10 } else { 1 }, Ordering::SeqCst);
    });
    std::future::pending::<()>().await;
    Ok(())
}

fn timeout_watch_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(hang_and_watch(&TIMEOUT_SEEN))
}

fn stalled_settle_watch_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(hang_and_watch(&STALLED_SETTLE_SEEN))
}

fn lease_watch_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(hang_and_watch(&LEASE_SEEN))
}

fn boom_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(async move { panic!("boom") })
}

fn quick_handler(
    _state: AppState,
    _payload: Value,
) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
    Box::pin(async move { Ok(()) })
}

#[tokio::test(start_paused = true)]
async fn a_run_over_its_timeout_fails_and_cancels_spawned_work() {
    let outcome = run_job_handler(
        "hang",
        timeout_watch_handler,
        AppState::for_test().with_profile("dev"),
        serde_json::json!({}),
        false,
        ExecutionBounds {
            timeout: Some(Duration::from_millis(250)),
            lease_lost: None,
        },
        crate::cost::WorkRun::default(),
    )
    .await;
    assert_eq!(
        outcome,
        JobExecutionOutcome::Failed("job timed out after 250ms".to_owned())
    );
    tokio::task::yield_now().await;
    assert_eq!(
        TIMEOUT_SEEN.load(Ordering::SeqCst),
        1,
        "timeout, not lease loss"
    );
}

/// A tracking store whose chosen calls never return (issue #3151).
struct StalledTrackingStore {
    stall_mark_running: bool,
    stall_settle: bool,
}

impl crate::job_tracking::JobTrackingStore for StalledTrackingStore {
    fn create<'a>(
        &'a self,
        _key: &'a str,
        _owner: crate::job_tracking::TrackedJobOwner,
    ) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }

    fn mark_running<'a>(
        &'a self,
        _key: &'a str,
    ) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'a>> {
        let stall = self.stall_mark_running;
        Box::pin(async move {
            if stall {
                std::future::pending::<()>().await;
            }
            Ok(())
        })
    }

    fn update_record<'a>(
        &'a self,
        _key: &'a str,
        _f: &'a (dyn Fn(&mut crate::job_tracking::TrackedJobRecord) + Send + Sync),
    ) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }

    fn complete<'a>(
        &'a self,
        _key: &'a str,
        _result: Value,
    ) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'a>> {
        let stall = self.stall_settle;
        Box::pin(async move {
            if stall {
                std::future::pending::<()>().await;
            }
            Ok(())
        })
    }

    fn fail<'a>(
        &'a self,
        _key: &'a str,
        _error: String,
    ) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'a>> {
        let stall = self.stall_settle;
        Box::pin(async move {
            if stall {
                std::future::pending::<()>().await;
            }
            Ok(())
        })
    }

    fn reset_for_retry<'a>(
        &'a self,
        _key: &'a str,
        _owner: crate::job_tracking::TrackedJobOwner,
        _expected: crate::job_tracking::RetryToken,
    ) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }

    fn get_with_token<'a>(
        &'a self,
        _key: &'a str,
    ) -> Pin<
        Box<
            dyn Future<
                    Output = AutumnResult<
                        Option<(
                            crate::job_tracking::TrackedJobRecord,
                            crate::job_tracking::RetryToken,
                        )>,
                    >,
                > + Send
                + 'a,
        >,
    > {
        Box::pin(async { Ok(None) })
    }
}

#[tokio::test]
async fn an_unstalled_store_answers_every_call() {
    use crate::job_tracking::{JobTrackingStore as _, TrackedJobOwner};
    let store = StalledTrackingStore {
        stall_mark_running: false,
        stall_settle: false,
    };
    store.create("k", TrackedJobOwner::Anonymous).await.unwrap();
    store.mark_running("k").await.unwrap();
    store.set_progress("k", 5, None).await.unwrap();
    store.complete("k", Value::Null).await.unwrap();
    store.fail("k", "e".to_owned()).await.unwrap();
    assert!(store.get("k").await.unwrap().is_none());
    assert!(store.get_with_token("k").await.unwrap().is_none());
    store
        .reset_for_retry(
            "k",
            TrackedJobOwner::Anonymous,
            crate::job_tracking::RetryToken::new(0),
        )
        .await
        .unwrap();
}

/// Run a tracked job against `store`. The run must end within a long
/// virtual deadline, or the test fails.
async fn run_tracked(
    store: StalledTrackingStore,
    handler: JobHandler,
    final_attempt: bool,
    timeout: Option<Duration>,
) -> JobExecutionOutcome {
    let state = AppState::for_test().with_profile("dev");
    state.insert_extension(crate::job_tracking::JobTrackingStoreEntry(Arc::new(store)));
    let payload = crate::job_tracking::wrap_tracked_payload("tracked-key", &serde_json::json!({}));
    tokio::time::timeout(
        Duration::from_secs(3600),
        run_job_handler(
            "tracked",
            handler,
            state,
            payload,
            final_attempt,
            ExecutionBounds {
                timeout,
                lease_lost: None,
            },
            crate::cost::WorkRun::default(),
        ),
    )
    .await
    .expect("a stalled tracking store must not hold the worker")
}

#[tokio::test(start_paused = true)]
async fn a_stalled_mark_running_counts_toward_the_timeout() {
    let outcome = run_tracked(
        StalledTrackingStore {
            stall_mark_running: true,
            stall_settle: false,
        },
        quick_handler,
        false,
        Some(Duration::from_millis(250)),
    )
    .await;
    assert_eq!(
        outcome,
        JobExecutionOutcome::Failed("job timed out after 250ms".to_owned())
    );
}

#[tokio::test(start_paused = true)]
async fn a_stalled_success_settle_is_capped() {
    let outcome = run_tracked(
        StalledTrackingStore {
            stall_mark_running: false,
            stall_settle: true,
        },
        quick_handler,
        true,
        Some(Duration::from_millis(250)),
    )
    .await;
    assert_eq!(outcome, JobExecutionOutcome::Succeeded);
}

#[tokio::test(start_paused = true)]
async fn a_stalled_failure_settle_is_capped() {
    let outcome = run_tracked(
        StalledTrackingStore {
            stall_mark_running: false,
            stall_settle: true,
        },
        stalled_settle_watch_handler,
        true,
        Some(Duration::from_millis(250)),
    )
    .await;
    assert_eq!(
        outcome,
        JobExecutionOutcome::Failed("job timed out after 250ms".to_owned())
    );
}

#[tokio::test(start_paused = true)]
async fn a_stalled_settle_ends_at_the_cap_even_with_a_longer_timeout() {
    let start = tokio::time::Instant::now();
    let outcome = run_tracked(
        StalledTrackingStore {
            stall_mark_running: false,
            stall_settle: true,
        },
        quick_handler,
        true,
        Some(Duration::from_secs(600)),
    )
    .await;
    assert_eq!(outcome, JobExecutionOutcome::Succeeded);
    assert_eq!(start.elapsed(), crate::job_tracking::TRACKING_SETTLE_CAP);
}

#[tokio::test(start_paused = true)]
async fn a_stalled_settle_ends_at_the_cap_with_no_timeout() {
    let start = tokio::time::Instant::now();
    let outcome = run_tracked(
        StalledTrackingStore {
            stall_mark_running: false,
            stall_settle: true,
        },
        boom_handler,
        false,
        None,
    )
    .await;
    assert!(matches!(outcome, JobExecutionOutcome::Panicked(_)));
    assert_eq!(start.elapsed(), crate::job_tracking::TRACKING_SETTLE_CAP);
}

#[tokio::test(start_paused = true)]
async fn a_stalled_terminal_write_outside_the_handler_is_capped() {
    let state = AppState::for_test().with_profile("dev");
    state.insert_extension(crate::job_tracking::JobTrackingStoreEntry(Arc::new(
        StalledTrackingStore {
            stall_mark_running: false,
            stall_settle: true,
        },
    )));
    let payload = crate::job_tracking::wrap_tracked_payload("tracked-key", &serde_json::json!({}));
    let start = tokio::time::Instant::now();
    tokio::time::timeout(
        Duration::from_secs(3600),
        crate::job_tracking::settle_tracked_payload_as_failed(&state, &payload, "cancelled"),
    )
    .await
    .expect("a stalled tracking store must not hold the caller");
    assert_eq!(start.elapsed(), crate::job_tracking::TRACKING_SETTLE_CAP);
}

#[tokio::test(start_paused = true)]
async fn a_lost_lease_stops_a_stalled_mark_running() {
    let lost = tokio_util::sync::CancellationToken::new();
    let state = AppState::for_test().with_profile("dev");
    state.insert_extension(crate::job_tracking::JobTrackingStoreEntry(Arc::new(
        StalledTrackingStore {
            stall_mark_running: true,
            stall_settle: false,
        },
    )));
    let payload = crate::job_tracking::wrap_tracked_payload("tracked-key", &serde_json::json!({}));
    let run = tokio::spawn(run_job_handler(
        "tracked",
        quick_handler,
        state,
        payload,
        false,
        ExecutionBounds {
            timeout: None,
            lease_lost: Some(lost.clone()),
        },
        crate::cost::WorkRun::default(),
    ));
    tokio::time::sleep(Duration::from_millis(50)).await;
    lost.cancel();
    assert_eq!(run.await.expect("run task"), JobExecutionOutcome::LeaseLost);
}

#[tokio::test(start_paused = true)]
async fn a_lost_lease_stops_the_run_and_flags_the_context() {
    let lost = tokio_util::sync::CancellationToken::new();
    let run = tokio::spawn(run_job_handler(
        "hang",
        lease_watch_handler,
        AppState::for_test().with_profile("dev"),
        serde_json::json!({}),
        false,
        ExecutionBounds {
            timeout: None,
            lease_lost: Some(lost.clone()),
        },
        crate::cost::WorkRun::default(),
    ));
    tokio::time::sleep(Duration::from_millis(50)).await;
    lost.cancel();
    let outcome = run.await.expect("run task");
    assert_eq!(outcome, JobExecutionOutcome::LeaseLost);
    tokio::task::yield_now().await;
    assert_eq!(
        LEASE_SEEN.load(Ordering::SeqCst),
        10,
        "lease loss is flagged"
    );
}

#[tokio::test(start_paused = true)]
async fn a_run_inside_its_bounds_succeeds() {
    let outcome = run_job_handler(
        "quick",
        quick_handler,
        AppState::for_test().with_profile("dev"),
        serde_json::json!({}),
        true,
        ExecutionBounds {
            timeout: Some(Duration::from_secs(1)),
            lease_lost: Some(tokio_util::sync::CancellationToken::new()),
        },
        crate::cost::WorkRun::default(),
    )
    .await;
    assert_eq!(outcome, JobExecutionOutcome::Succeeded);
}

#[test]
fn a_context_outside_a_run_is_never_cancelled() {
    let ctx = crate::job_tracking::JobContext::current();
    assert!(!ctx.lease_lost());
    assert!(!ctx.is_cancelled());
}

#[test]
fn default_timeout_fills_only_jobs_with_no_timeout() {
    let mut own = JobInfo::new("own", 1, 1, quick_handler);
    own.timeout = Some(Duration::from_secs(5));
    let jobs = vec![own, JobInfo::new("plain", 1, 1, quick_handler)];

    let unchanged = apply_default_timeout(jobs.clone(), 0);
    assert_eq!(unchanged[1].timeout, None, "0 means no limit");

    let applied = apply_default_timeout(jobs, 2_000);
    assert_eq!(
        applied[0].timeout,
        Some(Duration::from_secs(5)),
        "own timeout wins"
    );
    assert_eq!(applied[1].timeout, Some(Duration::from_secs(2)));
}

#[test]
fn lease_lost_is_never_a_capsule_outcome() {
    #[cfg(feature = "reporting")]
    assert!(job_capsule_outcome(&JobExecutionOutcome::LeaseLost, true).is_none());
}

static LOCAL_HUNG_RUNS: AtomicUsize = AtomicUsize::new(0);
static LOCAL_AFTER_RAN: AtomicUsize = AtomicUsize::new(0);

/// The timeout also bounds the local backend: a hung job fails, retries,
/// and frees the only worker for the next job.
#[tokio::test]
async fn local_backend_times_out_a_hung_job_and_frees_the_worker() {
    let _guard = global_job_runtime_test_lock().lock().await;
    clear_global_job_client();
    LOCAL_HUNG_RUNS.store(0, Ordering::SeqCst);
    LOCAL_AFTER_RAN.store(0, Ordering::SeqCst);

    let mut hung = JobInfo::new("local_hung", 2, 1, |_state, _payload| {
        Box::pin(async move {
            LOCAL_HUNG_RUNS.fetch_add(1, Ordering::SeqCst);
            std::future::pending::<()>().await;
            Ok(())
        })
    });
    hung.timeout = Some(Duration::from_millis(100));
    let after = JobInfo::new("local_after", 1, 1, |_state, _payload| {
        Box::pin(async move {
            LOCAL_AFTER_RAN.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    });
    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    let config = crate::config::JobConfig {
        workers: 1,
        ..Default::default()
    };
    start_runtime(vec![hung, after], &state, &shutdown, &config, true)
        .expect("local runtime starts");

    enqueue("local_hung", serde_json::json!({}))
        .await
        .expect("enqueue");
    enqueue("local_after", serde_json::json!({}))
        .await
        .expect("enqueue");

    let dead_letters = || {
        state
            .job_registry
            .snapshot()
            .get("local_hung")
            .map_or(0, |status| status.dead_letters)
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while (LOCAL_AFTER_RAN.load(Ordering::SeqCst) < 1 || dead_letters() < 1)
        && std::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        LOCAL_AFTER_RAN.load(Ordering::SeqCst),
        1,
        "the worker was freed"
    );
    assert_eq!(
        LOCAL_HUNG_RUNS.load(Ordering::SeqCst),
        2,
        "the timeout was retried"
    );
    let status = state
        .job_registry
        .snapshot()
        .get("local_hung")
        .cloned()
        .expect("registered");
    assert_eq!(status.dead_letters, 1, "the last attempt dead-letters");
    assert!(
        status
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("timed out")),
        "{status:?}"
    );

    shutdown.cancel();
    clear_global_job_client();
}
