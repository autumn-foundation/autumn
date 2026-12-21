//! Tracked job handles: unguessable-token status polling for `#[job]`.
//!
//! [`enqueue_tracked`] hands the caller a
//! [`TrackedJobHandle`] carrying a public, unguessable token distinct from the
//! internal job id. Inside the job handler, [`JobContext::current`] exposes
//! progress reporting (`set_progress`) and lets the handler record a terminal
//! result or a user-safe error. A [`JobTrackingStore`] persists that state,
//! keyed by a hash of the token, with a configurable TTL.

// autumn-determinism-gate: production code in this module must read time and
// mint identifiers through the framework's injected seams (ClockSource /
// Entropy), never `Instant::now()` / `Timestamp::now()` / `SystemTime::now()` /
// `Uuid::new_v4()` directly. See CONTRIBUTING.md "Determinism seam gate"
// (issue #1797). Justify exceptions with
// #[allow(clippy::disallowed_methods, reason = "…")] at the narrowest scope.
#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
// autumn-panic-gate: request-path module — production code path must be panic-free.
// See CONTRIBUTING.md "Request-path panic gate". Justify exceptions with
// #[allow(clippy::<lint>, reason = "…")] at the narrowest scope.
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented,
        clippy::indexing_slicing,
        clippy::string_slice,
        clippy::arithmetic_side_effects,
    )
)]

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

#[cfg(feature = "job-tracking")]
use axum::response::IntoResponse as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(feature = "postgres")]
use crate::db::cached_sql::cached;
use crate::time::{ClockSource, SignedDuration, SystemClock, Timestamp};
use crate::{AppState, AutumnError, AutumnResult};

/// Who is allowed to poll a tracked job's status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrackedJobOwner {
    /// No owner bound — the token itself is the capability.
    Anonymous,
    /// Bound to a specific (unauthenticated) session id.
    Session(String),
    /// Bound to an authenticated user/principal id.
    User(String),
}

impl TrackedJobOwner {
    /// Derive an owner binding from the current request's session: the
    /// authenticated user id if logged in (per `state.auth_session_key()`),
    /// else the raw (anonymous) session id.
    ///
    /// Binding to the session id means only *this* browser session — not
    /// other anonymous callers, and not other sessions once the user logs in
    /// elsewhere — may poll the status.
    pub async fn from_session(session: &crate::session::Session, state: &AppState) -> Self {
        if let Some(user_id) = session.get(state.auth_session_key()).await {
            return Self::User(user_id);
        }
        // A cookieless session gets a Set-Cookie only if the request dirties it, and reading
        // `session.id()` does not. Without the touch the bound id never reaches the browser, and
        // the next poll arrives as a different session and gets a 404.
        if !session.is_cookie_backed().await {
            session.touch().await;
        }
        Self::Session(session.id().await.into_string())
    }

    #[cfg_attr(not(feature = "job-tracking"), allow(dead_code))]
    /// Whether a request authenticated as `session` may poll a record bound
    /// to this owner.
    async fn authorizes(&self, session: &crate::session::Session, state: &AppState) -> bool {
        match self {
            Self::Anonymous => true,
            Self::User(expected) => {
                session.get(state.auth_session_key()).await.as_deref() == Some(expected.as_str())
            }
            Self::Session(expected) => &session.id().await == expected,
        }
    }
}

/// Lifecycle status of a tracked job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackedJobStatus {
    Pending,
    Running,
    Succeeded,
    Failed,
}

impl TrackedJobStatus {
    /// Terminal statuses stop htmx polling and are subject to TTL expiry.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed)
    }
}

/// A snapshot of a tracked job's progress and (if terminal) its result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackedJobRecord {
    pub status: TrackedJobStatus,
    pub progress_pct: Option<u8>,
    pub progress_message: Option<String>,
    pub result: Option<Value>,
    pub error: Option<String>,
    pub owner: TrackedJobOwner,
    #[serde(with = "crate::time::compat::serde_autosi")]
    pub updated_at: Timestamp,
}

/// An opaque write counter that a [`JobTrackingStore`] hands out and takes back.
///
/// It moves on every write to a record, even when the clock does not. Callers
/// get one from [`JobTrackingStore::get_with_token`] and give it to
/// [`JobTrackingStore::reset_for_retry`]. Only a store makes one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RetryToken(u64);

impl RetryToken {
    /// Wrap a store's write counter.
    #[must_use]
    pub const fn new(version: u64) -> Self {
        Self(version)
    }

    /// The wrapped write counter.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

// ── Shared record-mutation logic ──────────────────────────────────────────────
//
// `JobTrackingStore`'s status methods apply these transitions; each store implements only
// `update_record`, so all stores share the same status rules (#3208).

const fn apply_mark_running(record: &mut TrackedJobRecord) {
    if !record.status.is_terminal() {
        record.status = TrackedJobStatus::Running;
    }
}

fn apply_set_progress(record: &mut TrackedJobRecord, pct: u8, message: Option<String>) {
    if !record.status.is_terminal() {
        record.progress_pct = Some(pct);
        record.progress_message = message;
    }
}

fn apply_complete(record: &mut TrackedJobRecord, result: Value) {
    record.status = TrackedJobStatus::Succeeded;
    record.result = Some(result);
    record.error = None;
}

fn apply_fail(record: &mut TrackedJobRecord, error: String) {
    record.status = TrackedJobStatus::Failed;
    record.error = Some(error);
    record.result = None;
}

/// Persists tracked-job progress/result, keyed by a hash of the public token.
///
/// Dyn-safe (boxed-future methods) so it can be installed as an
/// `Arc<dyn JobTrackingStore>` `AppState` extension, mirroring
/// [`crate::auth::ApiTokenStore`] and [`crate::job::JobAdminBackend`].
pub trait JobTrackingStore: Send + Sync + 'static {
    /// Create a new pending record for `key` (the token hash).
    fn create<'a>(&'a self, key: &'a str, owner: TrackedJobOwner) -> BoxFut<'a, AutumnResult<()>>;

    /// Apply `f` to the live record for `key`, then set `updated_at` and
    /// write it. Do nothing if `key` is unknown or expired.
    ///
    /// A store can call `f` more than one time, for example after a failed
    /// compare-and-swap. Give `f` a fresh copy of the record each time.
    /// Change the record's [`RetryToken`] and refresh its TTL on each write.
    /// Return an error if the write cannot complete.
    ///
    /// Callers: use the status methods below. They apply the status rules.
    fn update_record<'a>(
        &'a self,
        key: &'a str,
        f: &'a (dyn Fn(&mut TrackedJobRecord) + Send + Sync),
    ) -> BoxFut<'a, AutumnResult<()>>;

    /// Transition a pending record to running.
    fn mark_running<'a>(&'a self, key: &'a str) -> BoxFut<'a, AutumnResult<()>> {
        self.update_record(key, &apply_mark_running)
    }

    /// Record progress. `pct` is clamped to `0..=100`.
    fn set_progress<'a>(
        &'a self,
        key: &'a str,
        pct: u8,
        message: Option<String>,
    ) -> BoxFut<'a, AutumnResult<()>> {
        let pct = pct.min(100);
        Box::pin(async move {
            self.update_record(key, &|record| {
                apply_set_progress(record, pct, message.clone());
            })
            .await
        })
    }

    /// Mark the record succeeded with a small JSON result payload.
    fn complete<'a>(&'a self, key: &'a str, result: Value) -> BoxFut<'a, AutumnResult<()>> {
        Box::pin(async move {
            self.update_record(key, &|record| apply_complete(record, result.clone()))
                .await
        })
    }

    /// Mark the record failed with a user-safe error message.
    fn fail<'a>(&'a self, key: &'a str, error: String) -> BoxFut<'a, AutumnResult<()>> {
        Box::pin(async move {
            self.update_record(key, &|record| apply_fail(record, error.clone()))
                .await
        })
    }

    /// Fetch the current record, or `None` if unknown or expired.
    fn get<'a>(&'a self, key: &'a str) -> BoxFut<'a, AutumnResult<Option<TrackedJobRecord>>> {
        Box::pin(async move { Ok(self.get_with_token(key).await?.map(|(record, _)| record)) })
    }

    /// Fetch the current record with its [`RetryToken`], or `None` if unknown
    /// or expired.
    fn get_with_token<'a>(
        &'a self,
        key: &'a str,
    ) -> BoxFut<'a, AutumnResult<Option<(TrackedJobRecord, RetryToken)>>>;

    /// Reset `key` to a fresh `pending` record for a retried attempt, but only
    /// if the stored record still has the `expected` token (read just before
    /// the retry decision). If any write landed since, this is a no-op, so a
    /// fast retry is never overwritten by a stale `pending` reset.
    fn reset_for_retry<'a>(
        &'a self,
        key: &'a str,
        owner: TrackedJobOwner,
        expected: RetryToken,
    ) -> BoxFut<'a, AutumnResult<()>>;
}

/// `AppState` extension carrying the installed [`JobTrackingStore`].
#[derive(Clone)]
pub struct JobTrackingStoreEntry(pub Arc<dyn JobTrackingStore>);

// ── Job context (progress reporting from inside a handler) ───────────────────

tokio::task_local! {
    static CURRENT_JOB_CONTEXT: JobContext;
}

/// A generic, user-safe failure message persisted when a tracked job's
/// handler fails or panics without calling
/// [`JobContext::set_user_error`].
pub(crate) const GENERIC_FAILURE_MESSAGE: &str = "The job failed.";

struct JobContextInner {
    key: String,
    store: Arc<dyn JobTrackingStore>,
    result: Mutex<Option<Value>>,
    user_error: Mutex<Option<String>>,
}

/// Signals that one run of a job shares with its worker (issue #3051).
#[derive(Clone, Default)]
pub(crate) struct RunSignals {
    lease_lost: Arc<std::sync::atomic::AtomicBool>,
    cancel: tokio_util::sync::CancellationToken,
}

impl RunSignals {
    /// Record that the worker lost its claim, and stop the run.
    pub(crate) fn mark_lease_lost(&self) {
        self.lease_lost.store(true, Ordering::SeqCst);
        self.cancel.cancel();
    }

    /// Stop the run (lease lost or timeout).
    pub(crate) fn cancel(&self) {
        self.cancel.cancel();
    }
}

/// Ambient handle a `#[job]` handler uses to report progress and to record a
/// terminal result or a user-safe error for a tracked job.
///
/// [`JobContext::current`] always returns a value. For a job enqueued via
/// plain [`crate::job::enqueue`] (not tracked), the tracking methods are
/// no-ops and [`is_tracked`](Self::is_tracked) reports `false`.
///
/// The run methods ([`lease_lost`](Self::lease_lost),
/// [`is_cancelled`](Self::is_cancelled), [`cancelled`](Self::cancelled)) work
/// for every job. Use them in work that the handler spawns: the worker drops
/// the handler future when it stops a run, but spawned tasks continue.
#[derive(Clone)]
pub struct JobContext {
    tracked: Option<Arc<JobContextInner>>,
    run: Option<RunSignals>,
}

impl JobContext {
    pub(crate) fn tracked(key: String, store: Arc<dyn JobTrackingStore>) -> Self {
        Self {
            tracked: Some(Arc::new(JobContextInner {
                key,
                store,
                result: Mutex::new(None),
                user_error: Mutex::new(None),
            })),
            run: None,
        }
    }

    pub(crate) const fn none() -> Self {
        Self {
            tracked: None,
            run: None,
        }
    }

    /// Attach the signals of the current run.
    pub(crate) fn with_run(mut self, run: RunSignals) -> Self {
        self.run = Some(run);
        self
    }

    /// Returns `true` after the worker lost its claim on this job.
    ///
    /// Another worker can then run the job. Stop work and do not commit side
    /// effects. An operator cancel does not set this.
    #[must_use]
    pub fn lease_lost(&self) -> bool {
        self.run
            .as_ref()
            .is_some_and(|run| run.lease_lost.load(Ordering::SeqCst))
    }

    /// Returns `true` after the worker stopped this run because it lost the
    /// lease or the timeout expired. An operator cancel does not set this.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.run
            .as_ref()
            .is_some_and(|run| run.cancel.is_cancelled())
    }

    /// Waits until the worker stops this run because it lost the lease or the
    /// timeout expired. Outside a job run, this never completes.
    pub async fn cancelled(&self) {
        match &self.run {
            Some(run) => run.cancel.cancelled().await,
            None => std::future::pending().await,
        }
    }

    /// The ambient context for the currently-executing job, or a no-op
    /// context when called outside a job or for an untracked job.
    #[must_use]
    pub fn current() -> Self {
        CURRENT_JOB_CONTEXT
            .try_with(Clone::clone)
            .unwrap_or_else(|_| Self::none())
    }

    /// Whether this context is bound to a tracked job's status record.
    #[must_use]
    pub const fn is_tracked(&self) -> bool {
        self.tracked.is_some()
    }

    /// Report progress. `pct` is clamped to `0..=100`. A no-op for an
    /// untracked context.
    ///
    /// # Errors
    ///
    /// Returns an error if the underlying store write fails.
    pub async fn set_progress(&self, pct: u8, message: Option<&str>) -> AutumnResult<()> {
        let Some(inner) = &self.tracked else {
            return Ok(());
        };
        inner
            .store
            .set_progress(&inner.key, pct, message.map(str::to_owned))
            .await
    }

    /// Record the JSON result to persist when the job succeeds. A no-op for
    /// an untracked context.
    ///
    /// # Panics
    ///
    /// Panics if the internal result mutex is poisoned (only possible if a
    /// previous holder panicked while holding it).
    pub fn set_result(&self, result: Value) {
        if let Some(inner) = &self.tracked {
            *inner
                .result
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(result);
        }
    }

    /// Record the user-safe error message to persist if the job ultimately
    /// fails (its last attempt, or a panic). A no-op for an untracked
    /// context.
    ///
    /// # Panics
    ///
    /// Panics if the internal error mutex is poisoned (only possible if a
    /// previous holder panicked while holding it).
    pub fn set_user_error(&self, message: impl Into<String>) {
        if let Some(inner) = &self.tracked {
            *inner
                .user_error
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(message.into());
        }
    }

    /// Persist the terminal success result. A no-op for an untracked context.
    pub(crate) async fn settle_success(&self) {
        let Some(inner) = &self.tracked else {
            return;
        };
        let result = inner
            .result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .unwrap_or(Value::Null);
        let _ = inner.store.complete(&inner.key, result).await;
    }

    /// Persist the terminal failure, using `default_message` if the handler
    /// never called [`Self::set_user_error`]. A no-op for an untracked
    /// context.
    pub(crate) async fn settle_failure(&self, default_message: &str) {
        let Some(inner) = &self.tracked else {
            return;
        };
        let message = inner
            .user_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .unwrap_or_else(|| default_message.to_owned());
        let _ = inner.store.fail(&inner.key, message).await;
    }
}

/// A terminal tracking write that waits for the queue ack (issue #2583).
///
/// Only the claim owner may settle the record. The queue ack checks the
/// claim, so a durable backend applies this after the ack succeeds. If the
/// ack is rejected, discard this value: another attempt owns the job.
#[must_use = "apply it after the queue ack, or discard it when the ack fails"]
pub(crate) enum PendingSettle {
    /// Nothing to write: the job is untracked, a retry is pending, or the lease is lost.
    None,
    /// Write the success result.
    Success(JobContext),
    /// Write the failure.
    Failure(JobContext),
}

impl PendingSettle {
    /// Write the held terminal status for `job`, bounded by [`TRACKING_SETTLE_CAP`].
    pub(crate) async fn apply(self, job: &str) {
        let write = async {
            match &self {
                Self::None => {}
                Self::Success(ctx) => ctx.settle_success().await,
                Self::Failure(ctx) => ctx.settle_failure(GENERIC_FAILURE_MESSAGE).await,
            }
        };
        if tokio::time::timeout(TRACKING_SETTLE_CAP, write)
            .await
            .is_err()
        {
            let cap_ms = TRACKING_SETTLE_CAP.as_millis();
            tracing::warn!(job, cap_ms, "tracking settle timed out");
        }
    }
}

/// Run `future` with `ctx` as the ambient [`JobContext`], so
/// [`JobContext::current`] resolves it from anywhere inside `future`
/// (including across `.await` points and nested async calls).
pub(crate) async fn scope<F: Future>(ctx: JobContext, future: F) -> F::Output {
    CURRENT_JOB_CONTEXT.scope(ctx, future).await
}

// ── Tracked-payload envelope ──────────────────────────────────────────────────

const ENVELOPE_MARKER: &str = "__autumn_tracked";
const ENVELOPE_KEY: &str = "k";
const ENVELOPE_ARGS: &str = "args";

/// Wrap `args` in the tracked-job envelope carrying the tracking key (a hash
/// of the raw token — never the raw token itself, so a leaked payload, admin
/// record, or queue dump never exposes the polling capability).
pub(crate) fn wrap_tracked_payload(key: &str, args: &Value) -> Value {
    serde_json::json!({
        ENVELOPE_MARKER: { ENVELOPE_KEY: key },
        ENVELOPE_ARGS: args,
    })
}

/// If `payload` is a tracked-job envelope, remove and return `(Some(key),
/// inner_args)`; otherwise return `(None, payload)` unchanged.
///
/// This is the single place a job handler's payload is unwrapped before
/// execution — called from the one choke point all three job backends run
/// handlers through.
pub(crate) fn take_tracked_payload(payload: Value) -> (Option<String>, Value) {
    let Value::Object(mut obj) = payload else {
        return (None, payload);
    };
    let key = obj
        .get(ENVELOPE_MARKER)
        .and_then(Value::as_object)
        .and_then(|marker| marker.get(ENVELOPE_KEY))
        .and_then(Value::as_str)
        .map(str::to_owned);
    match key {
        Some(key) => {
            let inner = obj.remove(ENVELOPE_ARGS).unwrap_or(Value::Null);
            (Some(key), inner)
        }
        None => (None, Value::Object(obj)),
    }
}

/// Borrowing counterpart of [`take_tracked_payload`], for callers (uniqueness
/// hashing, principal/correlation extraction) that only need to read fields
/// off the inner args without consuming the payload.
///
/// Agrees with [`take_tracked_payload`] on the fallback for a malformed
/// envelope (marker present, `args` missing): both report an empty
/// (`Value::Null`) inner payload rather than one falling back to the whole
/// wrapper while the other falls back to nothing.
pub(crate) fn split_tracked_payload(payload: &Value) -> (Option<&str>, &Value) {
    static NULL_ARGS: Value = Value::Null;
    let Some(obj) = payload.as_object() else {
        return (None, payload);
    };
    let Some(key) = obj
        .get(ENVELOPE_MARKER)
        .and_then(Value::as_object)
        .and_then(|marker| marker.get(ENVELOPE_KEY))
        .and_then(Value::as_str)
    else {
        return (None, payload);
    };
    (Some(key), obj.get(ENVELOPE_ARGS).unwrap_or(&NULL_ARGS))
}

// ── Global tracking-store install/resolve ─────────────────────────────────────

static GLOBAL_TRACKING_STORE: OnceLock<RwLock<Option<Arc<dyn JobTrackingStore>>>> = OnceLock::new();

const DEFAULT_TRACKING_TTL_SECS: u64 = 86_400;

/// Install `store` as this app's tracking store: both an `AppState`
/// extension (for [`tracking_store_from_state`], used where a state is
/// already in hand — e.g. inside the job-execution choke point) and the
/// process-global fallback used by the free `enqueue_tracked` functions,
/// which have no `AppState` to resolve an extension from — mirroring
/// [`install_job_client`](crate::job::enqueue::install_job_client).
pub(crate) fn install_tracking_store(state: &AppState, store: Arc<dyn JobTrackingStore>) {
    state.insert_extension(JobTrackingStoreEntry(store.clone()));
    let lock = GLOBAL_TRACKING_STORE.get_or_init(|| RwLock::new(None));
    if let Ok(mut guard) = lock.write() {
        *guard = Some(store);
    }
}

/// Install a default in-memory tracking store if this app doesn't already
/// have one installed. Called whenever a job runtime starts so
/// `enqueue_tracked` works even when a `JobClient` is constructed directly
/// (as the backend starters and their tests do) rather than through
/// `crate::job::start_runtime`, which installs a config-driven store first
/// (making this a no-op fallback in that path).
///
/// Also reinstalls when the process-global fallback is missing even though
/// `state` already carries an extension: `crate::job::clear_global_job_client`
/// resets [`GLOBAL_TRACKING_STORE`] but has no `AppState` to strip the
/// now-stale extension from, so relying on the extension alone would leave
/// the free `enqueue_tracked` functions permanently unable to resolve a
/// store after a clear-and-restart cycle that reuses the same `AppState`.
pub(crate) fn ensure_tracking_store_installed(state: &AppState) {
    if tracking_store_from_state(state).is_none() || global_tracking_store().is_none() {
        install_tracking_store(
            state,
            Arc::new(InMemoryJobTrackingStore::new(DEFAULT_TRACKING_TTL_SECS)),
        );
    }
}

/// Durable tracked-job store for the `SQLite` backend (issue #1907).
///
/// Same contract as [`PgJobTrackingStore`], over a table in the app's own
/// database file, so a tracked job's status survives a restart and is visible
/// to every process on the host — which a web/worker split needs. Timestamps
/// are epoch milliseconds, from the injected clock, matching the durable
/// `SQLite` job queue.
///
/// The runtime creates the table on first use: framework migrations are
/// Postgres SQL and do not run on `SQLite`.
#[cfg(feature = "sqlite")]
pub struct SqliteJobTrackingStore {
    pool: diesel_async::pooled_connection::deadpool::Pool<crate::db::RuntimeConnection>,
    ttl_secs: u64,
    clock: Arc<dyn ClockSource>,
    schema: Arc<tokio::sync::OnceCell<()>>,
}

/// A `version` column value as a token. The column never goes negative.
#[cfg(any(feature = "sqlite", feature = "db"))]
fn token_from_db(version: i64) -> RetryToken {
    RetryToken::new(u64::try_from(version).unwrap_or(0))
}

/// Decode a tracking row into its record and token.
#[cfg(any(feature = "sqlite", feature = "db"))]
fn decode_row(record: &str, version: i64) -> AutumnResult<(TrackedJobRecord, RetryToken)> {
    serde_json::from_str::<TrackedJobRecord>(record)
        .map(|record| (record, token_from_db(version)))
        .map_err(|error| {
            AutumnError::internal_server_error_msg(format!(
                "job tracking deserialize failed: {error}"
            ))
        })
}

/// A token as a `version` column value. Counters past `i64::MAX` match nothing.
#[cfg(any(feature = "sqlite", feature = "db"))]
fn token_to_db(token: RetryToken) -> i64 {
    i64::try_from(token.get()).unwrap_or(-1)
}

#[cfg(feature = "sqlite")]
#[derive(diesel::QueryableByName)]
struct SqliteTrackingRow {
    #[diesel(sql_type = diesel::sql_types::Text)]
    record: String,
    /// The token the compare-and-swap in `try_update_once` writes against.
    ///
    /// A counter, not the timestamp: two writes inside one millisecond — or any
    /// write under a clock that does not advance, which is every `#[sim_test]`
    /// — leave `updated_at` unchanged, so a stale writer's swap would still
    /// match and overwrite the fresher record.
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    version: i64,
}

/// How many times a Redis tracked-job update re-reads after losing its swap.
#[cfg(feature = "redis")]
const REDIS_CAS_RETRIES: usize = 5;

/// How many times a tracked-job update re-reads after losing its swap.
///
/// Only overlapping attempts of one job contend, so a couple of rounds is
/// plenty; the bound is what keeps a pathological loop finite.
#[cfg(feature = "sqlite")]
const CAS_RETRIES: usize = 5;

#[cfg(feature = "sqlite")]
impl SqliteJobTrackingStore {
    /// Construct a store backed by `pool`, expiring records `ttl_secs` after
    /// their last write.
    #[must_use]
    pub fn new(
        pool: diesel_async::pooled_connection::deadpool::Pool<crate::db::RuntimeConnection>,
        ttl_secs: u64,
    ) -> Self {
        Self {
            pool,
            ttl_secs,
            clock: Arc::new(SystemClock),
            schema: Arc::new(tokio::sync::OnceCell::new()),
        }
    }

    /// Replace the clock used to stamp writes and evaluate expiry.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn ClockSource>) -> Self {
        self.clock = clock;
        self
    }

    fn now_ms(&self) -> i64 {
        self.clock.now().as_millisecond()
    }

    fn expires_at_ms(&self, now_ms: i64) -> i64 {
        now_ms.saturating_add(
            i64::try_from(self.ttl_secs)
                .unwrap_or(i64::MAX)
                .saturating_mul(1_000),
        )
    }

    /// Check out a connection, creating the table on the first use.
    ///
    /// A failed attempt leaves the cell empty, so the next call retries.
    async fn conn(
        &self,
    ) -> AutumnResult<diesel_async::pooled_connection::deadpool::Object<crate::db::RuntimeConnection>>
    {
        use diesel_async::RunQueryDsl as _;

        let mut conn = self.pool.get().await.map_err(|error| {
            AutumnError::internal_server_error_msg(format!("job tracking pool error: {error}"))
        })?;
        if self.schema.initialized() {
            return Ok(conn);
        }
        for statement in [
            "CREATE TABLE IF NOT EXISTS autumn_job_tracking ( \
               key        TEXT   PRIMARY KEY NOT NULL, \
               record     TEXT   NOT NULL, \
               updated_at BIGINT NOT NULL, \
               expires_at BIGINT NOT NULL, \
               version    BIGINT NOT NULL DEFAULT 0)",
            "CREATE INDEX IF NOT EXISTS idx_autumn_job_tracking_expires_at \
             ON autumn_job_tracking (expires_at)",
        ] {
            diesel::sql_query(statement)
                .execute(&mut *conn)
                .await
                .map_err(|error| {
                    AutumnError::internal_server_error_msg(format!(
                        "job tracking schema setup failed: {error}"
                    ))
                })?;
        }
        // Tables from an earlier build lack `version`. SQLite has no `ADD COLUMN IF NOT EXISTS`, so
        // only a duplicate-column error means "already migrated"; anything else must propagate
        // and leave the cell retryable.
        if let Err(error) = diesel::sql_query(
            "ALTER TABLE autumn_job_tracking ADD COLUMN version BIGINT NOT NULL DEFAULT 0",
        )
        .execute(&mut *conn)
        .await
            && !error.to_string().contains("duplicate column name")
        {
            return Err(AutumnError::internal_server_error_msg(format!(
                "job tracking schema setup failed: {error}"
            )));
        }
        let _ = self.schema.set(());
        Ok(conn)
    }

    /// Read-modify-write under a compare-and-swap. A no-op if the key is
    /// unknown or expired.
    ///
    /// Delivery is at-least-once, so two attempts of one job can overlap after
    /// a visibility timeout. Without the swap the older attempt could read a
    /// running record, the newer one write `succeeded`, and the older one's
    /// blind `UPDATE` put `running` back — leaving a finished job reporting as
    /// running forever. `SQLite` serializes the writes but not the `SELECT`
    /// before them, so the guard has to be in the statement.
    ///
    /// A lost swap re-reads and reapplies rather than dropping the write: the
    /// mutation may be a `complete`, which must not be lost. Reapplying cannot
    /// clobber the winner, because `try_update_once` leaves an already-settled
    /// record alone. `f` is therefore `Fn`, not `FnOnce`.
    async fn update(
        &self,
        key: &str,
        f: impl Fn(&mut TrackedJobRecord) + Send + Sync,
    ) -> AutumnResult<()> {
        for _ in 0..CAS_RETRIES {
            if self.try_update_once(key, &f).await? {
                return Ok(());
            }
        }
        // Never `Ok(())`: a dropped `complete` or `fail` would leave the status endpoint at
        // running until the record expired.
        Err(AutumnError::internal_server_error_msg(format!(
            "job tracking update lost its compare-and-swap {CAS_RETRIES} times"
        )))
    }

    /// One read-modify-write attempt. Returns whether the swap landed.
    async fn try_update_once(
        &self,
        key: &str,
        // `&F` crosses an await, so `F` has to be `Sync` as well as `Send`.
        f: &(impl Fn(&mut TrackedJobRecord) + Send + Sync),
    ) -> AutumnResult<bool> {
        use diesel::OptionalExtension as _;
        use diesel_async::RunQueryDsl as _;

        // One clock sample for the record's `updated_at` and the column: `reset_for_retry`
        // compares the two, so samples straddling a millisecond would break its swap.
        let now = self.clock.now();
        let now_ms = now.as_millisecond();
        let mut conn = self.conn().await?;
        let row = diesel::sql_query(
            "SELECT record, version FROM autumn_job_tracking \
             WHERE key = ? AND expires_at > ?",
        )
        .bind::<diesel::sql_types::Text, _>(key)
        .bind::<diesel::sql_types::BigInt, _>(now_ms)
        .get_result::<SqliteTrackingRow>(&mut *conn)
        .await
        .optional()
        .map_err(|error| {
            AutumnError::internal_server_error_msg(format!("job tracking select failed: {error}"))
        })?;

        // Nothing to update, and nothing to retry.
        let Some(row) = row else {
            return Ok(true);
        };
        let mut record =
            serde_json::from_str::<TrackedJobRecord>(&row.record).map_err(|error| {
                AutumnError::internal_server_error_msg(format!(
                    "job tracking deserialize failed: {error}"
                ))
            })?;
        // A settled record is final. `apply_complete` and `apply_fail` replace the status
        // unconditionally, so without this a stale overlapping attempt (delivery is at-least-once)
        // could flip `failed` to `succeeded` or back. Only `reset_for_retry` leaves a terminal
        // state, and not via here.
        if record.status.is_terminal() {
            return Ok(true);
        }
        f(&mut record);
        record.updated_at = now;
        let payload = serde_json::to_string(&record).map_err(|error| {
            AutumnError::internal_server_error_msg(format!(
                "job tracking serialize failed: {error}"
            ))
        })?;

        // `version = ?` is the swap and the write bumps it, so it matches only if nothing wrote
        // since the read above.
        let written = diesel::sql_query(
            "UPDATE autumn_job_tracking \
             SET record = ?, updated_at = ?, expires_at = ?, version = version + 1 \
             WHERE key = ? AND version = ?",
        )
        .bind::<diesel::sql_types::Text, _>(&payload)
        .bind::<diesel::sql_types::BigInt, _>(now_ms)
        .bind::<diesel::sql_types::BigInt, _>(self.expires_at_ms(now_ms))
        .bind::<diesel::sql_types::Text, _>(key)
        .bind::<diesel::sql_types::BigInt, _>(row.version)
        .execute(&mut *conn)
        .await
        .map_err(|error| {
            AutumnError::internal_server_error_msg(format!("job tracking update failed: {error}"))
        })?;
        Ok(written > 0)
    }

    /// Serialize a fresh pending record for `owner`, stamped `now`.
    ///
    /// Takes the instant rather than reading the clock, so the caller writes
    /// the same value into the record and the column.
    fn pending_record(owner: TrackedJobOwner, now: Timestamp) -> AutumnResult<String> {
        let record = TrackedJobRecord {
            status: TrackedJobStatus::Pending,
            progress_pct: None,
            progress_message: None,
            result: None,
            error: None,
            owner,
            updated_at: now,
        };
        serde_json::to_string(&record).map_err(|error| {
            AutumnError::internal_server_error_msg(format!(
                "job tracking serialize failed: {error}"
            ))
        })
    }
}

#[cfg(feature = "sqlite")]
impl JobTrackingStore for SqliteJobTrackingStore {
    fn create<'a>(&'a self, key: &'a str, owner: TrackedJobOwner) -> BoxFut<'a, AutumnResult<()>> {
        Box::pin(async move {
            use diesel_async::RunQueryDsl as _;

            let now = self.clock.now();
            let now_ms = now.as_millisecond();
            let payload = Self::pending_record(owner, now)?;
            let mut conn = self.conn().await?;
            diesel::sql_query(
                "INSERT INTO autumn_job_tracking (key, record, updated_at, expires_at, version) \
                 VALUES (?, ?, ?, ?, 0) \
                 ON CONFLICT(key) DO UPDATE SET \
                     record = excluded.record, \
                     updated_at = excluded.updated_at, \
                     expires_at = excluded.expires_at, \
                     version = autumn_job_tracking.version + 1",
            )
            .bind::<diesel::sql_types::Text, _>(key)
            .bind::<diesel::sql_types::Text, _>(&payload)
            .bind::<diesel::sql_types::BigInt, _>(now_ms)
            .bind::<diesel::sql_types::BigInt, _>(self.expires_at_ms(now_ms))
            .execute(&mut *conn)
            .await
            .map_err(|error| {
                AutumnError::internal_server_error_msg(format!(
                    "job tracking insert failed: {error}"
                ))
            })?;
            Ok(())
        })
    }

    fn update_record<'a>(
        &'a self,
        key: &'a str,
        f: &'a (dyn Fn(&mut TrackedJobRecord) + Send + Sync),
    ) -> BoxFut<'a, AutumnResult<()>> {
        Box::pin(self.update(key, f))
    }

    fn reset_for_retry<'a>(
        &'a self,
        key: &'a str,
        owner: TrackedJobOwner,
        expected: RetryToken,
    ) -> BoxFut<'a, AutumnResult<()>> {
        Box::pin(async move {
            use diesel_async::RunQueryDsl as _;

            let now = self.clock.now();
            let now_ms = now.as_millisecond();
            let payload = Self::pending_record(owner, now)?;
            let mut conn = self.conn().await?;
            // Compare-and-swap, so a retry that settles before this call returns is not clobbered.
            diesel::sql_query(
                "UPDATE autumn_job_tracking \
                 SET record = ?, updated_at = ?, expires_at = ?, version = version + 1 \
                 WHERE key = ? AND version = ?",
            )
            .bind::<diesel::sql_types::Text, _>(&payload)
            .bind::<diesel::sql_types::BigInt, _>(now_ms)
            .bind::<diesel::sql_types::BigInt, _>(self.expires_at_ms(now_ms))
            .bind::<diesel::sql_types::Text, _>(key)
            .bind::<diesel::sql_types::BigInt, _>(token_to_db(expected))
            .execute(&mut *conn)
            .await
            .map_err(|error| {
                AutumnError::internal_server_error_msg(format!(
                    "job tracking reset failed: {error}"
                ))
            })?;
            Ok(())
        })
    }

    fn get_with_token<'a>(
        &'a self,
        key: &'a str,
    ) -> BoxFut<'a, AutumnResult<Option<(TrackedJobRecord, RetryToken)>>> {
        Box::pin(async move {
            use diesel::OptionalExtension as _;
            use diesel_async::RunQueryDsl as _;

            let now_ms = self.now_ms();
            let mut conn = self.conn().await?;
            let row = diesel::sql_query(
                "SELECT record, version FROM autumn_job_tracking \
                 WHERE key = ? AND expires_at > ?",
            )
            .bind::<diesel::sql_types::Text, _>(key)
            .bind::<diesel::sql_types::BigInt, _>(now_ms)
            .get_result::<SqliteTrackingRow>(&mut *conn)
            .await
            .optional()
            .map_err(|error| {
                AutumnError::internal_server_error_msg(format!(
                    "job tracking select failed: {error}"
                ))
            })?;

            row.map(|row| decode_row(&row.record, row.version))
                .transpose()
        })
    }
}

/// Build the tracking store matching `config.backend`.
///
/// Honors `config.tracking.ttl_secs`. Redis when `backend = "redis"` and a
/// valid URL is configured; `SQLite` when `backend = "sqlite"` and `state` has
/// a pool; Postgres when `backend = "postgres"` and `state` has a pool;
/// in-memory otherwise — including as a fallback when the selected backend is
/// not actually reachable or configured, which is logged rather than fatal,
/// since the job runtime itself raises the real error for that case.
fn store_for_config(
    state: &AppState,
    config: &crate::config::JobConfig,
) -> Arc<dyn JobTrackingStore> {
    // `state` is unused in builds with no database arm below (e.g. `redis`-only).
    let _ = state;
    match config.backend.as_str() {
        #[cfg(feature = "redis")]
        "redis" => {
            if let Some(store) = build_redis_tracking_store(config) {
                return Arc::new(store);
            }
            tracing::warn!(
                "jobs.backend=redis but jobs.redis.url is not configured; falling back to an \
                 in-memory job tracking store (tracked job status will not survive a restart)"
            );
        }
        // Records live in the queue's SQLite file, so a status survives a restart and is shared
        // by every process on the host, as a web/worker split needs (#1907).
        #[cfg(feature = "sqlite")]
        "sqlite" => {
            if let Some(pool) = state.pool() {
                return Arc::new(
                    SqliteJobTrackingStore::new(pool.clone(), config.tracking.ttl_secs)
                        .with_clock(state.clock_arc()),
                );
            }
            tracing::warn!(
                "jobs.backend=sqlite but no database pool is configured; falling back to an \
                 in-memory job tracking store (tracked job status will not survive a restart)"
            );
        }
        // Under `sqlite`, `state.pool()` is a SQLite pool, and the Postgres job backend is refused
        // earlier (see `start_postgres_runtime`), so this arm is compiled out.
        #[cfg(all(feature = "db", not(feature = "sqlite")))]
        "postgres" => {
            if let Some(pool) = state.pool() {
                let retention_window = state
                    .config_arc()
                    .retention
                    .window("job_tracking")
                    .map(|window| window.as_secs());
                return Arc::new(
                    PgJobTrackingStore::new(pool.clone(), config.tracking.ttl_secs)
                        .with_retention_window_secs(retention_window),
                );
            }
            tracing::warn!(
                "jobs.backend=postgres but no database pool is configured; falling back to an \
                 in-memory job tracking store (tracked job status will not survive a restart)"
            );
        }
        _ => {}
    }
    Arc::new(InMemoryJobTrackingStore::new(config.tracking.ttl_secs))
}

/// Install a tracking store built from `config` (honoring
/// `jobs.tracking.ttl_secs`) if this app doesn't already have one installed.
///
/// Called by `crate::job::start_runtime` before dispatching to a
/// backend-specific starter, so the config-driven TTL wins over
/// [`ensure_tracking_store_installed`]'s hardcoded default (that function
/// runs afterward, inside `install_job_client`, and is a no-op once a store
/// is already present).
///
/// See [`ensure_tracking_store_installed`] for why this also reinstalls when
/// the global fallback is missing, even if `state`'s extension is present.
pub(crate) fn ensure_tracking_store_installed_from_config(
    state: &AppState,
    config: &crate::config::JobConfig,
) {
    if tracking_store_from_state(state).is_none() || global_tracking_store().is_none() {
        install_tracking_store(state, store_for_config(state, config));
    }
}

/// Resolve the tracking store from `state`'s extensions.
pub(crate) fn tracking_store_from_state(state: &AppState) -> Option<Arc<dyn JobTrackingStore>> {
    state
        .extension::<JobTrackingStoreEntry>()
        .map(|entry| entry.0.clone())
}

/// Resolve the process-global tracking store used by the free
/// `enqueue_tracked` functions (which have no `AppState`).
pub(crate) fn global_tracking_store() -> Option<Arc<dyn JobTrackingStore>> {
    GLOBAL_TRACKING_STORE.get()?.read().ok()?.clone()
}

/// Reset the process-global tracking store, mirroring
/// [`crate::job::clear_global_job_client`].
///
/// Uses `get_or_init` rather than a `get()`-then-`set()` pair: with the
/// latter, a concurrent [`install_tracking_store`] could publish its slot
/// between the two calls, the `set` would fail silently, and the clear
/// would be lost (modelled in `chaos_job_tracking_store_loom`).
pub(crate) fn clear_global_tracking_store() {
    let lock = GLOBAL_TRACKING_STORE.get_or_init(|| RwLock::new(None));
    if let Ok(mut guard) = lock.write() {
        *guard = None;
    }
}

/// Reject a payload shaped like the tracked-job envelope: a top-level object
/// carrying a `__autumn_tracked` field.
///
/// Only [`wrap_tracked_payload`] (via `enqueue_tracked`/`enqueue_tracked_for`)
/// may construct a payload with this shape. Every other enqueue entry point
/// must call this first so that a plain job's `Args` struct can never
/// coincidentally collide with — and be silently misinterpreted as — a
/// tracked job's envelope by [`take_tracked_payload`]/[`split_tracked_payload`].
pub(crate) fn reject_reserved_envelope_marker(payload: &Value) -> AutumnResult<()> {
    let collides = payload
        .as_object()
        .is_some_and(|obj| obj.contains_key(ENVELOPE_MARKER));
    if collides {
        return Err(AutumnError::bad_request_msg(format!(
            "job payload must not contain a top-level '{ENVELOPE_MARKER}' field; this name is \
             reserved for autumn_web::job::enqueue_tracked"
        )));
    }
    Ok(())
}

/// If `payload` is a tracked-job envelope, settle its tracking record to
/// `failed` with `message`.
///
/// Used by each backend's execute path when it short-circuits before
/// `run_job_handler` runs (an admin-canceled job, an unregistered job name)
/// — without this, those paths are the only way a tracked job's status
/// record could be left stuck at `pending`/`running` until TTL expiry, even
/// though the job itself already reached a terminal outcome.
pub(crate) async fn settle_tracked_payload_as_failed(
    state: &AppState,
    payload: &Value,
    message: &str,
) {
    settle_tracked_payload_with_store(tracking_store_from_state(state), payload, message).await;
}

/// Like [`settle_tracked_payload_as_failed`], but resolves the store from
/// the process-global fallback instead of an `AppState` extension.
///
/// For use by admin backends (`RedisJobAdminBackend`, `PgJobAdminBackend`, and
/// the `SQLite` one) that operate directly against a queue backend with no
/// `AppState` in hand — an operator cancelling a job that hasn't reached a
/// worker yet goes through these paths, not `run_job_handler`.
pub(crate) async fn settle_tracked_payload_as_failed_globally(payload: &Value, message: &str) {
    settle_tracked_payload_with_store(global_tracking_store(), payload, message).await;
}

/// Longest wait for one terminal write to the tracking store. A stalled store
/// must not hold a worker. The record then expires through its TTL.
pub(crate) const TRACKING_SETTLE_CAP: std::time::Duration = std::time::Duration::from_secs(5);

/// Run one terminal write to the tracking store, bounded by
/// [`TRACKING_SETTLE_CAP`]. On a timeout, log a warning and return `Ok`: the
/// record then expires through its TTL.
pub(crate) async fn capped_settle(
    write: impl Future<Output = AutumnResult<()>>,
) -> AutumnResult<()> {
    tokio::time::timeout(TRACKING_SETTLE_CAP, write)
        .await
        .unwrap_or_else(|_| {
            let cap_ms = TRACKING_SETTLE_CAP.as_millis();
            tracing::warn!(cap_ms, "tracking settle timed out");
            Ok(())
        })
}

async fn settle_tracked_payload_with_store(
    store: Option<Arc<dyn JobTrackingStore>>,
    payload: &Value,
    message: &str,
) {
    let (key, _) = split_tracked_payload(payload);
    let Some(key) = key else {
        return;
    };
    if let Some(store) = store {
        let _ = capped_settle(store.fail(key, message.to_owned())).await;
    }
}

/// A tracking record's owner and [`RetryToken`], captured *before* an admin
/// retry makes the job visible to workers again, so
/// [`apply_retry_reset`] can later detect whether anything wrote to the
/// record in the meantime.
pub(crate) type RetrySnapshot = (TrackedJobOwner, RetryToken);

/// If `payload` is a tracked-job envelope, read its current tracking record.
///
/// Callers on the admin retry paths must call this *before* re-enqueueing —
/// i.e. before the retried job can possibly be claimed and executed — and
/// pass the result to [`apply_retry_reset`] once the retry is confirmed.
/// Reading it any later (e.g. after the re-enqueue) defeats the purpose: a
/// fast retry could already have run to completion and settled the record,
/// and a read at that point would capture the *fresh* terminal write as the
/// CAS baseline, making the later reset believe nothing has changed since
/// and clobber it anyway.
pub(crate) async fn capture_retry_snapshot(payload: &Value) -> Option<RetrySnapshot> {
    let (key, _) = split_tracked_payload(payload);
    let key = key?;
    let store = global_tracking_store()?;
    let (record, token) = store.get_with_token(key).await.ok().flatten()?;
    Some((record.owner, token))
}

/// If `payload` is a tracked-job envelope and `snapshot` is `Some` (i.e.
/// [`capture_retry_snapshot`] found a record before the retry was
/// re-enqueued), reset the tracking record back to `pending` — preserving
/// the captured owner — now that the admin retry has succeeded.
///
/// `mark_running`/`set_progress` intentionally no-op once a record is
/// terminal, to protect against a stray write from an abandoned attempt
/// overwriting a legitimate final result — but that guard also means a
/// retried job's progress would never surface without this: the public
/// status would stay at its previous `failed` state until the retry itself
/// settles. Resolves the store from the process-global fallback since none
/// of the three admin backends (`JobAdminMemoryBackend`,
/// `RedisJobAdminBackend`, `PgJobAdminBackend`) carry an `AppState`.
///
/// The reset only applies if the record is unchanged since `snapshot` was
/// captured ([`JobTrackingStore::reset_for_retry`] is a compare-and-swap on
/// the [`RetryToken`]), so a fast retry that already settled the record before
/// this call runs is left alone rather than stomped back to a stale
/// `pending`.
pub(crate) async fn apply_retry_reset(payload: &Value, snapshot: Option<RetrySnapshot>) {
    let Some((owner, expected)) = snapshot else {
        return;
    };
    let (key, _) = split_tracked_payload(payload);
    let Some(key) = key else {
        return;
    };
    let Some(store) = global_tracking_store() else {
        return;
    };
    let _ = store.reset_for_retry(key, owner, expected).await;
}

// ── enqueue_tracked ────────────────────────────────────────────────────────────

/// Built-in route prefix for polling a tracked job's status: the full path is
/// `{JOB_STATUS_PATH_PREFIX}{token}`.
pub(crate) const JOB_STATUS_PATH_PREFIX: &str = "/_autumn/jobs/";

/// A handle returned by [`enqueue_tracked`]/[`enqueue_tracked_for`] carrying
/// the public, unguessable token used to poll the job's tracked status.
///
/// The token is distinct from (and never reveals) the internal job id.
#[derive(Debug, Clone)]
pub struct TrackedJobHandle {
    /// The raw, unguessable polling token. Deliver this to the caller (e.g.
    /// embed it in a redirect or JSON response) — it cannot be recovered
    /// later; only its hash is persisted.
    pub token: String,
}

impl TrackedJobHandle {
    /// The path of the built-in status route for this handle's token.
    #[must_use]
    pub fn status_path(&self) -> String {
        format!("{JOB_STATUS_PATH_PREFIX}{}", self.token)
    }
}

/// Enqueue `name` with `payload`, returning a [`TrackedJobHandle`].
///
/// The handle's token is an anonymous capability: anyone holding the token
/// may poll the job's status. Use [`enqueue_tracked_for`] to bind status
/// access to a session or authenticated user instead.
///
/// # Errors
///
/// Returns an internal error when the job runtime or its tracking store are
/// not initialized, when `name` does not match a registered job, or when the
/// active backend rejects the enqueue operation.
pub async fn enqueue_tracked(name: &str, payload: Value) -> AutumnResult<TrackedJobHandle> {
    enqueue_tracked_for(name, payload, TrackedJobOwner::Anonymous).await
}

/// Like [`enqueue_tracked`], binding the tracked status record to `owner` so
/// only a request matching that session/user may poll it.
///
/// # Errors
///
/// See [`enqueue_tracked`].
pub async fn enqueue_tracked_for(
    name: &str,
    payload: Value,
    owner: TrackedJobOwner,
) -> AutumnResult<TrackedJobHandle> {
    let client = crate::job::global_job_client().ok_or_else(|| {
        AutumnError::internal_server_error(std::io::Error::other(
            "job runtime is not initialized; register jobs with AppBuilder::jobs()",
        ))
    })?;
    let store = global_tracking_store().ok_or_else(|| {
        AutumnError::internal_server_error(std::io::Error::other(
            "job tracking store is not initialized; register jobs with AppBuilder::jobs()",
        ))
    })?;

    let token = crate::auth::generate_raw_token();
    let key = crate::auth::hash_api_token(&token);
    store.create(&key, owner).await?;

    let wrapped = wrap_tracked_payload(&key, &payload);
    match client.enqueue_with_outcome(name, wrapped).await {
        Ok(crate::job::EnqueueOutcome::Queued) => {}
        Ok(crate::job::EnqueueOutcome::Deduplicated) => {
            capped_settle(store.fail(&key, "An equivalent job is already in progress.".to_owned()))
                .await?;
        }
        Ok(crate::job::EnqueueOutcome::Skipped) => {
            // An interceptor swallowed the job; settle the record so it is not left pending.
            capped_settle(store.fail(&key, "The job could not be enqueued.".to_owned())).await?;
        }
        Err(error) => {
            // The job never entered the queue; settle the record rather than leave it pending.
            let _ =
                capped_settle(store.fail(&key, "The job could not be enqueued.".to_owned())).await;
            return Err(error);
        }
    }

    Ok(TrackedJobHandle { token })
}

// ── Status route ───────────────────────────────────────────────────────────────

#[cfg(feature = "job-tracking")]
/// The built-in status route's axum path pattern (mounted at
/// `mount_framework_routes` time when `jobs.tracking.route_enabled`).
pub(crate) const JOB_STATUS_ROUTE_PATH: &str = "/_autumn/jobs/{token}";

#[cfg(feature = "job-tracking")]
/// JSON representation of a tracked job's status, returned by the built-in
/// status route to API clients (and reused as the data behind the htmx
/// fragment for browser clients).
#[derive(Debug, Clone, Serialize)]
struct JobStatusDto {
    status: TrackedJobStatus,
    progress: Option<u8>,
    message: Option<String>,
    result: Option<Value>,
    error: Option<String>,
}

#[cfg(feature = "job-tracking")]
impl From<&TrackedJobRecord> for JobStatusDto {
    fn from(record: &TrackedJobRecord) -> Self {
        Self {
            status: record.status,
            progress: record.progress_pct,
            message: record.progress_message.clone(),
            result: record.result.clone(),
            error: record.error.clone(),
        }
    }
}

#[cfg(feature = "job-tracking")]
/// Router for the framework's built-in tracked-job status endpoint.
///
/// Mounted automatically unless `jobs.tracking.route_enabled = false`.
pub(crate) fn status_router() -> axum::Router<AppState> {
    axum::Router::new().route(
        JOB_STATUS_ROUTE_PATH,
        axum::routing::get(job_status_handler),
    )
}

#[cfg(feature = "job-tracking")]
/// `GET /_autumn/jobs/{token}`: resolve the tracked-job record for `token`
/// and return it as JSON for API clients, or an htmx-pollable HTML fragment
/// for browsers (content-negotiated). Unknown, expired, and unauthorized
/// tokens all render the identical 404 so the route is never an
/// existence/ownership oracle.
async fn job_status_handler(
    axum::extract::State(state): axum::extract::State<AppState>,
    axum::extract::Path(token): axum::extract::Path<String>,
    session: crate::session::Session,
    headers: axum::http::HeaderMap,
) -> AutumnResult<axum::response::Response> {
    let not_found = || AutumnError::not_found_msg("This job status page could not be found.");

    let store = tracking_store_from_state(&state).ok_or_else(not_found)?;
    let key = crate::auth::hash_api_token(&token);
    let record = store.get(&key).await?.ok_or_else(not_found)?;
    if !record.owner.authorizes(&session, &state).await {
        return Err(not_found());
    }

    let path = format!("{JOB_STATUS_PATH_PREFIX}{token}");
    let mut response = render_status_response(&record, &headers, &path);
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

#[cfg(feature = "job-tracking")]
/// Whether the request prefers an htmx-pollable HTML fragment over JSON:
/// true for an htmx request (`HX-Request: true`) or an `Accept` header that
/// explicitly prefers `text/html` over JSON, per
/// [`crate::middleware::error_page_filter::accept_prefers_html`]. An absent,
/// empty, or bare-wildcard (`*/*`) `Accept` header — curl and most
/// `fetch()`/HTTP-client defaults — prefers JSON, since this route is
/// JSON-first for API clients and only a real browser navigation sends an
/// explicit `text/html` preference. Rendering is only possible with the
/// `maud` feature enabled.
#[cfg(feature = "maud")]
fn wants_html_response(headers: &axum::http::HeaderMap) -> bool {
    let is_htmx = headers
        .get("hx-request")
        .is_some_and(|value| value == "true");
    if is_htmx {
        return true;
    }
    // `accept_prefers_html` treats a bare `*/*` as a browser, but curl and most HTTP clients
    // send that too. This route is JSON-first, so require an explicit `text/html`, which every
    // real browser navigation sends.
    let accept = headers
        .get(axum::http::header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    accept.contains("text/html")
        && crate::middleware::error_page_filter::accept_prefers_html(headers)
}

#[cfg(feature = "job-tracking")]
#[cfg(feature = "maud")]
fn render_status_response(
    record: &TrackedJobRecord,
    headers: &axum::http::HeaderMap,
    path: &str,
) -> axum::response::Response {
    if wants_html_response(headers) {
        status_fragment(record, path).into_response()
    } else {
        axum::Json(JobStatusDto::from(record)).into_response()
    }
}

#[cfg(feature = "job-tracking")]
#[cfg(not(feature = "maud"))]
fn render_status_response(
    record: &TrackedJobRecord,
    _headers: &axum::http::HeaderMap,
    _path: &str,
) -> axum::response::Response {
    axum::Json(JobStatusDto::from(record)).into_response()
}

#[cfg(feature = "job-tracking")]
/// Render the htmx-pollable status fragment.
///
/// While pending/running, the wrapper `div` carries
/// `hx-get={path} hx-trigger="every 2s" hx-swap="outerHTML"` so it re-fetches
/// and replaces itself every 2 seconds with zero app-authored JS. Once the
/// job reaches a terminal state the fragment carries **no** `hx-*`
/// attributes, so htmx has nothing left to poll — it renders the download
/// link (when the result carries a `download_url`) or the failure message.
#[cfg(feature = "maud")]
fn status_fragment(record: &TrackedJobRecord, path: &str) -> maud::Markup {
    let terminal = record.status.is_terminal();
    let (hx_get, hx_trigger, hx_swap) = if terminal {
        (None, None, None)
    } else {
        (Some(path), Some("every 2s"), Some("outerHTML"))
    };
    let pct = record.progress_pct.unwrap_or(0);

    maud::html! {
        div id="autumn-job-status" class="autumn-job-status"
            hx-get=[hx_get] hx-trigger=[hx_trigger] hx-swap=[hx_swap]
        {
            @match record.status {
                TrackedJobStatus::Pending | TrackedJobStatus::Running => {
                    progress class="autumn-job-status__bar" value=(pct) max="100" {}
                    @if let Some(message) = &record.progress_message {
                        p class="autumn-job-status__message" { (message) }
                    } @else {
                        p class="autumn-job-status__message" { (pct) "%" }
                    }
                }
                TrackedJobStatus::Succeeded => {
                    @if let Some(url) = record
                        .result
                        .as_ref()
                        .and_then(|result| result.get("download_url"))
                        .and_then(Value::as_str)
                    {
                        p class="autumn-job-status__success" {
                            a href=(url) download="" { "Download" }
                        }
                    } @else {
                        p class="autumn-job-status__success" { "Completed." }
                    }
                }
                TrackedJobStatus::Failed => {
                    p class="autumn-job-status__error" {
                        (record.error.as_deref().unwrap_or(GENERIC_FAILURE_MESSAGE))
                    }
                }
            }
        }
    }
}

// ── In-memory store ───────────────────────────────────────────────────────────

struct MemoryEntry {
    record: TrackedJobRecord,
    expires_at: Timestamp,
    /// Write counter; the [`RetryToken`] value.
    version: u64,
}

/// Sweep expired entries out of an [`InMemoryJobTrackingStore`] every this
/// many [`InMemoryJobTrackingStore::create`] calls, so long-running processes
/// don't accumulate one dead `HashMap` entry per tracked job forever — `get`
/// already filters expired entries out of reads, but without this they'd
/// never actually be freed. Amortized rather than swept on every write to
/// keep the common-case cost of `create` O(1).
const IN_MEMORY_SWEEP_INTERVAL: u64 = 100;

/// In-memory [`JobTrackingStore`] for development, testing, and the `local`
/// job backend. State is lost on restart and not shared across processes.
#[derive(Clone)]
pub struct InMemoryJobTrackingStore {
    entries: Arc<RwLock<HashMap<String, MemoryEntry>>>,
    ttl: SignedDuration,
    clock: Arc<dyn ClockSource>,
    creates_since_sweep: Arc<AtomicU64>,
}

impl InMemoryJobTrackingStore {
    /// Construct a store whose records expire `ttl_secs` after their last
    /// write.
    #[must_use]
    pub fn new(ttl_secs: u64) -> Self {
        Self {
            entries: Arc::new(RwLock::new(HashMap::new())),
            // A huge `ttl_secs` clamps to the longest duration instead of
            // wrapping.
            ttl: crate::time_math::saturating_duration_secs(ttl_secs),
            clock: Arc::new(SystemClock),
            creates_since_sweep: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Replace the clock used to evaluate expiry.
    ///
    /// Defaults to [`SystemClock`]; tests pass a
    /// [`crate::time::FixedClock`] / [`crate::time::TickingClock`] to make
    /// expiry deterministic.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn ClockSource>) -> Self {
        self.clock = clock;
        self
    }

    fn is_live(&self, entry: &MemoryEntry) -> bool {
        entry.expires_at > self.clock.now()
    }

    #[cfg(test)]
    fn raw_entry_count(&self) -> usize {
        self.entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    #[allow(clippy::significant_drop_tightening)]
    fn insert_and_maybe_sweep(&self, key: &str, record: TrackedJobRecord, now: Timestamp) {
        let mut guard = self
            .entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let version = guard
            .get(key)
            .map_or(0, |entry| entry.version.saturating_add(1));
        guard.insert(
            key.to_owned(),
            MemoryEntry {
                record,
                expires_at: crate::time_math::saturating_ts_add(now, self.ttl),
                version,
            },
        );
        if self
            .creates_since_sweep
            .fetch_add(1, Ordering::Relaxed)
            .is_multiple_of(IN_MEMORY_SWEEP_INTERVAL)
        {
            guard.retain(|_, entry| entry.expires_at > now);
        }
    }

    #[allow(clippy::significant_drop_tightening)]
    fn with_record_mut<F>(&self, key: &str, f: F)
    where
        F: FnOnce(&mut TrackedJobRecord),
    {
        let mut guard = self
            .entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = self.clock.now();
        if let Some(entry) = guard.get_mut(key)
            && self.is_live(entry)
        {
            f(&mut entry.record);
            entry.record.updated_at = now;
            entry.expires_at = crate::time_math::saturating_ts_add(now, self.ttl);
            entry.version = entry.version.saturating_add(1);
        }
    }

    #[allow(clippy::significant_drop_tightening)]
    fn reset_for_retry_if_unchanged(
        &self,
        key: &str,
        owner: TrackedJobOwner,
        expected: RetryToken,
    ) {
        let now = self.clock.now();
        let mut guard = self
            .entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = guard.get(key)
            && self.is_live(entry)
            && entry.version == expected.get()
        {
            let version = entry.version.saturating_add(1);
            guard.insert(
                key.to_owned(),
                MemoryEntry {
                    record: TrackedJobRecord {
                        status: TrackedJobStatus::Pending,
                        progress_pct: None,
                        progress_message: None,
                        result: None,
                        error: None,
                        owner,
                        updated_at: now,
                    },
                    expires_at: crate::time_math::saturating_ts_add(now, self.ttl),
                    version,
                },
            );
        }
    }
}

impl JobTrackingStore for InMemoryJobTrackingStore {
    fn create<'a>(&'a self, key: &'a str, owner: TrackedJobOwner) -> BoxFut<'a, AutumnResult<()>> {
        Box::pin(async move {
            let now = self.clock.now();
            let record = TrackedJobRecord {
                status: TrackedJobStatus::Pending,
                progress_pct: None,
                progress_message: None,
                result: None,
                error: None,
                owner,
                updated_at: now,
            };
            self.insert_and_maybe_sweep(key, record, now);
            Ok(())
        })
    }

    fn update_record<'a>(
        &'a self,
        key: &'a str,
        f: &'a (dyn Fn(&mut TrackedJobRecord) + Send + Sync),
    ) -> BoxFut<'a, AutumnResult<()>> {
        Box::pin(async move {
            self.with_record_mut(key, f);
            Ok(())
        })
    }

    fn reset_for_retry<'a>(
        &'a self,
        key: &'a str,
        owner: TrackedJobOwner,
        expected: RetryToken,
    ) -> BoxFut<'a, AutumnResult<()>> {
        Box::pin(async move {
            self.reset_for_retry_if_unchanged(key, owner, expected);
            Ok(())
        })
    }

    fn get_with_token<'a>(
        &'a self,
        key: &'a str,
    ) -> BoxFut<'a, AutumnResult<Option<(TrackedJobRecord, RetryToken)>>> {
        Box::pin(async move {
            let guard = self
                .entries
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Ok(guard
                .get(key)
                .filter(|entry| self.is_live(entry))
                .map(|entry| (entry.record.clone(), RetryToken::new(entry.version))))
        })
    }
}

// ── Redis store ───────────────────────────────────────────────────────────────

/// Redis-backed [`JobTrackingStore`].
///
/// Each record is a single JSON blob under `SET … EX ttl_secs`, so a write
/// both persists and refreshes the TTL in one round trip, and Redis itself
/// expires stale records — no sweeper needed.
#[cfg(feature = "redis")]
#[derive(Clone)]
pub struct RedisJobTrackingStore {
    connection: redis::aio::ConnectionManager,
    key_prefix: String,
    ttl_secs: u64,
}

#[cfg(feature = "redis")]
impl RedisJobTrackingStore {
    /// Construct a store over an existing connection, namespacing keys under
    /// `key_prefix` and expiring records `ttl_secs` after their last write.
    #[must_use]
    pub fn new(
        connection: redis::aio::ConnectionManager,
        key_prefix: impl Into<String>,
        ttl_secs: u64,
    ) -> Self {
        Self {
            connection,
            key_prefix: key_prefix.into(),
            ttl_secs,
        }
    }

    fn key_for(&self, key: &str) -> String {
        format!("{}:tracking:{key}", self.key_prefix)
    }

    /// Serialize `record` with its write counter as a `version` field.
    fn encode(record: &TrackedJobRecord, version: u64) -> AutumnResult<String> {
        let mut value = serde_json::to_value(record).map_err(|error| {
            AutumnError::internal_server_error_msg(format!(
                "job tracking serialize failed: {error}"
            ))
        })?;
        if let Some(object) = value.as_object_mut() {
            object.insert("version".to_owned(), Value::from(version));
        }
        Ok(value.to_string())
    }

    /// Write `record` as write number `version`.
    async fn write(&self, key: &str, record: &TrackedJobRecord, version: u64) -> AutumnResult<()> {
        use redis::AsyncCommands as _;
        let payload = Self::encode(record, version)?;
        self.connection
            .clone()
            .set_ex::<_, _, ()>(self.key_for(key), payload, self.ttl_secs.max(1))
            .await
            .map_err(|error| {
                AutumnError::internal_server_error_msg(format!(
                    "job tracking redis write failed: {error}"
                ))
            })
    }

    /// Read a record with its write counter. A blob from an earlier build has
    /// no counter and reads as `0`.
    async fn read(&self, key: &str) -> AutumnResult<Option<(TrackedJobRecord, u64)>> {
        use redis::AsyncCommands as _;
        let payload: Option<String> = self
            .connection
            .clone()
            .get(self.key_for(key))
            .await
            .map_err(|error| {
                AutumnError::internal_server_error_msg(format!(
                    "job tracking redis read failed: {error}"
                ))
            })?;
        payload
            .map(|payload| {
                let deserialize_error = |error: serde_json::Error| {
                    AutumnError::internal_server_error_msg(format!(
                        "job tracking deserialize failed: {error}"
                    ))
                };
                let value = serde_json::from_str::<Value>(&payload).map_err(deserialize_error)?;
                let version = value.get("version").and_then(Value::as_u64).unwrap_or(0);
                let record =
                    serde_json::from_value::<TrackedJobRecord>(value).map_err(deserialize_error)?;
                Ok((record, version))
            })
            .transpose()
    }

    /// Read-modify-write under a compare-and-swap: a no-op if the key is
    /// unknown or expired. A lost swap re-reads and reapplies, so two writers
    /// never leave the same version on different content.
    async fn update(&self, key: &str, f: impl Fn(&mut TrackedJobRecord)) -> AutumnResult<()> {
        for _ in 0..REDIS_CAS_RETRIES {
            let Some((mut record, version)) = self.read(key).await? else {
                return Ok(());
            };
            f(&mut record);
            record.updated_at = crate::time::ambient_now();
            if self
                .write_if_unchanged(key, RetryToken::new(version), &record)
                .await?
            {
                return Ok(());
            }
        }
        Err(AutumnError::internal_server_error_msg(format!(
            "job tracking update lost its compare-and-swap {REDIS_CAS_RETRIES} times"
        )))
    }

    /// Atomically overwrite the record with `new_record`, but only if the
    /// stored write counter still equals `expected` — a compare-and-swap
    /// guard evaluated inside a single Lua script so the check-then-write
    /// cannot race against a concurrent write landing in between. Returns
    /// whether the swap landed.
    async fn write_if_unchanged(
        &self,
        key: &str,
        expected: RetryToken,
        new_record: &TrackedJobRecord,
    ) -> AutumnResult<bool> {
        const SCRIPT: &str = r"
local raw = redis.call('GET', KEYS[1])
if not raw then
  return 0
end
local record = cjson.decode(raw)
if (tonumber(record.version) or 0) ~= tonumber(ARGV[1]) then
  return 0
end
redis.call('SET', KEYS[1], ARGV[2], 'EX', ARGV[3])
return 1
";
        let payload = Self::encode(new_record, expected.get().saturating_add(1))?;
        let landed = redis::cmd("EVAL")
            .arg(SCRIPT)
            .arg(1)
            .arg(self.key_for(key))
            .arg(expected.get())
            .arg(payload)
            .arg(self.ttl_secs.max(1))
            .query_async::<i64>(&mut self.connection.clone())
            .await
            .map_err(|error| {
                AutumnError::internal_server_error_msg(format!(
                    "job tracking redis compare-and-swap failed: {error}"
                ))
            })?;
        Ok(landed == 1)
    }
}

#[cfg(feature = "redis")]
impl JobTrackingStore for RedisJobTrackingStore {
    fn create<'a>(&'a self, key: &'a str, owner: TrackedJobOwner) -> BoxFut<'a, AutumnResult<()>> {
        Box::pin(async move {
            let record = TrackedJobRecord {
                status: TrackedJobStatus::Pending,
                progress_pct: None,
                progress_message: None,
                result: None,
                error: None,
                owner,
                updated_at: crate::time::ambient_now(),
            };
            // A fresh token, so a reset holding the old record's one no-ops.
            let version = self
                .read(key)
                .await?
                .map_or(0, |(_, version)| version.saturating_add(1));
            self.write(key, &record, version).await
        })
    }

    fn update_record<'a>(
        &'a self,
        key: &'a str,
        f: &'a (dyn Fn(&mut TrackedJobRecord) + Send + Sync),
    ) -> BoxFut<'a, AutumnResult<()>> {
        Box::pin(self.update(key, f))
    }

    fn reset_for_retry<'a>(
        &'a self,
        key: &'a str,
        owner: TrackedJobOwner,
        expected: RetryToken,
    ) -> BoxFut<'a, AutumnResult<()>> {
        Box::pin(async move {
            let record = TrackedJobRecord {
                status: TrackedJobStatus::Pending,
                progress_pct: None,
                progress_message: None,
                result: None,
                error: None,
                owner,
                updated_at: crate::time::ambient_now(),
            };
            self.write_if_unchanged(key, expected, &record)
                .await
                .map(|_| ())
        })
    }

    fn get_with_token<'a>(
        &'a self,
        key: &'a str,
    ) -> BoxFut<'a, AutumnResult<Option<(TrackedJobRecord, RetryToken)>>> {
        Box::pin(async move {
            Ok(self
                .read(key)
                .await?
                .map(|(record, version)| (record, RetryToken::new(version))))
        })
    }
}

/// Build a [`RedisJobTrackingStore`] from `[jobs.redis]` config. Returns
/// `None` when no URL is configured or it fails to parse; the connection
/// manager itself connects lazily, so this never blocks on Redis being up.
#[cfg(feature = "redis")]
pub(crate) fn build_redis_tracking_store(
    config: &crate::config::JobConfig,
) -> Option<RedisJobTrackingStore> {
    let url = config
        .redis
        .url
        .clone()
        .filter(|url| !url.trim().is_empty())?;
    let client = crate::redis_tls::open_client(&url).ok()?;
    let connection = redis::aio::ConnectionManager::new_lazy_with_config(
        client,
        redis::aio::ConnectionManagerConfig::new(),
    )
    .ok()?;
    Some(RedisJobTrackingStore::new(
        connection,
        config.redis.key_prefix.clone(),
        config.tracking.ttl_secs,
    ))
}

// ── Postgres store ───────────────────────────────────────────────────────────

/// Maximum TTL in seconds (100 years). A larger value could overflow `timestamptz`.
#[cfg(feature = "postgres")]
const MAX_PG_TTL_SECS: i64 = 100 * 365 * 24 * 60 * 60;

/// The longest a progress write may leave `expires_at` unrefreshed, in
/// seconds. The bound is the smaller of this and 1% of the TTL.
#[cfg(feature = "postgres")]
const PG_REFRESH_SLACK_MAX_SECS: f64 = 60.0;

// Every Postgres statement the store runs is one of these fixed texts, run
// through `cached` so a connection prepares each once instead of on every
// write and read. A tracked job reads and writes its record several times.

/// A record and its write counter, if it has not expired.
#[cfg(feature = "postgres")]
const PG_READ_RECORD_SQL: &str = "SELECT record::TEXT AS record, version FROM autumn_job_tracking \
     WHERE key = $1 AND expires_at > NOW()";

/// A new pending record, replacing any record left under the same key.
#[cfg(feature = "postgres")]
const PG_CREATE_RECORD_SQL: &str = "INSERT INTO autumn_job_tracking (key, record, updated_at, expires_at) \
     VALUES ($1, $2::JSONB, $3, NOW() + make_interval(secs => $4::FLOAT8)) \
     ON CONFLICT (key) DO UPDATE SET \
         record = EXCLUDED.record, \
         updated_at = EXCLUDED.updated_at, \
         expires_at = EXCLUDED.expires_at, \
         version = autumn_job_tracking.version + 1";

/// A retry's fresh pending record, written only if the write counter is
/// still `$5`.
#[cfg(feature = "postgres")]
const PG_RESET_RECORD_SQL: &str = "UPDATE autumn_job_tracking SET record = $2::JSONB, updated_at = $3, \
     expires_at = NOW() + make_interval(secs => $4::FLOAT8), \
     version = version + 1 \
     WHERE key = $1 AND version = $5";

/// A settling write: the record is terminal, so it gets the full TTL from now.
#[cfg(feature = "postgres")]
const PG_SETTLE_RECORD_SQL: &str = "UPDATE autumn_job_tracking SET record = $2::JSONB, updated_at = $3, \
     expires_at = NOW() + make_interval(secs => $4::FLOAT8), \
     version = version + 1 \
     WHERE key = $1 AND expires_at > NOW()";

/// A progress write: the record is still pending or running.
///
/// `updated_at` and `expires_at` move only when the last refresh is more than
/// `$5` seconds old. Both columns are indexed, so an update that changes them
/// adds an entry to all three indexes and is never HOT. A job that reports
/// progress every few seconds rewrote all three indexes on every report; when
/// the two columns keep their values, Postgres can update the row in place
/// on its page (HOT) and the indexes are not touched. The record itself, and
/// `version`, change on every write as before.
#[cfg(feature = "postgres")]
const PG_PROGRESS_RECORD_SQL: &str = "UPDATE autumn_job_tracking SET record = $2::JSONB, \
     updated_at = CASE WHEN expires_at < NOW() + make_interval(secs => $4::FLOAT8 - $5::FLOAT8) \
       THEN $3 ELSE updated_at END, \
     expires_at = CASE WHEN expires_at < NOW() + make_interval(secs => $4::FLOAT8 - $5::FLOAT8) \
       THEN NOW() + make_interval(secs => $4::FLOAT8) ELSE expires_at END, \
     version = version + 1 \
     WHERE key = $1 AND expires_at > NOW()";

/// Postgres-backed [`JobTrackingStore`].
///
/// Each record is a single JSONB blob in `autumn_job_tracking`, keyed by the
/// token hash, with lazy expiry (reads filter on `expires_at`; writes refresh
/// it). A write that settles the record refreshes `expires_at` to the full
/// TTL. A progress write refreshes it only when the last refresh is more than
/// a minute (or 1% of the TTL or of the `[retention] job_tracking` window, if
/// smaller) old, so a live record always has at least the TTL less that slack
/// left after any write, and the retention sweep never takes a reporting job.
/// See the `create_job_tracking` and `add_version_to_job_tracking` framework
/// migrations.
///
/// The database clock (`NOW()`) sets and checks `expires_at`. Host clocks can
/// differ, so the store never uses them for expiry (#2875).
#[cfg(feature = "postgres")]
#[derive(Clone)]
pub struct PgJobTrackingStore {
    pool: diesel_async::pooled_connection::deadpool::Pool<diesel_async::AsyncPgConnection>,
    ttl_secs: u64,
    /// The `[retention] job_tracking` window, when one is set. The retention
    /// sweep deletes by `updated_at`, so a progress write may leave
    /// `updated_at` stale for at most 1% of it.
    retention_window_secs: Option<u64>,
    clock: Arc<dyn ClockSource>,
}

#[cfg(feature = "postgres")]
#[derive(diesel::QueryableByName)]
struct PgTrackingRow {
    #[diesel(sql_type = diesel::sql_types::Text)]
    record: String,
    /// Write counter; the [`RetryToken`] value.
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    version: i64,
}

#[cfg(feature = "postgres")]
impl PgJobTrackingStore {
    /// Construct a store backed by `pool`, expiring records `ttl_secs` after
    /// their last write.
    #[must_use]
    pub fn new(
        pool: diesel_async::pooled_connection::deadpool::Pool<diesel_async::AsyncPgConnection>,
        ttl_secs: u64,
    ) -> Self {
        Self {
            pool,
            ttl_secs,
            retention_window_secs: None,
            clock: Arc::new(SystemClock),
        }
    }

    /// Replace the clock that sets `updated_at`.
    ///
    /// Expiry does not use this clock. Default: [`SystemClock`].
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn ClockSource>) -> Self {
        self.clock = clock;
        self
    }

    /// The TTL in seconds, limited to `MAX_PG_TTL_SECS` so `NOW() + ttl` stays valid.
    fn ttl_secs_clamped(&self) -> i64 {
        i64::try_from(self.ttl_secs).map_or(MAX_PG_TTL_SECS, |secs| secs.min(MAX_PG_TTL_SECS))
    }

    /// Bound progress-write slack by the `[retention] job_tracking` window, so
    /// the retention sweep (`updated_at < now - window`) never sees a job that
    /// is still reporting progress as stale.
    /// Only `store_for_config`'s Postgres arm calls it, which a `sqlite` build
    /// compiles out.
    #[cfg(all(feature = "db", not(feature = "sqlite")))]
    #[must_use]
    pub(crate) const fn with_retention_window_secs(mut self, window_secs: Option<u64>) -> Self {
        self.retention_window_secs = window_secs;
        self
    }

    /// How stale a progress write may leave `updated_at` and `expires_at`:
    /// 1% of the TTL and of the retention window, at most
    /// [`PG_REFRESH_SLACK_MAX_SECS`].
    #[allow(clippy::cast_precision_loss)] // at most 100 years of seconds; 1% of it needs no precision
    fn refresh_slack_secs(&self) -> f64 {
        let ttl = self.ttl_secs_clamped() as f64;
        let bound = self
            .retention_window_secs
            .map_or(ttl, |window| ttl.min(window as f64));
        (bound / 100.0).min(PG_REFRESH_SLACK_MAX_SECS)
    }

    async fn conn(
        &self,
    ) -> AutumnResult<
        diesel_async::pooled_connection::deadpool::Object<diesel_async::AsyncPgConnection>,
    > {
        self.pool.get().await.map_err(|error| {
            AutumnError::internal_server_error_msg(format!("job tracking pool error: {error}"))
        })
    }

    /// Read-modify-write: a no-op if the key is unknown or expired.
    async fn update(&self, key: &str, f: impl FnOnce(&mut TrackedJobRecord)) -> AutumnResult<()> {
        use diesel::OptionalExtension as _;
        use diesel_async::RunQueryDsl as _;

        let now = self.clock.now();
        let mut conn = self.conn().await?;
        let row =
            cached(diesel::sql_query(PG_READ_RECORD_SQL).bind::<diesel::sql_types::Text, _>(key))
                .get_result::<PgTrackingRow>(&mut *conn)
                .await
                .optional()
                .map_err(|error| {
                    AutumnError::internal_server_error_msg(format!(
                        "job tracking select failed: {error}"
                    ))
                })?;

        let Some(row) = row else {
            return Ok(());
        };
        let mut record =
            serde_json::from_str::<TrackedJobRecord>(&row.record).map_err(|error| {
                AutumnError::internal_server_error_msg(format!(
                    "job tracking deserialize failed: {error}"
                ))
            })?;
        f(&mut record);
        record.updated_at = now;
        let payload = serde_json::to_string(&record).map_err(|error| {
            AutumnError::internal_server_error_msg(format!(
                "job tracking serialize failed: {error}"
            ))
        })?;

        let written = if record.status.is_terminal() {
            cached(
                diesel::sql_query(PG_SETTLE_RECORD_SQL)
                    .bind::<diesel::sql_types::Text, _>(key)
                    .bind::<diesel::sql_types::Text, _>(&payload)
                    .bind::<diesel::sql_types::Timestamptz, _>(crate::db::SqlTimestamp(now))
                    .bind::<diesel::sql_types::BigInt, _>(self.ttl_secs_clamped()),
            )
            .execute(&mut *conn)
            .await
        } else {
            cached(
                diesel::sql_query(PG_PROGRESS_RECORD_SQL)
                    .bind::<diesel::sql_types::Text, _>(key)
                    .bind::<diesel::sql_types::Text, _>(&payload)
                    .bind::<diesel::sql_types::Timestamptz, _>(crate::db::SqlTimestamp(now))
                    .bind::<diesel::sql_types::BigInt, _>(self.ttl_secs_clamped())
                    .bind::<diesel::sql_types::Double, _>(self.refresh_slack_secs()),
            )
            .execute(&mut *conn)
            .await
        };
        written.map_err(|error| {
            AutumnError::internal_server_error_msg(format!("job tracking update failed: {error}"))
        })?;
        Ok(())
    }
}

#[cfg(feature = "postgres")]
impl JobTrackingStore for PgJobTrackingStore {
    fn create<'a>(&'a self, key: &'a str, owner: TrackedJobOwner) -> BoxFut<'a, AutumnResult<()>> {
        Box::pin(async move {
            use diesel_async::RunQueryDsl as _;

            let now = self.clock.now();
            let record = TrackedJobRecord {
                status: TrackedJobStatus::Pending,
                progress_pct: None,
                progress_message: None,
                result: None,
                error: None,
                owner,
                updated_at: now,
            };
            let payload = serde_json::to_string(&record).map_err(|error| {
                AutumnError::internal_server_error_msg(format!(
                    "job tracking serialize failed: {error}"
                ))
            })?;
            let mut conn = self.conn().await?;
            cached(
                diesel::sql_query(PG_CREATE_RECORD_SQL)
                    .bind::<diesel::sql_types::Text, _>(key)
                    .bind::<diesel::sql_types::Text, _>(&payload)
                    .bind::<diesel::sql_types::Timestamptz, _>(crate::db::SqlTimestamp(now))
                    .bind::<diesel::sql_types::BigInt, _>(self.ttl_secs_clamped()),
            )
            .execute(&mut *conn)
            .await
            .map_err(|error| {
                AutumnError::internal_server_error_msg(format!(
                    "job tracking insert failed: {error}"
                ))
            })?;
            Ok(())
        })
    }

    fn update_record<'a>(
        &'a self,
        key: &'a str,
        f: &'a (dyn Fn(&mut TrackedJobRecord) + Send + Sync),
    ) -> BoxFut<'a, AutumnResult<()>> {
        Box::pin(self.update(key, f))
    }

    fn reset_for_retry<'a>(
        &'a self,
        key: &'a str,
        owner: TrackedJobOwner,
        expected: RetryToken,
    ) -> BoxFut<'a, AutumnResult<()>> {
        Box::pin(async move {
            use diesel_async::RunQueryDsl as _;

            let now = self.clock.now();
            let record = TrackedJobRecord {
                status: TrackedJobStatus::Pending,
                progress_pct: None,
                progress_message: None,
                result: None,
                error: None,
                owner,
                updated_at: now,
            };
            let payload = serde_json::to_string(&record).map_err(|error| {
                AutumnError::internal_server_error_msg(format!(
                    "job tracking serialize failed: {error}"
                ))
            })?;
            let mut conn = self.conn().await?;
            // Compare-and-swap, so a retry that settles before this call returns is not clobbered.
            cached(
                diesel::sql_query(PG_RESET_RECORD_SQL)
                    .bind::<diesel::sql_types::Text, _>(key)
                    .bind::<diesel::sql_types::Text, _>(&payload)
                    .bind::<diesel::sql_types::Timestamptz, _>(crate::db::SqlTimestamp(now))
                    .bind::<diesel::sql_types::BigInt, _>(self.ttl_secs_clamped())
                    .bind::<diesel::sql_types::BigInt, _>(token_to_db(expected)),
            )
            .execute(&mut *conn)
            .await
            .map_err(|error| {
                AutumnError::internal_server_error_msg(format!(
                    "job tracking reset failed: {error}"
                ))
            })?;
            Ok(())
        })
    }

    fn get_with_token<'a>(
        &'a self,
        key: &'a str,
    ) -> BoxFut<'a, AutumnResult<Option<(TrackedJobRecord, RetryToken)>>> {
        Box::pin(async move {
            use diesel::OptionalExtension as _;
            use diesel_async::RunQueryDsl as _;

            let mut conn = self.conn().await?;
            let row = cached(
                diesel::sql_query(PG_READ_RECORD_SQL).bind::<diesel::sql_types::Text, _>(key),
            )
            .get_result::<PgTrackingRow>(&mut *conn)
            .await
            .optional()
            .map_err(|error| {
                AutumnError::internal_server_error_msg(format!(
                    "job tracking select failed: {error}"
                ))
            })?;

            row.map(|row| decode_row(&row.record, row.version))
                .transpose()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::FixedClock;

    fn store() -> InMemoryJobTrackingStore {
        InMemoryJobTrackingStore::new(86_400)
    }

    // ── TrackedJobOwner::from_session ─────────────────────────────────────

    #[tokio::test]
    async fn from_session_touches_a_fresh_non_cookie_backed_session_so_its_cookie_is_set() {
        let session = crate::session::Session::new_for_test_without_cookie(
            "fresh-session-id".to_owned(),
            HashMap::new(),
        );
        let state = AppState::for_test();

        let owner = TrackedJobOwner::from_session(&session, &state).await;

        assert_eq!(
            owner,
            TrackedJobOwner::Session("fresh-session-id".to_owned())
        );
        assert!(
            session.has_pending_changes().await,
            "from_session must dirty a fresh, non-cookie-backed session so the browser \
             actually receives a cookie for the id the tracked job is bound to"
        );
    }

    #[tokio::test]
    async fn from_session_does_not_redundantly_touch_an_already_cookie_backed_session() {
        let session =
            crate::session::Session::new_for_test("existing-session-id".to_owned(), HashMap::new());
        let state = AppState::for_test();

        let owner = TrackedJobOwner::from_session(&session, &state).await;

        assert_eq!(
            owner,
            TrackedJobOwner::Session("existing-session-id".to_owned())
        );
        assert!(
            !session.has_pending_changes().await,
            "an already cookie-backed session doesn't need a forced re-save"
        );
    }

    #[tokio::test]
    async fn from_session_prefers_the_authenticated_user_id_over_the_session_id() {
        let session = crate::session::Session::new_for_test_without_cookie(
            "fresh-session-id".to_owned(),
            HashMap::new(),
        );
        let state = AppState::for_test();
        session.insert(state.auth_session_key(), "user-42").await;

        let owner = TrackedJobOwner::from_session(&session, &state).await;

        assert_eq!(owner, TrackedJobOwner::User("user-42".to_owned()));
    }

    #[cfg(all(feature = "db", not(feature = "sqlite")))]
    #[test]
    fn pg_progress_slack_is_bounded_by_ttl_and_retention_window() {
        use diesel_async::pooled_connection::AsyncDieselConnectionManager;
        use diesel_async::pooled_connection::deadpool::Pool;
        let pool = Pool::builder(AsyncDieselConnectionManager::<
            diesel_async::AsyncPgConnection,
        >::new("postgres://unused@127.0.0.1:1/unused"))
        .build()
        .expect("a pool builds without connecting");
        let slack = |ttl: u64, window: Option<u64>| {
            PgJobTrackingStore::new(pool.clone(), ttl)
                .with_retention_window_secs(window)
                .refresh_slack_secs()
        };
        assert!((slack(86_400, None) - 60.0).abs() < f64::EPSILON);
        assert!((slack(10, None) - 0.1).abs() < 1e-9);
        // A retention window shorter than the TTL bounds it, so the sweep's
        // `updated_at < now - window` never matches a job still reporting.
        assert!((slack(86_400, Some(30)) - 0.3).abs() < 1e-9);
        assert!((slack(86_400, Some(7 * 86_400)) - 60.0).abs() < f64::EPSILON);
        assert!((slack(u64::MAX, None) - 60.0).abs() < f64::EPSILON);
    }

    #[tokio::test]
    async fn in_memory_store_with_extreme_ttl_does_not_panic() {
        // #1611: a huge `ttl_secs` must clamp to a far-future deadline. Unclamped it overflows
        // the i64 seconds of a `SignedDuration`, or panics in `Timestamp + SignedDuration`.
        for ttl_secs in [
            u64::MAX,
            u64::try_from(i64::MAX).unwrap_or(u64::MAX),
            // Far past the range of a `Timestamp`, though it fits a `SignedDuration`.
            9_223_372_036_854_776_u64,
        ] {
            let store = InMemoryJobTrackingStore::new(ttl_secs);

            // Every write path stamps `expires_at = now + ttl`.
            store
                .create("k1", TrackedJobOwner::Anonymous)
                .await
                .unwrap();
            store.mark_running("k1").await.unwrap();
            store
                .set_progress("k1", 50, Some("half".to_owned()))
                .await
                .unwrap();
            let (_, token) = store.get_with_token("k1").await.unwrap().expect("record");
            store
                .reset_for_retry("k1", TrackedJobOwner::Anonymous, token)
                .await
                .unwrap();
            store
                .complete("k1", serde_json::json!({"ok": true}))
                .await
                .unwrap();

            assert!(
                store.get("k1").await.unwrap().is_some(),
                "a record written with an extreme TTL must be present and unexpired"
            );
        }
    }

    #[test]
    fn extreme_ttl_secs_clamps_to_a_representable_time_delta() {
        // The shared helper keeps a huge TTL from wrapping in the tracking
        // store's constructors.
        assert_eq!(
            crate::time_math::saturating_duration_secs(86_400),
            crate::time::SignedDuration::from_secs(86_400)
        );
        assert_eq!(
            crate::time_math::saturating_duration_secs(u64::MAX),
            crate::time::SignedDuration::MAX
        );
    }

    #[tokio::test]
    async fn create_then_get_roundtrips_pending_with_owner() {
        let store = store();
        store
            .create("k1", TrackedJobOwner::User("user:42".to_owned()))
            .await
            .unwrap();

        let record = store.get("k1").await.unwrap().expect("record");
        assert_eq!(record.status, TrackedJobStatus::Pending);
        assert_eq!(record.owner, TrackedJobOwner::User("user:42".to_owned()));
        assert!(record.progress_pct.is_none());
        assert!(record.result.is_none());
    }

    #[tokio::test]
    async fn reset_for_retry_applies_when_the_record_is_unchanged() {
        let store = store();
        store
            .create("k1", TrackedJobOwner::User("user:42".to_owned()))
            .await
            .unwrap();
        store.fail("k1", "boom".to_owned()).await.unwrap();
        let (stale, token) = store.get_with_token("k1").await.unwrap().expect("record");
        assert_eq!(stale.status, TrackedJobStatus::Failed);

        store
            .reset_for_retry("k1", stale.owner.clone(), token)
            .await
            .unwrap();

        let record = store.get("k1").await.unwrap().expect("record");
        assert_eq!(record.status, TrackedJobStatus::Pending);
        assert_eq!(record.owner, TrackedJobOwner::User("user:42".to_owned()));
    }

    #[tokio::test]
    async fn reset_for_retry_is_a_no_op_when_a_fresher_write_already_landed() {
        // The retried job settles before the admin retry path calls `reset_for_retry` with the
        // token it read before retrying.
        let store = store();
        store
            .create("k1", TrackedJobOwner::Anonymous)
            .await
            .unwrap();
        store.fail("k1", "boom".to_owned()).await.unwrap();
        let (stale, token) = store.get_with_token("k1").await.unwrap().expect("record");
        assert_eq!(stale.status, TrackedJobStatus::Failed);

        // The retried attempt runs to completion in the meantime.
        store
            .complete("k1", serde_json::json!({"already": "done"}))
            .await
            .unwrap();

        // The reset still holds the pre-retry token, so it must not clobber the newer result.
        store
            .reset_for_retry("k1", stale.owner, token)
            .await
            .unwrap();

        let record = store.get("k1").await.unwrap().expect("record");
        assert_eq!(
            record.status,
            TrackedJobStatus::Succeeded,
            "a reset computed from a stale read must not overwrite a write that landed since"
        );
        assert_eq!(record.result, Some(serde_json::json!({"already": "done"})));
    }

    #[tokio::test]
    async fn reset_for_retry_is_a_no_op_after_a_write_under_a_frozen_clock() {
        let at = Timestamp::now();
        let store = InMemoryJobTrackingStore::new(60).with_clock(Arc::new(FixedClock::at(at)));
        store
            .create("k1", TrackedJobOwner::Anonymous)
            .await
            .unwrap();
        store.fail("k1", "boom".to_owned()).await.unwrap();
        let (stale, token) = store.get_with_token("k1").await.unwrap().expect("record");

        store.mark_running("k1").await.unwrap();
        store
            .reset_for_retry("k1", stale.owner, token)
            .await
            .unwrap();

        let record = store.get("k1").await.unwrap().expect("record");
        assert_eq!(record.status, TrackedJobStatus::Failed);
    }

    #[tokio::test]
    async fn create_moves_the_token_so_an_old_token_cannot_reset() {
        let store = store();
        store
            .create("k1", TrackedJobOwner::Anonymous)
            .await
            .unwrap();
        let (_, old) = store.get_with_token("k1").await.unwrap().expect("record");

        store
            .create("k1", TrackedJobOwner::Anonymous)
            .await
            .unwrap();
        store.mark_running("k1").await.unwrap();
        store
            .reset_for_retry("k1", TrackedJobOwner::Anonymous, old)
            .await
            .unwrap();

        let record = store.get("k1").await.unwrap().expect("record");
        assert_eq!(record.status, TrackedJobStatus::Running);
    }

    #[tokio::test]
    async fn token_and_reset_ignore_a_missing_key() {
        let store = store();
        assert!(store.get_with_token("nope").await.unwrap().is_none());

        store
            .reset_for_retry("nope", TrackedJobOwner::Anonymous, RetryToken::new(0))
            .await
            .unwrap();
        assert!(store.get("nope").await.unwrap().is_none());
    }

    #[cfg(any(feature = "sqlite", feature = "db"))]
    #[test]
    fn db_tokens_round_trip_and_reject_out_of_range_values() {
        assert_eq!(token_from_db(7), RetryToken::new(7));
        assert_eq!(token_from_db(-1), RetryToken::new(0));
        assert_eq!(token_to_db(RetryToken::new(7)), 7);
        assert_eq!(token_to_db(RetryToken::new(u64::MAX)), -1);
    }

    #[tokio::test]
    async fn capture_retry_snapshot_before_enqueue_protects_a_fast_retry_from_being_reset() {
        // A snapshot taken after re-enqueueing could already see the retry's terminal write, so
        // the swap would match and reset that record to `pending`. Capturing before the retry is
        // visible pins the original `failed` record.
        let _guard = crate::job::global_job_runtime_test_lock().lock().await;
        crate::job::clear_global_job_client();

        let store: Arc<dyn JobTrackingStore> = Arc::new(InMemoryJobTrackingStore::new(60));
        let state = AppState::for_test().with_profile("dev");
        install_tracking_store(&state, store.clone());

        let key = "retry-snapshot-key";
        store.create(key, TrackedJobOwner::Anonymous).await.unwrap();
        store.fail(key, "boom".to_owned()).await.unwrap();
        let payload = wrap_tracked_payload(key, &serde_json::json!({}));

        // Captured before the retry is visible.
        let snapshot = capture_retry_snapshot(&payload).await;

        // The retry runs to completion before `apply_retry_reset` is called.
        store
            .complete(key, serde_json::json!({"already": "done"}))
            .await
            .unwrap();

        apply_retry_reset(&payload, snapshot).await;

        let record = store.get(key).await.unwrap().expect("record");
        assert_eq!(
            record.status,
            TrackedJobStatus::Succeeded,
            "a snapshot captured before the retry was exposed must not let apply_retry_reset \
             clobber a terminal write that landed since"
        );
        assert_eq!(record.result, Some(serde_json::json!({"already": "done"})));

        crate::job::clear_global_job_client();
    }

    // ── shared mutation logic (single source of truth for all backends) ──────

    #[test]
    fn apply_functions_implement_the_documented_transitions() {
        let mut record = TrackedJobRecord {
            status: TrackedJobStatus::Pending,
            progress_pct: None,
            progress_message: None,
            result: None,
            error: None,
            owner: TrackedJobOwner::Anonymous,
            updated_at: Timestamp::now(),
        };

        apply_mark_running(&mut record);
        assert_eq!(record.status, TrackedJobStatus::Running);

        apply_set_progress(&mut record, 40, Some("40%".to_owned()));
        assert_eq!(record.progress_pct, Some(40));
        assert_eq!(record.progress_message.as_deref(), Some("40%"));

        apply_complete(&mut record, serde_json::json!({"ok": true}));
        assert_eq!(record.status, TrackedJobStatus::Succeeded);
        assert_eq!(record.result, Some(serde_json::json!({"ok": true})));
        assert!(record.error.is_none());

        // A terminal record ignores further mark_running/set_progress calls.
        apply_mark_running(&mut record);
        assert_eq!(record.status, TrackedJobStatus::Succeeded);
        apply_set_progress(&mut record, 10, None);
        assert_eq!(record.progress_pct, Some(40));

        apply_fail(&mut record, "boom".to_owned());
        assert_eq!(record.status, TrackedJobStatus::Failed);
        assert_eq!(record.error.as_deref(), Some("boom"));
        assert!(record.result.is_none());
    }

    // ── provided transition methods (#3208) ──────────────────────────────

    /// A store with only the required methods. `update_record` applies `f`
    /// to a discarded copy first, as a lost compare-and-swap does.
    #[derive(Default)]
    struct MinimalStore {
        records: Mutex<HashMap<String, TrackedJobRecord>>,
        updates: AtomicU64,
    }

    impl JobTrackingStore for MinimalStore {
        fn create<'a>(
            &'a self,
            key: &'a str,
            owner: TrackedJobOwner,
        ) -> BoxFut<'a, AutumnResult<()>> {
            let record = TrackedJobRecord {
                status: TrackedJobStatus::Pending,
                progress_pct: None,
                progress_message: None,
                result: None,
                error: None,
                owner,
                updated_at: Timestamp::now(),
            };
            self.records.lock().unwrap().insert(key.to_owned(), record);
            Box::pin(async { Ok(()) })
        }

        fn update_record<'a>(
            &'a self,
            key: &'a str,
            f: &'a (dyn Fn(&mut TrackedJobRecord) + Send + Sync),
        ) -> BoxFut<'a, AutumnResult<()>> {
            Box::pin(async move {
                self.updates.fetch_add(1, Ordering::Relaxed);
                if let Some(record) = self.records.lock().unwrap().get_mut(key) {
                    f(&mut record.clone());
                    f(record);
                }
                Ok(())
            })
        }

        fn get_with_token<'a>(
            &'a self,
            key: &'a str,
        ) -> BoxFut<'a, AutumnResult<Option<(TrackedJobRecord, RetryToken)>>> {
            let found = self.records.lock().unwrap().get(key).cloned();
            Box::pin(async move { Ok(found.map(|record| (record, RetryToken::new(0)))) })
        }

        fn reset_for_retry<'a>(
            &'a self,
            key: &'a str,
            owner: TrackedJobOwner,
            _expected: RetryToken,
        ) -> BoxFut<'a, AutumnResult<()>> {
            self.create(key, owner)
        }
    }

    #[tokio::test]
    async fn provided_transitions_go_through_update_record() {
        let store = MinimalStore::default();
        store.create("k", TrackedJobOwner::Anonymous).await.unwrap();

        store.mark_running("k").await.unwrap();
        store
            .set_progress("k", 250, Some("almost".to_owned()))
            .await
            .unwrap();
        let record = store.get("k").await.unwrap().expect("record");
        assert_eq!(record.status, TrackedJobStatus::Running);
        assert_eq!(record.progress_pct, Some(100), "pct is clamped once");
        assert_eq!(record.progress_message.as_deref(), Some("almost"));

        store
            .complete("k", serde_json::json!({"rows": 3}))
            .await
            .unwrap();
        let record = store.get("k").await.unwrap().expect("record");
        assert_eq!(record.status, TrackedJobStatus::Succeeded);
        assert_eq!(record.result, Some(serde_json::json!({"rows": 3})));

        store.fail("k", "boom".to_owned()).await.unwrap();
        let record = store.get("k").await.unwrap().expect("record");
        assert_eq!(record.status, TrackedJobStatus::Failed);
        assert_eq!(record.error.as_deref(), Some("boom"));

        // A retried attempt starts again from pending.
        store
            .reset_for_retry("k", TrackedJobOwner::Anonymous, RetryToken::new(0))
            .await
            .unwrap();
        store.mark_running("k").await.unwrap();
        let record = store.get("k").await.unwrap().expect("record");
        assert_eq!(record.status, TrackedJobStatus::Running);

        assert_eq!(store.updates.load(Ordering::Relaxed), 5);
    }

    #[tokio::test]
    async fn in_memory_update_record_writes_only_when_polled() {
        let store = store();
        store.create("k", TrackedJobOwner::Anonymous).await.unwrap();

        drop(store.mark_running("k"));

        let record = store.get("k").await.unwrap().expect("record");
        assert_eq!(record.status, TrackedJobStatus::Pending);
    }

    /// The status rules that each real store gets from the trait defaults.
    async fn assert_status_contract(store: &dyn JobTrackingStore) {
        store.create("k", TrackedJobOwner::Anonymous).await.unwrap();
        store.mark_running("k").await.unwrap();
        store
            .set_progress("k", 250, Some("half".to_owned()))
            .await
            .unwrap();
        let record = store.get("k").await.unwrap().expect("record");
        assert_eq!(record.status, TrackedJobStatus::Running);
        assert_eq!(record.progress_pct, Some(100));
        assert_eq!(record.progress_message.as_deref(), Some("half"));

        store
            .complete("k", serde_json::json!({"rows": 3}))
            .await
            .unwrap();
        let record = store.get("k").await.unwrap().expect("record");
        assert_eq!(record.status, TrackedJobStatus::Succeeded);
        assert_eq!(record.result, Some(serde_json::json!({"rows": 3})));

        // A write to an unknown key does nothing.
        store.mark_running("missing").await.unwrap();
        store.fail("missing", "boom".to_owned()).await.unwrap();
        assert!(store.get("missing").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn in_memory_store_meets_the_status_contract() {
        assert_status_contract(&store()).await;
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_store_meets_the_status_contract() {
        let tmp = tempfile::TempDir::new().unwrap();
        let config = crate::config::DatabaseConfig {
            url: Some(format!("sqlite://{}", tmp.path().join("t.db").display())),
            ..Default::default()
        };
        let pool = crate::db::create_pool(&config).unwrap().expect("pool");
        assert_status_contract(&SqliteJobTrackingStore::new(pool, 60)).await;
    }

    #[tokio::test]
    async fn set_progress_clamps_above_100_and_persists_message() {
        let store = store();
        store
            .create("k1", TrackedJobOwner::Anonymous)
            .await
            .unwrap();
        store.mark_running("k1").await.unwrap();

        store
            .set_progress("k1", 250, Some("Rows 1200/5000".to_owned()))
            .await
            .unwrap();

        let record = store.get("k1").await.unwrap().expect("record");
        assert_eq!(record.status, TrackedJobStatus::Running);
        assert_eq!(record.progress_pct, Some(100));
        assert_eq!(record.progress_message.as_deref(), Some("Rows 1200/5000"));
    }

    #[tokio::test]
    async fn complete_is_terminal_and_stores_result_json() {
        let store = store();
        store
            .create("k1", TrackedJobOwner::Anonymous)
            .await
            .unwrap();
        store.mark_running("k1").await.unwrap();
        store.set_progress("k1", 50, None).await.unwrap();

        store
            .complete("k1", serde_json::json!({"download_url": "/blob/abc.csv"}))
            .await
            .unwrap();

        let record = store.get("k1").await.unwrap().expect("record");
        assert_eq!(record.status, TrackedJobStatus::Succeeded);
        assert_eq!(
            record.result,
            Some(serde_json::json!({"download_url": "/blob/abc.csv"}))
        );
        assert!(record.error.is_none());

        // A terminal record ignores further progress writes.
        store.set_progress("k1", 10, None).await.unwrap();
        let record = store.get("k1").await.unwrap().expect("record");
        assert_eq!(record.status, TrackedJobStatus::Succeeded);
        assert_eq!(record.progress_pct, Some(50));
    }

    #[tokio::test]
    async fn fail_stores_user_safe_error() {
        let store = store();
        store
            .create("k1", TrackedJobOwner::Anonymous)
            .await
            .unwrap();

        store
            .fail("k1", "The export could not be completed.".to_owned())
            .await
            .unwrap();

        let record = store.get("k1").await.unwrap().expect("record");
        assert_eq!(record.status, TrackedJobStatus::Failed);
        assert_eq!(
            record.error.as_deref(),
            Some("The export could not be completed.")
        );
        assert!(record.result.is_none());
    }

    #[tokio::test]
    async fn get_unknown_key_returns_none() {
        let store = store();
        assert!(store.get("nope").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn record_expires_after_ttl() {
        let start = Timestamp::now();
        let store = InMemoryJobTrackingStore::new(10)
            .with_clock(std::sync::Arc::new(FixedClock::at(start)));
        store
            .create("k1", TrackedJobOwner::Anonymous)
            .await
            .unwrap();

        let store = store.with_clock(std::sync::Arc::new(FixedClock::at(
            start + SignedDuration::from_secs(11),
        )));
        assert!(store.get("k1").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn terminal_write_refreshes_expiry() {
        let start = Timestamp::now();
        let store = InMemoryJobTrackingStore::new(10)
            .with_clock(std::sync::Arc::new(FixedClock::at(start)));
        store
            .create("k1", TrackedJobOwner::Anonymous)
            .await
            .unwrap();

        // Completing at t=8s must push expiry from t=10s to t=18s.
        let store = store.with_clock(std::sync::Arc::new(FixedClock::at(
            start + SignedDuration::from_secs(8),
        )));
        store
            .complete("k1", serde_json::json!({"download_url": "/blob/abc.csv"}))
            .await
            .unwrap();

        // t=15s: past the original TTL, but within the refreshed window.
        let store = store.with_clock(std::sync::Arc::new(FixedClock::at(
            start + SignedDuration::from_secs(15),
        )));
        let record = store.get("k1").await.unwrap();
        assert!(
            record.is_some(),
            "terminal write should have refreshed the TTL"
        );
    }

    #[tokio::test]
    async fn write_to_expired_key_is_a_no_op() {
        let start = Timestamp::now();
        let store =
            InMemoryJobTrackingStore::new(5).with_clock(std::sync::Arc::new(FixedClock::at(start)));
        store
            .create("k1", TrackedJobOwner::Anonymous)
            .await
            .unwrap();

        let store = store.with_clock(std::sync::Arc::new(FixedClock::at(
            start + SignedDuration::from_secs(6),
        )));
        // Expired: reads see it as gone, and writes must not resurrect it.
        store.set_progress("k1", 50, None).await.unwrap();
        assert!(store.get("k1").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn expired_entries_are_evicted_not_just_filtered() {
        let start = Timestamp::now();
        let store =
            InMemoryJobTrackingStore::new(1).with_clock(std::sync::Arc::new(FixedClock::at(start)));
        store
            .create("expired-key", TrackedJobOwner::Anonymous)
            .await
            .unwrap();

        let store = store.with_clock(std::sync::Arc::new(FixedClock::at(
            start + SignedDuration::from_secs(2),
        )));
        assert!(
            store.get("expired-key").await.unwrap().is_none(),
            "reads must already treat it as gone"
        );

        // Cross the amortized sweep threshold. The clock is fixed, so every filler entry stays
        // live and only the expired one should be removed.
        for i in 0..IN_MEMORY_SWEEP_INTERVAL {
            store
                .create(&format!("filler-{i}"), TrackedJobOwner::Anonymous)
                .await
                .unwrap();
        }

        assert_eq!(
            store.raw_entry_count(),
            usize::try_from(IN_MEMORY_SWEEP_INTERVAL).unwrap(),
            "the expired entry must actually be removed from the map, not just filtered on \
             read, or a long-running process leaks one entry per expired tracked job forever"
        );
    }

    // ── envelope ───────────────────────────────────────────────────────────

    #[test]
    fn wrap_then_take_roundtrips_key_and_inner_args() {
        let args = serde_json::json!({"account_id": 42});
        let wrapped = wrap_tracked_payload("abc123", &args);

        let (key, inner) = take_tracked_payload(wrapped);
        assert_eq!(key.as_deref(), Some("abc123"));
        assert_eq!(inner, args);
    }

    #[test]
    fn take_tracked_payload_on_untracked_payload_is_a_passthrough() {
        let args = serde_json::json!({"account_id": 42});
        let (key, inner) = take_tracked_payload(args.clone());
        assert!(key.is_none());
        assert_eq!(inner, args);
    }

    #[test]
    fn split_tracked_payload_borrows_inner_args_without_consuming() {
        let args = serde_json::json!({"account_id": 42});
        let wrapped = wrap_tracked_payload("abc123", &args);

        let (key, inner) = split_tracked_payload(&wrapped);
        assert_eq!(key, Some("abc123"));
        assert_eq!(inner, &args);
    }

    #[test]
    fn split_tracked_payload_on_untracked_payload_is_a_passthrough() {
        let args = serde_json::json!({"account_id": 42});
        let (key, inner) = split_tracked_payload(&args);
        assert!(key.is_none());
        assert_eq!(inner, &args);
    }

    #[test]
    fn reject_reserved_envelope_marker_rejects_a_colliding_top_level_field() {
        let colliding = serde_json::json!({"__autumn_tracked": {"k": "anything"}, "other": 1});
        let err =
            reject_reserved_envelope_marker(&colliding).expect_err("collision must be rejected");
        assert!(
            err.to_string().contains("__autumn_tracked"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn reject_reserved_envelope_marker_allows_ordinary_payloads() {
        assert!(reject_reserved_envelope_marker(&serde_json::json!({"account_id": 42})).is_ok());
        assert!(reject_reserved_envelope_marker(&Value::Null).is_ok());
        // A key that only starts with the marker is not a collision.
        assert!(
            reject_reserved_envelope_marker(&serde_json::json!({"__autumn_tracked_at": 1})).is_ok()
        );
    }

    #[test]
    fn take_and_split_tracked_payload_agree_on_a_malformed_envelope_missing_args() {
        // A marker with no `args` field, which `wrap_tracked_payload` never produces: both unwrap
        // functions must still agree on it.
        let malformed = serde_json::json!({"__autumn_tracked": {"k": "abc123"}});

        let (split_key, split_inner) = split_tracked_payload(&malformed);
        assert_eq!(split_key, Some("abc123"));
        assert_eq!(split_inner, &Value::Null);

        let (take_key, take_inner) = take_tracked_payload(malformed);
        assert_eq!(take_key.as_deref(), Some("abc123"));
        assert_eq!(take_inner, Value::Null);
    }

    // ── JobContext ─────────────────────────────────────────────────────────

    #[test]
    fn job_context_current_outside_job_is_noop() {
        let ctx = JobContext::current();
        assert!(!ctx.is_tracked());
    }

    #[tokio::test]
    async fn noop_context_methods_never_panic_or_error() {
        let ctx = JobContext::none();
        assert!(ctx.set_progress(50, Some("halfway")).await.is_ok());
        ctx.set_result(serde_json::json!({"ok": true}));
        ctx.set_user_error("should be discarded");
        // Settling a no-op context must not panic even though nothing is stored.
        ctx.settle_success().await;
        ctx.settle_failure(GENERIC_FAILURE_MESSAGE).await;
    }

    #[tokio::test]
    async fn scope_makes_context_ambient_for_current() {
        let store: Arc<dyn JobTrackingStore> = Arc::new(InMemoryJobTrackingStore::new(60));
        store
            .create("k1", TrackedJobOwner::Anonymous)
            .await
            .unwrap();
        let ctx = JobContext::tracked("k1".to_owned(), store.clone());

        let observed = scope(ctx, async { JobContext::current() }).await;
        assert!(observed.is_tracked());

        observed
            .set_progress(75, Some("almost done"))
            .await
            .unwrap();
        let record = store.get("k1").await.unwrap().expect("record");
        assert_eq!(record.progress_pct, Some(75));
    }

    #[tokio::test]
    async fn settle_success_persists_ctx_result() {
        let store: Arc<dyn JobTrackingStore> = Arc::new(InMemoryJobTrackingStore::new(60));
        store
            .create("k1", TrackedJobOwner::Anonymous)
            .await
            .unwrap();
        let ctx = JobContext::tracked("k1".to_owned(), store.clone());

        ctx.set_result(serde_json::json!({"download_url": "/blob/abc.csv"}));
        ctx.settle_success().await;

        let record = store.get("k1").await.unwrap().expect("record");
        assert_eq!(record.status, TrackedJobStatus::Succeeded);
        assert_eq!(
            record.result,
            Some(serde_json::json!({"download_url": "/blob/abc.csv"}))
        );
    }

    #[tokio::test]
    async fn pending_settle_writes_only_when_applied() {
        let store: Arc<dyn JobTrackingStore> = Arc::new(InMemoryJobTrackingStore::new(60));
        for key in ["dropped", "applied", "failed", "none"] {
            store.create(key, TrackedJobOwner::Anonymous).await.unwrap();
        }
        let ctx = |key: &str| JobContext::tracked(key.to_owned(), store.clone());

        // A rejected ack drops the held write.
        drop(PendingSettle::Success(ctx("dropped")));
        PendingSettle::Success(ctx("applied")).apply("j").await;
        PendingSettle::Failure(ctx("failed")).apply("j").await;
        PendingSettle::None.apply("j").await;

        let status = async |key: &str| store.get(key).await.unwrap().expect("record").status;
        assert_eq!(status("dropped").await, TrackedJobStatus::Pending);
        assert_eq!(status("applied").await, TrackedJobStatus::Succeeded);
        assert_eq!(status("failed").await, TrackedJobStatus::Failed);
        assert_eq!(status("none").await, TrackedJobStatus::Pending);
    }

    #[tokio::test]
    async fn settle_success_without_set_result_stores_null() {
        let store: Arc<dyn JobTrackingStore> = Arc::new(InMemoryJobTrackingStore::new(60));
        store
            .create("k1", TrackedJobOwner::Anonymous)
            .await
            .unwrap();
        let ctx = JobContext::tracked("k1".to_owned(), store.clone());

        ctx.settle_success().await;

        let record = store.get("k1").await.unwrap().expect("record");
        assert_eq!(record.status, TrackedJobStatus::Succeeded);
        assert_eq!(record.result, Some(Value::Null));
    }

    #[tokio::test]
    async fn settle_failure_uses_set_user_error_over_default() {
        let store: Arc<dyn JobTrackingStore> = Arc::new(InMemoryJobTrackingStore::new(60));
        store
            .create("k1", TrackedJobOwner::Anonymous)
            .await
            .unwrap();
        let ctx = JobContext::tracked("k1".to_owned(), store.clone());

        ctx.set_user_error("The export could not reach storage.");
        ctx.settle_failure(GENERIC_FAILURE_MESSAGE).await;

        let record = store.get("k1").await.unwrap().expect("record");
        assert_eq!(record.status, TrackedJobStatus::Failed);
        assert_eq!(
            record.error.as_deref(),
            Some("The export could not reach storage.")
        );
    }

    #[tokio::test]
    async fn settle_failure_without_set_user_error_uses_default_message() {
        let store: Arc<dyn JobTrackingStore> = Arc::new(InMemoryJobTrackingStore::new(60));
        store
            .create("k1", TrackedJobOwner::Anonymous)
            .await
            .unwrap();
        let ctx = JobContext::tracked("k1".to_owned(), store.clone());

        ctx.settle_failure(GENERIC_FAILURE_MESSAGE).await;

        let record = store.get("k1").await.unwrap().expect("record");
        assert_eq!(record.status, TrackedJobStatus::Failed);
        assert_eq!(record.error.as_deref(), Some(GENERIC_FAILURE_MESSAGE));
    }

    // ── enqueue_tracked (error paths reachable without a running job runtime) ─

    #[tokio::test]
    async fn enqueue_tracked_errors_when_job_runtime_is_not_initialized() {
        let _guard = crate::job::global_job_runtime_test_lock().lock().await;
        crate::job::clear_global_job_client();

        let err = enqueue_tracked("export_orders", serde_json::json!({}))
            .await
            .expect_err("no job runtime should be an error, not a panic");
        assert!(
            err.to_string().contains("job runtime is not initialized"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn enqueue_failure_settles_the_orphaned_pending_record_instead_of_leaking_it() {
        struct KeyCapturingStore {
            inner: InMemoryJobTrackingStore,
            last_created_key: std::sync::Mutex<Option<String>>,
        }

        impl JobTrackingStore for KeyCapturingStore {
            fn create<'a>(
                &'a self,
                key: &'a str,
                owner: TrackedJobOwner,
            ) -> BoxFut<'a, AutumnResult<()>> {
                *self.last_created_key.lock().unwrap() = Some(key.to_owned());
                self.inner.create(key, owner)
            }
            fn update_record<'a>(
                &'a self,
                key: &'a str,
                f: &'a (dyn Fn(&mut TrackedJobRecord) + Send + Sync),
            ) -> BoxFut<'a, AutumnResult<()>> {
                self.inner.update_record(key, f)
            }
            fn reset_for_retry<'a>(
                &'a self,
                key: &'a str,
                owner: TrackedJobOwner,
                expected: RetryToken,
            ) -> BoxFut<'a, AutumnResult<()>> {
                self.inner.reset_for_retry(key, owner, expected)
            }
            fn get_with_token<'a>(
                &'a self,
                key: &'a str,
            ) -> BoxFut<'a, AutumnResult<Option<(TrackedJobRecord, RetryToken)>>> {
                self.inner.get_with_token(key)
            }
        }

        let _guard = crate::job::global_job_runtime_test_lock().lock().await;
        crate::job::clear_global_job_client();

        let store = Arc::new(KeyCapturingStore {
            inner: InMemoryJobTrackingStore::new(60),
            last_created_key: std::sync::Mutex::new(None),
        });

        let state = AppState::for_test().with_profile("dev");
        install_tracking_store(&state, store.clone());

        let shutdown = tokio_util::sync::CancellationToken::new();
        crate::job::start_local_runtime(
            vec![crate::job::JobInfo::new(
                "registered_job",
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

        // An unregistered name fails the enqueue after `store.create` wrote the `Pending` record,
        // which must then be settled rather than leaked.
        let err = enqueue_tracked("unregistered_job", serde_json::json!({}))
            .await
            .expect_err("enqueueing an unregistered job name must error");
        assert!(
            err.to_string().contains("is not registered"),
            "unexpected error: {err}"
        );

        let key = store
            .last_created_key
            .lock()
            .unwrap()
            .clone()
            .expect("store.create should have been called");
        let record = store.get(&key).await.unwrap().expect("record");
        assert_eq!(
            record.status,
            TrackedJobStatus::Failed,
            "the orphaned Pending record must be settled to Failed, not left dangling"
        );

        shutdown.cancel();
        crate::job::clear_global_job_client();
    }

    // ── Redis/Postgres store selection (no live service needed) ──────────────

    #[tokio::test]
    async fn ensure_tracking_store_installed_reinstalls_after_clear_even_with_a_stale_state_extension()
     {
        let _guard = crate::job::global_job_runtime_test_lock().lock().await;
        crate::job::clear_global_job_client();

        let state = AppState::for_test();
        ensure_tracking_store_installed(&state);
        assert!(global_tracking_store().is_some(), "sanity: store installed");

        // A runtime restart that clears global state but reuses the same `AppState`.
        crate::job::clear_global_job_client();
        assert!(
            global_tracking_store().is_none(),
            "sanity: clear really did reset the global"
        );

        // `state` still carries the stale `JobTrackingStoreEntry`; the install must not trust it
        // and skip, or the global store stays `None`.
        ensure_tracking_store_installed(&state);
        assert!(
            global_tracking_store().is_some(),
            "the tracking store must be reinstalled after a clear even when \
             the same AppState (with its now-stale extension) is reused"
        );

        crate::job::clear_global_job_client();
    }

    #[tokio::test]
    async fn ensure_tracking_store_installed_from_config_reinstalls_after_clear_even_with_a_stale_state_extension()
     {
        let _guard = crate::job::global_job_runtime_test_lock().lock().await;
        crate::job::clear_global_job_client();

        let state = AppState::for_test();
        let config = crate::config::JobConfig::default();
        ensure_tracking_store_installed_from_config(&state, &config);
        assert!(global_tracking_store().is_some(), "sanity: store installed");

        crate::job::clear_global_job_client();
        assert!(
            global_tracking_store().is_none(),
            "sanity: clear reset the global"
        );

        ensure_tracking_store_installed_from_config(&state, &config);
        assert!(
            global_tracking_store().is_some(),
            "start_runtime's installer must reinstall after a clear even when \
             the same AppState (with its now-stale extension) is reused"
        );

        crate::job::clear_global_job_client();
    }

    #[cfg(feature = "redis")]
    #[test]
    fn build_redis_tracking_store_is_none_without_a_url() {
        let config = crate::config::JobConfig::default();
        assert!(config.redis.url.is_none());
        assert!(build_redis_tracking_store(&config).is_none());

        let mut config = crate::config::JobConfig::default();
        config.redis.url = Some("   ".to_owned());
        assert!(build_redis_tracking_store(&config).is_none());
    }

    #[cfg(feature = "redis")]
    #[tokio::test]
    async fn build_redis_tracking_store_is_some_for_an_unreachable_but_well_formed_url() {
        // `ConnectionManager::new_lazy_with_config` never dials eagerly, so this succeeds with
        // nothing listening; it only needs a Tokio runtime for its reconnect task.
        let mut config = crate::config::JobConfig::default();
        config.redis.url = Some("redis://127.0.0.1:19999".to_owned());
        assert!(build_redis_tracking_store(&config).is_some());
    }

    #[cfg(feature = "redis")]
    #[tokio::test]
    async fn store_for_config_falls_back_to_memory_when_redis_backend_has_no_url() {
        let config = crate::config::JobConfig {
            backend: "redis".to_owned(),
            ..Default::default()
        };
        let state = AppState::for_test();
        // Falling back must not panic; the resulting store is still usable.
        let store = store_for_config(&state, &config);
        assert!(store.get("nope").await.unwrap().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn capped_settle_returns_ok_when_the_write_stalls() {
        let start = tokio::time::Instant::now();
        let result = capped_settle(std::future::pending()).await;
        assert!(result.is_ok());
        assert_eq!(start.elapsed(), TRACKING_SETTLE_CAP);
    }

    #[tokio::test(start_paused = true)]
    async fn capped_settle_passes_a_store_error_through() {
        let result =
            capped_settle(async { Err(AutumnError::bad_request_msg("store refused")) }).await;
        assert!(result.is_err());
    }
}
