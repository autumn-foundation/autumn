//! The job admin surface and its in-memory backend.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, RwLock};

use serde::Serialize;
use serde_json::Value;

use crate::time::Timestamp;
use crate::{AppState, AutumnError, AutumnResult};

use super::JobId;
use super::enqueue::global_job_client;
use super::execution::EnqueueOutcome;
#[cfg(feature = "redis")]
use super::execution::RedisRecoveredRequeue;
use super::info::{JobConcurrency, JobUniqueness};
#[cfg(test)]
use super::queues::DEFAULT_QUEUE;
use super::queues::normalize_queue_name;

pub(super) const DEFAULT_JOB_ADMIN_HISTORY_LIMIT: usize = 1_000;
pub(super) const DEFAULT_JOB_ADMIN_PER_PAGE: u64 = 25;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum JobAdminStartDecision {
    Started,
    /// Started, and replaced an earlier attempt this process still showed as
    /// running. The caller balances that attempt's start.
    Superseded,
    Canceled,
    Missing,
    AlreadyTransitioned,
}

/// Boxed future returned by job-admin backends.
pub type JobAdminFuture<'a, T> = Pin<Box<dyn Future<Output = AutumnResult<T>> + Send + 'a>>;

/// Human-facing lifecycle status for a background job entry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobAdminStatus {
    /// Waiting to be picked up by a worker.
    #[default]
    Enqueued,
    /// Enqueued with a future due time (delayed/one-shot scheduled work).
    /// Not visible to workers until the due time passes.
    Scheduled,
    /// Currently executing in a worker.
    Running,
    /// Failed but already scheduled for an automatic retry.
    Retrying,
    /// Finished successfully.
    Completed,
    /// Finished with a terminal error.
    Failed,
    /// Removed from the failed set by an operator.
    Discarded,
    /// Canceled before it started.
    Canceled,
    /// Re-enqueued by an operator from a failed entry.
    Retried,
    /// Coalesced at enqueue time into an already-held unique job.
    Deduplicated,
}

impl JobAdminStatus {
    /// Stable display string used by the admin UI.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Enqueued => "enqueued",
            Self::Scheduled => "scheduled",
            Self::Running => "running",
            Self::Retrying => "retrying",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Discarded => "discarded",
            Self::Canceled => "canceled",
            Self::Retried => "retried",
            Self::Deduplicated => "deduplicated",
        }
    }

    /// `true` while the job can still run: the history limit never evicts it.
    const fn is_active(self) -> bool {
        matches!(
            self,
            Self::Enqueued | Self::Scheduled | Self::Running | Self::Retrying
        )
    }
}

/// A job row exposed to the admin dashboard.
///
/// Fields are added over time. Build one with `..Default::default()` so a
/// later field does not break the literal.
#[derive(Debug, Clone, Default, Serialize)]
pub struct JobAdminRecord {
    /// Stable runtime id for this job attempt.
    pub id: JobId,
    /// Job kind/name from `#[job(name = "...")]`.
    pub name: String,
    /// Named queue the job is routed to (from `#[job(queue = "...")]`).
    pub queue: String,
    /// Current lifecycle status.
    pub status: JobAdminStatus,
    /// Time the job entered the queue.
    pub enqueued_at: Option<String>,
    /// Due time for a delayed/scheduled job, if it is not yet runnable.
    pub scheduled_for: Option<String>,
    /// Time the job started running.
    pub started_at: Option<String>,
    /// Time the job finished, failed, or was operated on.
    pub finished_at: Option<String>,
    /// Current attempt number.
    pub attempt: u32,
    /// Maximum attempts configured for this job.
    pub max_attempts: u32,
    /// Last observed error, if any.
    pub last_error: Option<String>,
    /// Principal/user id extracted from common payload fields, if present.
    pub principal_id: Option<crate::auth::PrincipalId>,
    /// Correlation/request id extracted from common payload fields, if present.
    pub correlation_id: Option<String>,
    /// True when the job waits for a free concurrency slot rather than being
    /// ready to claim. Approximate: a parked job returns to its queue every
    /// ~100 ms to retry, so a read can catch a waiting job as `false`. Only
    /// the Redis backend tracks a parked set; every other backend reports
    /// `false` even for a job that is waiting.
    pub blocked_on_concurrency: bool,
}

/// Paginated records for one job status group.
#[derive(Debug, Clone, Serialize)]
pub struct JobAdminPage {
    /// Records for the requested page, sorted newest-first.
    pub records: Vec<JobAdminRecord>,
    /// Total records matching this status/time window.
    pub total: u64,
    /// Current page number, 1-indexed.
    pub page: u64,
    /// Records per page.
    pub per_page: u64,
}

impl JobAdminPage {
    /// Construct a page from preselected records.
    #[must_use]
    pub const fn new(records: Vec<JobAdminRecord>, total: u64, page: u64, per_page: u64) -> Self {
        Self {
            records,
            total,
            page,
            per_page,
        }
    }

    /// Total page count for this status group.
    #[must_use]
    pub const fn total_pages(&self) -> u64 {
        if self.per_page == 0 {
            return 0;
        }
        self.total.div_ceil(self.per_page)
    }
}

/// Scheduled task summary shown alongside ad-hoc jobs.
#[derive(Debug, Clone, Serialize)]
pub struct JobScheduleSummary {
    /// Registered scheduled task name.
    pub name: String,
    /// Human-readable schedule expression.
    pub schedule: String,
    /// Next scheduled run time, if the scheduler backend can report it.
    pub next_run_at: Option<String>,
    /// Last run result/status, if any.
    pub last_run_status: Option<String>,
}

/// Complete dashboard snapshot for `/admin/jobs`.
#[derive(Debug, Clone, Serialize)]
pub struct JobAdminSnapshot {
    /// Enqueued jobs, newest-first.
    pub enqueued: JobAdminPage,
    /// Scheduled (delayed) jobs awaiting their due time, soonest-due first.
    pub scheduled: JobAdminPage,
    /// Running jobs, newest-first.
    pub running: JobAdminPage,
    /// Completed jobs from the last 24 hours, newest-first.
    pub completed: JobAdminPage,
    /// Failed jobs from the last 7 days, newest-first.
    pub failed: JobAdminPage,
    /// Scheduled task summaries.
    pub schedules: Vec<JobScheduleSummary>,
    /// Maximum number of lifecycle entries retained by the default backend.
    pub bounded_history_limit: usize,
}

impl JobAdminSnapshot {
    /// Empty snapshot for apps that have not initialized a jobs runtime.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            enqueued: JobAdminPage::new(Vec::new(), 0, 1, DEFAULT_JOB_ADMIN_PER_PAGE),
            scheduled: JobAdminPage::new(Vec::new(), 0, 1, DEFAULT_JOB_ADMIN_PER_PAGE),
            running: JobAdminPage::new(Vec::new(), 0, 1, DEFAULT_JOB_ADMIN_PER_PAGE),
            completed: JobAdminPage::new(Vec::new(), 0, 1, DEFAULT_JOB_ADMIN_PER_PAGE),
            failed: JobAdminPage::new(Vec::new(), 0, 1, DEFAULT_JOB_ADMIN_PER_PAGE),
            schedules: Vec::new(),
            bounded_history_limit: DEFAULT_JOB_ADMIN_HISTORY_LIMIT,
        }
    }
}

/// How many jobs each dashboard list holds: the `total` of every page of a
/// [`JobAdminSnapshot`].
///
/// Fields are added over time. Build one with `..Default::default()` so a
/// later field does not break the literal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct JobAdminCounts {
    /// Jobs ready to run.
    pub enqueued: u64,
    /// Scheduled (delayed) jobs awaiting their due time.
    pub scheduled: u64,
    /// Running jobs.
    pub running: u64,
    /// Jobs completed in the last 24 hours.
    pub completed: u64,
    /// Jobs failed in the last 7 days.
    pub failed: u64,
}

impl From<&JobAdminSnapshot> for JobAdminCounts {
    fn from(snapshot: &JobAdminSnapshot) -> Self {
        Self {
            enqueued: snapshot.enqueued.total,
            scheduled: snapshot.scheduled.total,
            running: snapshot.running.total,
            completed: snapshot.completed.total,
            failed: snapshot.failed.total,
        }
    }
}

/// Per-list pagination for the job dashboard.
#[derive(Debug, Clone)]
pub struct JobAdminQuery {
    /// Page number for enqueued jobs.
    pub enqueued_page: u64,
    /// Page number for scheduled (delayed) jobs.
    pub scheduled_page: u64,
    /// Page number for running jobs.
    pub running_page: u64,
    /// Page number for completed jobs.
    pub completed_page: u64,
    /// Page number for failed jobs.
    pub failed_page: u64,
    /// Shared page size for all lists.
    pub per_page: u64,
}

impl Default for JobAdminQuery {
    fn default() -> Self {
        Self {
            enqueued_page: 1,
            scheduled_page: 1,
            running_page: 1,
            completed_page: 1,
            failed_page: 1,
            per_page: DEFAULT_JOB_ADMIN_PER_PAGE,
        }
    }
}

/// Read/operate surface consumed by first-party and custom job dashboards.
///
/// The default implementation is process-local and bounded. Durable external
/// queues can install their own backend in [`AppState`] by inserting
/// [`JobAdminBackendEntry`].
pub trait JobAdminBackend: Send + Sync + 'static {
    /// Return the dashboard snapshot for the supplied pagination.
    fn snapshot(&self, query: JobAdminQuery) -> JobAdminFuture<'_, JobAdminSnapshot>;

    /// Return the totals of the dashboard lists, without their jobs.
    ///
    /// An open dashboard polls this every 2 seconds. The default takes a whole
    /// [`snapshot`](Self::snapshot): override it when the backend can count
    /// without a read of the listed jobs.
    fn counts(&self) -> JobAdminFuture<'_, JobAdminCounts> {
        Box::pin(async move {
            let snapshot = self.snapshot(JobAdminQuery::default()).await?;
            Ok(JobAdminCounts::from(&snapshot))
        })
    }

    /// Retry a failed job using its original payload.
    fn retry(&self, id: &JobId) -> JobAdminFuture<'_, ()>;

    /// Discard a failed job so it no longer appears in the failed list.
    fn discard(&self, id: &JobId) -> JobAdminFuture<'_, ()>;

    /// Cancel an enqueued job that has not started.
    fn cancel(&self, id: &JobId) -> JobAdminFuture<'_, ()>;
}

/// Typed [`AppState`] extension carrying a job-admin backend.
#[derive(Clone)]
pub struct JobAdminBackendEntry(pub Arc<dyn JobAdminBackend>);

/// Resolve the active job-admin backend from application state.
#[must_use]
pub fn job_admin_backend(state: &AppState) -> Option<Arc<dyn JobAdminBackend>> {
    state
        .extension::<JobAdminBackendEntry>()
        .map(|entry| Arc::clone(&entry.0))
}

#[derive(Debug, Clone)]
pub(super) struct JobAdminStoredRecord {
    id: String,
    name: String,
    queue: String,
    payload: Value,
    pub(super) status: JobAdminStatus,
    enqueued_at: Option<Timestamp>,
    scheduled_for: Option<Timestamp>,
    started_at: Option<Timestamp>,
    finished_at: Option<Timestamp>,
    pub(super) attempt: u32,
    max_attempts: u32,
    last_error: Option<String>,
    principal_id: Option<crate::auth::PrincipalId>,
    correlation_id: Option<String>,
}

impl JobAdminStoredRecord {
    /// Sort key for the admin dashboard: the newest timestamp the record
    /// carries, newest-first after the caller's `reverse()`.
    ///
    /// A record with no timestamp at all sorts as if it were the newest thing
    /// in the list. That used to be spelled `unwrap_or_else(Timestamp::now)`, which
    /// both read the clock off-seam and made an ordering depend on when the
    /// dashboard happened to be rendered; `Timestamp::MAX` expresses the same
    /// "sorts newest" intent as a constant, since every real recorded timestamp
    /// is in the past.
    fn sort_time(&self) -> Timestamp {
        self.finished_at
            .or(self.started_at)
            .or(self.enqueued_at)
            .unwrap_or(Timestamp::MAX)
    }

    fn to_public(&self) -> JobAdminRecord {
        JobAdminRecord {
            id: JobId::new(self.id.clone()),
            name: self.name.clone(),
            queue: self.queue.clone(),
            status: self.status,
            enqueued_at: self.enqueued_at.map(format_job_admin_time),
            scheduled_for: self.scheduled_for.map(format_job_admin_time),
            started_at: self.started_at.map(format_job_admin_time),
            finished_at: self.finished_at.map(format_job_admin_time),
            attempt: self.attempt,
            max_attempts: self.max_attempts,
            last_error: self.last_error.clone(),
            principal_id: self.principal_id.clone(),
            correlation_id: self.correlation_id.clone(),
            blocked_on_concurrency: false,
        }
    }
}

#[derive(Debug)]
pub(super) struct JobAdminMemoryInner {
    pub(super) records: HashMap<String, JobAdminStoredRecord, foldhash::fast::RandomState>,
    /// Ids of records that left an active status, oldest first: the eviction
    /// order once `records` is over `history_limit`. Active records are not
    /// in it, so a large backlog of queued or delayed jobs costs pruning
    /// nothing. An id whose record became active again is dropped when it
    /// reaches the front, and pushed again when it finishes.
    finished: VecDeque<String>,
    history_limit: usize,
    /// Cancellation tokens for in-flight local delayed timers, keyed by job id.
    /// When a Scheduled local job is canceled via the admin API, the token is
    /// fired so the spawned timer task exits immediately and releases the unique
    /// lock rather than holding it until the original due time fires.
    pub(super) delay_cancelers:
        HashMap<String, tokio_util::sync::CancellationToken, foldhash::fast::RandomState>,
    /// Attempts of each job this process started and has not yet balanced in
    /// the `in_flight` gauge. Unlike `records`, it covers jobs another
    /// replica enqueued. Each attempt is balanced once: by the worker's
    /// settle, by recovery, or by a newer attempt.
    #[cfg(any(feature = "db", feature = "redis"))]
    local_claims: HashMap<String, Vec<u32>>,
}

/// Bounded process-local job dashboard backend used by the built-in runtime.
#[derive(Clone)]
pub struct JobAdminMemoryBackend {
    pub(super) inner: Arc<RwLock<JobAdminMemoryInner>>,
    /// Injected clock source for recorded lifecycle timestamps. Defaults to
    /// [`crate::time::SystemClock`]; the built-in runtime threads the app's
    /// injected clock in so a simulation records deterministic timestamps.
    clock: Arc<dyn crate::time::ClockSource>,
}

impl JobAdminMemoryBackend {
    /// Create a backend retaining the default number of lifecycle entries.
    #[must_use]
    pub fn new() -> Self {
        Self::with_history_limit(DEFAULT_JOB_ADMIN_HISTORY_LIMIT)
    }

    /// Create a backend retaining at most `history_limit` finished entries.
    #[must_use]
    pub fn with_history_limit(history_limit: usize) -> Self {
        Self {
            inner: Arc::new(RwLock::new(JobAdminMemoryInner {
                records: HashMap::default(),
                finished: VecDeque::new(),
                history_limit: history_limit.max(1),
                delay_cancelers: HashMap::default(),
                #[cfg(any(feature = "db", feature = "redis"))]
                local_claims: HashMap::new(),
            })),
            clock: Arc::new(crate::time::SystemClock),
        }
    }

    /// Replace the injected clock (builder / simulation helper), sharing the
    /// same underlying store. Mirrors [`crate::state::AppState::with_clock`].
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn crate::time::ClockSource>) -> Self {
        self.clock = clock;
        self
    }

    /// Record an enqueue that may carry a future due time. When `due_at` is in
    /// the future the record starts in the [`JobAdminStatus::Scheduled`] state
    /// so the dashboard surfaces it as a delayed job until it becomes runnable.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_enqueue_due(
        &self,
        id: String,
        name: &str,
        queue: &str,
        payload: Value,
        attempt: u32,
        max_attempts: u32,
        due_at: Option<Timestamp>,
        now: Timestamp,
    ) {
        let (principal_id, correlation_id) = job_payload_identity(&payload);
        let scheduled_for = due_at.filter(|due| *due > now);
        let status = if scheduled_for.is_some() {
            JobAdminStatus::Scheduled
        } else {
            JobAdminStatus::Enqueued
        };
        if let Ok(mut inner) = self.inner.write() {
            inner.records.insert(
                id.clone(),
                JobAdminStoredRecord {
                    id,
                    name: name.to_owned(),
                    queue: normalize_queue_name(queue),
                    payload,
                    status,
                    enqueued_at: Some(now),
                    scheduled_for,
                    started_at: None,
                    finished_at: None,
                    attempt,
                    max_attempts,
                    last_error: None,
                    principal_id,
                    correlation_id,
                },
            );
            prune_job_admin_history(&mut inner);
        }
    }

    /// Transition a job back to [`JobAdminStatus::Enqueued`] (retry or promotion
    /// from the delayed ZSET) and return `true` when the prior status was
    /// `Scheduled`.  Callers use this to avoid double-incrementing the `queued`
    /// actuator counter for initially-delayed jobs that were already counted at
    /// enqueue time.
    pub(super) fn record_requeued(&self, id: &str, attempt: u32) -> bool {
        let Ok(mut inner) = self.inner.write() else {
            return false;
        };
        let Some(record) = inner.records.get_mut(id) else {
            return false;
        };

        let was_scheduled = record.status == JobAdminStatus::Scheduled;
        record.status = JobAdminStatus::Enqueued;
        record.enqueued_at = Some(self.clock.now());
        record.scheduled_for = None;
        record.started_at = None;
        record.finished_at = None;
        record.attempt = attempt;
        was_scheduled
    }

    pub(super) fn try_record_start(&self, id: &str, attempt: u32) -> JobAdminStartDecision {
        let Ok(mut inner) = self.inner.write() else {
            return JobAdminStartDecision::Missing;
        };
        // The delay timer has fired, so its canceler is dead whatever the outcome.
        inner.delay_cancelers.remove(id);
        let Some(record) = inner.records.get_mut(id) else {
            return JobAdminStartDecision::Missing;
        };
        match record.status {
            JobAdminStatus::Enqueued | JobAdminStatus::Scheduled => {
                record.status = JobAdminStatus::Running;
                record.started_at = Some(self.clock.now());
                record.scheduled_for = None;
                record.finished_at = None;
                record.attempt = attempt;
                JobAdminStartDecision::Started
            }
            // A newer attempt starts while this process still shows an older
            // one as running (stale recovery requeued it here or elsewhere)
            // or as retrying (its lease was lost). Durable backends only.
            JobAdminStatus::Running | JobAdminStatus::Retrying if record.attempt < attempt => {
                let superseded = record.status == JobAdminStatus::Running;
                record.status = JobAdminStatus::Running;
                record.started_at = Some(self.clock.now());
                record.finished_at = None;
                record.attempt = attempt;
                if superseded {
                    JobAdminStartDecision::Superseded
                } else {
                    JobAdminStartDecision::Started
                }
            }
            JobAdminStatus::Canceled => JobAdminStartDecision::Canceled,
            _ => JobAdminStartDecision::AlreadyTransitioned,
        }
    }

    /// Note that this process started `attempt` of job `id`.
    #[cfg(any(feature = "db", feature = "redis"))]
    pub(super) fn note_local_claim(&self, id: &str, attempt: u32) {
        if let Ok(mut inner) = self.inner.write() {
            inner
                .local_claims
                .entry(id.to_owned())
                .or_default()
                .push(attempt);
        }
    }

    /// Drop the note for `attempt` of job `id`. Returns `true` when this
    /// process started it and had not balanced it yet: the caller must balance
    /// `in_flight`.
    #[cfg(any(feature = "db", feature = "redis"))]
    pub(super) fn take_local_claim(&self, id: &str, attempt: u32) -> bool {
        let Ok(mut inner) = self.inner.write() else {
            return false;
        };
        let Some(attempts) = inner.local_claims.get_mut(id) else {
            return false;
        };
        let Some(index) = attempts.iter().position(|noted| *noted == attempt) else {
            return false;
        };
        attempts.swap_remove(index);
        if attempts.is_empty() {
            inner.local_claims.remove(id);
        }
        true
    }

    /// Drop the notes for attempts of job `id` older than `attempt`. Returns
    /// how many there were.
    #[cfg(any(feature = "db", feature = "redis"))]
    pub(super) fn take_older_local_claims(&self, id: &str, attempt: u32) -> usize {
        let Ok(mut inner) = self.inner.write() else {
            return 0;
        };
        let Some(attempts) = inner.local_claims.get_mut(id) else {
            return 0;
        };
        let before = attempts.len();
        attempts.retain(|noted| *noted >= attempt);
        let taken = before.saturating_sub(attempts.len());
        if attempts.is_empty() {
            inner.local_claims.remove(id);
        }
        taken
    }

    /// `true` when an operator canceled the job `id`.
    pub(super) fn is_canceled(&self, id: &str) -> bool {
        self.inner.read().is_ok_and(|inner| {
            inner
                .records
                .get(id)
                .is_some_and(|record| record.status == JobAdminStatus::Canceled)
        })
    }

    pub(super) fn record_success(&self, id: &str) {
        let Ok(mut inner) = self.inner.write() else {
            return;
        };
        let Some(record) = inner.records.get_mut(id) else {
            return;
        };

        let was_active = record.status.is_active();
        record.status = JobAdminStatus::Completed;
        record.finished_at = Some(self.clock.now());
        record.last_error = None;
        if was_active {
            inner.finished.push_back(id.to_owned());
        }
        prune_job_admin_history(&mut inner);
    }

    pub(super) fn record_retrying(&self, id: &str, error: &str) {
        let Ok(mut inner) = self.inner.write() else {
            return;
        };
        let Some(record) = inner.records.get_mut(id) else {
            return;
        };

        record.status = JobAdminStatus::Retrying;
        record.finished_at = Some(self.clock.now());
        record.last_error = Some(error.to_owned());
    }

    /// Move a running record to `Retrying` after its worker lost the claim.
    ///
    /// Returns `true` when the record showed `attempt` as running and moved.
    /// Returns `false` when this process has no record, or stale recovery or
    /// a later attempt already moved it on. The `in_flight` balance does not
    /// depend on this: see `take_local_claim`.
    #[cfg(any(feature = "db", feature = "redis"))]
    pub(super) fn settle_lease_lost(&self, id: &str, attempt: u32, error: &str) -> bool {
        let Ok(mut inner) = self.inner.write() else {
            return false;
        };
        let Some(record) = inner.records.get_mut(id) else {
            return false;
        };
        if record.status != JobAdminStatus::Running || record.attempt != attempt {
            return false;
        }
        record.status = JobAdminStatus::Retrying;
        record.finished_at = Some(self.clock.now());
        record.last_error = Some(error.to_owned());
        true
    }

    /// Move a record that stale recovery requeued to `Enqueued` at
    /// `new_attempt`, so the replacement attempt can start.
    ///
    /// A missing record, or one already moved on, stays as it is.
    #[cfg(feature = "db")]
    pub(super) fn settle_recovered_requeue(&self, id: &str, new_attempt: u32, error: &str) {
        let Ok(mut inner) = self.inner.write() else {
            return;
        };
        let Some(record) = inner.records.get_mut(id) else {
            return;
        };
        if record.status != JobAdminStatus::Running
            || record.attempt.saturating_add(1) != new_attempt
        {
            return;
        }
        record.status = JobAdminStatus::Enqueued;
        record.enqueued_at = Some(self.clock.now());
        record.started_at = None;
        record.finished_at = None;
        record.attempt = new_attempt;
        record.last_error = Some(error.to_owned());
    }

    /// Move a record that Redis stale recovery requeued at `new_attempt` to
    /// `Enqueued` (`immediate`) or `Retrying` (due later, through the
    /// `delayed` set).
    ///
    /// A record that already shows `new_attempt` or a later one (the
    /// replacement started here) is left alone.
    #[cfg(feature = "redis")]
    pub(super) fn settle_redis_recovered_requeue(
        &self,
        id: &str,
        new_attempt: u32,
        error: &str,
        immediate: bool,
    ) -> RedisRecoveredRequeue {
        let Ok(mut inner) = self.inner.write() else {
            return RedisRecoveredRequeue::Requeued;
        };
        let Some(record) = inner.records.get_mut(id) else {
            return RedisRecoveredRequeue::Requeued;
        };
        if record.attempt >= new_attempt {
            return RedisRecoveredRequeue::ReplacementStarted;
        }
        let now = self.clock.now();
        record.last_error = Some(error.to_owned());
        if immediate {
            record.status = JobAdminStatus::Enqueued;
            record.enqueued_at = Some(now);
            record.scheduled_for = None;
            record.started_at = None;
            record.finished_at = None;
            record.attempt = new_attempt;
        } else {
            record.status = JobAdminStatus::Retrying;
            record.finished_at = Some(now);
        }
        RedisRecoveredRequeue::Requeued
    }

    pub(super) fn record_failure(&self, id: &str, error: String) {
        let Ok(mut inner) = self.inner.write() else {
            return;
        };
        let Some(record) = inner.records.get_mut(id) else {
            return;
        };

        let was_active = record.status.is_active();
        record.status = JobAdminStatus::Failed;
        record.finished_at = Some(self.clock.now());
        record.last_error = Some(error);
        if was_active {
            inner.finished.push_back(id.to_owned());
        }
        prune_job_admin_history(&mut inner);
    }

    pub(super) fn record_cancelled(&self, id: &str) {
        let Ok(mut inner) = self.inner.write() else {
            return;
        };
        let Some(record) = inner.records.get_mut(id) else {
            return;
        };

        let was_active = record.status.is_active();
        record.status = JobAdminStatus::Canceled;
        record.finished_at = Some(self.clock.now());
        if was_active {
            inner.finished.push_back(id.to_owned());
        }
    }

    pub(super) fn record_deduplicated(&self, id: &str) {
        let Ok(mut inner) = self.inner.write() else {
            return;
        };
        let Some(record) = inner.records.get_mut(id) else {
            return;
        };

        let was_active = record.status.is_active();
        record.status = JobAdminStatus::Deduplicated;
        record.finished_at = Some(self.clock.now());
        if was_active {
            inner.finished.push_back(id.to_owned());
        }
        prune_job_admin_history(&mut inner);
    }

    pub(super) fn retry_payload(&self, id: &str) -> AutumnResult<(String, Value)> {
        let mut inner = self
            .inner
            .write()
            .map_err(|_| AutumnError::internal_server_error_msg("job admin store lock poisoned"))?;
        let record = inner
            .records
            .get_mut(id)
            .ok_or_else(|| AutumnError::not_found_msg(format!("job '{id}' not found")))?;
        if record.status != JobAdminStatus::Failed {
            return Err(AutumnError::bad_request_msg(
                "only failed jobs can be retried",
            ));
        }
        let retry = (record.name.clone(), record.payload.clone());
        record.status = JobAdminStatus::Retried;
        record.finished_at = Some(self.clock.now());
        drop(inner);
        Ok(retry)
    }

    fn restore_failed_retry(&self, id: &str) {
        let Ok(mut inner) = self.inner.write() else {
            return;
        };
        let Some(record) = inner.records.get_mut(id) else {
            return;
        };

        if record.status == JobAdminStatus::Retried {
            record.status = JobAdminStatus::Failed;
            record.finished_at = Some(self.clock.now());
        }
    }

    fn ensure_retryable(&self, id: &str) -> AutumnResult<()> {
        let inner = self
            .inner
            .read()
            .map_err(|_| AutumnError::internal_server_error_msg("job admin store lock poisoned"))?;
        let record = inner
            .records
            .get(id)
            .ok_or_else(|| AutumnError::not_found_msg(format!("job '{id}' not found")))?;
        let status = record.status;
        drop(inner);
        if status != JobAdminStatus::Failed {
            return Err(AutumnError::bad_request_msg(
                "only failed jobs can be retried",
            ));
        }
        Ok(())
    }

    fn discard_failed(&self, id: &str) -> AutumnResult<()> {
        let mut inner = self
            .inner
            .write()
            .map_err(|_| AutumnError::internal_server_error_msg("job admin store lock poisoned"))?;
        let record = inner
            .records
            .get_mut(id)
            .ok_or_else(|| AutumnError::not_found_msg(format!("job '{id}' not found")))?;
        if record.status != JobAdminStatus::Failed {
            return Err(AutumnError::bad_request_msg(
                "only failed jobs can be discarded",
            ));
        }
        record.status = JobAdminStatus::Discarded;
        record.finished_at = Some(self.clock.now());
        drop(inner);
        Ok(())
    }

    pub(super) fn cancel_enqueued(&self, id: &str) -> AutumnResult<()> {
        let mut inner = self
            .inner
            .write()
            .map_err(|_| AutumnError::internal_server_error_msg("job admin store lock poisoned"))?;
        let record = inner
            .records
            .get_mut(id)
            .ok_or_else(|| AutumnError::not_found_msg(format!("job '{id}' not found")))?;
        if !matches!(
            record.status,
            JobAdminStatus::Enqueued | JobAdminStatus::Scheduled
        ) {
            return Err(AutumnError::bad_request_msg(
                "only enqueued or scheduled jobs can be canceled",
            ));
        }
        record.status = JobAdminStatus::Canceled;
        record.scheduled_for = None;
        record.finished_at = Some(self.clock.now());
        inner.finished.push_back(id.to_owned());
        let canceler = inner.delay_cancelers.remove(id);
        drop(inner);
        // Fire outside the lock so the timer task can release the unique lock without
        // waiting on this write lock.
        if let Some(token) = canceler {
            token.cancel();
        }
        Ok(())
    }

    /// Register a cancellation token for a local delayed timer.  When the
    /// admin cancels a Scheduled job the token is fired so the timer exits and
    /// releases the unique lock immediately rather than holding it until due.
    ///
    /// Returns `true` when the record is already `Canceled` (the admin canceled
    /// the job in the window between `record_enqueue_due` and here); the caller
    /// must then skip the timer entirely and clean up the unique lock and gauge.
    pub(super) fn register_delay_canceler(
        &self,
        id: String,
        token: tokio_util::sync::CancellationToken,
    ) -> bool {
        if let Ok(mut inner) = self.inner.write() {
            // Canceled during an interceptor: the caller cleans up immediately instead.
            if inner
                .records
                .get(&id)
                .is_some_and(|r| r.status == JobAdminStatus::Canceled)
            {
                return true;
            }
            inner.delay_cancelers.insert(id, token);
        }
        false
    }

    pub(super) fn snapshot_sync(&self, query: &JobAdminQuery) -> JobAdminSnapshot {
        let Ok(inner) = self.inner.read() else {
            return JobAdminSnapshot::empty();
        };
        let now = self.clock.now();
        let per_page = query.per_page.clamp(1, 100);
        JobAdminSnapshot {
            enqueued: paginate_job_admin_records(
                &inner,
                JobAdminStatus::Enqueued,
                None,
                query.enqueued_page,
                per_page,
            ),
            scheduled: paginate_job_admin_records(
                &inner,
                JobAdminStatus::Scheduled,
                None,
                query.scheduled_page,
                per_page,
            ),
            running: paginate_job_admin_records(
                &inner,
                JobAdminStatus::Running,
                None,
                query.running_page,
                per_page,
            ),
            completed: paginate_job_admin_records(
                &inner,
                JobAdminStatus::Completed,
                Some(crate::time_math::saturating_ts_add(
                    now,
                    crate::time::SignedDuration::from_hours(-24),
                )),
                query.completed_page,
                per_page,
            ),
            failed: paginate_job_admin_records(
                &inner,
                JobAdminStatus::Failed,
                Some(crate::time_math::saturating_ts_add(
                    now,
                    crate::time::SignedDuration::from_hours(-168),
                )),
                query.failed_page,
                per_page,
            ),
            schedules: Vec::new(),
            bounded_history_limit: inner.history_limit,
        }
    }

    #[cfg(test)]
    pub(super) fn new_for_test(history_limit: usize) -> Self {
        Self::with_history_limit(history_limit)
    }

    #[cfg(test)]
    pub(super) fn record_enqueue_for_test(
        &self,
        name: &str,
        payload: Value,
        attempt: u32,
        max_attempts: u32,
    ) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        self.record_enqueue_due(
            id.clone(),
            name,
            DEFAULT_QUEUE,
            payload,
            attempt,
            max_attempts,
            None,
            self.clock.now(),
        );
        id
    }

    #[cfg(test)]
    pub(super) fn record_start_for_test(&self, id: &str, attempt: u32) {
        let _ = self.try_record_start(id, attempt);
        #[cfg(any(feature = "db", feature = "redis"))]
        self.note_local_claim(id, attempt);
    }

    #[cfg(test)]
    pub(super) fn record_success_for_test(&self, id: &str) {
        self.record_success(id);
    }

    #[cfg(test)]
    pub(super) fn record_failure_for_test(&self, id: &str, error: &str) {
        self.record_failure(id, error.to_owned());
    }

    #[cfg(test)]
    pub(super) fn snapshot_record_for_test(&self, id: &str) -> Option<JobAdminStoredRecord> {
        self.inner.read().ok()?.records.get(id).cloned()
    }
}

impl Default for JobAdminMemoryBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl JobAdminBackend for JobAdminMemoryBackend {
    fn snapshot(&self, query: JobAdminQuery) -> JobAdminFuture<'_, JobAdminSnapshot> {
        Box::pin(async move { Ok(self.snapshot_sync(&query)) })
    }

    fn retry(&self, id: &JobId) -> JobAdminFuture<'_, ()> {
        let id = id.as_str().to_owned();
        Box::pin(async move {
            self.ensure_retryable(&id)?;
            let client = global_job_client().ok_or_else(|| {
                AutumnError::service_unavailable_msg("job runtime is not initialized")
            })?;
            let (name, payload) = self.retry_payload(&id)?;
            let payload_for_reset = payload.clone();
            // Snapshot before the retry is visible to workers, so the reset below can
            // detect (and skip) a retry that completes before this function returns.
            let retry_snapshot =
                crate::job_tracking::capture_retry_snapshot(&payload_for_reset).await;
            match client.enqueue_with_outcome(&name, payload).await {
                Ok(EnqueueOutcome::Queued) => {
                    // The tracked record is still terminal `Failed`, where
                    // mark_running/set_progress no-op; reset it to `Pending`.
                    crate::job_tracking::apply_retry_reset(&payload_for_reset, retry_snapshot)
                        .await;
                    Ok(())
                }
                Ok(EnqueueOutcome::Deduplicated) => {
                    // An equivalent unique job holds the key. Report the same conflict
                    // the durable backends do.
                    self.restore_failed_retry(&id);
                    Err(AutumnError::bad_request_msg(
                        "an equivalent unique job is already pending or running; \
                         retry after it settles",
                    ))
                }
                Ok(EnqueueOutcome::Skipped) => {
                    // An interceptor declined the retry, so it will never run.
                    self.restore_failed_retry(&id);
                    Err(AutumnError::bad_request_msg(
                        "the retry was intercepted and not delivered to the queue",
                    ))
                }
                Err(error) => {
                    self.restore_failed_retry(&id);
                    Err(error)
                }
            }
        })
    }

    fn discard(&self, id: &JobId) -> JobAdminFuture<'_, ()> {
        let id = id.as_str().to_owned();
        Box::pin(async move { self.discard_failed(&id) })
    }

    fn cancel(&self, id: &JobId) -> JobAdminFuture<'_, ()> {
        let id = id.as_str().to_owned();
        Box::pin(async move { self.cancel_enqueued(&id) })
    }
}

pub(super) fn format_job_admin_time(time: Timestamp) -> String {
    crate::time::compat::rfc3339_opts(time, crate::time::compat::Digits::Secs, true)
}

/// Evict the oldest finished records until the store is back within its
/// history limit. Active records are never evicted, so a backlog larger than
/// the limit keeps every active record and no finished one. Each call costs
/// one queue pop per record evicted, whatever the size of the backlog.
pub(super) fn prune_job_admin_history(inner: &mut JobAdminMemoryInner) {
    while inner.records.len() > inner.history_limit {
        let Some(id) = inner.finished.pop_front() else {
            break;
        };
        if inner
            .records
            .get(&id)
            .is_some_and(|record| !record.status.is_active())
        {
            inner.records.remove(&id);
        }
    }
}

pub(super) fn paginate_job_admin_records(
    inner: &JobAdminMemoryInner,
    status: JobAdminStatus,
    since: Option<Timestamp>,
    page: u64,
    per_page: u64,
) -> JobAdminPage {
    let page = page.max(1);
    let mut records: Vec<_> = inner
        .records
        .values()
        .filter(|record| {
            record.status == status
                && since.is_none_or(|cutoff| {
                    record
                        .finished_at
                        .or(record.started_at)
                        .or(record.enqueued_at)
                        .is_some_and(|time| time >= cutoff)
                })
        })
        .cloned()
        .collect();
    records.sort_by_key(JobAdminStoredRecord::sort_time);
    records.reverse();

    let total = records.len() as u64;
    let start =
        usize::try_from(page.saturating_sub(1).saturating_mul(per_page)).unwrap_or(usize::MAX);
    let take = usize::try_from(per_page).unwrap_or(usize::MAX);
    let page_records = records
        .into_iter()
        .skip(start)
        .take(take)
        .map(|record| record.to_public())
        .collect();

    JobAdminPage::new(page_records, total, page, per_page)
}

/// Append a canonical (sorted-key) JSON encoding of `value` to `out`.
///
/// `serde_json::to_string` is already deterministic for a given `Value`, but
/// two semantically-equal payloads can carry different key orders (e.g. when
/// built manually vs. via struct serialization). Sorting object keys makes the
/// derived unique key stable across producers and app instances.
pub(super) fn write_canonical_json(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            out.push('{');
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for (index, key) in keys.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).unwrap_or_default());
                out.push(':');
                write_canonical_json(&map[*key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical_json(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// FNV-1a 64-bit hash: deterministic across processes, releases, and replicas,
/// unlike `std::hash::DefaultHasher` whose output is not a stability guarantee.
pub(super) fn fnv1a_64(input: &str) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET_BASIS;
    for byte in input.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

/// Whether `attempt` is a job's last allowed attempt.
///
/// The single comparison every backend's retry-vs-terminal decision is built
/// on: shared so the `final_attempt` flag computed before execution (which
/// decides whether a tracked job's status settles to `failed` or stays
/// `running`) can never silently drift from that same backend's own
/// post-execution retry/dead-letter decision.
pub(super) fn is_final_attempt<T: PartialOrd>(attempt: &T, max_attempts: &T) -> bool {
    attempt >= max_attempts
}

/// Derive the uniqueness key for a job payload.
///
/// With `unique_by` fields configured the key concatenates the canonical JSON
/// of each selected field (missing fields read as `null`); otherwise it is a
/// stable hash of the full canonicalized payload.
pub(super) fn job_unique_key(uniqueness: &JobUniqueness, payload: &Value) -> String {
    let (_, payload) = crate::job_tracking::split_tracked_payload(payload);
    let (_, payload) = crate::payload_version::split_version(payload);
    if uniqueness.by.is_empty() {
        let mut canonical = String::new();
        write_canonical_json(payload, &mut canonical);
        return format!("args:{:016x}", fnv1a_64(&canonical));
    }
    let mut key = String::new();
    for (index, field) in uniqueness.by.iter().enumerate() {
        if index > 0 {
            key.push('\u{1f}');
        }
        key.push_str(field);
        key.push('=');
        let value = payload.get(field).unwrap_or(&Value::Null);
        write_canonical_json(value, &mut key);
    }
    key
}

/// Resolve the concurrency scope value for a job payload.
///
/// Returns `None` when the limit is unscoped (one shared slot pool per job
/// type). A configured-but-missing field reads as canonical `null` so all
/// payloads lacking the field share one scope.
pub(super) fn job_concurrency_scope(
    concurrency: &JobConcurrency,
    payload: &Value,
) -> Option<String> {
    let (_, payload) = crate::job_tracking::split_tracked_payload(payload);
    let (_, payload) = crate::payload_version::split_version(payload);
    concurrency.key.as_ref().map(|field| {
        let mut scope = String::new();
        write_canonical_json(payload.get(field).unwrap_or(&Value::Null), &mut scope);
        scope
    })
}

pub(super) fn job_payload_identity(
    payload: &Value,
) -> (Option<crate::auth::PrincipalId>, Option<String>) {
    let (_, payload) = crate::job_tracking::split_tracked_payload(payload);
    let (_, payload) = crate::payload_version::split_version(payload);
    let principal = first_payload_string(payload, &["principal_id", "principal", "user_id"])
        .map(crate::auth::PrincipalId::new);
    let correlation = first_payload_string(payload, &["correlation_id", "request_id"]);
    (principal, correlation)
}

pub(super) fn first_payload_string(payload: &Value, keys: &[&str]) -> Option<String> {
    let object = payload.as_object()?;
    for key in keys {
        let Some(value) = object.get(*key) else {
            continue;
        };
        if let Some(raw) = value.as_str() {
            if !raw.is_empty() {
                return Some(raw.to_owned());
            }
        } else if value.is_number() || value.is_boolean() {
            return Some(value.to_string());
        }
    }
    None
}

pub(super) fn default_job_admin_backend_for_state(state: &AppState) -> JobAdminMemoryBackend {
    let backend = JobAdminMemoryBackend::new().with_clock(state.clock_arc());
    if job_admin_backend(state).is_none() {
        state.insert_extension(JobAdminBackendEntry(Arc::new(backend.clone())));
    }
    backend
}
