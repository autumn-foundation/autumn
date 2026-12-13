//! The global job client and the `enqueue*` entry points.

#[cfg(test)]
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

use serde_json::Value;

use crate::time::{SignedDuration, Timestamp};
use crate::{AppState, AutumnError, AutumnResult};

#[cfg(test)]
use super::admin::JobAdminMemoryBackend;
use super::capsule::{EnqueueSchedule, after_commit_seam, replayed_enqueue};
use super::execution::JobClient;
#[cfg(all(feature = "sqlite", test))]
use super::execution::JobRuntimeSettings;

pub(super) static GLOBAL_JOB_CLIENT: OnceLock<RwLock<Option<Arc<JobClient>>>> = OnceLock::new();

pub fn global_job_runtime_test_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// The entropy source a job client mints job ids from.
///
/// A replay answers an enqueue before a job id is drawn, so the draw must not
/// go on the capsule's random tape: it would shift every later draw by one
/// (#2351 item 11).
pub(super) fn job_client_entropy(state: &AppState) -> Arc<dyn crate::entropy::Entropy> {
    let entropy = state.entropy_arc();
    entropy.unrecorded().unwrap_or(entropy)
}

/// Retrieves the global initialized job client.
///
/// Returns `None` if the job runtime hasn't been started yet.
#[must_use]
pub fn global_job_client() -> Option<Arc<JobClient>> {
    GLOBAL_JOB_CLIENT
        .get()
        .and_then(|lock| lock.read().ok().and_then(|guard| guard.clone()))
}

/// Install the runtime's [`JobClient`] both as the process-global client (used
/// by the free [`enqueue`] functions and `#[job]` handlers) **and** as an
/// [`AppState`] extension, so callers that hold an `AppState` — notably the
/// event bus's durable dispatch — can enqueue against *this* app's client
/// rather than racing on the process-global one.
pub fn install_job_client(state: &AppState, client: JobClient) {
    state.insert_extension(client.clone());
    init_global_job_client(client);
    // `enqueue_tracked` needs a tracking store as soon as a runtime is live, including
    // for callers that build a `JobClient` directly instead of via `start_runtime`.
    crate::job_tracking::ensure_tracking_store_installed(state);
}

pub fn init_global_job_client(client: JobClient) {
    let lock = GLOBAL_JOB_CLIENT.get_or_init(|| RwLock::new(None));
    let mut guard = lock
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = Some(Arc::new(client));
}

pub fn clear_global_job_client() {
    let lock = GLOBAL_JOB_CLIENT.get_or_init(|| RwLock::new(None));
    {
        let mut guard = lock
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = None;
    }
    crate::job_tracking::clear_global_tracking_store();
}

/// Enqueue a job payload on the configured runtime backend.
///
/// # Errors
///
/// Returns an internal error when the jobs runtime is not initialized, when
/// `name` does not match a registered job, or when the active backend rejects
/// the enqueue operation.
pub async fn enqueue(name: &str, payload: Value) -> AutumnResult<()> {
    if let Some(answer) = replayed_enqueue(name, &payload, EnqueueSchedule::Immediate) {
        return answer;
    }
    let Some(client) = global_job_client() else {
        return Err(AutumnError::internal_server_error(std::io::Error::other(
            "job runtime is not initialized; register jobs with AppBuilder::jobs()",
        )));
    };
    client.enqueue(name, payload).await
}

/// Resolve the process-global [`JobClient`], or the standard "runtime is not
/// initialized" error.
///
/// Callers that need *both* the client's clock and its enqueue path must hold
/// this one handle across both — see the note in [`enqueue_in`].
pub(super) fn require_job_client() -> AutumnResult<Arc<JobClient>> {
    global_job_client().ok_or_else(|| {
        AutumnError::internal_server_error(std::io::Error::other(
            "job runtime is not initialized; register jobs with AppBuilder::jobs()",
        ))
    })
}

/// The instant a relative delay is measured from, given which backend will
/// decide whether the deadline has arrived.
///
/// Free function taking the decision as a parameter so both arms are reachable
/// from a unit test — the Postgres arm otherwise needs a live pool. See
/// [`JobClient::due_origin`] for why the two arms differ.
pub(super) fn due_origin_for(
    durable_is_pg: bool,
    clock: &dyn crate::time::ClockSource,
) -> Timestamp {
    if durable_is_pg {
        #[allow(
            clippy::disallowed_methods,
            reason = "the Postgres claim query compares `run_at <= NOW()` on the DATABASE \
                      clock, so a deadline for that backend has to be measured from the \
                      same real timeline; the injected clock would put `run_at` years off \
                      the one it is compared to. See `JobClient::due_origin`."
        )]
        return Timestamp::now();
    }
    clock.now()
}

/// Convert a relative delay into an absolute due instant, measured from `now`.
///
/// Saturates to `Timestamp::MAX` on overflow, which a delay of a few
/// thousand years already reaches.
///
/// The single home of the overflow clamp: every enqueue-side due-time
/// computation reaches it, so a pathological delay can never panic on one
/// path and clamp on another.
pub fn due_at_from(now: Timestamp, delay: std::time::Duration) -> Timestamp {
    let Ok(delta) = SignedDuration::try_from(delay) else {
        return Timestamp::MAX;
    };
    now.checked_add(delta).unwrap_or(Timestamp::MAX)
}

/// A relative delay, paired with the monotonic instant it was captured at.
///
/// The Postgres arm computes its deadline from *its own* read of the
/// database's clock, taken right before the INSERT — not from the instant
/// this delay was captured. Anything that runs between those two points (an
/// enqueue interceptor doing async work, a saturated connection pool making
/// `pool.get()` wait) must not silently extend the caller's requested delay
/// by however long that wait took. Carrying the capture instant lets that
/// arm subtract the elapsed time and bind only what is left, the same way
/// the local backend already recomputes its remaining sleep after an
/// interceptor runs.
#[derive(Debug, Clone, Copy)]
pub(super) struct RelativeDelay {
    pub(super) duration: std::time::Duration,
    pub(super) captured_at: crate::time::MonotonicInstant,
}

impl RelativeDelay {
    pub(super) const fn new(
        duration: std::time::Duration,
        captured_at: crate::time::MonotonicInstant,
    ) -> Self {
        Self {
            duration,
            captured_at,
        }
    }

    /// The delay still owed as of `now`, saturating at zero once `now` is
    /// far enough past the capture instant to have already consumed it.
    pub(super) const fn remaining(self, now: crate::time::MonotonicInstant) -> std::time::Duration {
        self.duration
            .saturating_sub(self.captured_at.elapsed_at(now))
    }
}

/// Enqueue a one-shot job to run once after `delay` elapses.
///
/// This is the deferred-execution companion to [`enqueue`]: the job is recorded
/// immediately but is not delivered to a worker until `delay` has passed, then
/// runs through the normal execution path (retries, backoff, dead-letter).
///
/// On the durable backends (`postgres`, `redis`) the due time is persisted, so a
/// pending delay survives a worker/process restart. The in-process (`local`)
/// backend is local-safe only: a pending delay is lost if the process restarts
/// before the job becomes due.
///
/// For recurring work use `#[scheduled]`; for durable multi-step orchestration
/// use Autumn Harvest. See `docs/guide/jobs.md`.
///
/// # Errors
///
/// Returns an internal error when the jobs runtime is not initialized, when
/// `name` does not match a registered job, or when the active backend rejects
/// the enqueue operation.
pub async fn enqueue_in(
    name: &str,
    payload: Value,
    delay: std::time::Duration,
) -> AutumnResult<()> {
    // One global lookup serves both the clock read and the submit. The global client is
    // swappable: with two lookups, a concurrent `TestApp::build` could stamp the due
    // instant from app A's virtual clock and submit to app B, where it never becomes due.
    if let Some(answer) = replayed_enqueue(name, &payload, EnqueueSchedule::After(delay)) {
        return answer;
    }
    let client = require_job_client()?;
    client
        .enqueue_relative(name, payload, delay)
        .await
        .map(|_| ())
}

/// Enqueue a one-shot job to run once at the absolute instant `when`.
///
/// Behaves like [`enqueue_in`] but takes an absolute due time. A `when` in the
/// past runs the job immediately. Calendar/timezone math is the caller's
/// concern — `when` is an absolute UTC instant.
///
/// # Errors
///
/// Returns an internal error when the jobs runtime is not initialized, when
/// `name` does not match a registered job, or when the active backend rejects
/// the enqueue operation.
pub async fn enqueue_at(name: &str, payload: Value, when: Timestamp) -> AutumnResult<()> {
    if let Some(answer) = replayed_enqueue(name, &payload, EnqueueSchedule::At(when)) {
        return answer;
    }
    let client = require_job_client()?;
    client.enqueue_due(name, payload, Some(when)).await
}

/// Enqueue a job using an **already-open connection** so the INSERT
/// participates in the caller's transaction.
///
/// For the `postgres` backend this provides atomic enqueue: if the
/// surrounding `db.tx` rolls back, the job disappears with it. For
/// `redis` and `local` backends the `conn` argument is ignored and the
/// call falls back to the normal enqueue path.
///
/// # Errors
///
/// Returns an error if the job runtime is not initialized, if `args`
/// cannot be serialized to JSON, or if the database INSERT fails.
///
/// # Example
///
/// ```rust,ignore
/// db.tx(move |conn| async move {
///     diesel::insert_into(orders::table).values(&order).execute(conn).await?;
///     autumn_web::job::enqueue_on_conn("send_confirmation", &args, conn).await?;
///     Ok(())
/// }.scope_boxed()).await?;
/// ```
#[cfg(feature = "postgres")]
pub async fn enqueue_on_conn<A: serde::Serialize>(
    name: &str,
    args: A,
    conn: &mut diesel_async::AsyncPgConnection,
) -> AutumnResult<()> {
    let payload = serde_json::to_value(&args).map_err(|e| {
        AutumnError::internal_server_error(std::io::Error::other(format!(
            "job args serialization failed: {e}"
        )))
    })?;
    if let Some(answer) = replayed_enqueue(name, &payload, EnqueueSchedule::Immediate) {
        return answer;
    }
    let Some(client) = global_job_client() else {
        return Err(AutumnError::internal_server_error(std::io::Error::other(
            "job runtime is not initialized; register jobs with AppBuilder::jobs()",
        )));
    };
    client.enqueue_on_conn(name, payload, conn).await
}

/// Transactional delayed enqueue.
///
/// Like [`enqueue_on_conn`] but the job becomes runnable only after `delay`
/// elapses (and after the surrounding transaction commits). On the `postgres`
/// backend this is crash-safe — the future `run_at` is persisted in the same
/// transaction as the domain write.
///
/// # Errors
///
/// Returns an error if the job runtime is not initialized, if `args` cannot be
/// serialized to JSON, or if the database INSERT fails.
#[cfg(feature = "postgres")]
pub async fn enqueue_in_on_conn<A: serde::Serialize>(
    name: &str,
    args: A,
    delay: std::time::Duration,
    conn: &mut diesel_async::AsyncPgConnection,
) -> AutumnResult<()> {
    // One global lookup for both the clock read and the enqueue; see `enqueue_in`.
    let payload = serde_json::to_value(&args).map_err(|e| {
        AutumnError::internal_server_error(std::io::Error::other(format!(
            "job args serialization failed: {e}"
        )))
    })?;
    if let Some(answer) = replayed_enqueue(name, &payload, EnqueueSchedule::After(delay)) {
        return answer;
    }
    let client = require_job_client()?;
    client
        .enqueue_on_conn_relative_due(name, payload, conn, delay)
        .await
}

/// Transactional delayed enqueue at an absolute instant. See
/// [`enqueue_in_on_conn`].
///
/// # Errors
///
/// Returns an error if the job runtime is not initialized, if `args` cannot be
/// serialized to JSON, or if the database INSERT fails.
#[cfg(feature = "postgres")]
pub async fn enqueue_at_on_conn<A: serde::Serialize>(
    name: &str,
    args: A,
    when: Timestamp,
    conn: &mut diesel_async::AsyncPgConnection,
) -> AutumnResult<()> {
    let payload = serde_json::to_value(&args).map_err(|e| {
        AutumnError::internal_server_error(std::io::Error::other(format!(
            "job args serialization failed: {e}"
        )))
    })?;
    if let Some(answer) = replayed_enqueue(name, &payload, EnqueueSchedule::At(when)) {
        return answer;
    }
    let client = require_job_client()?;
    client
        .enqueue_on_conn_due(name, payload, conn, Some(when))
        .await
}

/// Enqueue a job that fires **only after the surrounding transaction commits**.
///
/// This is the module-level companion to [`JobClient::enqueue_after_commit`].
/// It delegates to the globally initialized job client.
///
/// When called inside a [`Db::tx`](crate::db::Db::tx) block, the enqueue is
/// deferred until the transaction commits. On rollback the job is dropped.
/// This process-local deferral is not crash-safe: if the process exits after
/// the commit but before the callback runs, no job may be recorded.
///
/// When called outside any active transaction, the job is enqueued
/// immediately with a `debug`-level log noting the eager path.
///
/// For the `postgres` backend, prefer [`enqueue_in_tx`] when you have the
/// connection available: writing the job row inside the same transaction
/// gives exactly-once enqueue with no after-commit indirection.
///
/// # Errors
///
/// Returns an error if the job runtime is not initialized or if `args`
/// cannot be serialized to JSON.
pub async fn enqueue_after_commit<A: serde::Serialize>(name: &str, args: A) -> AutumnResult<()> {
    let payload = serde_json::to_value(&args).map_err(|e| {
        AutumnError::internal_server_error(std::io::Error::other(format!(
            "job args serialization failed: {e}"
        )))
    })?;
    let registration = payload.clone();
    after_commit_seam(
        name,
        &payload,
        EnqueueSchedule::Immediate,
        Box::pin(async move {
            after_commit_client()?
                .enqueue_after_commit(name, registration)
                .await
        }),
    )
    .await
}

/// The job client an after-commit registration uses.
pub(super) fn after_commit_client() -> AutumnResult<Arc<JobClient>> {
    global_job_client().ok_or_else(|| {
        AutumnError::internal_server_error(std::io::Error::other(
            "job runtime is not initialized; register jobs with AppBuilder::jobs()",
        ))
    })
}

/// Delayed variant of [`enqueue_after_commit`]: after the surrounding
/// transaction commits, the job is enqueued to become runnable `delay` later.
///
/// Like [`enqueue_after_commit`], the after-commit deferral is process-local and
/// not crash-safe. For a crash-safe transactional delay on the `postgres`
/// backend, prefer [`enqueue_in_on_conn`].
///
/// # Errors
///
/// Returns an error if the job runtime is not initialized or if `args` cannot
/// be serialized to JSON.
pub async fn enqueue_in_after_commit<A: serde::Serialize>(
    name: &str,
    args: A,
    delay: std::time::Duration,
) -> AutumnResult<()> {
    let payload = serde_json::to_value(&args).map_err(|e| {
        AutumnError::internal_server_error(std::io::Error::other(format!(
            "job args serialization failed: {e}"
        )))
    })?;
    let registration = payload.clone();
    let schedule = EnqueueSchedule::After(delay);
    after_commit_seam(
        name,
        &payload,
        schedule,
        Box::pin(async move {
            // The delay is measured from commit time, not from this call.
            after_commit_client()?
                .enqueue_after_commit_delay(name, registration, delay)
                .await
        }),
    )
    .await
}

/// Absolute-instant variant of [`enqueue_in_after_commit`].
///
/// # Errors
///
/// Returns an error if the job runtime is not initialized or if `args` cannot
/// be serialized to JSON.
pub async fn enqueue_at_after_commit<A: serde::Serialize>(
    name: &str,
    args: A,
    when: Timestamp,
) -> AutumnResult<()> {
    let payload = serde_json::to_value(&args).map_err(|e| {
        AutumnError::internal_server_error(std::io::Error::other(format!(
            "job args serialization failed: {e}"
        )))
    })?;
    let registration = payload.clone();
    after_commit_seam(
        name,
        &payload,
        EnqueueSchedule::At(when),
        Box::pin(async move {
            after_commit_client()?
                .enqueue_after_commit_due(name, registration, Some(when))
                .await
        }),
    )
    .await
}

/// Enqueue a job inside an **already-open connection**, writing the job row
/// inside the caller's transaction for exactly-once semantics.
///
/// This is the optimal-path API for the `postgres` backend: the job row
/// is written inside the user's own DB transaction. If the transaction rolls
/// back, the job row disappears with it — no after-commit indirection needed.
///
/// For `redis` and `local` backends `conn` is ignored and the call falls back
/// to the normal enqueue path (same as [`enqueue_on_conn`]).
///
/// # Errors
///
/// Returns an error if the job runtime is not initialized, if `args`
/// cannot be serialized to JSON, or if the database INSERT fails.
///
/// # Example
///
/// ```rust,ignore
/// db.tx(move |conn| {
///     scoped_boxed(async move {
///         let user = diesel::insert_into(users::table).values(&new_user)
///             .get_result(conn).await?;
///         autumn_web::job::enqueue_in_tx("welcome_email", &WelcomeArgs { user_id: user.id }, conn).await?;
///         Ok(user)
///     })
/// }).await?;
/// ```
#[cfg(feature = "postgres")]
pub async fn enqueue_in_tx<A: serde::Serialize>(
    name: &str,
    args: A,
    conn: &mut diesel_async::AsyncPgConnection,
) -> AutumnResult<()> {
    enqueue_on_conn(name, args, conn).await
}

#[cfg(test)]
impl JobClient {
    /// A `JobClient` with no backend installed, for unit tests that only need
    /// its clock/entropy seams. Callers set whichever backend field the case is
    /// about, so a new field lands in one place rather than in every test.
    pub(super) fn bare_for_test(clock: Arc<dyn crate::time::ClockSource>) -> Self {
        Self {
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
            entropy: Arc::new(crate::entropy::OsEntropy),
            clock,
            resilience_config: None,
            #[cfg(feature = "postgres")]
            shard_local: false,
        }
    }

    /// A client with no backend that knows job `name` at schema `version`.
    #[cfg(feature = "sqlite")]
    pub(crate) fn versioned_for_test(name: &str, version: u32) -> Self {
        let mut client = Self::bare_for_test(Arc::new(crate::time::SystemClock));
        client.per_job_settings.insert(
            name.to_owned(),
            JobRuntimeSettings {
                version,
                ..JobRuntimeSettings::default()
            },
        );
        client
    }
}
