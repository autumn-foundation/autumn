//! The job client handle, runtime settings, execution bounds, lease heartbeats and attempt records.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use serde_json::Value;

#[cfg(any(feature = "db", feature = "redis"))]
use crate::AppState;
use crate::time::Timestamp;

#[cfg(any(feature = "db", feature = "redis"))]
use super::admin::JobAdminStartDecision;
use super::admin::{JobAdminMemoryBackend, job_concurrency_scope, job_unique_key};
#[cfg(feature = "postgres")]
use super::capsule::EnqueueSlot;
use super::info::{JobConcurrency, JobUniqueness, JobUniquenessWindow};
use super::local::LocalJobCoordination;
#[cfg(feature = "postgres")]
use super::postgres::PgPool;
#[cfg(feature = "redis")]
use super::redis_records::{RedisClient, RedisJobRecord};
#[cfg(feature = "sqlite")]
use super::sqlite;

/// The runtime client for interacting with the job queue.
///
/// Used to enqueue jobs to the active backend (local or Redis).
#[derive(Clone)]
pub struct JobClient {
    pub(super) local_sender: Option<tokio::sync::mpsc::Sender<QueuedJob>>,
    pub(super) local_coordination: Option<Arc<LocalJobCoordination>>,
    #[cfg(feature = "redis")]
    pub(super) redis: Option<RedisClient>,
    #[cfg(feature = "postgres")]
    pub(super) pg_pool: Option<PgPool>,
    /// The durable `SQLite` queue's pool, when `jobs.backend = "sqlite"` is the
    /// running backend (issue #1907).
    #[cfg(feature = "sqlite")]
    pub(super) sqlite: Option<sqlite::SqliteJobQueue>,
    pub(super) registry: crate::actuator::JobRegistry,
    pub(super) job_admin: JobAdminMemoryBackend,
    pub(super) default_max_attempts: u32,
    pub(super) default_initial_backoff_ms: u64,
    pub(super) per_job_settings: HashMap<String, JobRuntimeSettings>,
    pub interceptor: Option<Arc<dyn crate::interceptor::JobInterceptor>>,
    pub(super) resilience_config: Option<Arc<crate::config::ResilienceConfig>>,
    /// `jobs.postgres.shard_local` (#3072). When `true`, an in-transaction
    /// enqueue does not use the fleet-wide `job_queue` breaker. A
    /// control-database outage must not stop shard enqueues.
    #[cfg(feature = "postgres")]
    pub(super) shard_local: bool,
    /// Injected entropy source for minting job ids. Defaults to
    /// [`crate::entropy::OsEntropy`]; a simulation seeds it via the app's
    /// [`crate::state::AppState::with_entropy`] so job ids replay deterministically.
    pub(super) entropy: Arc<dyn crate::entropy::Entropy>,
    /// Injected clock source for recorded job timestamps (`enqueued_at`, due-at
    /// filtering, backoff-delay math). Defaults to [`crate::time::SystemClock`];
    /// a simulation pins it via the app's [`crate::state::AppState::with_clock`]
    /// so recorded timestamps replay deterministically.
    pub(super) clock: Arc<dyn crate::time::ClockSource>,
}

/// Per-job configuration captured from [`JobInfo`] at runtime start.
#[derive(Debug, Clone, Default)]
pub(super) struct JobRuntimeSettings {
    pub(super) max_attempts: u32,
    pub(super) initial_backoff_ms: u64,
    /// Named queue the job is routed to (defaults to `"default"`).
    pub(super) queue: String,
    pub(super) uniqueness: Option<JobUniqueness>,
    pub(super) concurrency: Option<JobConcurrency>,
    /// Declared payload schema version (issue #1205), copied from
    /// [`JobInfo::version`]. `0` (the `Default`) and `1` both mean "unversioned"
    /// so the enqueue chokepoints only wrap when `version > 1`.
    pub(super) version: u32,
}

#[cfg(test)]
impl JobRuntimeSettings {
    pub(super) fn basic(max_attempts: u32, initial_backoff_ms: u64) -> Self {
        Self {
            max_attempts,
            initial_backoff_ms,
            ..Self::default()
        }
    }
}

/// Uniqueness/concurrency values resolved against one concrete payload.
#[derive(Debug, Clone, Default)]
pub(super) struct ResolvedJobConstraints {
    pub(super) unique_key: Option<String>,
    pub(super) unique_window: Option<JobUniquenessWindow>,
    pub(super) concurrency_limit: Option<u32>,
    pub(super) concurrency_scope: Option<String>,
}

impl ResolvedJobConstraints {
    pub(super) fn for_payload(settings: &JobRuntimeSettings, payload: &Value) -> Self {
        let (unique_key, unique_window) = settings.uniqueness.as_ref().map_or((None, None), |u| {
            (Some(job_unique_key(u, payload)), Some(u.window))
        });
        let (concurrency_limit, concurrency_scope) =
            settings.concurrency.as_ref().map_or((None, None), |c| {
                (Some(c.limit), job_concurrency_scope(c, payload))
            });
        Self {
            unique_key,
            unique_window,
            concurrency_limit,
            concurrency_scope,
        }
    }

    #[cfg(any(feature = "redis", feature = "db"))]
    pub(super) fn unique_window_tag(&self) -> Option<&'static str> {
        self.unique_window.map(JobUniquenessWindow::tag)
    }
}

/// Whether an enqueue stored a new job, coalesced into an existing one, or
/// was never delivered at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnqueueOutcome {
    Queued,
    Deduplicated,
    /// A `JobInterceptor::intercept_enqueue` completed without ever awaiting
    /// the `next` future it was handed, so the job was never actually
    /// delivered to any backend — distinct from `Queued` (which callers must
    /// not treat as a successful delivery).
    Skipped,
}

/// One item on its way into [`JobClient::enqueue_many_pg`]'s batched
/// `INSERT`. Every in-memory step already ran for it: capsule replay, id,
/// constraints, registry and admin bookkeeping.
#[cfg(feature = "postgres")]
pub(super) struct BatchEnqueueRow {
    /// Index into the caller's `items`. Used to send the batch's outcome
    /// back to the right slot, no matter what order rows insert in.
    pub(super) result_index: usize,
    pub(super) id: String,
    pub(super) payload_json: String,
    pub(super) due_at: Option<Timestamp>,
    pub(super) unique_key: Option<String>,
    pub(super) concurrency_key: Option<String>,
    pub(super) slot: Option<EnqueueSlot>,
    pub(super) now: Timestamp,
    #[cfg(feature = "telemetry-otlp")]
    pub(super) traceparent: Option<String>,
    #[cfg(feature = "telemetry-otlp")]
    pub(super) tracestate: Option<String>,
}

/// Specifies the due instant for an after-commit enqueue.
///
/// `At` carries a pre-resolved absolute instant (or `None` for immediate).
/// `After` carries a relative delay to be converted to an absolute instant
/// **inside the after-commit callback** so the delay is measured from commit
/// time rather than from the original API call time.
#[derive(Debug, Clone, Copy)]
pub(super) enum AfterCommitDue {
    At(Option<Timestamp>),
    After(std::time::Duration),
}

#[derive(Debug)]
pub(super) struct QueuedJob {
    pub(super) id: String,
    pub(super) name: String,
    /// Named queue this job is routed to (defaults to `"default"`).
    pub(super) queue: String,
    pub(super) payload: Value,
    pub(super) attempt: u32,
    pub(super) max_attempts: u32,
    pub(super) initial_backoff_ms: u64,
    /// The tenant of the request that enqueued the job. Used only to
    /// attribute cost: the handler does not run in this tenant's scope.
    pub(super) tenant: Option<String>,
    /// `true` after the job waited for the cost signal (issue #1720).
    pub(super) cost_waited: bool,
    /// W3C `traceparent` serialized at enqueue time.  `None` when the
    /// `telemetry-otlp` feature is disabled or no active span was present.
    #[cfg(feature = "telemetry-otlp")]
    pub(super) traceparent: Option<String>,
    /// W3C `tracestate` serialized at enqueue time.
    #[cfg(feature = "telemetry-otlp")]
    pub(super) tracestate: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum JobExecutionOutcome {
    Succeeded,
    Failed(String),
    Panicked(String),
    /// The worker lost its claim and stopped the handler (issue #3051).
    /// Another worker owns the job now, so this worker must not settle it.
    LeaseLost,
}

/// Limits on one job run (issue #3051).
#[derive(Clone, Default)]
pub struct ExecutionBounds {
    /// Fail the run when it takes longer than this.
    pub(crate) timeout: Option<std::time::Duration>,
    /// Cancelled when the worker loses its claim on the job.
    pub(crate) lease_lost: Option<tokio_util::sync::CancellationToken>,
}

/// How a bounded run ended.
pub(super) enum BoundedRun<T> {
    Finished(T),
    TimedOut(std::time::Duration),
    LeaseLost,
}

/// Poll `run` until it finishes, its timeout expires, or the lease is lost.
///
/// On a timeout or a lost lease, the run future is dropped and `signals` is
/// cancelled, so work the handler spawned can stop too.
pub(super) async fn bound_run<F: Future>(
    run: F,
    bounds: &ExecutionBounds,
    signals: &crate::job_tracking::RunSignals,
) -> BoundedRun<F::Output> {
    let lease_lost = async {
        match &bounds.lease_lost {
            Some(token) => token.cancelled().await,
            None => std::future::pending().await,
        }
    };
    let timeout = async {
        match bounds.timeout {
            Some(limit) => {
                tokio::time::sleep(limit).await;
                limit
            }
            None => std::future::pending().await,
        }
    };
    // Lease loss first: when the claim is gone, stop at once.
    let ended = tokio::select! {
        biased;
        () = lease_lost => BoundedRun::LeaseLost,
        output = run => BoundedRun::Finished(output),
        limit = timeout => BoundedRun::TimedOut(limit),
    };
    match &ended {
        BoundedRun::Finished(_) => {}
        BoundedRun::TimedOut(_) => signals.cancel(),
        BoundedRun::LeaseLost => signals.mark_lease_lost(),
    }
    ended
}

/// Failure message for a run that exceeded its timeout.
pub(super) fn job_timeout_message(limit: std::time::Duration) -> String {
    format!("job timed out after {}ms", limit.as_millis())
}

/// Shortest visibility timeout a durable backend uses. The heartbeat renews
/// every third of it, so this keeps renewals at least 10ms apart. A shorter
/// configured value is raised to this one.
#[cfg(any(feature = "db", feature = "redis"))]
pub(super) const MIN_VISIBILITY_TIMEOUT_MS: u64 = 30;

/// The visibility timeout a durable backend uses for both stale recovery and
/// the heartbeat: the configured value, but not less than
/// [`MIN_VISIBILITY_TIMEOUT_MS`]. Both use the same value, so the first renewal
/// always comes inside the lease.
#[cfg(any(feature = "db", feature = "redis"))]
pub(super) fn effective_visibility_timeout_ms(configured: u64) -> u64 {
    configured.max(MIN_VISIBILITY_TIMEOUT_MS)
}

/// [`effective_visibility_timeout_ms`] for a runtime start, with a warning
/// when the configured value was too short.
#[cfg(any(feature = "db", feature = "redis"))]
pub(super) fn runtime_visibility_timeout_ms(backend: &str, configured: u64) -> u64 {
    let effective = effective_visibility_timeout_ms(configured);
    if effective != configured {
        tracing::warn!(
            backend,
            configured_ms = configured,
            effective_ms = effective,
            "job visibility timeout is too short; using the minimum"
        );
    }
    effective
}

/// Error recorded when a worker loses its claim on a running job.
#[cfg(any(feature = "db", feature = "redis"))]
pub(super) const LEASE_LOST_ERROR: &str = "job lease lost; another worker owns the job";

/// How often a worker renews its claim: a third of the visibility timeout.
/// Runtimes pass [`effective_visibility_timeout_ms`], so this is at least 10ms.
/// The 1ms floor only keeps `tokio::time::interval` from panicking on zero.
#[cfg(any(feature = "db", feature = "redis"))]
pub(super) fn lease_heartbeat_interval(visibility_timeout_ms: u64) -> std::time::Duration {
    std::time::Duration::from_millis(visibility_timeout_ms / 3)
        .max(std::time::Duration::from_millis(1))
}

/// How long a worker keeps running without a successful renewal: two thirds
/// of the visibility timeout, so it stops before another worker can recover
/// the claim.
#[cfg(any(feature = "db", feature = "redis"))]
pub(super) const fn lease_give_up_after(visibility_timeout_ms: u64) -> std::time::Duration {
    std::time::Duration::from_millis(visibility_timeout_ms.saturating_mul(2) / 3)
}

/// Result of one claim renewal.
#[cfg(any(feature = "db", feature = "redis"))]
#[derive(Debug)]
pub(super) enum LeaseRenewal {
    /// The worker still holds the claim, and its expiry moved forward.
    Renewed,
    /// The worker no longer holds the claim.
    Lost,
    /// The renewal did not complete. The heartbeat tries again.
    Failed(String),
}

/// Renews a durable job's claim while the job runs (issue #3051).
///
/// The heartbeat is its own task. On a multi-thread runtime, a handler that
/// blocks its thread does not stop the heartbeat. The heartbeat stops when
/// [`Self::stop`] runs, when the value is dropped, or when the process stops.
/// Thus crash recovery continues to work.
#[cfg(any(feature = "db", feature = "redis"))]
pub(super) struct LeaseHeartbeat {
    lost: tokio_util::sync::CancellationToken,
    stop: tokio_util::sync::CancellationToken,
    task: Option<tokio::task::JoinHandle<()>>,
}

#[cfg(any(feature = "db", feature = "redis"))]
impl LeaseHeartbeat {
    /// Start the heartbeat for a claim sent at `claimed_at`, before the
    /// handler runs.
    ///
    /// When the claim and the run setup took a third of the lease or more,
    /// the first renewal is already due. It runs here, before the handler is
    /// first polled: if the claim is gone, the lost token is cancelled on
    /// return, so `bound_run` never starts the handler while another worker
    /// may run the job.
    pub(super) async fn start<R, F>(
        claimed_at: tokio::time::Instant,
        visibility_timeout_ms: u64,
        mut renew: R,
    ) -> Self
    where
        R: FnMut() -> F + Send + 'static,
        F: Future<Output = LeaseRenewal> + Send + 'static,
    {
        let interval = lease_heartbeat_interval(visibility_timeout_ms);
        let started = tokio::time::Instant::now();
        if started < crate::time_math::saturating_tokio_deadline(claimed_at, interval) {
            return Self::spawn(claimed_at, visibility_timeout_ms, renew);
        }
        let give_up_at = crate::time_math::saturating_tokio_deadline(
            claimed_at,
            lease_give_up_after(visibility_timeout_ms),
        );
        // Keep the renewal outside the select, as `spawn` does.
        let mut renewing = Box::pin(renew());
        let renewal = tokio::select! {
            biased;
            renewal = &mut renewing => Some(renewal),
            () = tokio::time::sleep_until(give_up_at) => {
                tokio::spawn(renewing);
                None
            }
        };
        match renewal {
            Some(LeaseRenewal::Renewed) => Self::spawn(started, visibility_timeout_ms, renew),
            Some(LeaseRenewal::Failed(error)) if tokio::time::Instant::now() < give_up_at => {
                tracing::warn!(error = %error, "job lease renewal failed; retrying");
                Self::spawn(claimed_at, visibility_timeout_ms, renew)
            }
            _ => {
                tracing::warn!("job lease lost before the handler started; not running it");
                let lost = tokio_util::sync::CancellationToken::new();
                lost.cancel();
                Self {
                    lost,
                    stop: tokio_util::sync::CancellationToken::new(),
                    task: None,
                }
            }
        }
    }

    /// Call `renew` every third of `visibility_timeout_ms`, counting from
    /// `claimed_at`: an instant taken just before the claim was sent.
    ///
    /// A `Lost` result cancels the lost token and ends the heartbeat. A
    /// `Failed` result is logged and tried again. When no renewal succeeds
    /// for two thirds of the visibility timeout, the heartbeat also cancels
    /// the lost token: another worker can recover the claim soon, so this
    /// worker must stop first.
    pub(super) fn spawn<R, F>(
        claimed_at: tokio::time::Instant,
        visibility_timeout_ms: u64,
        mut renew: R,
    ) -> Self
    where
        R: FnMut() -> F + Send + 'static,
        F: Future<Output = LeaseRenewal> + Send + 'static,
    {
        let interval = lease_heartbeat_interval(visibility_timeout_ms);
        let give_up_after = lease_give_up_after(visibility_timeout_ms);
        let lost = tokio_util::sync::CancellationToken::new();
        let stop = tokio_util::sync::CancellationToken::new();
        let task = tokio::spawn({
            let lost = lost.clone();
            let stop = stop.clone();
            async move {
                // The claim's deadline counts from when the worker sent the
                // claim, which can be well before this task starts.
                let mut last_renewed = claimed_at;
                let mut next_attempt =
                    crate::time_math::saturating_tokio_deadline(last_renewed, interval);
                loop {
                    // Biased: stop goes first, so a sim gets the same order each run.
                    tokio::select! {
                        biased;
                        () = stop.cancelled() => return,
                        () = tokio::time::sleep_until(next_attempt) => {}
                    }
                    let started = tokio::time::Instant::now();
                    // Attempts start one interval apart. A slow renewal does
                    // not push the next one toward the give-up time.
                    next_attempt = crate::time_math::saturating_tokio_deadline(started, interval);
                    // The give-up time also bounds a renewal that stalls.
                    let give_up_at =
                        crate::time_math::saturating_tokio_deadline(last_renewed, give_up_after);
                    // Keep the renewal outside the select. `select!` drops the
                    // losing futures before it runs a branch. diesel-async
                    // panics when it drops a `SQLite` query in flight on a
                    // current-thread runtime.
                    let mut renewing = Box::pin(renew());
                    // Biased: a renewal that completes at the give-up time counts.
                    let renewal = tokio::select! {
                        biased;
                        () = stop.cancelled() => None,
                        renewal = &mut renewing => Some(renewal),
                        () = tokio::time::sleep_until(give_up_at) => {
                            tracing::warn!("job lease renewal stalled too long; stopping the job");
                            lost.cancel();
                            None
                        }
                    };
                    let Some(renewal) = renewal else {
                        // Let the renewal in flight finish on its own task.
                        // Do not drop it. A late renewal never moves a claim
                        // time back.
                        tokio::spawn(renewing);
                        return;
                    };
                    match renewal {
                        LeaseRenewal::Renewed => last_renewed = started,
                        LeaseRenewal::Lost => {
                            lost.cancel();
                            return;
                        }
                        LeaseRenewal::Failed(error) => {
                            if last_renewed.elapsed() >= give_up_after {
                                tracing::warn!(
                                    error = %error,
                                    "job lease renewal failed too long; stopping the job"
                                );
                                lost.cancel();
                                return;
                            }
                            tracing::warn!(error = %error, "job lease renewal failed; retrying");
                        }
                    }
                }
            }
        });
        Self {
            lost,
            stop,
            task: Some(task),
        }
    }

    /// Token that is cancelled when the claim is lost.
    pub(super) fn lost_token(&self) -> tokio_util::sync::CancellationToken {
        self.lost.clone()
    }

    /// Run `settle` (the ack or nack) while the heartbeat still renews the
    /// claim, then stop it. A settle that stalls past the lease must not let
    /// stale recovery requeue a job whose handler already finished. A renewal
    /// that lands after the settle matches no claim, or only moves a new
    /// claim's time forward.
    pub(super) async fn stop_after<F: Future>(self, settle: F) -> F::Output {
        let settled = settle.await;
        self.stop().await;
        settled
    }

    /// Stop renewing and wait for the heartbeat task to end.
    pub(super) async fn stop(mut self) {
        self.stop.cancel();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

#[cfg(any(feature = "db", feature = "redis"))]
impl Drop for LeaseHeartbeat {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

/// Record that a durable worker starts `attempt`. When it replaces an earlier
/// attempt this process started, balance that attempt's start here: recovery
/// and the old worker's lease loss then find no note and count nothing (see
/// `record_lease_lost`).
///
/// The caller notes the claim (`note_local_claim`) after its registry
/// `record_start`. Recovery must not take a note before the gauge counts the
/// start.
///
/// Use the note, not the admin record, to find the starts of this process. A
/// job that another replica enqueued has no admin record here.
#[cfg(any(feature = "db", feature = "redis"))]
pub(super) fn record_attempt_start(
    name: &str,
    id: &str,
    attempt: u32,
    state: &AppState,
    job_admin: &JobAdminMemoryBackend,
) -> JobAdminStartDecision {
    let decision = job_admin.try_record_start(id, attempt);
    if decision != JobAdminStartDecision::Canceled {
        for _ in 0..job_admin.take_older_local_claims(id, attempt) {
            state.job_registry.record_retry(
                name,
                "visibility timeout expired",
                attempt.saturating_sub(1),
            );
        }
    }
    decision
}

/// Record a row that Postgres or `SQLite` stale recovery requeued at
/// `new_attempt`. When this process started the previous attempt, this
/// balances its start, so a later lease loss of either attempt is counted
/// once (see `record_lease_lost`).
#[cfg(feature = "db")]
pub(super) fn record_recovered_requeue(
    name: &str,
    id: &str,
    new_attempt: u32,
    state: &AppState,
    job_admin: &JobAdminMemoryBackend,
) {
    const ERROR: &str = "visibility timeout expired";
    let previous = new_attempt.saturating_sub(1);
    let started_here = job_admin.take_local_claim(id, previous);
    job_admin.settle_recovered_requeue(id, new_attempt, ERROR);
    if started_here {
        state.job_registry.record_retry(name, ERROR, previous);
    }
}

/// Record a claim that stale recovery dead-lettered at `attempt`. Count the
/// failure. Balance `in_flight` only if this process started that attempt.
/// Another replica's worker can own the claim.
#[cfg(any(feature = "db", feature = "redis"))]
pub(super) fn record_recovered_failure(
    name: &str,
    id: &str,
    attempt: u32,
    error: &str,
    state: &AppState,
    job_admin: &JobAdminMemoryBackend,
) {
    if job_admin.take_local_claim(id, attempt) {
        state
            .job_registry
            .record_failure(name, error.to_owned(), true);
    } else {
        state
            .job_registry
            .record_failure_not_started(name, error.to_owned(), true);
    }
}

/// [`settle_redis_claim`] for the claim `record` holds.
#[cfg(feature = "redis")]
pub(super) fn settle_redis_record(
    state: &AppState,
    job_admin: &JobAdminMemoryBackend,
    record: &RedisJobRecord,
    applied: bool,
) {
    settle_redis_claim(
        state,
        job_admin,
        &record.name,
        &record.id,
        record.attempt,
        applied,
    );
}

/// A Redis ack for attempt `attempt` of job `id` returned. Drop the note of
/// the claim. If the ack applied to nothing, another worker or recovery took
/// the claim. Then balance the start, unless recovery in this process already
/// did. If the ack applied but a newer attempt balanced the start, undo the
/// decrement that the caller makes next.
#[cfg(feature = "redis")]
pub(super) fn settle_redis_claim(
    state: &AppState,
    job_admin: &JobAdminMemoryBackend,
    name: &str,
    id: &str,
    attempt: u32,
    applied: bool,
) {
    let started_here = job_admin.take_local_claim(id, attempt);
    if applied && !started_here {
        // A newer attempt balanced this start. The caller's `record_*` call
        // decrements again.
        state.job_registry.restore_in_flight(name);
    } else if started_here && !applied {
        state.job_registry.record_retry(name, LEASE_LOST_ERROR, 0);
    }
}

/// Record a claim that Redis stale recovery requeued at `new_attempt`.
/// `immediate` is true when the job is due at once. A delayed requeue is
/// recorded as enqueued when the `delayed` set promotes it.
#[cfg(feature = "redis")]
pub(super) fn record_redis_recovered_requeue(
    name: &str,
    id: &str,
    new_attempt: u32,
    error: &str,
    immediate: bool,
    state: &AppState,
    job_admin: &JobAdminMemoryBackend,
) {
    let previous = new_attempt.saturating_sub(1);
    let started_here = job_admin.take_local_claim(id, previous);
    let settled = job_admin.settle_redis_recovered_requeue(id, new_attempt, error, immediate);
    if started_here {
        state.job_registry.record_retry(name, error, previous);
    }
    // A replacement that started here already took the job off the queue.
    if immediate && settled != RedisRecoveredRequeue::ReplacementStarted {
        state.job_registry.record_enqueue(name);
    }
}

/// What Redis stale recovery's requeue changed in this process's admin
/// record.
#[cfg(feature = "redis")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RedisRecoveredRequeue {
    /// The record was moved to the new attempt, or this process has none.
    Requeued,
    /// The record already shows the new attempt or a later one: the
    /// replacement started here and was left alone.
    ReplacementStarted,
}

/// Record a run that stopped because its worker lost the claim. The job is
/// not settled: the worker that holds the claim now owns that.
///
/// Stale recovery in this process can have recorded the job already, and a
/// replacement attempt can be running. So this balances the start only while
/// this process still holds the note of `attempt`.
#[cfg(any(feature = "db", feature = "redis"))]
pub(super) fn record_lease_lost(
    name: &str,
    id: &str,
    attempt: u32,
    state: &AppState,
    job_admin: &JobAdminMemoryBackend,
) {
    tracing::warn!(job = %name, job_id = %id, "{LEASE_LOST_ERROR}; handler stopped");
    let started_here = job_admin.take_local_claim(id, attempt);
    job_admin.settle_lease_lost(id, attempt, LEASE_LOST_ERROR);
    if started_here {
        // Balances this worker's `record_start`.
        state.job_registry.record_retry(name, LEASE_LOST_ERROR, 0);
    }
}
