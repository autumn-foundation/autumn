//! Runtime start and the in-process local backend.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, RwLock};

use serde_json::Value;

use crate::{AppState, AutumnError, AutumnResult};

use super::admin::{
    JobAdminMemoryBackend, JobAdminStartDecision, default_job_admin_backend_for_state,
    is_final_attempt, job_concurrency_scope, job_unique_key,
};
use super::enqueue::{install_job_client, job_client_entropy};
use super::execution::{ExecutionBounds, JobClient, JobExecutionOutcome, QueuedJob};
#[cfg(feature = "telemetry-otlp")]
use super::handler::restore_job_trace_context;
use super::handler::{build_job_consumer_span, run_job_handler};
use super::info::{JobInfo, JobUniqueness, JobUniquenessWindow};
#[cfg(feature = "db")]
use super::pg_runtime::start_postgres_runtime;
use super::pg_runtime::{build_per_job_settings, validate_unique_job_names};
use super::queues::{
    QueueLimits, QueueSchedule, QueueSlots, normalize_queue_name, normalized_queue_name,
};
#[cfg(feature = "redis")]
use super::redis_worker::start_redis_runtime;
#[cfg(feature = "sqlite")]
use super::sqlite;
use super::tenant_lanes;

/// Starts the background job execution runtime.
///
/// This initializes the configured job worker backend (local, redis, or postgres)
/// and launches background worker tasks that run until the shutdown cancellation token is triggered.
///
/// # Errors
///
/// Returns an error if:
/// - There are duplicate job names registered in the workspace
/// - Redis or Postgres connection/initialization fails (if those backends are selected)
pub fn start_runtime(
    jobs: Vec<JobInfo>,
    state: &AppState,
    shutdown: &tokio_util::sync::CancellationToken,
    config: &crate::config::JobConfig,
    run_workers: bool,
) -> AutumnResult<()> {
    let jobs = apply_default_timeout(jobs, config.default_timeout_ms);
    validate_unique_job_names(&jobs).map_err(|error| {
        AutumnError::internal_server_error(std::io::Error::other(format!(
            "invalid jobs configuration: {error}"
        )))
    })?;

    crate::job_tracking::ensure_tracking_store_installed_from_config(state, config);
    if config.max_backoff_ms == 0 {
        tracing::warn!("jobs.max_backoff_ms = 0: every job retry is due at once, with no backoff");
    }
    state.insert_extension(JobMaxBackoff(config.max_backoff_ms));
    if config.tenants != crate::config::JobTenantsConfig::default() && config.backend != "local" {
        tracing::warn!(
            backend = %config.backend,
            "[jobs.tenants] applies to the local backend only; it has no effect here"
        );
    }

    match config.backend.as_str() {
        "local" => {
            start_local_runtime_inner(
                jobs,
                state,
                shutdown,
                config.workers,
                config.max_attempts,
                config.initial_backoff_ms,
                &config.queues,
                &config.pin,
                &config.tenants,
                run_workers,
            );
            Ok(())
        }
        "postgres" => {
            #[cfg(feature = "db")]
            {
                start_postgres_runtime(jobs, state, shutdown, config, run_workers)
            }
            #[cfg(not(feature = "db"))]
            {
                let _ = (jobs, state, shutdown, config, run_workers);
                Err(AutumnError::internal_server_error(std::io::Error::other(
                    "jobs.backend=postgres requested but db feature is disabled",
                )))
            }
        }
        "sqlite" => {
            #[cfg(feature = "sqlite")]
            {
                sqlite::start_runtime(jobs, state, shutdown, config, run_workers)
            }
            #[cfg(not(feature = "sqlite"))]
            {
                let _ = (jobs, state, shutdown, config, run_workers);
                Err(AutumnError::internal_server_error(std::io::Error::other(
                    "jobs.backend=sqlite requires a build of autumn-web compiled with \
                     --features sqlite; on Postgres use jobs.backend=postgres",
                )))
            }
        }
        "redis" => {
            #[cfg(feature = "redis")]
            {
                start_redis_runtime(jobs, state, shutdown, config, run_workers)
            }
            #[cfg(not(feature = "redis"))]
            {
                let _ = jobs;
                let _ = state;
                let _ = shutdown;
                let _ = config;
                let _ = run_workers;
                Err(AutumnError::internal_server_error(std::io::Error::other(
                    "jobs.backend=redis requested but redis feature is disabled",
                )))
            }
        }
        other => {
            tracing::warn!(backend = %other, "unknown jobs backend; falling back to local backend");
            start_local_runtime_inner(
                jobs,
                state,
                shutdown,
                config.workers,
                config.max_attempts,
                config.initial_backoff_ms,
                &config.queues,
                &config.pin,
                &config.tenants,
                run_workers,
            );
            Ok(())
        }
    }
}

/// Give each job with no `#[job(timeout)]` the `jobs.default_timeout_ms`
/// limit. `0` means no limit.
pub(super) fn apply_default_timeout(
    mut jobs: Vec<JobInfo>,
    default_timeout_ms: u64,
) -> Vec<JobInfo> {
    if default_timeout_ms > 0 {
        for job in &mut jobs {
            job.timeout
                .get_or_insert_with(|| std::time::Duration::from_millis(default_timeout_ms));
        }
    }
    jobs
}

/// Process-local uniqueness holds and concurrency slots for the local backend.
///
/// The local backend is in-process and non-durable, so a plain mutex-guarded
/// map is sufficient: a crashed process loses the queue itself along with any
/// held keys, which means a dead worker can never deadlock a key beyond the
/// process lifetime.
pub struct LocalJobCoordination {
    inner: std::sync::Mutex<LocalJobCoordinationInner>,
    /// Injected clock backing unique-hold TTL expiry.
    ///
    /// Read inside the mutex critical section (so the `Arc` deref is free) and
    /// only when a `unique_for` window is configured. Under a `#[sim_test]` this
    /// makes a uniqueness window expire when `Sim::advance` crosses it rather
    /// than when the real machine clock does.
    clock: Arc<dyn crate::time::ClockSource>,
}

impl Default for LocalJobCoordination {
    /// Coordination on the real system clock — the behaviour before the clock
    /// became injectable. The runtime installs the app's clock via
    /// [`with_clock`](LocalJobCoordination::with_clock).
    fn default() -> Self {
        Self {
            inner: std::sync::Mutex::default(),
            clock: Arc::new(crate::time::SystemClock),
        }
    }
}

#[derive(Default)]
pub(super) struct LocalJobCoordinationInner {
    // These maps are keyed by unique keys and concurrency groups built from
    // job payload fields, which can come from request data, so they keep
    // std's DoS-resistant hasher. The other job maps are keyed by job names,
    // queue names and framework-generated ids, and use foldhash.
    unique_holds: HashMap<String, LocalUniqueHold>,
    running_slots: HashMap<String, u32>,
    waiting: HashMap<String, VecDeque<QueuedJob>>,
    /// Deferrable jobs that wait for the cost signal to fall (issue #1720).
    deferred: Vec<QueuedJob>,
    /// `true` while one task checks `deferred`.
    deferred_waiter: bool,
}

pub(super) struct LocalUniqueHold {
    job_id: String,
    expires_at: Option<crate::time::MonotonicInstant>,
}

pub(super) fn local_unique_hold_key(name: &str, unique_key: &str) -> String {
    format!("{name}\u{1f}{unique_key}")
}

pub(super) fn local_concurrency_group(name: &str, scope: Option<&str>) -> String {
    scope.map_or_else(|| name.to_string(), |scope| format!("{name}\u{1f}{scope}"))
}

pub(super) enum LocalSlotDecision {
    Acquired(QueuedJob),
    Parked,
}

impl LocalJobCoordination {
    /// Keep `job` until the cost signal falls. Return `true` when no task
    /// checks the deferred jobs yet, so the caller must start one.
    pub(super) fn defer(&self, job: QueuedJob) -> bool {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.deferred.push(job);
        let running = std::mem::replace(&mut inner.deferred_waiter, true);
        drop(inner);
        !running
    }

    /// Take the deferred jobs that may go back on the queue. Return `false` as
    /// the second value when no job is left; the checking task then stops.
    pub(super) fn take_deferred(
        &self,
        ready: impl Fn(&QueuedJob) -> bool,
    ) -> (Vec<QueuedJob>, bool) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (go, stay): (Vec<_>, Vec<_>) = std::mem::take(&mut inner.deferred)
            .into_iter()
            .partition(|job| ready(job));
        let more = !stay.is_empty();
        inner.deferred = stay;
        inner.deferred_waiter = more;
        drop(inner);
        (go, more)
    }

    /// Coordination reading TTL expiry from `clock` (the app's injected clock).
    pub(super) fn with_clock(clock: Arc<dyn crate::time::ClockSource>) -> Self {
        Self {
            inner: std::sync::Mutex::default(),
            clock,
        }
    }

    /// Try to hold the unique key for `job_id`; `false` means an equivalent
    /// job already holds it (the enqueue should coalesce).
    pub(super) fn try_acquire_unique(
        &self,
        name: &str,
        unique_key: &str,
        job_id: &str,
        window: JobUniquenessWindow,
    ) -> bool {
        let Ok(mut inner) = self.inner.lock() else {
            return true;
        };
        let key = local_unique_hold_key(name, unique_key);
        let now = self.clock.monotonic();
        if let Some(hold) = inner.unique_holds.get(&key) {
            let expired = hold.expires_at.is_some_and(|expires_at| expires_at <= now);
            if !expired {
                return false;
            }
        }
        let expires_at = match window {
            // `unique_for` is app-supplied and `Instant + Duration` panics on overflow;
            // saturating makes an absurd window hold effectively forever.
            JobUniquenessWindow::TtlMs(ms) => {
                Some(now.saturating_add(std::time::Duration::from_millis(ms)))
            }
            JobUniquenessWindow::Pending | JobUniquenessWindow::Running => None,
        };
        inner.unique_holds.insert(
            key,
            LocalUniqueHold {
                job_id: job_id.to_owned(),
                expires_at,
            },
        );
        true
    }

    /// Release the unique key if `job_id` is still the holder.
    ///
    /// TTL-window holds are intentionally never released here; they expire by
    /// time so a burst keeps coalescing even after the job completed.
    pub(super) fn release_unique(&self, name: &str, unique_key: &str, job_id: &str) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let key = local_unique_hold_key(name, unique_key);
        let holder_matches = inner
            .unique_holds
            .get(&key)
            .is_some_and(|hold| hold.job_id == job_id && hold.expires_at.is_none());
        if holder_matches {
            inner.unique_holds.remove(&key);
        }
    }

    /// Acquire a concurrency slot for `group`, or park the job until one
    /// frees up. Parked jobs are resumed by [`Self::release_slot`].
    fn acquire_slot_or_park(&self, group: &str, limit: u32, job: QueuedJob) -> LocalSlotDecision {
        let Ok(mut inner) = self.inner.lock() else {
            return LocalSlotDecision::Acquired(job);
        };
        let running = inner.running_slots.get(group).copied().unwrap_or(0);
        if running >= limit {
            inner
                .waiting
                .entry(group.to_string())
                .or_default()
                .push_back(job);
            return LocalSlotDecision::Parked;
        }
        let slot = inner.running_slots.entry(group.to_string()).or_insert(0);
        *slot = slot.saturating_add(1);
        LocalSlotDecision::Acquired(job)
    }

    /// Free one slot for `group` and hand back the next parked job, if any.
    fn release_slot(&self, group: &str) -> Option<QueuedJob> {
        let Ok(mut inner) = self.inner.lock() else {
            return None;
        };
        if let Some(count) = inner.running_slots.get_mut(group) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                inner.running_slots.remove(group);
            }
        }
        let next = inner
            .waiting
            .get_mut(group)
            .and_then(std::collections::VecDeque::pop_front);
        if inner.waiting.get(group).is_some_and(VecDeque::is_empty) {
            inner.waiting.remove(group);
        }
        next
    }
}

/// Combined/worker-role local startup used by the in-crate test suites, which
/// always run workers. The role-aware [`start_local_runtime_inner`] carries the
/// `run_workers` gate for the production dispatch.
#[cfg(test)]
pub fn start_local_runtime(
    jobs: Vec<JobInfo>,
    state: &AppState,
    shutdown: &tokio_util::sync::CancellationToken,
    workers: usize,
    default_max_attempts: u32,
    default_initial_backoff_ms: u64,
    queues_config: &crate::config::JobQueuesConfig,
) {
    start_local_runtime_inner(
        jobs,
        state,
        shutdown,
        workers,
        default_max_attempts,
        default_initial_backoff_ms,
        queues_config,
        &[],
        &crate::config::JobTenantsConfig::default(),
        true,
    );
}

/// Local-backend startup with explicit worker gating.
///
/// `run_workers == false` (web role) installs the enqueue client but spawns no
/// ingress/worker tasks, so `Jobs::enqueue` still works while zero `#[job]`
/// loops run. The in-process `local` backend is non-durable, so a split role on
/// it, or a `combined` preset with no job workers, is rejected earlier at
/// startup; this path only sees `run_workers == false` via direct calls in
/// tests.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn start_local_runtime_inner(
    jobs: Vec<JobInfo>,
    state: &AppState,
    shutdown: &tokio_util::sync::CancellationToken,
    workers: usize,
    default_max_attempts: u32,
    default_initial_backoff_ms: u64,
    queues_config: &crate::config::JobQueuesConfig,
    pin: &[String],
    tenants: &crate::config::JobTenantsConfig,
    run_workers: bool,
) {
    let job_admin = default_job_admin_backend_for_state(state);
    let per_job_settings = build_per_job_settings(&jobs);
    let jobs_by_name: Arc<RwLock<HashMap<String, JobInfo>>> = Arc::new(RwLock::new(
        jobs.into_iter().map(|j| (j.name.clone(), j)).collect(),
    ));

    {
        let guard = jobs_by_name
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for job in guard.values() {
            state
                .job_registry
                .register_on_queue(&job.name, &normalize_queue_name(&job.queue));
        }
    }

    // The web role enqueues but drains nothing, so it skips the `max(1)` floor.
    let worker_count = if run_workers { workers.max(1) } else { 0 };
    let (tx, mut rx) = tokio::sync::mpsc::channel::<QueuedJob>(1024);
    let coordination = Arc::new(LocalJobCoordination::with_clock(state.clock_arc()));

    // A queue declared on a job but missing from `[jobs] queues` still drains, at lowest
    // priority.
    let declared_queues = collect_declared_queues(&jobs_by_name);
    let (mut schedule, unconfigured) = QueueSchedule::effective(queues_config, &declared_queues);
    for queue in &unconfigured {
        tracing::warn!(
            queue = %queue,
            "job declares queue '{queue}' which is not in [jobs] queues; draining it at \
             lowest priority. Add it to the configured queue list to control its priority.",
        );
    }
    // Queue pinning (#1623): drain only the pinned subset.
    let uncovered = schedule.retain_pinned(pin);
    if should_warn_pin_coverage(run_workers, pin) {
        warn_pinned_uncovered_queues(
            &uncovered,
            pin,
            schedule.names().is_empty(),
            &background_task_queues(state),
        );
    }
    let pin_active = !pin.is_empty();
    // Keep only limits for queues this process drains, so reservations for queues other
    // replicas serve do not consume this process's shared slots (#1623).
    let mut limits = QueueLimits::from_config(queues_config);
    limits.retain_queues(&schedule.names());
    let slots = QueueSlots::new(worker_count, limits);
    // Tenant isolation (#3072): fair order, per-tenant slots, lanes.
    let isolation = tenant_lanes::TenantJobIsolation::from_config(tenants, worker_count);
    let buffer = Arc::new(if isolation.is_some() {
        LocalQueueBuffer::with_tenant_fairness()
    } else {
        LocalQueueBuffer::new()
    });

    let client = JobClient {
        local_sender: Some(tx.clone()),
        local_coordination: Some(Arc::clone(&coordination)),
        #[cfg(feature = "redis")]
        redis: None,
        #[cfg(feature = "postgres")]
        pg_pool: None,
        #[cfg(feature = "sqlite")]
        sqlite: None,
        registry: state.job_registry.clone(),
        job_admin: job_admin.clone(),
        default_max_attempts,
        default_initial_backoff_ms,
        per_job_settings,
        interceptor: state
            .extension::<Arc<dyn crate::interceptor::JobInterceptor>>()
            .map(|arc| (*arc).clone()),
        entropy: job_client_entropy(state),
        clock: state.clock_arc(),
        resilience_config: state
            .extension::<crate::config::AutumnConfig>()
            .map(|c| Arc::new(c.resilience.clone())),
        #[cfg(feature = "postgres")]
        shard_local: false,
    };
    install_job_client(state, client);

    // Ingress: route each job (retries and unparked jobs included) into its queue in the
    // shared buffer. The web role has no workers to drain it, so it skips this.
    if run_workers {
        let buffer = Arc::clone(&buffer);
        let shutdown = shutdown.clone();
        crate::sim::spawn_app_task(state, async move {
            loop {
                tokio::select! {
                    // Fixed branch order, so a sim replays it (#3067).
                    biased;
                    () = shutdown.cancelled() => break,
                    maybe = rx.recv() => {
                        match maybe {
                            Some(job) => buffer.push(job),
                            None => break,
                        }
                    }
                }
            }
        });
    }

    for worker_index in 0..worker_count {
        let state = state.clone();
        let tx = tx.clone();
        let job_admin = job_admin.clone();
        let jobs_by_name = Arc::clone(&jobs_by_name);
        let buffer = Arc::clone(&buffer);
        let shutdown = shutdown.clone();
        let coordination = Arc::clone(&coordination);
        let slots = Arc::clone(&slots);
        let mut cursor = schedule.cursor();
        let isolation = isolation.clone();

        crate::sim::spawn_app_task(&state.clone(), async move {
            let lane = isolation
                .as_ref()
                .and_then(|isolation| isolation.lane_of_worker(worker_index));
            loop {
                // Register interest before checking so an enqueue that lands
                // between the pop attempt and the await is never lost.
                let notified = buffer.notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if let Some(isolation) = &isolation {
                    // Tenant isolation (#3072): the same slot rules, plus a
                    // tenant permit and a lane check on each pop.
                    let mut candidates: Vec<String> = cursor.next_order().to_vec();
                    if !pin_active {
                        for queue in buffer.fair_queue_names() {
                            if !candidates.contains(&queue) {
                                candidates.push(queue);
                            }
                        }
                    }
                    let mut ran = false;
                    for queue in &candidates {
                        let reserved = if slots.is_active() {
                            match slots.try_reserve(queue) {
                                Some(guard) => Some(guard),
                                None => continue,
                            }
                        } else {
                            None
                        };
                        let Some((job, permit)) = buffer.try_pop_fair(queue, isolation, lane)
                        else {
                            continue;
                        };
                        let slot = reserved.unwrap_or_else(|| slots.acquire(queue));
                        execute_local_job(
                            job,
                            &jobs_by_name,
                            &tx,
                            &state,
                            &job_admin,
                            &coordination,
                        )
                        .await;
                        drop(slot);
                        drop(permit);
                        // A freed tenant slot can admit a job that another
                        // worker skipped. That worker can be on any lane.
                        buffer.notify.notify_waiters();
                        ran = true;
                        break;
                    }
                    if ran {
                        continue;
                    }
                } else if slots.is_active() {
                    // Reserve under the running-count lock before popping, so two workers
                    // cannot both pass the cap check and both pop (#1623).
                    let order = cursor.next_order();
                    let mut ran = false;
                    for queue in order.iter() {
                        let Some(guard) = slots.try_reserve(queue) else {
                            continue;
                        };
                        if let Some(job) = buffer.try_pop_from(queue) {
                            execute_local_job(
                                job,
                                &jobs_by_name,
                                &tx,
                                &state,
                                &job_admin,
                                &coordination,
                            )
                            .await;
                            drop(guard);
                            ran = true;
                            break;
                        }
                        drop(guard);
                    }
                    if ran {
                        continue;
                    }
                } else {
                    // No caps or reservations: one multi-queue pop over the (pinned) order.
                    let next = cursor.next_order();
                    let order = slots.claimable_borrowed(&next);
                    // With a pin, bound the never-strand sweep to this order.
                    let allowed = pin_active.then_some(&*order);
                    if let Some(job) = buffer.try_pop(&order, allowed) {
                        let _slot = slots.acquire(normalized_queue_name(&job.queue));
                        execute_local_job(
                            job,
                            &jobs_by_name,
                            &tx,
                            &state,
                            &job_admin,
                            &coordination,
                        )
                        .await;
                        continue;
                    }
                }
                tokio::select! {
                    // Fixed branch order, so a sim replays it (#3067).
                    biased;
                    () = shutdown.cancelled() => break,
                    () = notified => {}
                }
            }
        });
    }
}

/// Whether this process should evaluate queue-pin coverage and emit the AC6
/// startup diagnostic (issue #1623). Only worker/combined roles
/// (`run_workers == true`) claim queues, so a web replica (`run_workers ==
/// false`) runs zero workers and intentionally covers nothing — it must never
/// warn about queues it will not drain. An empty `pin` restricts nothing, so
/// there is likewise no coverage gap to report. Mirrors the doctor web-role
/// skip; since doctor queue-coverage is informational-only, this runtime guard
/// is the authoritative AC6 check.
pub(super) const fn should_warn_pin_coverage(run_workers: bool, pin: &[String]) -> bool {
    run_workers && !pin.is_empty()
}

/// Startup zero-coverage guard for queue pinning (issue #1623, AC6). Emits a
/// loud diagnostic when `jobs.pin` leaves configured/declared queues without a
/// worker in this process, or matches nothing at all. No-op when `pin` is empty.
///
/// `task_queues` holds the queues of background tasks (#3545). A pin that
/// names one of them matches work: the task drains it.
pub(super) fn warn_pinned_uncovered_queues(
    uncovered: &[String],
    pin: &[String],
    schedule_empty: bool,
    task_queues: &[String],
) {
    if pin.is_empty() {
        return;
    }
    if pin_matches_no_work(pin, schedule_empty, task_queues) {
        tracing::error!(
            pin = ?pin,
            "jobs.pin {pin:?} matches none of the configured or declared job queues; \
             this worker process will claim no jobs at all. Fix jobs.pin or the queue config.",
        );
    }
    if !uncovered.is_empty() {
        tracing::warn!(
            uncovered = ?uncovered,
            pin = ?pin,
            "jobs.pin leaves job queue(s) {uncovered:?} with no worker coverage in this \
             process; jobs enqueued to them will accumulate unless another worker process \
             (unpinned, or pinned to those queues) drains them.",
        );
    }
}

/// Whether `pin` matches no job queue and no background task queue.
pub(super) fn pin_matches_no_work(
    pin: &[String],
    schedule_empty: bool,
    task_queues: &[String],
) -> bool {
    schedule_empty
        && !pin
            .iter()
            .any(|p| task_queues.contains(&normalize_queue_name(p)))
}

/// The queues of the background tasks of the app behind `state` (#3545).
pub fn background_task_queues(state: &AppState) -> Vec<String> {
    state
        .extension::<crate::background::BackgroundQueues>()
        .map(|queues| queues.0.clone())
        .unwrap_or_default()
}

/// Distinct queue names declared by the given jobs, in first-seen order.
///
/// The single source of the job-declared queue set: both the runtime drain-plan
/// path (via [`collect_declared_queues`], over the `Arc<RwLock<…>>` registry) and
/// the `autumn jobs manifest` emitter (via [`effective_drained_queues_from_jobs`],
/// over the builder's `Vec<JobInfo>`) funnel through here, so the emitted manifest
/// can never drift from what the runtime actually drains.
pub(super) fn collect_declared_queues_from_jobs<'a>(
    jobs: impl IntoIterator<Item = &'a JobInfo>,
) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut queues = Vec::new();
    for job in jobs {
        let name = normalize_queue_name(&job.queue);
        if seen.insert(name.clone()) {
            queues.push(name);
        }
    }
    queues
}

/// Distinct queue names declared by the registered jobs.
pub(super) fn collect_declared_queues(
    jobs_by_name: &Arc<RwLock<HashMap<String, JobInfo>>>,
) -> Vec<String> {
    let guard = jobs_by_name
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    collect_declared_queues_from_jobs(guard.values())
}

/// The full set of queue names the running app actually drains: the configured
/// `[jobs.queues]` plus every `#[job(queue = "…")]`-declared queue the runtime
/// appends to the effective schedule at lowest priority (#1756).
///
/// This is the ground-truth "must be drained" set that a fleet manifest emits so
/// a topology-aware `autumn doctor --strict` coverage check sees exactly what the
/// runtime drains — never a stale config-only view that false-positives on
/// job-declared queues. It runs the same [`QueueSchedule::effective`] union the
/// runtime boot path runs, over the builder's raw `Vec<JobInfo>` (the emit path
/// holds the job slice, not the runtime's `Arc<RwLock<…>>` registry), so the
/// emitted manifest can never drift from the real drain plan.
///
/// Exposed through the `autumn jobs manifest` subcommand, which runs the app
/// under `AUTUMN_DUMP_JOBS=1` and writes these names to the manifest path doctor
/// consumes (via [`render_jobs_manifest`]); an app can also declare them inline
/// under `[jobs.fleet]`.
///
/// `extra` holds the queues of background tasks (#3545). They follow the job
/// queues.
pub(super) fn effective_drained_queues_from_jobs(
    cfg: &crate::config::JobQueuesConfig,
    jobs: &[JobInfo],
    extra: &[String],
) -> Vec<String> {
    let mut declared = collect_declared_queues_from_jobs(jobs);
    for queue in extra {
        let queue = normalize_queue_name(queue);
        if !declared.contains(&queue) {
            declared.push(queue);
        }
    }
    QueueSchedule::effective(cfg, &declared).0.names()
}

/// Serialize the ground-truth drained-queue set (#1756) as the TOML manifest
/// `autumn doctor` consumes: a single top-level `queues = [...]` array, ordered
/// highest priority first exactly as the runtime drains. Emitted to stdout by
/// `AUTUMN_DUMP_JOBS=1` and read back by doctor's `resolve_declared_queues`.
///
/// `background_queues` holds the queues of background tasks (#3545), so the
/// `autumn doctor` coverage check includes them.
#[allow(
    clippy::expect_used,
    reason = "infallible: manifest is a plain string array; TOML serialization cannot fail"
)]
pub fn render_jobs_manifest(
    cfg: &crate::config::JobQueuesConfig,
    jobs: &[JobInfo],
    background_queues: &[String],
) -> String {
    #[derive(serde::Serialize)]
    struct JobsManifest {
        queues: Vec<String>,
    }
    let manifest = JobsManifest {
        queues: effective_drained_queues_from_jobs(cfg, jobs, background_queues),
    };
    toml::to_string(&manifest)
        .expect("jobs manifest is a plain string array; serialization is infallible")
}

pub(super) const LOCAL_QUEUE_WARN_THRESHOLD: usize = 10_000;

/// Shared, priority-ordered job buffer for the in-process backend.
///
/// Jobs are bucketed per named queue; workers pop the highest-priority
/// non-empty queue according to their [`QueueCursor`]. A fallback sweep ensures
/// a job whose queue is somehow outside the drain order is never stranded.
pub(super) struct LocalQueueBuffer {
    pub(super) inner:
        std::sync::Mutex<HashMap<String, VecDeque<QueuedJob>, foldhash::fast::RandomState>>,
    /// With `[jobs.tenants]` (#3072): each queue served round-robin by
    /// tenant, in place of `inner`.
    pub(super) fair: Option<
        std::sync::Mutex<
            HashMap<String, tenant_lanes::FairBucket<QueuedJob>, foldhash::fast::RandomState>,
        >,
    >,
    notify: tokio::sync::Notify,
}

impl LocalQueueBuffer {
    pub(super) fn new() -> Self {
        Self {
            inner: std::sync::Mutex::new(HashMap::default()),
            fair: None,
            notify: tokio::sync::Notify::new(),
        }
    }

    /// A buffer that serves each queue round-robin by tenant (#3072).
    pub(super) fn with_tenant_fairness() -> Self {
        Self {
            fair: Some(std::sync::Mutex::new(HashMap::default())),
            ..Self::new()
        }
    }

    #[allow(clippy::significant_drop_tightening)]
    pub(super) fn push(&self, job: QueuedJob) {
        if let Some(fair) = &self.fair {
            {
                let mut map = fair
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                // Probe by borrow: an owned key is only built for a new bucket.
                let queue = normalized_queue_name(&job.queue);
                #[allow(clippy::option_if_let_else)] // the else branch re-borrows the map mutably
                let bucket = match map.get_mut(queue) {
                    Some(bucket) => bucket,
                    None => map
                        .entry(queue.to_owned())
                        .or_insert_with(tenant_lanes::FairBucket::new),
                };
                if bucket.len() == LOCAL_QUEUE_WARN_THRESHOLD {
                    tracing::warn!(
                        queue = %job.queue,
                        threshold = LOCAL_QUEUE_WARN_THRESHOLD,
                        "local job queue has grown past the warning threshold; \
                         memory use is unbounded — consider reducing enqueue rate or \
                         switching to the Redis or Postgres backend"
                    );
                }
                bucket.push(job.tenant.clone(), job);
            }
            // Wake every idle worker: a single woken worker can be on a lane
            // that does not serve this tenant.
            self.notify.notify_waiters();
            return;
        }
        {
            let mut map = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // Probe by borrow: the queue's bucket exists after its first job.
            let queue = normalized_queue_name(&job.queue);
            #[allow(clippy::option_if_let_else)] // the else branch re-borrows the map mutably
            let bucket = match map.get_mut(queue) {
                Some(bucket) => bucket,
                None => map.entry(queue.to_owned()).or_default(),
            };
            if bucket.len() == LOCAL_QUEUE_WARN_THRESHOLD {
                tracing::warn!(
                    queue = %job.queue,
                    threshold = LOCAL_QUEUE_WARN_THRESHOLD,
                    "local job queue has grown past the warning threshold; \
                     memory use is unbounded — consider reducing enqueue rate or \
                     switching to the Redis or Postgres backend"
                );
            }
            bucket.push_back(job);
        }
        self.notify.notify_one();
    }

    /// Pop the highest-priority ready job. `order` is this iteration's queue
    /// attempt order. When `allowed` is `Some`, the never-strand fallback sweep
    /// is restricted to that set so a pinned or capped worker never drains a
    /// queue outside its allocation (issue #1623); `None` preserves the
    /// original "drain anything rather than strand work" behavior (AC4).
    #[allow(clippy::significant_drop_tightening)]
    pub(super) fn try_pop(
        &self,
        order: &[String],
        allowed: Option<&[String]>,
    ) -> Option<QueuedJob> {
        let mut map = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for name in order {
            if let Some(job) = map.get_mut(name).and_then(VecDeque::pop_front) {
                return Some(job);
            }
        }
        // Never strand work: drain any queue outside the configured order,
        // subject to the pin/cap allow-set when one is in effect.
        for (name, queue) in map.iter_mut() {
            // A linear scan of the borrowed order: a handful of queues, so it
            // beats hashing, and nothing is copied into a set per iteration.
            if allowed.is_some_and(|set| !set.contains(name)) {
                continue;
            }
            if let Some(job) = queue.pop_front() {
                return Some(job);
            }
        }
        None
    }

    /// Pop the next ready job from exactly `queue`, or `None`. Used by the
    /// atomic reserve-then-claim path (#1623), where a slot is reserved for a
    /// specific queue *before* the pop, so the pop must be scoped to that one
    /// queue rather than sweeping the whole priority order.
    #[allow(clippy::significant_drop_tightening)]
    pub(super) fn try_pop_from(&self, queue: &str) -> Option<QueuedJob> {
        let mut map = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.get_mut(queue).and_then(VecDeque::pop_front)
    }

    /// Pop the next job of `queue` that `isolation` admits on `lane`, with
    /// the tenant permit that it holds while it runs (#3072).
    #[allow(clippy::significant_drop_tightening)]
    fn try_pop_fair(
        &self,
        queue: &str,
        isolation: &tenant_lanes::TenantJobIsolation,
        lane: Option<u16>,
    ) -> Option<(QueuedJob, tenant_lanes::JobAdmit)> {
        let mut map = self
            .fair
            .as_ref()?
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let bucket = map.get_mut(queue)?;
        let popped = bucket.pop_where(|tenant| isolation.try_admit(tenant, lane));
        if bucket.len() == 0 {
            map.remove(queue);
        }
        popped
    }

    /// The queues that hold fair-buffered jobs now.
    pub(super) fn fair_queue_names(&self) -> Vec<String> {
        self.fair.as_ref().map_or_else(Vec::new, |fair| {
            fair.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .keys()
                .cloned()
                .collect()
        })
    }
}

/// `AppState` extension: the `[jobs] max_backoff_ms` cap. `start_runtime`
/// installs it. Without it, [`crate::backoff::DEFAULT_JOB_MAX_BACKOFF_MS`]
/// applies.
#[derive(Clone, Copy, Debug)]
pub struct JobMaxBackoff(pub(crate) u64);

/// The delay in ms before a job retry, for every backend (issue #3054).
///
/// `attempt` is the 1-indexed attempt that failed. The delay is full jitter
/// in `[0, min(cap, initial_backoff_ms * 2^(attempt-1))]`, drawn from
/// `state.entropy()`. Jobs that fail together therefore do not retry
/// together, and a [`crate::sim::Sim`] seed replays the same delays.
pub fn job_retry_delay_ms(state: &AppState, initial_backoff_ms: u64, attempt: u32) -> u64 {
    let cap = state
        .extension::<JobMaxBackoff>()
        .map_or(crate::backoff::DEFAULT_JOB_MAX_BACKOFF_MS, |cap| cap.0);
    crate::backoff::full_jitter_ms(
        state.entropy(),
        initial_backoff_ms,
        cap,
        attempt.saturating_sub(1),
    )
}

#[allow(clippy::too_many_lines)]
pub(super) async fn execute_local_job(
    mut job: QueuedJob,
    jobs_by_name: &Arc<RwLock<HashMap<String, JobInfo>>>,
    tx: &tokio::sync::mpsc::Sender<QueuedJob>,
    state: &AppState,
    job_admin: &JobAdminMemoryBackend,
    coordination: &Arc<LocalJobCoordination>,
) {
    let maybe_info = jobs_by_name
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&job.name)
        .map(|info| {
            (
                info.handler,
                info.max_attempts,
                info.initial_backoff_ms,
                info.uniqueness.clone(),
                info.concurrency.clone(),
                info.timeout,
            )
        });
    let Some((handler, info_max_attempts, info_backoff_ms, uniqueness, concurrency, timeout)) =
        maybe_info
    else {
        if job_admin.try_record_start(&job.id, job.attempt) == JobAdminStartDecision::Canceled {
            state.job_registry.record_cancel(&job.name);
            job_admin.record_cancelled(&job.id);
            crate::job_tracking::settle_tracked_payload_as_failed(
                state,
                &job.payload,
                "This job was canceled.",
            )
            .await;
            return;
        }
        state.job_registry.record_start(&job.name);
        state
            .job_registry
            .record_failure(&job.name, format!("unknown job '{}'", job.name), true);
        crate::alerts::notify_dead_lettered_job(
            state,
            &job.name,
            &job.id,
            &format!("unknown job '{}'", job.name),
        );
        job_admin.record_failure(&job.id, format!("unknown job '{}'", job.name));
        crate::job_tracking::settle_tracked_payload_as_failed(
            state,
            &job.payload,
            crate::job_tracking::GENERIC_FAILURE_MESSAGE,
        )
        .await;
        return;
    };

    // Cost gate (#1720): while the cost signal is high a deferrable job waits unstarted,
    // holding no slot or attempt. One task rechecks the deferred list and requeues jobs
    // when the signal falls. A canceled job never waits; the cancel branch below settles it.
    if !job_admin.is_canceled(&job.id)
        && let Some(signal) =
            crate::cost::deferral_signal(state, crate::cost::WorkKind::Job, &job.name)
    {
        crate::cost::note_deferral(&signal);
        tracing::info!(job = %job.name, value = signal.value(), "cost signal is high; job waits");
        // The wait for the first signal value is not a window.
        job.cost_waited = crate::cost::is_window(&signal);
        if coordination.defer(job) {
            tokio::spawn(run_deferred_job_waiter(
                Arc::clone(coordination),
                signal,
                job_admin.clone(),
                tx.clone(),
            ));
        }
        return;
    }

    // Concurrency gate: park the job when its group is saturated. Parked jobs
    // keep their enqueued status and resume when release_slot pops them.
    let job_name = job.name.clone();
    let concurrency_group = concurrency.as_ref().map(|conc| {
        let scope = job_concurrency_scope(conc, &job.payload);
        (
            local_concurrency_group(&job.name, scope.as_deref()),
            conc.limit,
        )
    });
    let job = if let Some((group, limit)) = &concurrency_group {
        match coordination.acquire_slot_or_park(group, *limit, job) {
            LocalSlotDecision::Acquired(job) => job,
            LocalSlotDecision::Parked => {
                state.job_registry.record_concurrency_blocked(&job_name);
                return;
            }
        }
    } else {
        job
    };

    if job_admin.try_record_start(&job.id, job.attempt) == JobAdminStartDecision::Canceled {
        state.job_registry.record_cancel(&job.name);
        job_admin.record_cancelled(&job.id);
        release_local_unique_hold(
            coordination,
            uniqueness.as_ref(),
            &job.name,
            &job.payload,
            &job.id,
        );
        finish_local_slot(coordination, concurrency_group.as_ref(), tx, state);
        crate::job_tracking::settle_tracked_payload_as_failed(
            state,
            &job.payload,
            "This job was canceled.",
        )
        .await;
        return;
    }
    state.job_registry.record_start(&job.name);

    // A pending-window unique key is held only until execution starts.
    if let Some(unique) = &uniqueness
        && unique.window == JobUniquenessWindow::Pending
    {
        let key = job_unique_key(unique, &job.payload);
        coordination.release_unique(&job.name, &key, &job.id);
    }

    let max_attempts = if job.max_attempts != 0 {
        job.max_attempts
    } else if info_max_attempts != 0 {
        info_max_attempts
    } else {
        5
    };
    let backoff_ms = if job.initial_backoff_ms != 0 {
        job.initial_backoff_ms
    } else if info_backoff_ms != 0 {
        info_backoff_ms
    } else {
        250
    };

    let job_span = build_job_consumer_span(&job.name, job.attempt);
    #[cfg(feature = "telemetry-otlp")]
    if let Some(cx) =
        restore_job_trace_context(job.traceparent.as_deref(), job.tracestate.as_deref())
    {
        use tracing_opentelemetry::OpenTelemetrySpanExt as _;
        let _ = job_span.set_parent(cx);
    }
    let final_attempt = is_final_attempt(&job.attempt, &max_attempts);
    // The local queue has no claim, so only the timeout bounds the run.
    let bounds = ExecutionBounds {
        timeout,
        lease_lost: None,
    };
    let f = run_job_handler(
        &job.name,
        handler,
        state.clone(),
        job.payload.clone(),
        final_attempt,
        bounds,
        crate::cost::WorkRun {
            tenant: job.tenant.clone(),
            waited: job.cost_waited,
        },
    );
    let outcome = tracing::Instrument::instrument(f, job_span).await;
    match outcome {
        // No claim on this queue, so no lost lease.
        JobExecutionOutcome::LeaseLost => {}
        JobExecutionOutcome::Succeeded => {
            state.job_registry.record_success(&job.name);
            job_admin.record_success(&job.id);
            release_local_unique_hold(
                coordination,
                uniqueness.as_ref(),
                &job.name,
                &job.payload,
                &job.id,
            );
        }
        JobExecutionOutcome::Failed(error) => {
            #[allow(clippy::if_not_else)]
            if !is_final_attempt(&job.attempt, &max_attempts) {
                // Running-window keys stay held across retries. A pending-window key was
                // released at start; re-acquire it so duplicates coalesce while the retry
                // waits. If a duplicate took the key meanwhile, drop the retry into it rather
                // than run both unprotected.
                if let Some(unique) = &uniqueness
                    && unique.window == JobUniquenessWindow::Pending
                {
                    let key = job_unique_key(unique, &job.payload);
                    if !coordination.try_acquire_unique(&job.name, &key, &job.id, unique.window) {
                        // This job left the ready set at start, so it owns no waiting mark;
                        // popping one would steal the duplicate's and hide its backlog.
                        state
                            .job_registry
                            .record_deduplicated(&job.name, crate::actuator::WaitingMark::None);
                        job_admin.record_deduplicated(&job.id);
                        // It never runs again: settle the tracked record now, or it stays
                        // non-terminal until TTL.
                        crate::job_tracking::settle_tracked_payload_as_failed(
                            state,
                            &job.payload,
                            "An equivalent job is already in progress.",
                        )
                        .await;
                        finish_local_slot(coordination, concurrency_group.as_ref(), tx, state);
                        return;
                    }
                }
                state
                    .job_registry
                    .record_retry(&job.name, &error, job.attempt);
                job_admin.record_retrying(&job.id, &error);
                let sender = tx.clone();
                let registry = state.job_registry.clone();
                let job_admin = job_admin.clone();
                let id = job.id.clone();
                let name = job.name.clone();
                let queue = job.queue.clone();
                let payload = job.payload;
                #[cfg(feature = "telemetry-otlp")]
                let traceparent = job.traceparent;
                #[cfg(feature = "telemetry-otlp")]
                let tracestate = job.tracestate;
                let tenant = job.tenant;
                let delay = job_retry_delay_ms(state, backoff_ms, job.attempt);
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                    registry.record_enqueue(&name);
                    job_admin.record_requeued(&id, job.attempt.saturating_add(1));
                    let _ = sender
                        .send(QueuedJob {
                            id,
                            name,
                            queue,
                            payload,
                            attempt: job.attempt.saturating_add(1),
                            max_attempts,
                            initial_backoff_ms: backoff_ms,
                            tenant,
                            cost_waited: false,
                            #[cfg(feature = "telemetry-otlp")]
                            traceparent,
                            #[cfg(feature = "telemetry-otlp")]
                            tracestate,
                        })
                        .await;
                });
            } else {
                state
                    .job_registry
                    .record_failure(&job.name, error.clone(), true);
                crate::alerts::notify_dead_lettered_job(state, &job.name, &job.id, &error);
                job_admin.record_failure(&job.id, error);
                release_local_unique_hold(
                    coordination,
                    uniqueness.as_ref(),
                    &job.name,
                    &job.payload,
                    &job.id,
                );
            }
        }
        JobExecutionOutcome::Panicked(error) => {
            tracing::error!(job = %job.name, error = %error, "local job handler panicked");
            state
                .job_registry
                .record_failure(&job.name, error.clone(), true);
            crate::alerts::notify_dead_lettered_job(state, &job.name, &job.id, &error);
            job_admin.record_failure(&job.id, error);
            release_local_unique_hold(
                coordination,
                uniqueness.as_ref(),
                &job.name,
                &job.payload,
                &job.id,
            );
        }
    }

    // The concurrency slot frees as soon as the handler is no longer running,
    // including while a retry waits out its backoff.
    finish_local_slot(coordination, concurrency_group.as_ref(), tx, state);
}

/// The registered deferrable job names while the cost signal is high (issue
/// #1720). The durable backends do not claim these jobs. Empty otherwise.
#[cfg(any(feature = "db", feature = "redis"))]
pub fn deferred_job_names(
    state: &AppState,
    jobs_by_name: &RwLock<HashMap<String, JobInfo>>,
) -> Vec<String> {
    if !crate::cost::deferring_jobs(state) {
        return Vec::new();
    }
    jobs_by_name
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .keys()
        .filter(|name| crate::cost::is_deferrable(crate::cost::WorkKind::Job, name))
        .cloned()
        .collect()
}

/// The deferred names as one JSON array, for the Redis and `SQLite` claims.
#[cfg(any(feature = "sqlite", feature = "redis"))]
pub fn deferred_names_json(deferred: &[String]) -> String {
    if deferred.is_empty() {
        return "[]".to_owned();
    }
    serde_json::to_string(deferred).unwrap_or_else(|_| "[]".to_owned())
}

/// The cost run of a durable job that was ready at `ready_ms` (unix ms). It
/// counts as waited when a real window held it (issue #1720).
#[cfg(any(feature = "db", feature = "redis"))]
pub fn durable_work_run(state: &AppState, ready_ms: Option<i64>) -> crate::cost::WorkRun {
    crate::cost::WorkRun {
        tenant: None,
        waited: ready_ms
            .and_then(|ms| u64::try_from(ms).ok())
            .is_some_and(|ms| crate::cost::held_in_window(state, ms)),
    }
}

/// Check the deferred local jobs every recheck interval (issue #1720). Put a
/// job back on the queue when the cost signal falls or an operator cancels it.
pub(super) async fn run_deferred_job_waiter(
    coordination: Arc<LocalJobCoordination>,
    signal: Arc<crate::cost::CostSignal>,
    job_admin: JobAdminMemoryBackend,
    sender: tokio::sync::mpsc::Sender<QueuedJob>,
) {
    loop {
        tokio::select! {
            // The runtime stopped: its queue is gone, as for any queued local job.
            () = sender.closed() => return,
            () = tokio::time::sleep(signal.recheck()) => {}
        }
        let low = !signal.is_high();
        let (ready, more) = coordination.take_deferred(|job| low || job_admin.is_canceled(&job.id));
        for job in ready {
            tracing::info!(job = %job.name, "job goes back on the queue");
            if sender.send(job).await.is_err() {
                return;
            }
        }
        if !more {
            return;
        }
    }
}

/// Release a unique hold after a job settles. No-op for TTL-window holds
/// (they expire by time) and when another job has since taken the key.
pub(super) fn release_local_unique_hold(
    coordination: &Arc<LocalJobCoordination>,
    uniqueness: Option<&JobUniqueness>,
    name: &str,
    payload: &Value,
    job_id: &str,
) {
    if let Some(unique) = uniqueness {
        let key = job_unique_key(unique, payload);
        coordination.release_unique(name, &key, job_id);
    }
}

/// Free the job's concurrency slot and resume the next parked job, if any.
pub(super) fn finish_local_slot(
    coordination: &Arc<LocalJobCoordination>,
    concurrency_group: Option<&(String, u32)>,
    tx: &tokio::sync::mpsc::Sender<QueuedJob>,
    state: &AppState,
) {
    let Some((group, _limit)) = concurrency_group else {
        return;
    };
    if let Some(next) = coordination.release_slot(group) {
        state.job_registry.record_concurrency_unblocked(&next.name);
        let tx = tx.clone();
        tokio::spawn(async move {
            let _ = tx.send(next).await;
        });
    }
}
