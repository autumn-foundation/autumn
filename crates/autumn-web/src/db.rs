//! Database connection pool and extractor.
//!
//! This module provides async connectivity via `diesel-async` with the
//! `deadpool` connection pool. The backend is whichever [`RuntimeConnection`]
//! resolves to — Postgres by default, `SQLite` under the crate's `sqlite`
//! feature. The pool is created at startup by
//! [`AppBuilder::run`](crate::app::AppBuilder::run) and stored in
//! [`crate::state::AppState`].
//!
//! When no `database.primary_url` or legacy `database.url` is configured,
//! [`create_pool`] returns `Ok(None)` and the application runs without a
//! database -- useful for static-site or API-gateway use cases.
//!
//! # The [`Db`] extractor
//!
//! Declare `db: Db` in your handler signature to get a pooled connection.
//! The connection is automatically returned to the pool when `Db` is dropped
//! at the end of the request. A `Db` dropped inside a transaction closes its
//! connection instead, so Postgres rolls back and releases the locks (#3844).
//!
//! ```rust,no_run
//! use autumn_web::prelude::*;
//!
//! #[get("/hello")]
//! async fn hello(db: Db) -> AutumnResult<String> {
//!     // Use `db` with Diesel queries...
//!     Ok("hello from db".to_string())
//! }
//! ```

// autumn-determinism-gate: production code in this module must read time and
// mint identifiers through the framework's injected seams (ClockSource /
// Entropy), never `Instant::now()` / `Timestamp::now()` / `SystemTime::now()` /
// `Uuid::new_v4()` directly. See CONTRIBUTING.md "Determinism seam gate"
// (issue #1797). Justify exceptions with
// #[allow(clippy::disallowed_methods, reason = "…")] at the narrowest scope.
#![cfg_attr(not(test), deny(clippy::disallowed_methods))]

use axum::extract::FromRequestParts;
use diesel;
// Named by the Postgres pool builder, TLS connector and migration connection.
#[cfg(feature = "postgres")]
use diesel_async::AsyncPgConnection;
use diesel_async::pooled_connection::AsyncDieselConnectionManager;
#[cfg(not(feature = "sqlite"))]
use diesel_async::pooled_connection::RecyclingMethod;
/// The deadpool connection pool Autumn's database seam produces.
///
/// Re-exported so a plugin implementing
/// [`DatabasePoolProvider`] — a stable plugin surface (issue #1601) — can name
/// the type its `create_pool` returns without taking its own `diesel-async`
/// dependency at a matching major.
pub use diesel_async::pooled_connection::deadpool::Pool;
use futures::FutureExt as _;
use std::any::Any;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::Instrument as _;

use crate::config::DatabaseConfig;
use crate::error::AutumnError;

/// The database connection type the runtime is built against.
///
/// Defaults to Postgres (`AsyncPgConnection`). Enabling the crate's `sqlite`
/// feature flips it to a `SQLite` connection. Threading this alias (instead of a
/// hard-coded `AsyncPgConnection`) through the connection-typed surface — the
/// pool, the pooled connection, the transaction/query helpers, and the
/// `#[repository]`/`#[model]` generated code — is what lets the same codebase
/// target either backend.
///
/// FEATURE-UNIFICATION HAZARD: the `sqlite` feature must ONLY be enabled by an
/// end application (or an explicit `--features sqlite` build). If any workspace
/// crate or dev-dependency enables it, cargo feature unification flips this
/// alias for every consumer in the graph and breaks the Postgres default. See
/// the doc comment above `sqlite = []` in `crates/autumn-web/Cargo.toml`.
#[cfg(not(feature = "sqlite"))]
pub type RuntimeConnection = diesel_async::AsyncPgConnection;
/// See [`RuntimeConnection`] (Postgres variant) for the full contract. Under
/// the `sqlite` feature the runtime is built against a `SQLite` connection.
#[cfg(all(feature = "sqlite", not(feature = "ledger-capture")))]
pub type RuntimeConnection =
    diesel_async::sync_connection_wrapper::SyncConnectionWrapper<diesel::SqliteConnection>;
/// See [`RuntimeConnection`] (Postgres variant).
///
/// Under the Ledger capture, each blocking call runs through
/// [`crate::ledger_capture::CaptureSpawn`]. It carries the async caller's
/// stack to the thread that runs the statement.
#[cfg(all(feature = "sqlite", feature = "ledger-capture"))]
pub type RuntimeConnection = diesel_async::sync_connection_wrapper::SyncConnectionWrapper<
    diesel::SqliteConnection,
    crate::ledger_capture::CaptureSpawn,
>;

/// The diesel query backend the runtime is built against — the companion of
/// [`RuntimeConnection`].
///
/// Defaults to Postgres (`diesel::pg::Pg`); the `sqlite` feature flips it to
/// `diesel::sqlite::Sqlite`. Generated `#[repository]`/`#[model]` CRUD names
/// this alias (as `::autumn_web::RuntimeBackend`) wherever a diesel
/// `QueryFragment<_>` / `SelectableHelper<_>` bound must resolve to the *active*
/// backend rather than a hard-coded `Pg`. Threading it (instead of `Pg`) through
/// the always-emitted upsert set-clause and boxed-query types is what lets the
/// same generated code type-check on either backend. Genuinely Postgres-only
/// query fragments (advisory-lock upserts, FTS `searchable`) keep an explicit
/// `Pg` bound — they are not portable and are cfg-gated off under `sqlite`.
#[cfg(not(feature = "sqlite"))]
pub type RuntimeBackend = diesel::pg::Pg;
/// See [`RuntimeBackend`] (Postgres variant). Under the `sqlite` feature the
/// runtime query backend is `diesel::sqlite::Sqlite`.
#[cfg(feature = "sqlite")]
pub type RuntimeBackend = diesel::sqlite::Sqlite;

/// `update`, or `None` when its changeset sets no column.
///
/// Such an `UPDATE` has no SQL: diesel fails when it builds the statement.
/// Generated repository code reads the rows instead.
#[doc(hidden)]
#[must_use]
pub fn unless_empty_update<U>(update: U) -> Option<U>
where
    U: diesel::query_builder::QueryFragment<RuntimeBackend>,
{
    use diesel::result::{EmptyChangeset, Error};

    let empty = matches!(
        update.is_noop(&RuntimeBackend::default()),
        Err(Error::QueryBuilderError(error)) if error.is::<EmptyChangeset>()
    );
    (!empty).then_some(update)
}

// The fleet modules carry their own `//!` docs. An outer doc here would
// make rustdoc resolve their links in this module.
pub mod fleet;
pub mod fleet_engine;
/// Cross-tenant analytics over a fleet's replicas (issue #3236, ADR 0032).
#[cfg(feature = "sqlite")]
pub mod fleet_lake;
pub mod fleet_ownership;
/// Continuous replication of a fleet's databases (ADR 0019 §5).
#[cfg(feature = "sqlite")]
pub mod fleet_replication;
/// Background work on fleet databases nobody asks for (issue 3234).
#[cfg(feature = "sqlite")]
pub mod fleet_sweeper;
pub mod fleet_tombstones;
pub mod pooler;

pub(crate) mod cached_sql;
#[cfg(not(feature = "sqlite"))]
mod session_timeout;
#[cfg(not(feature = "sqlite"))]
#[doc(hidden)]
pub use session_timeout::set_session_timeout;

/// Diesel's prelude for async code. Use it in place of `diesel::prelude::*`.
///
/// `diesel::prelude::*` also imports the blocking `RunQueryDsl` and
/// `SaveChangesDsl`. In a module with `#[model]` or `#[repository]`, the
/// generated code then fails with E0034 ("multiple applicable items in
/// scope"). This prelude has all of Diesel's prelude, but those two names
/// are the `diesel_async` traits.
///
/// ```rust,ignore
/// use autumn_web::db::prelude::*;
///
/// let n: i64 = notes::table.count().get_result(&mut *db).await?;
/// ```
pub mod prelude {
    pub use diesel::prelude::*;
    // A named import hides the glob import of the same name.
    pub use diesel_async::{AsyncConnection, RunQueryDsl, SaveChangesDsl};
}

/// `TEXT`-backed newtypes for foreign model-field types on `SQLite` (#1924).
#[cfg(feature = "sqlite")]
pub mod sqlite_types;

pub mod sql_time;
pub use sql_time::{
    AsSqlTime, SqlDate, SqlDateTime, SqlNullableDate, SqlNullableDateTime, SqlNullableTime,
    SqlNullableTimestamp, SqlTime, SqlTimestamp,
};

// ── After-commit callback infrastructure ─────────────────────────────────────

/// A boxed async callback registered for post-transaction execution.
///
/// Stored in [`AFTER_COMMIT_REGISTRY`] during an active [`Db::tx`] block.
/// The registry is drained and each callback is awaited after the transaction
/// commits successfully. On rollback or panic the callbacks are dropped
/// without being called.
pub type CommitCallback = Box<
    dyn FnOnce() -> Pin<Box<dyn Future<Output = crate::AutumnResult<()>> + Send + 'static>>
        + Send
        + 'static,
>;

tokio::task_local! {
    /// Task-local registry used by [`Db::tx`] to accumulate after-commit
    /// callbacks. Only set while the [`Db::tx`] future is being polled;
    /// absent outside a transaction block.
    ///
    /// Use [`register_after_commit`]: a callback pushed here directly does not
    /// mark a failure capsule incomplete.
    pub static AFTER_COMMIT_REGISTRY: Arc<Mutex<Vec<CommitCallback>>>;
}

/// Timeouts that each framework transaction sets with `SET LOCAL` (#3057).
///
/// A transaction pooler (`PgBouncer` in transaction mode) drops a session
/// `SET`, but keeps a `SET LOCAL` for the transaction that issued it. The
/// values are milliseconds. `Some(0)` turns the limit off. An unset value is
/// sent as `DEFAULT`, so the timeout of the role or the database applies, as
/// it does for the session `SET` of a checkout.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TxTimeouts {
    /// `statement_timeout`, in milliseconds.
    pub(crate) statement_ms: Option<u64>,
    /// `idle_in_transaction_session_timeout`, in milliseconds.
    pub(crate) idle_in_transaction_ms: Option<u64>,
}

#[cfg_attr(
    feature = "sqlite",
    allow(
        dead_code,
        reason = "`SET LOCAL` is Postgres-only; SQLite sends nothing"
    )
)]
impl TxTimeouts {
    /// Build from the configured durations. Each value is capped at
    /// `i32::MAX` milliseconds, the Postgres maximum.
    pub(crate) fn new(
        statement: Option<std::time::Duration>,
        idle_in_transaction: Option<std::time::Duration>,
    ) -> Self {
        Self {
            statement_ms: statement.map(pg_timeout_ms),
            idle_in_transaction_ms: idle_in_transaction.map(pg_timeout_ms),
        }
    }

    /// The timeouts from an app's `[database]` config.
    pub(crate) fn from_config(config: &crate::config::DatabaseConfig) -> Self {
        Self::new(config.statement_timeout, config.idle_in_transaction_timeout)
    }

    /// The `SET LOCAL` batch, or `None` when neither value is set. Then
    /// nothing is sent, and a transaction costs no extra round trip.
    ///
    /// The batch always has both statements, in this order. The capsule
    /// recorder matches that exact form (`capsule::wire`).
    pub(crate) fn set_local_sql(self) -> Option<String> {
        (self.statement_ms.is_some() || self.idle_in_transaction_ms.is_some()).then(|| {
            format!(
                "SET LOCAL statement_timeout = {}; \
                 SET LOCAL idle_in_transaction_session_timeout = {}",
                PgTimeout(self.statement_ms),
                PgTimeout(self.idle_in_transaction_ms)
            )
        })
    }

    /// Run `fut` with these timeouts in scope. Each outermost transaction
    /// that [`scoped_transaction`] opens in `fut` sets them with `SET LOCAL`.
    pub(crate) async fn scope<F: std::future::Future>(self, fut: F) -> F::Output {
        TX_TIMEOUTS.scope(self, fut).await
    }

    /// The timeouts in scope for this task: the innermost `Db` scope, else
    /// the request defaults, else `None`.
    pub(crate) fn current() -> Option<Self> {
        TX_TIMEOUTS
            .try_with(|t| *t)
            .ok()
            .or_else(|| REQUEST_TX_TIMEOUTS.try_with(std::cell::Cell::get).ok())
    }
}

/// Tower layer that puts the request defaults of [`TxTimeouts`] in scope for
/// each request (#3057).
///
/// It has a named future, so a request allocates no box and does not clone
/// the inner service (#2830).
#[cfg_attr(
    feature = "sqlite",
    allow(
        dead_code,
        reason = "`SET LOCAL` is Postgres-only; SQLite sends nothing"
    )
)]
#[derive(Clone, Copy)]
pub(crate) struct TxTimeoutsLayer(TxTimeouts);

#[cfg_attr(
    feature = "sqlite",
    allow(
        dead_code,
        reason = "`SET LOCAL` is Postgres-only; SQLite sends nothing"
    )
)]
impl TxTimeoutsLayer {
    pub(crate) const fn new(timeouts: TxTimeouts) -> Self {
        Self(timeouts)
    }
}

impl<S> tower::Layer<S> for TxTimeoutsLayer {
    type Service = TxTimeoutsService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        TxTimeoutsService {
            inner,
            timeouts: self.0,
        }
    }
}

/// Tower service of [`TxTimeoutsLayer`].
#[cfg_attr(
    feature = "sqlite",
    allow(
        dead_code,
        reason = "`SET LOCAL` is Postgres-only; SQLite sends nothing"
    )
)]
#[derive(Clone)]
pub(crate) struct TxTimeoutsService<S> {
    inner: S,
    timeouts: TxTimeouts,
}

impl<S, Req> tower::Service<Req> for TxTimeoutsService<S>
where
    S: tower::Service<Req>,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = tokio::task::futures::TaskLocalFuture<std::cell::Cell<TxTimeouts>, S::Future>;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Req) -> Self::Future {
        // The inner call can record a route override. The future starts with
        // the value that the call left.
        let (fut, timeouts) =
            REQUEST_TX_TIMEOUTS.sync_scope(std::cell::Cell::new(self.timeouts), || {
                let fut = self.inner.call(req);
                (fut, REQUEST_TX_TIMEOUTS.with(std::cell::Cell::get))
            });
        REQUEST_TX_TIMEOUTS.scope(std::cell::Cell::new(timeouts), fut)
    }
}

/// Run background work (a scheduled task or a job) with the app's configured
/// [`TxTimeouts`] in scope, so its framework transactions set them as a
/// request's do (#3057). A `Db` method inside still scopes its own values.
///
/// The values are read here, so the returned future holds no borrow of
/// `state`.
pub(crate) fn scope_background_tx_timeouts<S: DbState, F: std::future::Future>(
    state: &S,
    fut: F,
) -> impl std::future::Future<Output = F::Output> + use<S, F> {
    let timeouts = TxTimeouts::new(
        state.statement_timeout(),
        state.idle_in_transaction_timeout(),
    );
    TX_TIMEOUTS.scope(timeouts, fut)
}

/// Record a route's [`StatementTimeout`] for the request's transactions.
///
/// The request layer sits outside the route layer that adds the extension,
/// so an extractor that sees it reports it here. `Db` does this itself.
/// Generated repositories call it through `__private`.
#[doc(hidden)]
pub fn note_route_statement_timeout(parts: &axum::http::request::Parts) {
    if let Some(timeout) = parts.extensions.get::<StatementTimeout>() {
        note_statement_timeout(*timeout);
    }
}

/// Record a route's [`StatementTimeout`] for the request's transactions, for
/// a handler that receives the extension itself (the offline-sync routes).
pub(crate) fn note_statement_timeout(timeout: StatementTimeout) {
    let ms = pg_timeout_ms(timeout.0);
    let _ = REQUEST_TX_TIMEOUTS.try_with(|cell| {
        let mut timeouts = cell.get();
        timeouts.statement_ms = Some(ms);
        cell.set(timeouts);
    });
}

/// The largest timeout setting that Postgres accepts, in milliseconds.
const PG_TIMEOUT_MAX_MS: u64 = i32::MAX as u64;

/// Zero disables the timeout, so keep positive sub-millisecond limits enabled.
pub(crate) fn timeout_millis(timeout: std::time::Duration) -> u64 {
    if timeout.is_zero() {
        return 0;
    }
    u64::try_from(timeout.as_millis())
        .unwrap_or(u64::MAX)
        .max(1)
}

/// A Postgres timeout setting in milliseconds, capped at [`PG_TIMEOUT_MAX_MS`].
pub(crate) fn pg_timeout_ms(timeout: std::time::Duration) -> u64 {
    timeout_millis(timeout).min(PG_TIMEOUT_MAX_MS)
}

/// The value of a Postgres timeout setting, as written in a `SET`.
///
/// `None` (nothing configured) is `DEFAULT`: the value that the session
/// started with, from the connection URL, the role or the database. `Some(0)`
/// turns the timeout off. The two are not the same when the role has a
/// timeout. A number is capped at [`PG_TIMEOUT_MAX_MS`], because Postgres
/// refuses a larger one.
#[derive(Clone, Copy)]
struct PgTimeout(Option<u64>);

impl std::fmt::Display for PgTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Some(ms) => write!(f, "{}", ms.min(PG_TIMEOUT_MAX_MS)),
            None => f.write_str("DEFAULT"),
        }
    }
}

tokio::task_local! {
    /// The [`TxTimeouts`] of one `Db`: set by [`Db::tx`] and its siblings.
    static TX_TIMEOUTS: TxTimeouts;
}

tokio::task_local! {
    /// The request's [`TxTimeouts`], for code that opens a transaction on a
    /// connection of its own (generated repositories). Set by the request
    /// layer. Mutable so that a route override can replace the default.
    static REQUEST_TX_TIMEOUTS: std::cell::Cell<TxTimeouts>;
}

/// Issue the in-scope [`TxTimeouts`] as `SET LOCAL`, at transaction depth 1
/// only. A savepoint keeps the outer transaction's values.
///
/// Does not wait for the reply. If Postgres refuses the batch, the transaction
/// is aborted, so its next statement fails.
///
/// # Errors
///
/// Returns the database error when the connection is already closed.
#[cfg(not(feature = "sqlite"))]
async fn apply_tx_timeouts<C>(conn: &mut C) -> Result<(), diesel::result::Error>
where
    C: diesel_async::AsyncConnection + Send,
{
    use diesel_async::TransactionManager as _;
    let Some(sql) = TxTimeouts::current().and_then(TxTimeouts::set_local_sql) else {
        return Ok(());
    };
    let depth = C::TransactionManager::transaction_manager_status_mut(conn)
        .transaction_depth()?
        .map(std::num::NonZeroU32::get);
    if depth == Some(1) {
        session_timeout::send_without_reply(conn, &sql).await?;
    }
    Ok(())
}

/// `SET LOCAL` is Postgres syntax. `SQLite` has no such settings.
#[cfg(feature = "sqlite")]
#[allow(
    clippy::unused_async,
    clippy::needless_pass_by_ref_mut,
    reason = "same signature as the Postgres version"
)]
async fn apply_tx_timeouts<C>(_conn: &mut C) -> Result<(), diesel::result::Error>
where
    C: diesel_async::AsyncConnection + Send,
{
    Ok(())
}

/// Per-request accumulator for database query timing, used by the
/// `Server-Timing` middleware to surface `db;dur=…;desc="N queries"`.
///
/// Populated by the [`RequestQueryTimer`] connection instrumentation, which
/// [`Db::checkout`] installs only on connections checked out while this
/// task-local is scoped (i.e. while the `ServerTimingLayer` has scoped the
/// request — see [`request_db_timing_active`]). The timer only *records* when
/// the task-local is scoped; a stale one left on a reused connection has an
/// `on_start` that is a cheap bool-probe no-op formatting and recording nothing. It
/// fires on every diesel-async query (including the raw `.load()`/`.execute()`
/// calls generated repositories run). The connection instrumentation is the
/// sole writer during a request — helpers like [`run_instrumented`]
/// deliberately do *not* record here, to avoid double-counting the same
/// statement. When the middleware is disabled the scope is absent, so opted-out
/// requests pay only that per-query bool probe (no `DebugQuery` formatting, no
/// allocation).
#[derive(Default, Debug)]
pub(crate) struct RequestDbTimings {
    /// Total elapsed time across all DB queries for this request, in
    /// microseconds. Microseconds keep the header format (`f64` ms rounded
    /// to three decimals) consistent with the access-log clock without an
    /// f64 atomic.
    pub(crate) total_us: AtomicU64,
    /// Number of instrumented DB queries this request performed.
    pub(crate) query_count: std::sync::atomic::AtomicUsize,
}

tokio::task_local! {
    /// Task-local accumulator populated by DB instrumentation and read by
    /// the `Server-Timing` middleware. See [`RequestDbTimings`].
    pub(crate) static REQUEST_DB_TIMINGS: Arc<RequestDbTimings>;
}

tokio::task_local! {
    /// Set while [`Db::checkout`] waits on `pool.get()`.
    ///
    /// deadpool recycles an idle connection inside `pool.get()`, and the
    /// diesel-async recycle check runs a ping query (`SELECT $1`) on it. That
    /// connection still carries the [`RequestQueryTimer`] a previous request
    /// installed (deadpool never resets instrumentation), and the timer probes
    /// the *current* task's lanes, so without this scope the ping is counted
    /// as an application query of the request that checked the connection
    /// out: one more query in `Server-Timing`, cost metering and the test
    /// harness's query count whenever a connection is reused.
    #[cfg(feature = "db")]
    static POOL_CHECKOUT: ();
}

tokio::task_local! {
    /// Task-local sink for request-wide SQL query capture, independent of the
    /// `Server-Timing` timing accumulator ([`REQUEST_DB_TIMINGS`]).
    ///
    /// Scoped by the test harness (`RequestBuilder::send`) around the whole
    /// request so every instrumented statement is retained as a
    /// [`crate::inspector::QueryRecord`] for `TestResponse` query-count / N+1
    /// assertions. Kept as a separate task-local lane — not folded into
    /// `RequestDbTimings` — so query capture is unaffected by how the
    /// `Server-Timing` middleware scopes (and nests) its per-scope timing
    /// accumulators. Absent in production, where the capture lane is never
    /// scoped and nothing is retained.
    #[cfg(feature = "db")]
    pub(crate) static REQUEST_QUERY_CAPTURE: Arc<Mutex<Vec<crate::inspector::QueryRecord>>>;
}

tokio::task_local! {
    /// Task-local sink for the devtools recorder ([`crate::devtools`]), a
    /// fourth lane beside timing, test capture and cost metering.
    ///
    /// Scoped by the recorder layer around each request when the devtools
    /// protocol is mounted (the `dev` profile of a debug build with
    /// `[dev] devtools = true`). Kept apart from [`REQUEST_QUERY_CAPTURE`] so a
    /// test harness that scopes its own capture around the same request sees
    /// every statement too.
    #[cfg(feature = "db")]
    pub(crate) static REQUEST_DEVTOOLS_CAPTURE: Arc<crate::devtools::QuerySink>;
}

/// Split diesel's `DebugQuery` text into the statement and the rendered bind
/// list that follows its `-- binds:` marker. See [`strip_bind_annotation`].
///
/// Diesel writes `{statement} -- binds: {binds:?}`, and the marker text can
/// also occur before the annotation (inside a SQL literal or comment) or after
/// it (inside a bind value). The annotation's marker is the first one whose
/// remainder is exactly one complete `Debug` list, `[...]` to the end of the
/// text: a marker inside a SQL literal is followed by more SQL, so its
/// remainder is not a lone list, and a marker inside a bind value comes after
/// the real one. With no such marker the text is split at the first one,
/// which can only cut the statement short, never move bind text into it.
#[cfg(feature = "db")]
fn split_bind_annotation(sql: &str) -> (&str, Option<&str>) {
    const MARKER: &str = "-- binds:";
    let split_at = |idx: usize| {
        let binds = sql[idx + MARKER.len()..].trim();
        (sql[..idx].trim_end(), Some(binds))
    };
    let mut first = None;
    for (idx, _) in sql.match_indices(MARKER) {
        first.get_or_insert(idx);
        if is_whole_debug_list(sql[idx + MARKER.len()..].trim()) {
            return split_at(idx);
        }
    }
    first.map_or((sql, None), split_at)
}

/// Whether `text` is one `Debug`-rendered list: it opens with `[` and that
/// bracket closes at its last byte. Quoted strings and chars are skipped with
/// their backslash escapes, so brackets inside a value do not count.
#[cfg(feature = "db")]
fn is_whole_debug_list(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.first() != Some(&b'[') {
        return false;
    }
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == q {
                quote = None;
            }
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'[' | b'(' | b'{' => depth += 1,
            b']' | b')' | b'}' => {
                let Some(d) = depth.checked_sub(1) else {
                    return false;
                };
                depth = d;
                if depth == 0 {
                    return i + 1 == bytes.len();
                }
            }
            _ => {}
        }
    }
    false
}

/// Strip the trailing `-- binds: [...]` annotation that diesel's `DebugQuery`
/// `Display` appends to a query's SQL text.
///
/// diesel-async feeds each real query into the `StartQuery` instrumentation
/// event as a `DebugQuery` (see `diesel::debug_query` /
/// `AsyncPgConnection::with_prepared_statement`), whose `Display` renders
/// `"{sql} -- binds: {binds:?}"` — the format lives in
/// `diesel::query_builder::debug_query::display`
/// (`write!(f, "{query} -- binds: {debug_binds:?}")`). So the SQL text we
/// materialise from `query.to_string()` is e.g.
/// `SELECT * FROM books WHERE author_id = $1 -- binds: [1]`.
///
/// The per-row executions of an N+1 pattern share the same parameterised
/// statement (`… WHERE author_id = $1`) and differ only in their bind values
/// (`-- binds: [1]`, `-- binds: [2]`, …). If the capture path retained that
/// annotation, [`crate::inspector::normalize_sql`] (which only collapses
/// whitespace and lower-cases) would treat each per-row execution as a distinct
/// template, so [`crate::inspector::detect_n_plus_one`] would never see the
/// repetition and `assert_no_n_plus_one()` would miss the N+1 it exists to
/// catch. Truncating at the `-- binds` marker leaves the parameterised
/// statement — `$N` placeholders intact — so repeated per-row queries collapse
/// to one template.
///
/// Robust to input without the marker (transaction-control SQL diesel runs via
/// `batch_execute`, or synthetic test input): returns the input unchanged. The
/// marker text inside a SQL literal or a bind value does not move the split;
/// see [`split_bind_annotation`].
#[cfg(feature = "db")]
fn strip_bind_annotation(sql: &str) -> &str {
    split_bind_annotation(sql).0
}

/// Record one instrumented DB query into the current request's
/// [`REQUEST_DB_TIMINGS`], if any. No-op when the task-local is unset —
/// which is the case whenever the `Server-Timing` middleware is disabled
/// or the query runs outside a request (e.g. background job).
pub(crate) fn record_request_db_query(elapsed: Duration, sql: Option<&str>) {
    // Lane 1: the `Server-Timing` accumulator.
    let _ = REQUEST_DB_TIMINGS.try_with(|t| {
        let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        t.total_us.fetch_add(micros, Ordering::Relaxed);
        t.query_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    });

    // Lane 3: per-request cost metering (#1720).
    #[cfg(feature = "db")]
    crate::cost::record_db_query();

    // Lane 4: the devtools recorder, active only when it scoped a sink.
    #[cfg(feature = "db")]
    if let Some(sql) = sql {
        let _ = REQUEST_DEVTOOLS_CAPTURE.try_with(|sink| {
            let (statement, binds) = split_bind_annotation(sql);
            sink.record(statement, binds, elapsed);
        });
    }

    // Lane 2: SQL capture, active only when a test scoped `REQUEST_QUERY_CAPTURE`.
    // Each lane may be active without the other.
    #[cfg(feature = "db")]
    if let Some(sql) = sql {
        let _ = REQUEST_QUERY_CAPTURE.try_with(|sink| {
            if let Ok(mut list) = sink.lock() {
                list.push(crate::inspector::QueryRecord {
                    // Drop diesel's `-- binds: [...]` suffix so repeated per-row
                    // queries share one template and `detect_n_plus_one` sees them.
                    sql: strip_bind_annotation(sql).to_owned(),
                    params: Vec::new(),
                    elapsed_ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
                    location: String::new(),
                });
            }
        });
    }
}

/// Whether the current task is inside a [`REQUEST_DB_TIMINGS`] scope — i.e.
/// whether the `ServerTimingLayer` (only active when `[observability]
/// server_timing` is enabled) has wrapped this request's handler future.
///
/// Cheap: probes the task-local without cloning the `Arc`, allocating, or
/// formatting anything. Probed by [`RequestQueryTimer::on_start`] on every
/// query: when no scope is active (the production default, `server_timing`
/// unset), the timer records nothing and skips the `DebugQuery` formatting, so
/// an always-installed timer costs opted-out requests only this bool probe per
/// query — no per-statement allocation.
#[cfg(feature = "db")]
pub(crate) fn request_db_timing_active() -> bool {
    REQUEST_DB_TIMINGS.try_with(|_| ()).is_ok()
}

/// Whether the current task is inside a [`REQUEST_QUERY_CAPTURE`] scope — i.e.
/// whether the test harness (`RequestBuilder::send`) has scoped a capture sink
/// around this request.
///
/// Mirrors [`request_db_timing_active`]: a cheap task-local probe that neither
/// clones the `Arc` nor allocates. [`Db::checkout`] installs the
/// [`RequestQueryTimer`] instrumentation when EITHER this lane or the timing
/// lane is active, so query capture works even when `server_timing` is off (the
/// common test case) and no `REQUEST_DB_TIMINGS` scope exists.
#[cfg(feature = "db")]
pub(crate) fn request_query_capture_active() -> bool {
    REQUEST_QUERY_CAPTURE.try_with(|_| ()).is_ok()
}

/// Whether any per-request DB lane is active: `Server-Timing` timing, test
/// query capture, cost metering (issue #1720), or the devtools recorder.
#[cfg(feature = "db")]
fn request_db_lane_active() -> bool {
    request_db_timing_active()
        || request_query_capture_active()
        || crate::cost::request_cost_active()
        || REQUEST_DEVTOOLS_CAPTURE.try_with(|_| ()).is_ok()
}

/// diesel-async [`Instrumentation`](diesel::connection::Instrumentation)
/// that feeds every executed statement into the per-request
/// [`REQUEST_DB_TIMINGS`] accumulator for the `Server-Timing` `db` metric.
///
/// Installed on a pooled connection at [`Db::checkout`] only when a
/// [`REQUEST_DB_TIMINGS`] scope is active (see [`request_db_timing_active`]),
/// i.e. only for requests the `ServerTimingLayer` is measuring — so opted-out
/// requests never install it and pay no per-query overhead. Because generated
/// repositories run raw `diesel-async` `.load()`/`.execute()` (they do not go
/// through [`run_instrumented`]), the connection-level instrumentation is the
/// only thing that observes those queries. It brackets each statement between
/// the `StartQuery`/`FinishQuery` events the connection emits and records the
/// elapsed wall time via [`record_request_db_query`], which is a no-op when no
/// request has scoped the task-local (background jobs, or the middleware being
/// disabled) — so it never panics off-request.
///
/// Only genuine application statements are timed. The dedicated
/// connection-establish, prepared-statement-cache, and
/// `BeginTransaction`/`CommitTransaction`/`RollbackTransaction` events are
/// ignored outright. Crucially, diesel-async runs the transaction-control SQL
/// itself (`BEGIN`, `COMMIT`, `ROLLBACK`, and the `SAVEPOINT`/`RELEASE`
/// variants for nested transactions) through `batch_execute`, which emits a
/// `StartQuery`/`FinishQuery` pair with that SQL — exactly like a real query.
/// Left unfiltered, a transaction wrapping a single `SELECT` would report
/// `desc="3 queries"` (BEGIN + SELECT + COMMIT) and fold begin/commit latency
/// into `db;dur`. Likewise [`Db::checkout`] issues a `SET statement_timeout`
/// housekeeping statement on every checkout, which would otherwise add a bogus
/// `+1 query` to every request before any app SQL runs. So at `StartQuery` we
/// inspect the statement text and skip timing when it is a housekeeping /
/// transaction-control command (see
/// [`RequestQueryTimer::is_uncounted_statement`]). Queries on a single
/// connection are strictly sequential (`&mut conn`), so a single
/// `Option<Instant>` slot is sufficient — there is no overlap between a start
/// and its finish, and skipping a start leaves the slot empty so the matching
/// finish is a no-op.
///
/// The timer is installed at [`Db::checkout`] (before the housekeeping `SET`)
/// **only when a `REQUEST_DB_TIMINGS` scope is active** — i.e. only for requests
/// the `ServerTimingLayer` is measuring. This gate matters because
/// `set_instrumentation` wholesale replaces the connection's instrumentation:
/// installing unconditionally would clobber any global default an application
/// registered via `diesel::connection::set_default_instrumentation` (query
/// logging, tracing, metrics), even when `server_timing` is disabled. Gating on
/// the scope leaves an opted-out app's instrumentation fully intact. When the
/// scope *is* active, installing a fresh timer per checkout also clears any
/// stale timer a pooled connection carried from a prior timed request. A stale
/// timer left on a connection later reused by an opted-out request is a cheap
/// no-op: `on_start` probes [`request_db_timing_active`] before doing any work,
/// so it never formats SQL or allocates off-scope.
///
/// Autumn does not currently *compose* with an app-registered
/// `set_default_instrumentation` — while `server_timing` is enabled its timer
/// replaces the app's on measured checkouts. This is a documented limitation
/// (`server_timing` is a dev/off-by-default feature); apps needing both should
/// keep it disabled in that environment.
#[cfg(feature = "db")]
pub(crate) struct RequestQueryTimer {
    /// The currently in-flight statement (start instant + SQL text), if any.
    pending: Option<PendingQuery>,
    /// Injected clock supplying the start/finish instants.
    ///
    /// Diesel's `Instrumentation::on_connection_event` signature is frozen and
    /// carries no time, so the only way to reach the app's clock from inside it
    /// is a field on the timer. Installed per checkout from
    /// `DbCheckoutParams::clock`, so a `#[sim_test]` sees virtual query
    /// latencies. It costs one `Arc` deref per statement — and only on
    /// connections that actually carry a timer, which `Db::checkout` installs
    /// solely while a query observer is scoped.
    clock: std::sync::Arc<dyn crate::time::ClockSource>,
    /// The sim gate's turn for the running statement. This timer replaces the
    /// gate's own instrumentation on a connection, so it takes the turn too
    /// (issue #3067). Off a sim runtime it does nothing.
    turn: crate::sim::gate::QueryTurn,
    /// The devtools sink of the request that checked the connection out.
    ///
    /// A `SQLite` statement runs on a blocking thread, where the request's
    /// [`REQUEST_DEVTOOLS_CAPTURE`] scope is not visible, so the timer carries
    /// the sink itself. Both handles are weak, and the link is valid only while
    /// the [`Db`] that installed it holds its lease: `Db` drops the lease
    /// before the connection goes back to the pool, so another task that reuses
    /// the connection while the request is still running cannot record into
    /// the request.
    devtools: Option<DevtoolsLink>,
}

/// A timer's link to one checkout's devtools sink. See
/// [`RequestQueryTimer::devtools`].
#[cfg(feature = "db")]
struct DevtoolsLink {
    sink: std::sync::Weak<crate::devtools::QuerySink>,
    lease: std::sync::Weak<()>,
}

#[cfg(feature = "db")]
impl std::fmt::Debug for RequestQueryTimer {
    // Hand-written because `dyn ClockSource` is not `Debug`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestQueryTimer")
            .field("pending", &self.pending)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "db")]
impl Default for RequestQueryTimer {
    /// A timer on the real system clock — the behaviour before the clock became
    /// injectable. Used by the unit tests that drive `on_start`/`on_finish`
    /// directly with synthetic instants and never read this field.
    fn default() -> Self {
        Self {
            pending: None,
            clock: std::sync::Arc::new(crate::time::SystemClock),
            turn: crate::sim::gate::QueryTurn::default(),
            devtools: None,
        }
    }
}

/// The SQL text of a statement, or an empty string when diesel cannot build it.
///
/// `to_string` panics on such a statement, for example an `UPDATE` whose
/// changeset sets no column. The caller of the query gets the diesel error.
#[cfg(feature = "db")]
pub(crate) fn statement_sql(query: &(impl std::fmt::Display + ?Sized)) -> String {
    use std::fmt::Write as _;

    let mut sql = String::new();
    if write!(sql, "{query}").is_err() {
        sql.clear();
    }
    sql
}

/// A statement whose `StartQuery` has fired but whose `FinishQuery` has not.
///
/// Holds the start instant (for latency) and the materialised SQL text (so a
/// capturing accumulator can retain it). Queries on a single connection are
/// strictly sequential, so a single slot suffices.
#[cfg(feature = "db")]
#[derive(Debug)]
struct PendingQuery {
    started_at: crate::time::MonotonicInstant,
    sql: String,
}

#[cfg(feature = "db")]
impl RequestQueryTimer {
    /// A timer reading its instants from `clock` (the app's injected clock).
    ///
    /// With a `lease`, takes the current request's devtools sink, if one is
    /// scoped, so a statement run on a blocking thread still reaches it for as
    /// long as the lease is held.
    fn with_clock(
        clock: std::sync::Arc<dyn crate::time::ClockSource>,
        lease: Option<&Arc<()>>,
    ) -> Self {
        let devtools = lease.and_then(|lease| {
            REQUEST_DEVTOOLS_CAPTURE
                .try_with(|sink| DevtoolsLink {
                    sink: Arc::downgrade(sink),
                    lease: Arc::downgrade(lease),
                })
                .ok()
        });
        Self {
            pending: None,
            clock,
            turn: crate::sim::gate::QueryTurn::default(),
            devtools,
        }
    }

    /// The carried devtools sink, while the checkout that installed it still
    /// holds the connection, its request is still recording, and the request's
    /// own scope is not visible here (a blocking thread).
    fn detached_devtools_sink(&self) -> Option<Arc<crate::devtools::QuerySink>> {
        if REQUEST_DEVTOOLS_CAPTURE.try_with(|_| ()).is_ok() {
            return None;
        }
        let link = self.devtools.as_ref()?;
        link.lease.upgrade()?;
        link.sink.upgrade()
    }

    /// Whether `sql` is a statement that must **not** be counted as an
    /// application query in the `Server-Timing` `db` metric. Two kinds reach
    /// the connection instrumentation but are not application work:
    ///
    /// * **Transaction control** that diesel-async runs via `batch_execute`
    ///   (which emits a `StartQuery`/`FinishQuery` pair just like a real
    ///   query): `BEGIN`, `COMMIT`, `ROLLBACK`, the `SAVEPOINT`/`RELEASE`
    ///   nested-transaction variants, and the two-word `START TRANSACTION` form.
    /// * **Session/config housekeeping** — any leading-token `SET`. This covers
    ///   the `SET statement_timeout` that [`Db::checkout`] issues on every
    ///   checkout before handing the connection to the request, as well as
    ///   `SET TRANSACTION`. None of these are application queries.
    ///
    /// Matches a case-insensitive leading token in
    /// `{BEGIN, COMMIT, ROLLBACK, SAVEPOINT, RELEASE, SET}`, plus the two-word
    /// `START TRANSACTION` form. See the type-level docs.
    fn is_uncounted_statement(sql: &str) -> bool {
        let mut tokens = sql.split_whitespace();
        let Some(first) = tokens.next() else {
            return false;
        };
        match first.to_ascii_uppercase().as_str() {
            "BEGIN" | "COMMIT" | "ROLLBACK" | "SAVEPOINT" | "RELEASE" | "SET" => true,
            "START" => tokens
                .next()
                .is_some_and(|second| second.eq_ignore_ascii_case("TRANSACTION")),
            _ => false,
        }
    }

    /// Record the start of a statement.
    ///
    /// Probes both [`request_db_timing_active`] and
    /// [`request_query_capture_active`] first: when NEITHER the timing
    /// accumulator nor the capture sink is scoped (the opted-out / off-request
    /// path) the timer does nothing and — crucially — never invokes `sql`, so
    /// the caller's `DebugQuery` `to_string()` allocation is skipped entirely.
    /// This is what makes it safe to leave a `RequestQueryTimer` installed on a
    /// pooled connection that a later opted-out request reuses: the stale timer
    /// is a cheap bool-probe no-op, not a per-query allocator.
    ///
    /// When either lane *is* active, the SQL text is materialised and inspected:
    /// housekeeping / transaction-control statements (see
    /// [`Self::is_uncounted_statement`], e.g. the checkout `SET
    /// statement_timeout`) leave the slot empty so they are excluded from the
    /// accumulator; genuine application statements record their start instant.
    /// Clearing the slot keeps the matching `FinishQuery` a no-op.
    ///
    /// `sql` is a closure so the (allocating) formatting is deferred until we
    /// know the statement will be counted. Extracted from the event handler so
    /// the start/finish accounting is unit-testable without constructing a
    /// (non-exhaustive, unstable-to-build) `InstrumentationEvent`.
    fn on_start(&mut self, now: crate::time::MonotonicInstant, sql: impl FnOnce() -> String) {
        // Pool housekeeping (the recycle ping) is never an application query.
        let observed = request_db_lane_active() || self.detached_devtools_sink().is_some();
        if !observed || POOL_CHECKOUT.try_with(|()| ()).is_ok() {
            self.pending = None;
            return;
        }
        let sql = sql();
        self.pending = if sql.is_empty() || Self::is_uncounted_statement(&sql) {
            None
        } else {
            Some(PendingQuery {
                started_at: now,
                sql,
            })
        };
    }

    /// Record the completion of the in-flight statement, accumulating its
    /// elapsed time into the per-request accumulator. A `FinishQuery` without
    /// a matching `StartQuery` is ignored.
    fn on_finish(&mut self, now: crate::time::MonotonicInstant) {
        if let Some(p) = self.pending.take() {
            let elapsed = now.saturating_duration_since(p.started_at);
            record_request_db_query(elapsed, Some(&p.sql));
            if let Some(sink) = self.detached_devtools_sink() {
                let (statement, binds) = split_bind_annotation(&p.sql);
                sink.record(statement, binds, elapsed);
            }
        }
    }
}

#[cfg(feature = "db")]
impl diesel::connection::Instrumentation for RequestQueryTimer {
    fn on_connection_event(&mut self, event: diesel::connection::InstrumentationEvent<'_>) {
        use diesel::connection::InstrumentationEvent;
        match event {
            InstrumentationEvent::StartQuery { query, .. } => {
                // This timer replaces the capture on the connection, so it
                // forwards the statement.
                #[cfg(feature = "ledger-capture")]
                if crate::ledger_capture::enabled() {
                    crate::ledger_capture::observe(&statement_sql(query), None);
                }
                // Deferred so an opted-out timer never formats the SQL.
                let now = self.clock.monotonic();
                self.on_start(now, || statement_sql(query));
                self.turn.start();
            }
            InstrumentationEvent::FinishQuery { .. } => {
                self.turn.finish();
                let now = self.clock.monotonic();
                self.on_finish(now);
            }
            // Connection, statement-cache and transaction events are not timed.
            _ => {}
        }
    }
}

/// Total count of after-commit callback errors since process start.
///
/// Incremented each time a callback registered via [`register_after_commit`]
/// or [`Db::tx`] returns an error **after** the transaction has already
/// committed. The underlying transaction is unaffected; this counter surfaces
/// failures for alerting and dashboards.
///
/// Exposed by the `/actuator/health` endpoint as the top-level
/// `autumn_after_commit_failures_total` field.
pub static AFTER_COMMIT_FAILURES_TOTAL: AtomicU64 = AtomicU64::new(0);

pub(crate) fn record_after_commit_failure() -> u64 {
    AFTER_COMMIT_FAILURES_TOTAL.fetch_add(1, Ordering::Relaxed) + 1
}

/// Total number of transaction retries triggered by a transient serialization
/// failure (`40001`) or deadlock (`40P01`) since process start.
///
/// Incremented by [`Db::tx_with`] each time a retryable transaction error is
/// re-run under a stronger isolation level. Surfaces contention on the existing
/// metrics surface (`autumn_tx_retries_total`).
pub static TX_RETRIES_TOTAL: AtomicU64 = AtomicU64::new(0);

/// Total number of transactions that exhausted their retry budget without
/// succeeding, since process start. Exposed as `autumn_tx_retry_exhausted_total`.
pub static TX_RETRY_EXHAUSTED_TOTAL: AtomicU64 = AtomicU64::new(0);

// The serialization-failure retry loop is Postgres-only, so these helpers are
// unused in a `sqlite` library build; unit tests still call them.
#[cfg_attr(feature = "sqlite", allow(dead_code))]
pub(crate) fn record_tx_retry() -> u64 {
    TX_RETRIES_TOTAL.fetch_add(1, Ordering::Relaxed) + 1
}

#[cfg_attr(feature = "sqlite", allow(dead_code))]
pub(crate) fn record_tx_retry_exhausted() -> u64 {
    TX_RETRY_EXHAUSTED_TOTAL.fetch_add(1, Ordering::Relaxed) + 1
}

/// Guidance appended to the nested-`tx` rejection, naming the supported
/// alternative for a same-connection nested transaction.
const NESTED_TX_MESSAGE: &str = "Nested Db::tx calls are not supported; use \
    autumn_web::db::savepoint(conn, ..) inside the closure for a same-connection savepoint";

pub(crate) fn reject_ambient_after_commit_registry_for_tx() -> Result<(), AutumnError> {
    if AFTER_COMMIT_REGISTRY.try_with(|_| ()).is_ok() {
        return Err(AutumnError::bad_request_msg(NESTED_TX_MESSAGE));
    }
    Ok(())
}

/// Run the committed transaction's after-commit callbacks on a new task.
///
/// A spawned task does not inherit task-locals, so the [`TxTimeouts`] in
/// scope here (the request's, or a scheduled task's or job's) are carried
/// into it. A repository write in a callback then sets them as well (#3057).
pub(crate) fn spawn_committed_after_commit_callbacks(
    callbacks: Vec<CommitCallback>,
) -> Option<tokio::task::JoinHandle<()>> {
    if callbacks.is_empty() {
        return None;
    }
    // The callbacks run on a detached task that capture cannot see (#2351).
    // An app's `register_after_commit` callback marks the capsule incomplete
    // here; a framework callback already recorded its effect at registration.
    #[cfg(feature = "reporting")]
    crate::capsule::boundary::note_committed_after_commit();

    let timeouts = TxTimeouts::current().unwrap_or_default();
    let callbacks_run = async move {
        for cb in callbacks {
            let result = match std::panic::catch_unwind(AssertUnwindSafe(cb)) {
                Ok(callback) => AssertUnwindSafe(callback).catch_unwind().await,
                Err(panic) => Err(panic),
            };

            match result {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    let failures_total = record_after_commit_failure();
                    tracing::error!(
                        autumn.after_commit.failures_total = failures_total,
                        "after_commit callback failed (tx already committed): {e}"
                    );
                }
                Err(panic) => {
                    let failures_total = record_after_commit_failure();
                    let panic = after_commit_panic_message(&*panic);
                    tracing::error!(
                        autumn.after_commit.failures_total = failures_total,
                        "after_commit callback panicked (tx already committed): {panic}"
                    );
                }
            }
        }
    };
    // During a capsule replay the callbacks get the replay tape, so they never
    // reach live services (#2351).
    #[cfg(feature = "reporting")]
    let callbacks_run = crate::capsule::boundary::carry_detached(callbacks_run);
    Some(tokio::task::spawn(
        TX_TIMEOUTS.scope(timeouts, callbacks_run),
    ))
}

fn after_commit_panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&'static str>() {
        return (*message).to_owned();
    }

    if let Some(message) = payload.downcast_ref::<String>() {
        return message.clone();
    }

    "non-string panic payload".to_owned()
}

/// Register a callback to run after the current database transaction commits.
///
/// If called inside a [`Db::tx`] block, the callback is deferred until the
/// transaction commits successfully. On rollback the callback is dropped
/// without being called.
///
/// The deferred callback is process-local work spawned after commit. It avoids
/// side effects for rolled-back transactions, but it is not a crash-safe
/// delivery mechanism. For side effects that must survive process exit, write a
/// durable outbox or queue row inside the same database transaction and use
/// this callback only as an optional wake-up hint.
///
/// If called **outside** any active transaction, the callback runs immediately
/// (eager execution) with a `debug`-level log note.
///
/// # Example
///
/// ```rust,ignore
/// db.tx(move |conn| {
///     scoped_boxed(async move {
///         diesel::insert_into(users::table).values(&new_user).execute(conn).await?;
///         autumn_web::db::register_after_commit(|| async {
///             welcome_email_job.enqueue("user_id", user_id).await
///         }).await;
///         Ok(())
///     })
/// }).await?;
/// ```
pub async fn register_after_commit<F, Fut>(f: F)
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = crate::AutumnResult<()>> + Send + 'static,
{
    let mut f_opt = Some(f);
    AFTER_COMMIT_REGISTRY
        .try_with(|registry| {
            let Some(f) = f_opt.take() else {
                return;
            };
            // Counted until it runs, or until a rollback drops it.
            #[cfg(feature = "reporting")]
            let pending = crate::capsule::boundary::PendingAfterCommit::register();
            let boxed: CommitCallback = Box::new(move || {
                #[cfg(feature = "reporting")]
                pending.started();
                Box::pin(f())
            });
            registry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(boxed);
        })
        .ok();
    if let Some(f) = f_opt {
        tracing::debug!("register_after_commit: no active transaction; running callback eagerly");
        if let Err(e) = f().await {
            let failures_total = record_after_commit_failure();
            tracing::error!(
                autumn.after_commit.failures_total = failures_total,
                "register_after_commit eager callback failed: {e}"
            );
        }
    }
}

/// Trait to abstract the state requirement for the `Db` extractor.
/// This breaks the circular dependency between the database extractor
/// and the central `AppState`.
/// Process-wide handle to the real system clock, cloned by
/// [`DbState::clock`]'s default body and by the state-less checkout paths.
///
/// A fresh `Arc::new(SystemClock)` per DB extraction would heap-allocate for a
/// zero-sized type on every request; cloning one shared handle is a relaxed
/// refcount bump.
static DEFAULT_SYSTEM_CLOCK: std::sync::LazyLock<std::sync::Arc<dyn crate::time::ClockSource>> =
    std::sync::LazyLock::new(|| std::sync::Arc::new(crate::time::SystemClock));

pub trait DbState {
    /// Returns the database connection pool, if configured.
    fn pool(&self) -> Option<&Pool<RuntimeConnection>>;

    /// Returns the metrics collector, if configured.
    fn metrics(&self) -> Option<&crate::middleware::MetricsCollector> {
        None
    }

    /// Returns the read/replica connection pool, if configured.
    fn replica_pool(&self) -> Option<&Pool<RuntimeConnection>> {
        None
    }

    /// Returns the pool used for read-only work.
    ///
    /// Defaults to the replica role when present, otherwise the primary role.
    fn read_pool(&self) -> Option<&Pool<RuntimeConnection>> {
        self.replica_pool().or_else(|| self.pool())
    }

    /// Returns the configured shard set, when `[[database.shards]]`
    /// entries exist. Defaults to `None` so unsharded states need no
    /// changes.
    fn shards(&self) -> Option<&crate::sharding::ShardSet> {
        None
    }

    /// Returns the pool of the database role of boundary `name`.
    ///
    /// Defaults to the primary pool, so a state with no roles needs no
    /// changes. [`AppState`](crate::state::AppState) gives the pool of
    /// `[database.roles.<name>]`. See
    /// [`AppState::pool_for`](crate::state::AppState::pool_for).
    fn boundary_pool(&self, name: &str) -> Option<Pool<RuntimeConnection>> {
        let _ = name;
        self.pool().cloned()
    }

    /// Whether [`Self::boundary_pool`] gives role pools, not the primary
    /// pool. A role pool does not record failure-capture traffic.
    fn boundary_roles_configured(&self) -> bool {
        false
    }

    /// Returns any registered database connection checkout interceptors.
    fn db_interceptors(
        &self,
    ) -> Vec<std::sync::Arc<dyn crate::interceptor::DbConnectionInterceptor>> {
        Vec::new()
    }

    /// Why failure-capsule capture cannot record this app's database traffic,
    /// when its pool topology carries a gap (see
    /// [`DatabaseTopology::capture_gap`]). Defaults to `None`: the pools
    /// record, or capture is off entirely.
    #[cfg(feature = "reporting")]
    fn db_capture_gap(&self) -> Option<std::sync::Arc<str>> {
        None
    }
    /// Returns the global statement timeout, if configured.
    fn statement_timeout(&self) -> Option<std::time::Duration> {
        None
    }

    /// Returns the global `idle_in_transaction_session_timeout`, if
    /// configured (#3057).
    fn idle_in_transaction_timeout(&self) -> Option<std::time::Duration> {
        None
    }

    /// Returns the app's injected clock, used to time connection checkouts and
    /// individual statements.
    ///
    /// Defaults to the real [`crate::time::SystemClock`], which is exactly what
    /// this timing read was before the clock became injectable — so an existing
    /// `impl DbState` needs no change. [`crate::state::AppState`] overrides it
    /// with the clock the app was built with, which is what makes DB timings
    /// virtual (and reproducible) under a `#[sim_test]`.
    fn clock(&self) -> std::sync::Arc<dyn crate::time::ClockSource> {
        std::sync::Arc::clone(&DEFAULT_SYSTEM_CLOCK)
    }

    /// Returns the slow query threshold.
    fn slow_query_threshold(&self) -> std::time::Duration {
        std::time::Duration::from_millis(500)
    }

    /// The three durations that each checkout reads.
    ///
    /// `AppState` reads them with one lookup of the config. A state that
    /// overrides the methods above needs no override here.
    #[doc(hidden)]
    fn checkout_limits(&self) -> CheckoutLimits {
        CheckoutLimits {
            statement_timeout: self.statement_timeout(),
            idle_in_transaction_timeout: self.idle_in_transaction_timeout(),
            slow_query_threshold: self.slow_query_threshold(),
        }
    }
}

/// See [`DbState::checkout_limits`].
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckoutLimits {
    /// [`DbState::statement_timeout`].
    pub statement_timeout: Option<std::time::Duration>,
    /// [`DbState::idle_in_transaction_timeout`].
    pub idle_in_transaction_timeout: Option<std::time::Duration>,
    /// [`DbState::slow_query_threshold`].
    pub slow_query_threshold: std::time::Duration,
}

// ── SQL telemetry helpers ─────────────────────────────────────────────────────

/// Scrub a SQL string to remove literal parameter values.
///
/// Replaces values with `?` placeholders to prevent PII leakage in
/// slow-query logs while still surfacing the query shape for performance
/// analysis.
///
/// Rules:
/// - Single-quoted string literals `'...'` → `'?'`
/// - Unquoted integer/float literals → `?`
/// - Postgres `$N` positional parameters are left untouched
///
/// # Examples
///
/// ```
/// use autumn_web::db::scrub_sql;
///
/// assert_eq!(scrub_sql("SELECT * FROM users WHERE name = 'Alice'"),
///            "SELECT * FROM users WHERE name = '?'");
/// assert_eq!(scrub_sql("SELECT * FROM orders WHERE id = 42"),
///            "SELECT * FROM orders WHERE id = ?");
/// assert_eq!(scrub_sql("SELECT * FROM t WHERE x = $1"),
///            "SELECT * FROM t WHERE x = $1");
/// ```
/// Consumes the body of an E-string escape literal and its closing `'`.
///
/// Called after the opening `'` has already been consumed. Handles
/// `\'` backslash-escaped quotes so they do not prematurely close the string.
fn consume_estring_body(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    loop {
        match chars.next() {
            None => break,
            Some('\'') => {
                if chars.peek() == Some(&'\'') {
                    chars.next(); // consume the doubled quote
                } else {
                    break;
                }
            }
            Some('\\') => {
                chars.next(); // skip the character after the backslash
            }
            Some(_) => {}
        }
    }
}

/// Consumes the body of a dollar-quoted string and its closing `$tag$`.
///
/// Called after the opening `$tag$` delimiter has already been consumed.
/// Uses a simple sliding-window match — sufficient for valid SQL.
fn consume_dollar_quoted_body(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, tag: &str) {
    let closing: Vec<char> = format!("${tag}$").chars().collect();
    let clen = closing.len();
    let mut match_count = 0usize;
    for sc in chars.by_ref() {
        if sc == closing[match_count] {
            match_count += 1;
            if match_count == clen {
                break; // Found the closing delimiter.
            }
        } else {
            match_count = 0;
            // The current char may start a new partial match.
            if sc == closing[0] {
                match_count = 1;
            }
        }
    }
}

/// Returns true for every char that can legally precede a bare numeric
/// literal in SQL — whitespace, comparison, arithmetic, and structural chars.
#[inline]
const fn is_separator(c: char) -> bool {
    matches!(
        c,
        ' ' | '\t' | '\n'          // whitespace
        | '=' | '<' | '>'          // comparison
        | '!' | '+' | '-'          // arithmetic / negation (signed literals)
        | '*' | '/' | '%'          // arithmetic operators
        | '(' | ',' // structure
    )
}

#[must_use]
pub fn scrub_sql(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    // A digit only starts a literal after a separator, so identifiers like
    // `table1` keep their digits. Start of input counts as a separator.
    let mut prev_is_sep = true; // treat start-of-input as a separator boundary

    let mut chars = sql.chars().peekable();

    while let Some(c) = chars.next() {
        // ── E-string literal  E'...' / e'...'  (backslash-escape aware) ──
        // Checked before the single-quote handler so the `E` prefix is consumed.
        if (c == 'E' || c == 'e') && chars.peek() == Some(&'\'') {
            chars.next(); // consume the opening '
            out.push_str("'?'");
            prev_is_sep = false;
            consume_estring_body(&mut chars);
            continue;
        }

        // ── Single-quoted string literal ─────────────────────────────────
        if c == '\'' {
            out.push_str("'?'");
            prev_is_sep = false;
            loop {
                match chars.next() {
                    None => break,
                    Some('\'') => {
                        if chars.peek() == Some(&'\'') {
                            // `''` is an escaped quote, not the end of the string.
                            chars.next();
                        } else {
                            break;
                        }
                    }
                    Some(_) => {}
                }
            }
            continue;
        }

        // ── Dollar sign: positional parameter or dollar-quoted string ─────
        if c == '$' {
            let next_ch = chars.peek().copied();

            // Positional parameter $N — pass through verbatim.
            if next_ch.is_some_and(|nc| nc.is_ascii_digit()) {
                out.push('$');
                prev_is_sep = false;
                while chars.peek().is_some_and(char::is_ascii_digit) {
                    if let Some(d) = chars.next() {
                        out.push(d);
                    }
                }
                continue;
            }

            // Dollar-quoted string: $$ (anonymous) or $tag$ (tagged).
            let mut tag = String::new();
            let mut found_closing_dollar = false;

            if next_ch == Some('$') {
                chars.next();
                found_closing_dollar = true;
            } else if next_ch.is_some_and(|nc| nc.is_alphabetic() || nc == '_') {
                while let Some(&tc) = chars.peek() {
                    if tc == '$' {
                        chars.next(); // consume the closing `$` of the opening tag
                        found_closing_dollar = true;
                        break;
                    } else if tc.is_alphanumeric() || tc == '_' {
                        tag.push(tc);
                        chars.next();
                    } else {
                        break;
                    }
                }
            }

            if found_closing_dollar {
                out.push_str("'?'");
                prev_is_sep = false;
                consume_dollar_quoted_body(&mut chars, &tag);
            } else {
                out.push('$');
                out.push_str(&tag);
                prev_is_sep = false;
            }
            continue;
        }

        // ── Unquoted numeric literal ──────────────────────────────────────
        let is_leading_dot =
            c == '.' && prev_is_sep && chars.peek().is_some_and(char::is_ascii_digit);
        if (c.is_ascii_digit() && prev_is_sep) || is_leading_dot {
            out.push('?');
            if is_leading_dot {
                chars.next(); // consume the leading dot
            }
            while chars
                .peek()
                .is_some_and(|d| d.is_ascii_digit() || *d == '.' || *d == '_')
            {
                chars.next();
            }
            // Optional exponent: e/E [+/-] <digits>.
            if chars.peek().is_some_and(|e| *e == 'e' || *e == 'E') {
                chars.next(); // consume 'e'/'E'
                if chars.peek().is_some_and(|s| *s == '+' || *s == '-') {
                    chars.next(); // consume optional sign
                }
                while chars.peek().is_some_and(char::is_ascii_digit) {
                    chars.next();
                }
            }
            prev_is_sep = false;
            continue;
        }

        // ── Regular character ─────────────────────────────────────────────
        out.push(c);
        prev_is_sep = is_separator(c);
    }

    out
}

/// Instrument a database query: time it, log slow queries with a scrubbed SQL
/// fingerprint, record metrics, and map Postgres `57014` (statement timeout)
/// to [`AutumnError::query_timeout`].
///
/// Times the query on the **real** system clock. Prefer
/// [`run_instrumented_with_clock`] where an injected clock is reachable, so the
/// recorded latency follows virtual time under a
/// [`#[sim_test]`](crate::sim_test).
///
/// # Parameters
/// - `sql`: The raw SQL string for slow-query fingerprinting (scrubbed before logging).
/// - `route_key`: Label string used for metrics, e.g. `"GET /users"`.
/// - `slow_threshold`: Queries taking longer than this emit a `WARN` log.
/// - `metrics`: The [`crate::middleware::MetricsCollector`] to record into.
/// - `query`: The async closure that actually executes the query.
///
/// # Returns
/// The result of `query()`, with Postgres `57014` mapped to
/// [`AutumnError::query_timeout`].
///
/// # Errors
/// Returns [`AutumnError`] from the underlying query, or [`AutumnError::query_timeout`]
/// when Postgres cancels the statement due to `statement_timeout`.
pub async fn run_instrumented<F, Fut, T>(
    sql: &str,
    route_key: &str,
    slow_threshold: std::time::Duration,
    metrics: &crate::middleware::metrics::MetricsCollector,
    query: F,
) -> Result<T, AutumnError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<T, diesel::result::Error>>,
{
    // No state here, so the ambient clock (issue #2967): a running `Sim`
    // controls it.
    run_instrumented_with_clock(
        &crate::time::AmbientClock,
        sql,
        route_key,
        slow_threshold,
        metrics,
        query,
    )
    .await
}

/// [`run_instrumented`], timing the query on an injected clock.
///
/// The determinism-seam twin (#1797): pass `state.clock()` and the recorded
/// latency follows virtual time under a [`#[sim_test]`](crate::sim_test)
/// instead of the real machine clock.
///
/// ```rust,ignore
/// let rows = autumn_web::db::run_instrumented_with_clock(
///     state.clock(),
///     "SELECT …",
///     "GET /users",
///     slow_threshold,
///     state.metrics(),
///     || users::table.load(&mut conn),
/// )
/// .await?;
/// ```
///
/// # Parameters
///
/// As [`run_instrumented`], plus `clock`: the source both timing readings are
/// taken from. Borrowed rather than owned so
/// [`AppState::clock`](crate::state::AppState::clock) — which hands out a
/// `&dyn ClockSource` — is directly usable; no `Arc` handle is needed.
///
/// # Errors
///
/// As [`run_instrumented`].
pub async fn run_instrumented_with_clock<F, Fut, T>(
    clock: &dyn crate::time::ClockSource,
    sql: &str,
    route_key: &str,
    slow_threshold: std::time::Duration,
    metrics: &crate::middleware::metrics::MetricsCollector,
    query: F,
) -> Result<T, AutumnError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<T, diesel::result::Error>>,
{
    let start = clock.monotonic();
    let result = query().await;
    let elapsed = clock.monotonic().saturating_duration_since(start);
    let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);

    // Recorded for failed queries too.
    let verb = sql.split_whitespace().next().unwrap_or("?");
    // Formatted on the stack, not into a `String` per query. Kept to one
    // statement: `fmt::Arguments` is `!Send` and must not live across an `.await`.
    metrics.record_db_query_fmt(format_args!("{route_key} {verb}"), elapsed_ms);
    // Not recorded into the Server-Timing accumulator: the `RequestQueryTimer`
    // installed at `Db::checkout` already times every statement, including this one.

    if elapsed >= slow_threshold {
        let fingerprint = scrub_sql(sql);
        tracing::warn!(
            route = %route_key,
            sql = %fingerprint,
            duration_ms = elapsed_ms,
            "slow database query"
        );
    }

    // Postgres 57014 becomes `query_timeout`.
    result.map_err(|db_err| {
        if is_query_canceled(&db_err) {
            tracing::warn!(
                route = %route_key,
                duration_ms = elapsed_ms,
                "database query cancelled: statement_timeout exceeded"
            );
            AutumnError::query_timeout(format!(
                "Database query timed out after {elapsed_ms}ms (statement_timeout exceeded)"
            ))
        } else {
            AutumnError::from(db_err)
        }
    })
}

/// The SQLSTATE of the database error in `error`'s chain. `SQLite` has none.
pub(crate) fn database_sqlstate(error: &AutumnError) -> Option<diesel::result::SqlState> {
    match error.downcast_chain_ref::<diesel::result::Error>()? {
        diesel::result::Error::DatabaseError(_, info) => info.sqlstate(),
        _ => None,
    }
}

/// Whether a healthy Postgres raises `state` because of the values of a row.
///
/// The classes are data errors (22, for example a value too long for its
/// column, or a NUL), constraint violations (23) and program limits (54, for
/// example a unique key too long for its index).
pub(crate) fn is_row_sqlstate(state: diesel::result::SqlState) -> bool {
    matches!(state.class().as_str(), "22" | "23" | "54")
}

/// Walk `err`'s source chain looking for a `tokio_postgres` SQLSTATE matching
/// `predicate`, downcasting each link to [`tokio_postgres::Error`] and
/// [`tokio_postgres::error::DbError`] in turn. Shared by [`is_query_canceled`]
/// and [`is_retryable_txn_error`] — both need the same downcast-through-the-
/// chain strategy, only with a different SQLSTATE to look for.
#[cfg(feature = "postgres")]
pub(crate) fn source_chain_has_sqlstate(
    err: &(dyn std::error::Error + 'static),
    predicate: impl Fn(&tokio_postgres::error::SqlState) -> bool,
) -> bool {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(err);
    while let Some(e) = source {
        if e.downcast_ref::<tokio_postgres::Error>()
            .and_then(tokio_postgres::Error::code)
            .is_some_and(&predicate)
        {
            return true;
        }
        if e.downcast_ref::<tokio_postgres::error::DbError>()
            .is_some_and(|db_err| predicate(db_err.code()))
        {
            return true;
        }
        source = e.source();
    }
    false
}

/// Check whether a Diesel error wraps a Postgres `57014` `query_canceled` error.
///
/// Reads the SQLSTATE, not the message text. See
/// [`crate::error::error_chain_is_query_canceled`].
fn is_query_canceled(err: &diesel::result::Error) -> bool {
    crate::error::error_chain_is_query_canceled(err)
}

/// Error type for pool creation failures.
///
/// Returned by [`create_pool`] (and the other topology builders) when a pool
/// cannot be constructed. Historically this was a bare alias for deadpool's
/// `BuildError`; it now also carries the boot-time refusal emitted when the
/// configured backend is not the one this build serves — a `SQLite` target in a
/// default build, or a Postgres target under `--features sqlite` (issue #1614)
/// — so callers fail fast at pool construction with an actionable message
/// instead of at the first query. The [`Build`](PoolError::Build) variant delegates its `Display` to the
/// underlying `BuildError`, so the Postgres path's error text is unchanged.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PoolError {
    /// The underlying deadpool builder failed (e.g., timeouts configured
    /// without a runtime, or an invalid max-size configuration).
    #[error(transparent)]
    Build(#[from] diesel_async::pooled_connection::deadpool::BuildError),

    /// A recognized backend that this build does not serve was configured. The
    /// message names the feature that serves it. See
    /// [`DatabaseBackend`](crate::config::DatabaseBackend).
    #[error("{0}")]
    UnsupportedBackend(String),

    /// A `[database.roles.<name>]` entry has no usable URL.
    #[error("database.roles.{name}: {message}")]
    Role {
        /// The role name.
        name: String,
        /// Why the URL is not usable.
        message: String,
    },
}

/// Primary plus optional read-replica database pools.
#[derive(Clone)]
pub struct DatabaseTopology {
    primary: Pool<RuntimeConnection>,
    replica: Option<Pool<RuntimeConnection>>,
    /// Connection URL to target with startup migrations, when the provider
    /// resolved one at runtime that the static config doesn't carry (e.g. the
    /// managed-Postgres provider whose socket URL is only known after boot).
    /// Scoping it to the topology keeps it per-app instead of a process global.
    migration_url: Option<String>,
    /// Why failure-capsule capture cannot record this topology's traffic, when
    /// the pool factory had to step aside (a TLS-required URL, a custom
    /// provider). Scoped to the topology for the same reason as
    /// `migration_url`: two apps in one process can disagree, and one app's
    /// gap must never mark the other app's capsules truncated.
    #[cfg(feature = "reporting")]
    capture_gap: Option<String>,
}

impl DatabaseTopology {
    /// Build a topology from explicit primary and optional replica pools.
    ///
    /// This is useful for custom [`DatabasePoolProvider`] implementations that
    /// need to create or decorate both roles themselves.
    #[must_use]
    pub const fn from_pools(
        primary: Pool<RuntimeConnection>,
        replica: Option<Pool<RuntimeConnection>>,
    ) -> Self {
        Self {
            primary,
            replica,
            migration_url: None,
            #[cfg(feature = "reporting")]
            capture_gap: None,
        }
    }

    /// Build a topology from a primary pool only.
    #[must_use]
    pub const fn primary_only(primary: Pool<RuntimeConnection>) -> Self {
        Self {
            primary,
            replica: None,
            migration_url: None,
            #[cfg(feature = "reporting")]
            capture_gap: None,
        }
    }

    /// Attach a runtime-resolved migration URL (see [`Self::migration_url`]).
    ///
    /// Providers whose primary URL isn't present in the static config — such as
    /// the managed-Postgres provider — call this so startup migrations target
    /// the pool that was actually built, without publishing the URL to a
    /// process-global shared across every app instance.
    #[must_use]
    pub fn with_migration_url(mut self, url: Option<String>) -> Self {
        self.migration_url = url;
        self
    }

    /// The runtime-resolved migration URL, if the provider supplied one.
    #[must_use]
    pub fn migration_url(&self) -> Option<&str> {
        self.migration_url.as_deref()
    }

    /// Record why failure-capsule capture cannot record this topology's
    /// traffic (see [`Self::capture_gap`]).
    #[cfg(feature = "reporting")]
    #[must_use]
    pub fn with_capture_gap(mut self, reason: Option<String>) -> Self {
        self.capture_gap = reason;
        self
    }

    /// Why failure-capsule capture cannot record this topology's traffic, or
    /// `None` when it can (or capture is off).
    ///
    /// Carried on the topology — not in process state — so two apps in one
    /// process each note their own gap on their own capsules.
    #[cfg(feature = "reporting")]
    #[must_use]
    pub fn capture_gap(&self) -> Option<&str> {
        self.capture_gap.as_deref()
    }

    /// Primary/write role pool.
    #[must_use]
    pub const fn primary(&self) -> &Pool<RuntimeConnection> {
        &self.primary
    }

    /// Optional read/replica role pool.
    #[must_use]
    pub const fn replica(&self) -> Option<&Pool<RuntimeConnection>> {
        self.replica.as_ref()
    }

    /// Pool used for read-only work.
    #[must_use]
    pub fn read(&self) -> &Pool<RuntimeConnection> {
        self.replica.as_ref().unwrap_or(&self.primary)
    }
}

/// Whether continuous `SQLite` replication (#1628) is active in this process.
///
/// Process-global on purpose. The per-connection pragma batch below is installed
/// by a `custom_setup` callback that has no access to `AutumnConfig`, and
/// replication is inherently a single-process, single-database concern — #1614's
/// `SQLite` tier is single-host and single-writer, and continuous replication
/// *depends* on exactly one component being allowed to checkpoint.
static SQLITE_REPLICATION_ACTIVE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub(crate) use crate::config::SqliteTuning;

/// How a pooled `SQLite` connection may write, which picks its pragmas.
#[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SqliteAccess {
    /// A read-only target: no writing pragmas.
    ReadOnly,
    /// A writable target under continuous replication: only the replicator
    /// checkpoints.
    Replicated,
    /// A writable target without replication.
    ReadWrite,
}

impl SqliteAccess {
    /// The access of a writable target, by whether replication is on.
    #[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
    pub(crate) const fn writable(replicating: bool) -> Self {
        if replicating {
            Self::Replicated
        } else {
            Self::ReadWrite
        }
    }
}

/// The per-connection pragma batch a pooled `SQLite` connection is set up with.
///
/// Pure over its inputs so the decision is unit-testable without a pool, a
/// database, or the process-global replication latch.
///
/// * A **read-only** target gets the non-writing pragmas only: `journal_mode =
///   WAL` and `synchronous` both write, and would fail connection setup with
///   "attempt to write a readonly database", taking the whole pool 503.
/// * When **replication is active** (#1628), `wal_autocheckpoint = 0` is added so
///   the replicator is the only component that ever checkpoints. An
///   auto-checkpoint rewrites the main database file, which would tear a base
///   snapshot mid-copy, and restarts the WAL under a new salt, which would force
///   an expensive fresh generation every 1000 pages.
/// * The `busy_timeout` pragma is applied unconditionally, but it does **not**
///   cover `cache=shared` table-lock conflicts: those return `SQLITE_LOCKED`
///   without invoking the busy handler at all (the pool does not wire
///   `sqlite3_unlock_notify`), so the pragma is inert for that one lock class —
///   harmless, not harmful (issue #2881).
/// * A non-zero [`SqliteTuning`] value adds `mmap_size` or `cache_size` at the
///   end, in every variant. Neither writes to the file.
#[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
pub(crate) fn sqlite_connection_pragmas(access: SqliteAccess, tuning: SqliteTuning) -> String {
    use std::fmt::Write as _;

    let base = match access {
        SqliteAccess::ReadOnly => {
            "PRAGMA busy_timeout = 5000; \
         PRAGMA foreign_keys = ON;"
        }
        SqliteAccess::Replicated => {
            "PRAGMA busy_timeout = 5000; \
         PRAGMA journal_mode = WAL; \
         PRAGMA wal_autocheckpoint = 0; \
         PRAGMA synchronous = NORMAL; \
         PRAGMA foreign_keys = ON;"
        }
        SqliteAccess::ReadWrite => {
            "PRAGMA busy_timeout = 5000; \
         PRAGMA journal_mode = WAL; \
         PRAGMA synchronous = NORMAL; \
         PRAGMA foreign_keys = ON;"
        }
    };
    let mut pragmas = String::from(base);
    // Writing to a `String` cannot fail. Config validation refuses values
    // that SQLite cannot read. A config built in code skips it, so clamp:
    // SQLite sets `cache_size` to 0 when its value overflows.
    if tuning.mmap_size > 0 {
        let mmap_size = tuning.mmap_size.min(i64::MAX.unsigned_abs());
        let _ = write!(pragmas, " PRAGMA mmap_size = {mmap_size};");
    }
    if tuning.cache_size_kib > 0 {
        let kib = tuning
            .cache_size_kib
            .min(u64::from(i32::MAX.unsigned_abs()));
        // A negative value is a size in KiB, not a page count.
        let _ = write!(pragmas, " PRAGMA cache_size = -{kib};");
    }
    pragmas
}

/// Declare that continuous replication is active in this process.
///
/// Once set, every `SQLite` connection this process's pools create is given
/// `PRAGMA wal_autocheckpoint = 0`, so `SQLite` never restarts the write-ahead
/// log on its own. That matters twice over: an auto-checkpoint rewrites the
/// **main database file**, which would tear a base snapshot the replicator is
/// copying, and it restarts the WAL, which would force an expensive fresh
/// generation every 1000 pages. The replicator checkpoints deliberately
/// instead, and only once everything in the WAL is already offsite.
///
/// **Latch-only, and read per connection.** It can be turned on but never off,
/// because the pragma is installed by a `custom_setup` callback that runs each
/// time deadpool *creates* a connection — lazily, and again after a recycle —
/// for the whole life of the process. A second app booted in the same process
/// (the workspace's own consolidated test binary is exactly that) must not be
/// able to clear the flag out from under a replicating app's pool and let its
/// connections auto-checkpoint behind the replicator's back.
pub(crate) fn set_sqlite_replication_active() {
    SQLITE_REPLICATION_ACTIVE.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether [`set_sqlite_replication_active`] has been called in this process.
#[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
pub(crate) fn sqlite_replication_active() -> bool {
    SQLITE_REPLICATION_ACTIVE.load(std::sync::atomic::Ordering::Relaxed)
}

/// Build the manager config for a Postgres pool.
///
/// Uses [`RecyclingMethod::Fast`]. Deadpool's default `Verified` method sends
/// a `SELECT 1` on every checkout to prove the connection is alive.
/// [`session_timeout::idle_check_hook`] proves it only for a connection that
/// was idle, so a busy pool pays no round trip per checkout (issue #2485).
///
/// Also plugs in a TLS setup callback when the URL asks for TLS: diesel-async's
/// default establish path hardcodes `NoTls`, which cannot satisfy
/// `sslmode=require`. `sslmode` absent/`disable`/`prefer` keeps the default
/// (`NoTls`) path, so existing configurations behave exactly as before. See
/// [`tls`] for the full posture table.
#[cfg(not(feature = "sqlite"))]
fn pg_manager_config(
    url: &str,
) -> diesel_async::pooled_connection::ManagerConfig<AsyncPgConnection> {
    let mut config = diesel_async::pooled_connection::ManagerConfig::<AsyncPgConnection>::default();
    config.recycling_method = RecyclingMethod::Fast;
    let posture = tls::TlsPosture::from_database_url(url);
    if posture != tls::TlsPosture::Off {
        config.custom_setup = tls::setup_callback(posture);
    }
    config
}

fn build_pool(
    url: &str,
    pool_size: usize,
    connect_timeout_secs: u64,
    tuning: SqliteTuning,
) -> Result<Pool<RuntimeConnection>, PoolError> {
    #[cfg(feature = "ledger-capture")]
    crate::ledger_capture::install();
    // Under `sqlite`, `RuntimeConnection` is a SQLite connection (#1614). This block
    // is then the whole body, so it is the tail expression.
    #[cfg(feature = "sqlite")]
    {
        build_sqlite_pool(url, pool_size, connect_timeout_secs, tuning)
    }

    // The pool below is Postgres-only, so refuse a SQLite target at boot rather
    // than fail on the first query.
    #[cfg(not(feature = "sqlite"))]
    if crate::config::DatabaseBackend::detect(url) == Some(crate::config::DatabaseBackend::Sqlite) {
        return Err(PoolError::UnsupportedBackend(format!(
            "SQLite is a recognized database backend but its runtime pool is only available in \
             a build of autumn-web compiled with `--features sqlite`; this is a default \
             (Postgres) build (target: {target:?})",
            target = crate::db_url::redact_target(url)
        )));
    }

    #[cfg(not(feature = "sqlite"))]
    {
        warn_if_sqlite_tuning_on_postgres(tuning);
        let _ = crate::lock::pooler::warn_if_pooled(url);
        let timeout = Duration::from_secs(connect_timeout_secs);
        let config = pg_manager_config(url);
        let manager =
            AsyncDieselConnectionManager::<AsyncPgConnection>::new_with_config(url, config);
        Ok(Pool::builder(manager)
            .max_size(pool_size.max(1))
            .wait_timeout(Some(timeout))
            .create_timeout(Some(timeout))
            .post_recycle(session_timeout::idle_check_hook(timeout))
            .runtime(deadpool::Runtime::Tokio1)
            .build()?)
    }
}

/// Log a warning when a Postgres pool gets `SQLite` read tuning: Postgres has
/// no such pragmas, so the pool ignores it. Returns `true` when it warns.
#[cfg(not(feature = "sqlite"))]
fn warn_if_sqlite_tuning_on_postgres(tuning: SqliteTuning) -> bool {
    if tuning == SqliteTuning::OFF {
        return false;
    }
    tracing::warn!(
        mmap_size = tuning.mmap_size,
        cache_size_kib = tuning.cache_size_kib,
        "database.mmap_size and database.cache_size_kib apply only to SQLite; \
         this Postgres pool ignores them"
    );
    true
}

/// Normalize a configured `SQLite` target into the filename token diesel's
/// `SqliteConnection` understands.
///
/// diesel's `SQLite` backend passes the string straight to `sqlite3_open`, which
/// understands a filesystem path, a `file:` URI, or the special `:memory:`
/// token — but **not** a `sqlite:` URL scheme. Strip the recognized `SQLite` URL
/// spellings down to that: `sqlite::memory:`, `sqlite://:memory:`, and an empty
/// `sqlite://` all become an in-memory database; `sqlite:///path` /
/// `sqlite://path` / `sqlite:path` reduce to their path; a `file:` URI passes
/// through unchanged.
///
/// A bare path passes through this function unchanged too, but no configured
/// target reaches it that way: [`build_sqlite_pool`] refuses anything
/// [`DatabaseBackend::detect`](crate::config::DatabaseBackend::detect) does not
/// classify as `SQLite`, and a bare path is deliberately unclassified. The two
/// scheme-less in-memory spellings (`:memory:` and the empty string) are the
/// exception the pool admits explicitly.
#[cfg(feature = "sqlite")]
fn normalize_sqlite_target(url: &str) -> String {
    if url.starts_with("file:") {
        return url.to_owned();
    }
    let rest = url
        .strip_prefix("sqlite://")
        .or_else(|| url.strip_prefix("sqlite:"))
        .unwrap_or(url);
    if rest.is_empty() || rest == ":memory:" {
        return String::from(":memory:");
    }
    rest.to_owned()
}

/// Whether a normalized `SQLite` target names a **private** in-memory database
/// (each such connection is its own private database, so the pool must be
/// single-slot to stay consistent — see [`build_sqlite_pool`]).
///
/// Covers every in-memory spelling `SQLite` accepts through this pool: the bare
/// `:memory:` token, the `file:` URI form `file::memory:` (with or without a
/// query string — addresses Codex P1: the multi-slot default would otherwise
/// hand out connections that each see a different, empty in-memory database),
/// and any `file:` URI that asks for `mode=memory`.
///
/// A **shared-cache** in-memory database (`cache=shared`) is the deliberate
/// exception: it IS shareable across the pool's connections within one process,
/// so it must NOT be forced single-slot and returns `false` here.
#[cfg(feature = "sqlite")]
fn sqlite_target_is_memory(target: &str) -> bool {
    if sqlite_target_is_shared_cache(target) {
        return false;
    }
    target == ":memory:"
        || target == "file::memory:"
        || target.starts_with("file::memory:?")
        || target.contains("mode=memory")
}

/// Whether a `SQLite` database URL (any accepted spelling) resolves to **any**
/// in-memory target — the private spellings (`sqlite::memory:` / `:memory:` /
/// `file::memory:`) AND the shared-cache in-memory form
/// (`file::memory:?cache=shared`, `file:app?mode=memory&cache=shared`).
///
/// This is deliberately broader than [`sqlite_target_is_memory`] (the pool
/// *sizing* predicate): it does NOT exempt `cache=shared`. It is the predicate
/// the startup-migration reject uses, because **no** in-memory target — private
/// or shared-cache — can retain a registered migration for the runtime pool. The
/// migration runs on a transient synchronous connection; `SQLite` destroys a
/// shared in-memory database the moment its *last* connection closes, and the
/// runtime deadpool is created lazily (it may not have checked out a connection
/// yet), so the pool's first checkout opens a fresh, empty in-memory database and
/// every DB-backed request then 500s with "no such table". Only a **file-backed**
/// database survives the migration connection closing, so that is the sole
/// supported remedy.
///
/// Pool *sizing* deliberately keeps using [`sqlite_target_is_memory`] instead:
/// a shared-cache in-memory database IS shareable across the pool's connections
/// within one live process, so it must NOT be forced single-slot. The two
/// predicates answer different questions ("share across the pool?" vs. "survive
/// the migration connection closing?") and must not be conflated.
#[cfg(feature = "sqlite")]
pub(crate) fn sqlite_target_is_any_in_memory(url: &str) -> bool {
    let target = normalize_sqlite_target(url);
    target == ":memory:"
        || target == "file::memory:"
        || target.starts_with("file::memory:?")
        || target.contains("mode=memory")
}

/// Whether a normalized `SQLite` target names a **read-only** database via its
/// URI query string (`mode=ro`, or `immutable=1`/`immutable=true`).
///
/// A read-only target rejects any write, so the per-connection setup batch must
/// skip the write-affecting pragmas (`journal_mode = WAL`) that would otherwise
/// fail with "attempt to write a readonly database" and take the whole pool 503
/// (see [`build_sqlite_pool`]). The query string is parsed key-by-key
/// (case-insensitive keys and values) rather than substring-matched, so an
/// unrelated value that merely contains `ro` never trips it.
///
/// A plain file path, an in-memory target (`mode=memory`, which is not
/// read-only), and a `cache=shared` target all return `false`.
#[cfg(feature = "sqlite")]
fn sqlite_target_is_read_only(target: &str) -> bool {
    let Some((_, query)) = target.split_once('?') else {
        return false;
    };
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let (key, value) = (key.trim(), value.trim());
        if key.eq_ignore_ascii_case("mode") && value.eq_ignore_ascii_case("ro") {
            return true;
        }
        if key.eq_ignore_ascii_case("immutable")
            && (value == "1" || value.eq_ignore_ascii_case("true"))
        {
            return true;
        }
    }
    false
}

/// Whether a normalized `SQLite` target enables **shared-cache mode**
/// (`cache=shared` in the URI query string).
///
/// Shared cache multiplexes several connections over one in-memory (or file)
/// database inside the process, but its table-lock protocol makes concurrent
/// deferred read→write transactions deadlock permanently: the deferred lock
/// upgrade fails with `SQLITE_LOCKED` / `SQLITE_BUSY_SNAPSHOT`, which bypasses
/// the busy-timeout handler, so no amount of retrying unblocks it (issue
/// #2885). `SQLite`'s own docs call shared-cache mode "obsolete" and
/// "discouraged", recommending WAL mode instead — and WAL does **not** fix this
/// deadlock class (the table-lock protocol is orthogonal to the journal mode).
///
/// [`Db::tx_immediate`] only stops the participating writers from all reading
/// before their upgrade attempts — the first `BEGIN IMMEDIATE` takes the write
/// transaction up front. It is not a completion guarantee (a concurrent
/// reader's table lock can still fail that writer's write with
/// `SQLITE_LOCKED_SHAREDCACHE`), and it does **not** make the other writers
/// wait: under shared cache their `BEGIN IMMEDIATE` fails immediately,
/// since `SQLite` never invokes the busy handler for `SQLITE_LOCKED` (this pool
/// does not wire `sqlite3_unlock_notify`). Concurrent shared-cache writers
/// must therefore still be serialized, or retried with backoff (each attempt
/// through `tx_immediate`) by the application; the real fix is a WAL-mode file
/// database, where `tx_immediate` does queue on the busy timeout.
///
/// Autumn keeps supporting shared cache (the test suite uses it deliberately —
/// see [`crate::test_urls`]), so this is a warning, not a refusal.
/// [`build_sqlite_pool`] logs a loud boot warning when it sees this so the
/// deadlock mode is never a surprise.
///
/// The same bypass means the unconditional `PRAGMA busy_timeout = 5000` from
/// [`sqlite_connection_pragmas`] does **not** bound shared-cache lock waits,
/// so the `statement_timeout` rejection message is scoped by this predicate
/// (issue #2881).
///
/// Only an exact `cache=shared` query pair counts; a path or another
/// parameter merely containing that text does not.
#[cfg(feature = "sqlite")]
pub(crate) fn sqlite_target_is_shared_cache(target: &str) -> bool {
    sqlite_uri_has_query_pair(target, "cache", "shared")
}

/// Whether `target` is a `SQLite` URI filename whose effective `key` query
/// parameter is exactly `value`, read the way `SQLite` reads it: only a `file:`
/// URI has query parameters (a plain path containing `?` is just a filename),
/// the `#fragment` is ignored, names and values are percent-decoded before the
/// case-sensitive comparison, and a repeated parameter takes its last value.
/// A `%00` ends the name or value it is in. `target` may be a raw configured
/// URL (`sqlite:file:...`) or an already normalized one.
#[cfg(feature = "sqlite")]
fn sqlite_uri_has_query_pair(target: &str, key: &str, value: &str) -> bool {
    let target = normalize_sqlite_target(target);
    if !target.starts_with("file:") {
        return false;
    }
    let without_fragment = target
        .split_once('#')
        .map_or(target.as_str(), |(head, _)| head);
    let Some((_, query)) = without_fragment.split_once('?') else {
        return false;
    };
    query
        .split('&')
        .map(|pair| pair.split_once('=').unwrap_or((pair, "")))
        .rfind(|(k, _)| percent_decode(k) == key.as_bytes())
        .is_some_and(|(_, v)| percent_decode(v) == value.as_bytes())
}

/// Decode `%XX` escapes the way `SQLite`'s URI parser does; a `%` not followed
/// by two hex digits is kept literally. A decoded NUL (`%00`) stops the
/// decoding. `SQLite` drops the rest of that name or value (issue #3032).
#[cfg(feature = "sqlite")]
fn percent_decode(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let (Some(hi), Some(lo)) = (
                bytes.get(i + 1).and_then(|b| (*b as char).to_digit(16)),
                bytes.get(i + 2).and_then(|b| (*b as char).to_digit(16)),
            )
        {
            if hi == 0 && lo == 0 {
                break;
            }
            // Two hex digits always fit in a byte.
            out.push(u8::try_from(hi * 16 + lo).unwrap_or(b'%'));
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

/// Build a deadpool pool over `SyncConnectionWrapper<SqliteConnection>` for a
/// `SQLite` target (issue #1614, PR2).
///
/// `SyncConnectionWrapper` runs synchronous diesel `SqliteConnection` calls on
/// Tokio's blocking pool, so this integrates with the async runtime like the
/// Postgres path. Pool sizing is deliberately conservative: `SQLite` is
/// single-writer, so a large pool only multiplies `SQLITE_BUSY` contention, and
/// an in-memory database is **private per connection** — a multi-slot pool over
/// `:memory:` would hand out connections that each see a different, empty
/// database (so migrations applied on one would be invisible on another).
/// In-memory targets are therefore forced to a single slot; file targets
/// respect the configured size (still small by convention).
#[cfg(feature = "sqlite")]
fn build_sqlite_pool(
    url: &str,
    pool_size: usize,
    connect_timeout_secs: u64,
    tuning: SqliteTuning,
) -> Result<Pool<RuntimeConnection>, PoolError> {
    build_sqlite_pool_with(
        url,
        pool_size,
        connect_timeout_secs,
        SqliteCheckpointOwner::ProcessLatch,
        tuning,
    )
}

/// Who checkpoints the WAL of a `SQLite` pool's database.
#[cfg(feature = "sqlite")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SqliteCheckpointOwner {
    /// Follow [`sqlite_replication_active`], read as each connection is
    /// created: the control database, which the process replicator owns.
    ProcessLatch,
    /// A fleet database (ADR 0019): `true` when a fleet replicator owns its
    /// checkpoints, `false` when `SQLite` auto-checkpoints. Never the process
    /// latch — a fleet database the control replicator does not ship must
    /// not lose auto-checkpointing, or its `-wal` grows without bound.
    Fleet(bool),
}

#[cfg(feature = "sqlite")]
impl SqliteCheckpointOwner {
    fn replicating(self) -> bool {
        match self {
            Self::ProcessLatch => sqlite_replication_active(),
            Self::Fleet(replicating) => replicating,
        }
    }
}

/// [`build_sqlite_pool`] with an explicit [`SqliteCheckpointOwner`].
#[cfg(feature = "sqlite")]
pub(crate) fn build_sqlite_pool_with(
    url: &str,
    pool_size: usize,
    connect_timeout_secs: u64,
    checkpoint_owner: SqliteCheckpointOwner,
    tuning: SqliteTuning,
) -> Result<Pool<RuntimeConnection>, PoolError> {
    // A fleet database builds its pool here, not through `build_pool`.
    #[cfg(feature = "ledger-capture")]
    crate::ledger_capture::install();
    // Under `sqlite` the URL must name a SQLite target: everything below treats it as a
    // filename, so a Postgres URL, another backend's URL, a scheme typo or a bare path
    // would open a junk file. `DatabaseConfig::validate` rejects these at boot, but
    // `create_pool` is public and can be handed an unvalidated config.
    //
    // The bare in-memory spellings ("" and ":memory:") carry no scheme, so `detect`
    // does not classify them; they are admitted explicitly.
    match crate::config::DatabaseBackend::detect(url) {
        _ if crate::db_url::is_bare_in_memory_sqlite(url) => {}
        Some(crate::config::DatabaseBackend::Sqlite) => {}
        Some(crate::config::DatabaseBackend::Postgres) => {
            return Err(PoolError::UnsupportedBackend(format!(
                "this build of autumn-web targets SQLite (compiled with `--features sqlite`) but \
                 the configured database URL is a Postgres target; configure a `sqlite:` URL \
                 instead (target: {target:?})",
                target = crate::db_url::redact_target(url)
            )));
        }
        None => {
            return Err(PoolError::UnsupportedBackend(format!(
                "this build of autumn-web targets SQLite (compiled with `--features sqlite`) but \
                 the configured database URL names no recognized database backend; configure a \
                 SQLite target spelled `sqlite:<path>`, `sqlite://<path>`, or `file:<path>` — a \
                 bare filesystem path is not accepted (target: {target:?})",
                target = crate::db_url::redact_target(url)
            )));
        }
    }

    let timeout = Duration::from_secs(connect_timeout_secs);
    let target = normalize_sqlite_target(url);
    // Shared-cache mode turns concurrent deferred read->write transactions into a
    // permanent deadlock: the lock upgrade returns SQLITE_LOCKED, bypassing the busy
    // handler, and WAL does not help (#2885). A warning, not a refusal: tests use
    // shared-cache in-memory targets on purpose.
    if sqlite_target_is_shared_cache(&target) {
        tracing::warn!(
            target = %crate::db_url::redact_target(url),
            "SQLite shared-cache mode (`cache=shared`) is enabled on this pool. \
             Concurrent deferred read→write transactions can deadlock permanently \
             under shared cache: the lock upgrade fails with SQLITE_LOCKED / \
             SQLITE_BUSY_SNAPSHOT, which bypasses the busy-timeout handler, and \
             WAL mode does not fix this deadlock class (issue #2885). An up-front \
             BEGIN IMMEDIATE (Db::tx_immediate) stops writers from all reading \
             before they upgrade, but it guarantees no winner: other writers, and \
             a writer blocked by a concurrent reader's table lock, still get \
             SQLITE_LOCKED without consulting the busy timeout, so they fail fast \
             rather than queue. Prefer a WAL-mode file database; if shared \
             cache is required, serialize writers or retry each one through \
             Db::tx_immediate with backoff. SQLite itself discourages \
             shared-cache mode: https://www.sqlite.org/sharedcache.html"
        );
    }
    let max_size = if sqlite_target_is_memory(&target) {
        1
    } else {
        pool_size.max(1)
    };
    // Every new connection gets the pragmas in `custom_setup`. SQLite defaults to
    // `foreign_keys` OFF (constraints silently ignored) and a busy handler that fails
    // at once on a held writer lock (overlapping writes become 5xx). `busy_timeout` is
    // set first so the statements after it wait on the lock instead of failing.
    //
    // A read-only target (`mode=ro`, `immutable`) skips `journal_mode = WAL`, which
    // writes the file header and `-wal`/`-shm` sidecars and would fail every connection.
    let mut config = diesel_async::pooled_connection::ManagerConfig::<RuntimeConnection>::default();
    config.custom_setup = Box::new(move |url: &str| {
        let url = url.to_owned();
        // The setup runs synchronously on a blocking thread. At `create_timeout`,
        // deadpool drops only the `JoinHandle` and the setup finishes on its thread.
        // This prevents two failures:
        //
        // - An async setup holds a diesel-async `CancelWrapper` for the query in
        //   flight. When deadpool drops it, its `Drop` calls `block_in_place`,
        //   which panics on a current-thread runtime.
        // - A setup in `tokio::spawn` needs the runtime thread to poll it. When
        //   a startup hook runs under `Handle::block_on` on a helper thread (as
        //   `TestApp` does) and the runtime thread waits for it, it never runs.
        //
        // A blocking thread needs neither the scheduler nor a tokio timer.
        //
        // Ungated: on a sim runtime whose thread waits for a startup hook the gate
        // never opens, so each connection would wait 2 s. The setup touches no sim state.
        let setup = crate::time::spawn_blocking_ungated(move || {
            sqlite_connection_setup(&url, checkpoint_owner, tuning)
        });
        async move {
            let conn = setup.await.map_err(|e| {
                diesel::ConnectionError::BadConnection(format!(
                    "SQLite connection setup task failed: {e}"
                ))
            })??;
            Ok(RuntimeConnection::new(conn))
        }
        .boxed()
    });
    let manager =
        AsyncDieselConnectionManager::<RuntimeConnection>::new_with_config(target, config);
    Ok(Pool::builder(manager)
        .max_size(max_size)
        .wait_timeout(Some(timeout))
        .create_timeout(Some(timeout))
        .runtime(deadpool::Runtime::Tokio1)
        .build()?)
}

/// The text that names a normalized `SQLite` target in an error, with its
/// credentials masked.
#[cfg(feature = "sqlite")]
fn sqlite_target_label(target: &str) -> String {
    if target.starts_with("file:") {
        return crate::db_url::redact_target(target);
    }
    let label = crate::db_url::redact_target(&format!("sqlite://{target}"));
    label
        .strip_prefix("sqlite://")
        .map_or_else(|| label.clone(), str::to_owned)
}

/// Open a normalized `SQLite` target. An error names the target.
#[cfg(feature = "sqlite")]
fn open_sqlite(target: &str) -> diesel::ConnectionResult<diesel::SqliteConnection> {
    use diesel::Connection as _;

    diesel::SqliteConnection::establish(target).map_err(|error| match error {
        diesel::ConnectionError::BadConnection(message) => diesel::ConnectionError::BadConnection(
            format!("{message} (database: {})", sqlite_target_label(target)),
        ),
        other => other,
    })
}

/// Create the directory of a normalized `SQLite` target (issue #4081).
///
/// `SQLite` creates a missing database file but not its directory. Does nothing
/// for an in-memory target, or for one that must not create the file (`mode=rw`,
/// `mode=ro`, `immutable`).
#[cfg(feature = "sqlite")]
fn create_sqlite_directory(target: &str) -> diesel::ConnectionResult<()> {
    // `sqlite://`, not `sqlite:`: a target `//x` must keep both slashes.
    let file = crate::replication::database_target(&format!("sqlite://{target}"));
    let Some(file) = file.filter(|file| file.creates_file() && !sqlite_target_is_read_only(target))
    else {
        return Ok(());
    };
    let Some(directory) = file.path().parent() else {
        return Ok(());
    };
    std::fs::create_dir_all(directory).map_err(|error| {
        diesel::ConnectionError::BadConnection(format!(
            "cannot create the directory of the SQLite database: {error} (database: {})",
            sqlite_target_label(target)
        ))
    })
}

/// Open one pool connection and set it up. Blocking: it runs on the blocking
/// thread that `build_sqlite_pool_with` starts for each new connection.
///
/// It applies the per-connection pragmas, then probes for FTS5.
#[cfg(feature = "sqlite")]
fn sqlite_connection_setup(
    url: &str,
    checkpoint_owner: SqliteCheckpointOwner,
    tuning: SqliteTuning,
) -> diesel::ConnectionResult<diesel::SqliteConnection> {
    use diesel::connection::SimpleConnection as _;

    // A fleet creates its own directories, so a missing one there is an error.
    if checkpoint_owner == SqliteCheckpointOwner::ProcessLatch {
        create_sqlite_directory(url)?;
    }
    let mut conn = open_sqlite(url)?;
    let access = if sqlite_target_is_read_only(url) {
        SqliteAccess::ReadOnly
    } else {
        SqliteAccess::writable(checkpoint_owner.replicating())
    };
    let pragmas = sqlite_connection_pragmas(access, tuning);
    apply_sqlite_pragmas(&mut conn, &pragmas)
        .map_err(diesel::ConnectionError::CouldntSetupConfiguration)?;
    // Full-text search requires FTS5 (#1910); there is no fallback to LIKE. Probe in
    // the always-writable `temp` database (safe on read-only targets) so a missing
    // FTS5 fails with a clear message, not "no such module: fts5" from a migration.
    conn.batch_execute(
        "CREATE VIRTUAL TABLE temp.__autumn_fts5_probe USING fts5(x); \
         DROP TABLE temp.__autumn_fts5_probe;",
    )
    .map_err(|e| sqlite_fts5_missing(&e))?;
    Ok(conn)
}

/// The setup error when the linked `SQLite` library has no FTS5. `probe` is the
/// error of the FTS5 probe.
#[cfg(feature = "sqlite")]
fn sqlite_fts5_missing(probe: &diesel::result::Error) -> diesel::ConnectionError {
    diesel::ConnectionError::CouldntSetupConfiguration(diesel::result::Error::QueryBuilderError(
        format!(
            "SQLite FTS5 is not available in the linked SQLite library, but \
             autumn-web full-text search (searchable repositories / the \
             `--search` scaffold, issue #1910) requires it. Build with the \
             bundled, FTS5-enabled SQLite by enabling autumn-web's `sqlite` \
             feature (it turns on `libsqlite3-sys/bundled`, whose amalgamation \
             defines SQLITE_ENABLE_FTS5). Underlying probe error: {probe}"
        )
        .into(),
    ))
}

/// Apply the per-connection pragmas, retrying while the database is locked.
///
/// `PRAGMA journal_mode = WAL` takes an exclusive lock, and `SQLite` does not run
/// the busy handler for it, so the `busy_timeout` set one statement earlier does
/// not cover it. Connections created at the same time against a brand-new file
/// therefore race, and every loser fails setup with "database is locked" — a 5xx
/// on any request that needed one (#1907).
///
/// The journal mode is a persistent property of the file, so one winner settles
/// it and each retry is then a no-op. The whole retry budget is well inside the
/// pool's `create_timeout`. Blocking: it sleeps on the thread between attempts.
#[cfg(feature = "sqlite")]
fn apply_sqlite_pragmas(
    conn: &mut diesel::SqliteConnection,
    pragmas: &str,
) -> Result<(), diesel::result::Error> {
    use diesel::connection::SimpleConnection as _;

    /// Attempts in total, the first one included.
    const ATTEMPTS: u32 = 10;
    /// Wait between attempts. The lock is held for one statement, not a query.
    const RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(25);

    let mut attempt = 1;
    loop {
        match conn.batch_execute(pragmas) {
            Ok(()) => return Ok(()),
            Err(error) if attempt < ATTEMPTS && sqlite_error_is_locked(&error) => {
                attempt += 1;
                std::thread::sleep(RETRY_DELAY);
            }
            Err(error) => return Err(error),
        }
    }
}

/// Whether a `SQLite` error is the busy/locked one worth retrying.
///
/// `SQLITE_BUSY` and `SQLITE_LOCKED` both reach diesel as a message; there is no
/// typed code to match on.
#[cfg(feature = "sqlite")]
pub(crate) fn sqlite_error_is_locked(error: &diesel::result::Error) -> bool {
    let message = error.to_string();
    message.contains("database is locked") || message.contains("database table is locked")
}

/// Create a connection pool from the database configuration.
///
/// Returns `Ok(None)` if no primary database URL is configured
/// (`database.primary_url` and the legacy `database.url` are absent or `null`
/// in `autumn.toml`).
///
/// # Errors
///
/// Returns [`PoolError`] if the pool cannot be built (e.g., invalid
/// max-size configuration).
pub fn create_pool(config: &DatabaseConfig) -> Result<Option<Pool<RuntimeConnection>>, PoolError> {
    let Some(url) = config.effective_primary_url() else {
        return Ok(None);
    };

    #[cfg(feature = "sqlite")]
    reject_sqlite_unsupported_timeouts(config, url)?;

    let pool = build_pool(
        url,
        config.effective_primary_pool_size(),
        config.connect_timeout_secs,
        config.sqlite_tuning(),
    )?;

    Ok(Some(pool))
}

/// Build one pool for each `[database.roles.<name>]` entry.
///
/// A role pool has `pool_size` connections, or `database.pool_size`. Each
/// connection uses the URL of
/// [`DatabaseRoleConfig::effective_url`](crate::db_roles::DatabaseRoleConfig::effective_url).
/// The pools connect on first use.
///
/// # Errors
///
/// Returns [`PoolError::Role`] when a role has no usable URL, and the
/// errors of [`create_pool`].
pub fn create_role_pools(config: &DatabaseConfig) -> Result<crate::db_roles::RolePools, PoolError> {
    let mut pools = std::collections::BTreeMap::new();
    for (name, role) in &config.roles {
        let url = role
            .effective_url(config.effective_primary_url())
            .map_err(|message| PoolError::Role {
                name: name.clone(),
                message,
            })?;
        let size = role.pool_size.unwrap_or(config.pool_size);
        pools.insert(
            name.clone(),
            build_pool(
                &url,
                size,
                config.connect_timeout_secs,
                config.sqlite_tuning(),
            )?,
        );
    }
    Ok(crate::db_roles::RolePools::new(pools))
}

/// Reject a configured `database.statement_timeout` under the `SQLite` backend.
///
/// `SQLite` cannot enforce a per-statement wall-clock timeout through the async
/// connection wrapper: diesel's `SqliteConnection` exposes no
/// interrupt/progress-handler hook (nor the raw `sqlite3` handle) through
/// `SyncConnectionWrapper`, so a runaway query cannot be aborted mid-flight.
/// Rather than silently ignore a correctness guarantee we cannot honor, this
/// fails the boot fast with an actionable message (fail-closed, issue #1996).
///
/// A `None` or zero timeout (the default) asks for no guarantee and boots
/// cleanly, so ordinary `SQLite` apps are unaffected — only an operator who
/// explicitly configured a timeout we cannot meet is stopped. This is the single
/// choke point for every pool-construction entry point: the built-in
/// `create_pool`, `create_topology`, and `create_shard_topology` factories all
/// call it before the pool is built, and `setup_database` calls it once more at
/// the pool-provider dispatch boundary so a custom
/// [`DatabasePoolProvider`](crate::db::DatabasePoolProvider) — whose
/// `create_topology`/`create_shard_topology` need not route through those
/// factories — cannot bypass the guard. No configured timeout can reach a live
/// `SQLite` pool. `busy_timeout` bounds lock waits only for lock modes that
/// consult the busy handler; it does **not** bound `cache=shared` table-lock
/// waits, which return `SQLITE_LOCKED` without invoking the busy handler at
/// all (issue #2881). A real per-statement timeout is tracked by
/// #1996/#1910.
///
/// `target` is the pool's database target (the raw configured URL is fine —
/// [`sqlite_target_is_shared_cache`] only inspects the query string) and is
/// used solely to scope the lock-wait claim in the error message so it does
/// not lie for `cache=shared` targets.
///
/// # Errors
///
/// Returns [`PoolError::UnsupportedBackend`] when `statement_timeout` is `Some`
/// and non-zero.
#[cfg(feature = "sqlite")]
pub(crate) fn reject_sqlite_statement_timeout(
    statement_timeout: Option<Duration>,
    target: &str,
) -> Result<(), PoolError> {
    let Some(timeout) = statement_timeout.filter(|t| !t.is_zero()) else {
        return Ok(());
    };
    // `cache=shared` table-lock conflicts return `SQLITE_LOCKED` without consulting
    // the busy handler, so the message must not claim `busy_timeout` bounds them (#2881).
    let wait_clause = if sqlite_target_is_shared_cache(target) {
        "and note that `cache=shared` table-lock conflicts return SQLITE_LOCKED \
         immediately, without consulting the busy handler (this pool does not \
         wire sqlite3_unlock_notify), so `busy_timeout` does NOT bound those \
         waits (issue #2881)"
    } else {
        "(`busy_timeout` already bounds lock waits)"
    };
    Err(PoolError::UnsupportedBackend(format!(
        "SQLite backend cannot enforce database.statement_timeout ({}ms): diesel's \
         SqliteConnection exposes no interrupt/progress-handler hook through the async \
         connection wrapper, so a runaway query cannot be aborted. Unset \
         database.statement_timeout for the SQLite backend {wait_clause}, or run on Postgres. \
         Tracking issue: #1996/#1910.",
        timeout.as_millis()
    )))
}

/// Reject every timeout `SQLite` cannot enforce: `database.statement_timeout`
/// and `database.idle_in_transaction_timeout` (#3057). Each pool factory and
/// provider path calls this one guard, so none can miss a setting.
///
/// # Errors
///
/// Returns [`PoolError::UnsupportedBackend`] for the first nonzero setting.
#[cfg(feature = "sqlite")]
pub(crate) fn reject_sqlite_unsupported_timeouts(
    config: &DatabaseConfig,
    target: &str,
) -> Result<(), PoolError> {
    reject_sqlite_statement_timeout(config.statement_timeout, target)?;
    reject_sqlite_idle_in_transaction_timeout(config.idle_in_transaction_timeout)
}

/// Reject a configured `database.idle_in_transaction_timeout` under the
/// `SQLite` backend (#3057). `SQLite` has no such setting, so a nonzero value
/// would look enforced and not be. `None` and zero are allowed.
///
/// # Errors
///
/// Returns [`PoolError::UnsupportedBackend`] for a nonzero value.
#[cfg(feature = "sqlite")]
pub(crate) fn reject_sqlite_idle_in_transaction_timeout(
    timeout: Option<Duration>,
) -> Result<(), PoolError> {
    let Some(timeout) = timeout.filter(|t| !t.is_zero()) else {
        return Ok(());
    };
    Err(PoolError::UnsupportedBackend(format!(
        "SQLite backend cannot enforce database.idle_in_transaction_timeout ({}ms). \
         Unset it for the SQLite backend, or run on Postgres.",
        timeout.as_millis()
    )))
}

/// Reject a `SQLite` `replica_url` that cannot act as a real read replica for the
/// given `primary_url`.
///
/// Under the `sqlite` feature a configured replica cannot replicate: `SQLite` has
/// no primary/replica replication in this pool architecture. Two single-slot
/// `:memory:` pools are two *private* empty databases, and a distinct replica
/// *file* has nothing replicating into it, so read-routed queries would hit an
/// empty replica after writes and schema setup went to the primary. Reject an
/// in-memory or distinct-file replica with an actionable boot error (addresses
/// Codex P2). A replica that normalizes to the SAME file as the primary is the
/// same database — harmless — so it is allowed. `normalize_sqlite_target` is
/// reused so "same file" matches how the pool actually opens the file, and
/// `sqlite_target_is_memory` so pool sizing and this guard agree on what
/// "in-memory" means. Shared by the control-database and per-shard topologies so
/// the two rejection rules cannot drift.
#[cfg(feature = "sqlite")]
fn reject_unusable_sqlite_replica(primary_url: &str, replica_url: &str) -> Result<(), PoolError> {
    let replica_target = normalize_sqlite_target(replica_url);
    let primary_target = normalize_sqlite_target(primary_url);
    if sqlite_target_is_memory(&replica_target) || replica_target != primary_target {
        return Err(PoolError::UnsupportedBackend(format!(
            "SQLite does not support a separate read replica: replica_url {replica:?} \
             is in-memory or differs from primary_url {primary:?}. Configure only a \
             primary, or point the replica at the same database file as the primary.",
            replica = crate::db_url::redact_target(replica_url),
            primary = crate::db_url::redact_target(primary_url)
        )));
    }
    Ok(())
}

/// Create primary and optional replica pools from the database configuration.
///
/// Returns `Ok(None)` when neither `database.primary_url` nor the legacy
/// `database.url` compatibility field is configured.
///
/// # Errors
///
/// Returns [`PoolError`] if either configured role cannot be built.
pub fn create_topology(config: &DatabaseConfig) -> Result<Option<DatabaseTopology>, PoolError> {
    let Some(primary_url) = config.effective_primary_url() else {
        return Ok(None);
    };

    #[cfg(feature = "sqlite")]
    reject_sqlite_unsupported_timeouts(config, primary_url)?;

    let primary = build_pool(
        primary_url,
        config.effective_primary_pool_size(),
        config.connect_timeout_secs,
        config.sqlite_tuning(),
    )?;

    #[cfg(feature = "sqlite")]
    if let Some(replica_url) = config.replica_url.as_deref() {
        reject_unusable_sqlite_replica(primary_url, replica_url)?;
    }

    let replica = config
        .replica_url
        .as_deref()
        .map(|url| {
            build_pool(
                url,
                config.effective_replica_pool_size(),
                config.connect_timeout_secs,
                config.sqlite_tuning(),
            )
        })
        .transpose()?;

    Ok(Some(DatabaseTopology::from_pools(primary, replica)))
}

/// Create one shard's primary and optional replica pools, applying the
/// shard's pool-size and timeout fallbacks to the `[database]` defaults.
///
/// # Errors
///
/// Returns [`PoolError`] if either configured role cannot be built.
pub fn create_shard_topology(
    shard: &crate::config::ShardConfig,
    defaults: &DatabaseConfig,
) -> Result<DatabaseTopology, PoolError> {
    // SQLite shards get the same guard as the control database. A shard inherits
    // the `[database]` `statement_timeout`.
    #[cfg(feature = "sqlite")]
    reject_sqlite_unsupported_timeouts(defaults, &shard.primary_url)?;

    let primary = build_pool(
        &shard.primary_url,
        shard.effective_primary_pool_size(defaults),
        defaults.connect_timeout_secs,
        defaults.sqlite_tuning(),
    )?;

    // Same SQLite-replica rule as the control database: a distinct or in-memory
    // replica would route reads to an unrelated, empty database.
    #[cfg(feature = "sqlite")]
    if let Some(replica_url) = shard.replica_url.as_deref() {
        reject_unusable_sqlite_replica(&shard.primary_url, replica_url)?;
    }

    let replica = shard
        .replica_url
        .as_deref()
        .map(|url| {
            build_pool(
                url,
                shard.effective_replica_pool_size(defaults),
                defaults.connect_timeout_secs,
                defaults.sqlite_tuning(),
            )
        })
        .transpose()?;

    Ok(DatabaseTopology::from_pools(primary, replica))
}

// ── Transaction options, retry, and isolation (issue #1202) ──────────────────

/// Postgres transaction isolation level, requested per call via [`TxOptions`].
///
/// `ReadCommitted` is Postgres' default and Autumn's default; the stronger
/// levels are opt-in on [`Db::tx_with`]. See the transactions guide for what
/// each level buys and costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IsolationLevel {
    /// Postgres default. Each statement sees rows committed before it began.
    #[default]
    ReadCommitted,
    /// A snapshot fixed at the first query; no non-repeatable or phantom reads.
    RepeatableRead,
    /// Full serializability (SSI). Transactions behave as if run one at a time;
    /// conflicts surface as `40001` and are retried by [`Db::tx_with`].
    Serializable,
}

impl IsolationLevel {
    /// The SQL fragment used in tracing (`db.isolation`).
    const fn as_str(self) -> &'static str {
        match self {
            Self::ReadCommitted => "read_committed",
            Self::RepeatableRead => "repeatable_read",
            Self::Serializable => "serializable",
        }
    }
}

/// Default number of attempts (including the first) for the retrying isolation
/// levels. Chosen to match the jobs system's default retry budget.
const DEFAULT_TX_MAX_ATTEMPTS: u32 = 5;

/// Options for [`Db::tx_with`]: isolation level, access mode, and the automatic
/// retry policy for transient serialization failures.
///
/// [`TxOptions::default`] is byte-for-byte equivalent to today's [`Db::tx`]:
/// READ COMMITTED, read-write, a single attempt, and no retry.
///
/// ```rust
/// use autumn_web::db::{TxOptions, IsolationLevel};
///
/// let opts = TxOptions::serializable().read_only().max_attempts(8);
/// assert_eq!(opts.isolation, IsolationLevel::Serializable);
/// assert!(opts.read_only);
/// assert_eq!(opts.max_attempts, 8);
/// ```
#[derive(Debug, Clone, Copy)]
pub struct TxOptions {
    /// Requested isolation level.
    pub isolation: IsolationLevel,
    /// Run the transaction `READ ONLY`.
    pub read_only: bool,
    /// Add `DEFERRABLE` (only meaningful for `SERIALIZABLE READ ONLY`).
    pub deferrable: bool,
    /// Total attempts including the first. `1` disables retry.
    pub max_attempts: u32,
    /// Backoff before the first retry; doubles each subsequent retry.
    pub initial_backoff: Duration,
    /// Upper bound on any single backoff delay.
    pub max_backoff: Duration,
}

impl Default for TxOptions {
    fn default() -> Self {
        Self {
            isolation: IsolationLevel::ReadCommitted,
            read_only: false,
            deferrable: false,
            max_attempts: 1,
            initial_backoff: Duration::from_millis(5),
            max_backoff: Duration::from_millis(500),
        }
    }
}

impl TxOptions {
    /// READ COMMITTED, no retry — identical to [`Db::tx`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// READ COMMITTED (the default), no retry.
    #[must_use]
    pub fn read_committed() -> Self {
        Self {
            isolation: IsolationLevel::ReadCommitted,
            ..Self::default()
        }
    }

    /// REPEATABLE READ with automatic retry (`serialization_failure` can occur
    /// at this level too).
    #[must_use]
    pub fn repeatable_read() -> Self {
        Self {
            isolation: IsolationLevel::RepeatableRead,
            max_attempts: DEFAULT_TX_MAX_ATTEMPTS,
            ..Self::default()
        }
    }

    /// SERIALIZABLE with automatic retry. This is the correctness-critical
    /// default: conflicts surface as `40001` and are retried transparently.
    #[must_use]
    pub fn serializable() -> Self {
        Self {
            isolation: IsolationLevel::Serializable,
            max_attempts: DEFAULT_TX_MAX_ATTEMPTS,
            ..Self::default()
        }
    }

    /// Set the isolation level, keeping the other options.
    #[must_use]
    pub const fn isolation(mut self, level: IsolationLevel) -> Self {
        self.isolation = level;
        self
    }

    /// Run the transaction `READ ONLY`.
    #[must_use]
    pub const fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    /// Add `DEFERRABLE` (for `SERIALIZABLE READ ONLY`).
    #[must_use]
    pub const fn deferrable(mut self) -> Self {
        self.deferrable = true;
        self
    }

    /// Set the maximum number of attempts (clamped to at least 1). A value of
    /// `1` disables retry.
    #[must_use]
    pub const fn max_attempts(mut self, attempts: u32) -> Self {
        self.max_attempts = if attempts < 1 { 1 } else { attempts };
        self
    }

    /// `max_attempts`, clamped to at least 1.
    ///
    /// The `max_attempts` field is public (struct-literal update syntax is a
    /// supported way to build a `TxOptions`), so a value of `0` can reach the
    /// struct without going through [`TxOptions::max_attempts`]'s clamp. The
    /// retry loop calls this instead of reading the field directly, so `0`
    /// always behaves like `1` (run the closure once, no retry) rather than
    /// skipping the closure entirely.
    // Only the Postgres retry loop uses this; unit tests still call it.
    #[cfg_attr(feature = "sqlite", allow(dead_code))]
    const fn effective_max_attempts(&self) -> u32 {
        if self.max_attempts < 1 {
            1
        } else {
            self.max_attempts
        }
    }

    /// Set the backoff before the first retry.
    #[must_use]
    pub const fn initial_backoff(mut self, delay: Duration) -> Self {
        self.initial_backoff = delay;
        self
    }

    /// Set the ceiling on any single backoff delay.
    #[must_use]
    pub const fn max_backoff(mut self, delay: Duration) -> Self {
        self.max_backoff = delay;
        self
    }
}

/// Whether the retry loop should re-run the closure or return the error.
// The retry machinery is Postgres-only (see `Db::tx_with`); unit tests still use it
// under `sqlite`.
#[cfg_attr(feature = "sqlite", allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RetryDecision {
    Retry,
    Stop,
}

/// Decide whether a just-failed attempt should be retried.
///
/// `attempt` is the 1-indexed number of the attempt that just failed. A retry
/// happens only when the error is retryable **and** attempts remain.
#[cfg_attr(feature = "sqlite", allow(dead_code))]
const fn retry_decision(attempt: u32, max_attempts: u32, retryable: bool) -> RetryDecision {
    if retryable && attempt < max_attempts {
        RetryDecision::Retry
    } else {
        RetryDecision::Stop
    }
}

/// Deterministic capped exponential backoff base: `initial * 2^(attempt-1)`,
/// saturating on overflow and capped at `max`.
///
/// Same exponential shape and cap as [`crate::backoff::ceiling_ms`]. Kept
/// jitter-free so it is unit-testable. [`retry_backoff_delay`] adds the jitter.
#[cfg_attr(feature = "sqlite", allow(dead_code))]
fn retry_backoff_base(initial: Duration, max: Duration, attempt: u32) -> Duration {
    // Cap the shift so `2^shift` never overflows and huge attempts saturate.
    let shift = attempt.saturating_sub(1).min(31);
    let multiplier = 1u32 << shift;
    initial.checked_mul(multiplier).unwrap_or(max).min(max)
}

/// [`retry_backoff_base`] with +/-20% jitter applied, never exceeding `max`.
///
/// Jitter decorrelates a thundering herd of transactions all retrying after the
/// same conflict. Delegates to [`crate::cache::jittered_ttl`] (rather than
/// re-implementing the RNG/fallback logic) so there's one jitter
/// implementation in the crate, including its `getrandom`-failure fallback to
/// `SystemTime` entropy instead of silently degrading to no jitter.
#[cfg_attr(feature = "sqlite", allow(dead_code))]
fn retry_backoff_delay(initial: Duration, max: Duration, attempt: u32) -> Duration {
    let base = retry_backoff_base(initial, max, attempt);
    crate::cache::jittered_ttl(base, 0.2).min(max)
}

/// Whether `err` wraps a Postgres serialization failure (`40001`) or deadlock
/// (`40P01`) — the two transient errors that are safe to retry by re-running
/// the whole transaction.
///
/// Classification is structural and authoritative, never based on scanning an
/// arbitrary error's displayed message: a `diesel::result::Error` anywhere in
/// `err`'s source chain (not just the top-level wrapped error — a custom `E`
/// that wraps a diesel error via `#[source]`/`#[from]` is still found) is
/// classified by its `DatabaseErrorKind`. `diesel-async`'s Postgres backend
/// maps `40001` to `SerializationFailure` directly from the real SQLSTATE (see
/// `diesel_async::pg::error_helper::from_tokio_postgres_error`) — fully
/// reliable, no message inspection involved. Any *other* kind (e.g.
/// `UniqueViolation`) is trusted as non-retryable outright — never
/// string-matched, so a constraint name or key value that happens to contain
/// `"40001"` cannot misclassify it.
///
/// `40P01` (deadlock) has no dedicated `DatabaseErrorKind` and always surfaces
/// as `Unknown`. Worse: the wrapper type diesel-async uses to carry Postgres's
/// error fields for an `Unknown`-kind error (`PostgresDbErrorWrapper`, private
/// to diesel-async) implements only `DatabaseErrorInformation`, not
/// `std::error::Error` — so `source_chain_has_sqlstate`'s downcast walk can
/// **never** reach the real SQLSTATE for it; there is no structural path to a
/// deadlock's code at all through this crate boundary. The only signal
/// available is the message, so this checks it — but with an **exact**
/// match, not a substring: Postgres's deadlock detector always raises the
/// primary message as precisely `"deadlock detected"` with nothing else (the
/// context lives in DETAIL/HINT, not here), so an app's own `RAISE EXCEPTION`
/// would have to reproduce that exact string as its *entire* message to
/// collide — unlike a substring check, which a longer business message
/// merely mentioning the phrase would already trip.
///
/// When no `diesel::result::Error` is found anywhere in the chain, this checks
/// for a raw `tokio_postgres` SQLSTATE directly (a custom `E` that bypasses
/// diesel). If neither is found, the error is **not** retried — there is
/// deliberately no generic message-substring fallback beyond the one exact
/// match above: retrying based on bare text risks misclassifying an unrelated
/// domain/validation error as a transient conflict, silently re-running a
/// non-idempotent closure and delaying the response.
#[cfg_attr(feature = "sqlite", allow(dead_code))]
#[must_use]
pub fn is_retryable_txn_error(err: &AutumnError) -> bool {
    if let Some(diesel_err) = err.downcast_chain_ref::<diesel::result::Error>() {
        return match diesel_err {
            // diesel-async maps 40001 to SerializationFailure from the real SQLSTATE.
            diesel::result::Error::DatabaseError(
                diesel::result::DatabaseErrorKind::SerializationFailure,
                _,
            ) => true,
            // 40P01 (deadlock) surfaces as Unknown. diesel-async's Postgres backend
            // never exposes its SQLSTATE in the chain, so today only the exact
            // message match fires; the chain walk covers backends that do.
            diesel::result::Error::DatabaseError(
                diesel::result::DatabaseErrorKind::Unknown,
                info,
            ) => {
                chain_has_retryable_sqlstate(diesel_err)
                    || info
                        .message()
                        .trim()
                        .eq_ignore_ascii_case("deadlock detected")
            }
            // Other kinds (UniqueViolation, ...) are never string-matched: a
            // constraint name containing "40001" must not trigger a retry.
            _ => chain_has_retryable_sqlstate(diesel_err),
        };
    }

    raw_error_has_retryable_sqlstate(err)
}

/// Whether a Postgres `40001` or `40P01` SQLSTATE is in `err`'s source chain.
#[cfg(feature = "postgres")]
fn chain_has_retryable_sqlstate(err: &(dyn std::error::Error + 'static)) -> bool {
    source_chain_has_sqlstate(err, is_retryable_sqlstate)
}

/// Without the Postgres client there is no SQLSTATE to read.
#[cfg(not(feature = "postgres"))]
fn chain_has_retryable_sqlstate(_err: &(dyn std::error::Error + 'static)) -> bool {
    false
}

#[cfg(feature = "postgres")]
fn is_retryable_sqlstate(state: &tokio_postgres::error::SqlState) -> bool {
    use tokio_postgres::error::SqlState;
    *state == SqlState::T_R_SERIALIZATION_FAILURE || *state == SqlState::T_R_DEADLOCK_DETECTED
}

/// A raw `tokio_postgres` error with a retryable SQLSTATE (no diesel error in
/// the chain).
#[cfg(feature = "postgres")]
fn raw_error_has_retryable_sqlstate(err: &AutumnError) -> bool {
    // No text-based fallback; see `is_retryable_txn_error` for why.
    err.downcast_chain_ref::<tokio_postgres::Error>()
        .and_then(tokio_postgres::Error::code)
        .is_some_and(is_retryable_sqlstate)
        || err
            .downcast_chain_ref::<tokio_postgres::error::DbError>()
            .is_some_and(|db| is_retryable_sqlstate(db.code()))
}

#[cfg(not(feature = "postgres"))]
const fn raw_error_has_retryable_sqlstate(_err: &AutumnError) -> bool {
    false
}

/// Run `f` inside a transaction on `conn`, adapting the `ScopedBoxFuture`
/// callback shape used throughout Autumn's generated code to the
/// `AsyncFnOnce` callback [`diesel_async::AsyncConnection::transaction`]
/// expects since diesel-async 0.9.
///
/// This is a runtime support function for code generated by Autumn proc
/// macros. It is semver-exempt; do not call it directly.
///
/// # Errors
///
/// Returns the error from `f`, or a `diesel::result::Error` from starting,
/// committing, or rolling back the transaction.
#[doc(hidden)]
pub async fn scoped_transaction<'a, T, E, C, F>(conn: &'a mut C, f: F) -> Result<T, E>
where
    C: diesel_async::AsyncConnection + Send,
    T: Send + 'a,
    E: From<diesel::result::Error> + Send + 'a,
    F: for<'r> FnOnce(&'r mut C) -> scoped_futures::ScopedBoxFuture<'a, 'r, Result<T, E>>
        + Send
        + 'a,
{
    // Mirrors diesel-async 0.9's default `TransactionManager::transaction`, but
    // drives the boxed future directly: its `AsyncFnOnce` bounds reject
    // `ScopedBoxFuture`.
    //
    // This function compiles again for each closure, so it holds only the code
    // that depends on `f`. The rest is in helpers that compile once.
    begin_scoped(conn).await?;
    let result = f(&mut *conn).await;
    let end = TxEnd::of(&result);
    match end_scoped(conn, end).await {
        Ok(()) => result,
        Err(end_error) => Err(end_error.into()),
    }
}

/// How a transaction ends.
#[derive(Clone, Copy)]
enum TxEnd {
    Commit,
    Rollback,
}

impl TxEnd {
    const fn of<T, E>(result: &Result<T, E>) -> Self {
        match result {
            Ok(_) => Self::Commit,
            Err(_) => Self::Rollback,
        }
    }
}

/// Open a transaction and set its local timeouts. A failure leaves none open.
async fn begin_scoped<C>(conn: &mut C) -> Result<(), diesel::result::Error>
where
    C: diesel_async::AsyncConnection + Send,
{
    use diesel_async::TransactionManager as _;

    C::TransactionManager::begin_transaction(conn).await?;
    if let Err(set_error) = apply_tx_timeouts(conn).await {
        end_scoped(conn, TxEnd::Rollback).await?;
        return Err(set_error);
    }
    Ok(())
}

/// Commit or roll back the transaction that [`begin_scoped`] opened.
async fn end_scoped<C>(conn: &mut C, end: TxEnd) -> Result<(), diesel::result::Error>
where
    C: diesel_async::AsyncConnection + Send,
{
    use diesel_async::TransactionManager as _;

    match end {
        TxEnd::Commit => C::TransactionManager::commit_transaction(conn).await,
        TxEnd::Rollback => match C::TransactionManager::rollback_transaction(conn).await {
            // A broken transaction manager means the rollback error is a
            // consequence of the original error; the caller surfaces the original.
            Err(diesel::result::Error::BrokenTransactionManager) => Ok(()),
            other => other,
        },
    }
}

/// Run a write read-modify-write closure inside a transaction that takes the
/// `SQLite` write lock up front (`BEGIN IMMEDIATE`).
///
/// On Postgres this delegates to [`scoped_transaction`] unchanged. On `SQLite` it
/// begins the transaction with `BEGIN IMMEDIATE` before running `f`, so a
/// concurrent writer queues on the connection's `busy_timeout` instead of
/// failing its deferred read→write snapshot upgrade with `SQLITE_BUSY_SNAPSHOT`
/// (which bypasses the busy handler). It is the transaction primitive for
/// generated write-RMW paths (`with_lock`, `update`, `delete_by_id`,
/// `find_or_create_by`); read-only transactions, [`Db::tx`], and [`savepoint`]
/// deliberately stay on the deferred [`scoped_transaction`] so read-only user
/// transactions keep their read concurrency. User code that wants this mode
/// explicitly should call [`Db::tx_immediate`], not this function.
///
/// This is a runtime support function for code generated by Autumn proc macros.
/// It is semver-exempt; do not call it directly.
///
/// # `SQLite` nesting parity
///
/// The `BEGIN IMMEDIATE` is issued **through** diesel's `AnsiTransactionManager`
/// (`begin_transaction_sql`) rather than as a raw statement, so the manager's
/// depth counter is synchronized (0 → 1). A nested [`savepoint`] or a
/// `TransactionManager`-driven `.transaction()` inside `f` therefore emits a
/// `SAVEPOINT` (matching Postgres) instead of a raw `BEGIN` that would fail with
/// "cannot start a transaction within a transaction". Commit and rollback also
/// route through the manager, so its depth/status bookkeeping stays correct. If
/// a `COMMIT` fails, the manager leaves the connection marked in-transaction,
/// so deadpool sees a broken transaction manager and discards the connection
/// rather than recycling it with an open write transaction.
///
/// # Errors
///
/// Returns the error from `f`, or a `diesel::result::Error` from starting or
/// committing the transaction. On `SQLite` a panic inside `f` rolls the
/// transaction back (through the transaction manager) before resuming the
/// unwind, so the pooled connection is never recycled with an open write
/// transaction.
/// Run `f` on `conn`, wrapped in a [`scoped_immediate_transaction`] only when
/// `wrap` is true.
///
/// This exists for the counter-cache write paths (#1325). Several no-hooks
/// mutation paths are deliberately transaction-free: they issue exactly one
/// statement, so a `BEGIN`/`COMMIT` round trip would be pure overhead. A counter
/// cache makes that one statement two, which must commit or roll back together
/// — so those paths need a transaction if, and only if, the model actually
/// declares a counter cache.
///
/// `#[model]` and `#[repository]` are separate proc-macro invocations, so the
/// repository macro cannot see the model's `#[belongs_to(..., counter_cache)]`
/// attributes; it learns about them from the `const HAS_COUNTER_CACHES` the
/// model emits. That const is what callers pass as `wrap`.
///
/// Previously the macro branched on that const and emitted the **whole mutation
/// body twice** — once inside a transaction closure, once bare — at seven sites
/// per repository. That is free at runtime (the const folds) but not at compile
/// time: both copies are parsed, name-resolved, type-checked and borrow-checked
/// on every build, and it accounted for ~13.5% of every generated repository.
/// Routing both cases through one closure here keeps the runtime behaviour
/// exactly as it was — no transaction is opened when `wrap` is false — while the
/// body is emitted once.
///
/// This is a runtime support function for code generated by Autumn proc macros.
/// It is semver-exempt; do not call it directly.
///
/// # Errors
///
/// Returns the error from `f`, or a `diesel::result::Error` from starting or
/// committing the transaction when one is opened.
#[doc(hidden)]
pub async fn maybe_immediate_transaction<'a, T, E, F>(
    conn: &'a mut RuntimeConnection,
    wrap: bool,
    f: F,
) -> Result<T, E>
where
    T: Send + 'a,
    E: From<diesel::result::Error> + Send + 'a,
    F: for<'r> FnOnce(
            &'r mut RuntimeConnection,
        ) -> scoped_futures::ScopedBoxFuture<'a, 'r, Result<T, E>>
        + Send
        + 'a,
{
    if wrap {
        scoped_immediate_transaction(conn, f).await
    } else {
        f(conn).await
    }
}

#[doc(hidden)]
pub async fn scoped_immediate_transaction<'a, T, E, F>(
    conn: &'a mut RuntimeConnection,
    f: F,
) -> Result<T, E>
where
    T: Send + 'a,
    E: From<diesel::result::Error> + Send + 'a,
    F: for<'r> FnOnce(
            &'r mut RuntimeConnection,
        ) -> scoped_futures::ScopedBoxFuture<'a, 'r, Result<T, E>>
        + Send
        + 'a,
{
    crate::backend_select! {
        pg => { scoped_transaction(conn, f).await },
        sqlite => {{
            begin_immediate(conn).await?;

            // Without `catch_unwind`, a panic would skip the rollback and deadpool
            // could recycle the connection with an open write transaction.
            let outcome = AssertUnwindSafe(f(&mut *conn)).catch_unwind().await;
            match outcome {
                Ok(result) => {
                    let end = TxEnd::of(&result);
                    match end_immediate(conn, end).await {
                        Ok(()) => result,
                        Err(commit_error) => Err(commit_error.into()),
                    }
                }
                Err(panic) => {
                    rollback_after_panic(conn).await;
                    std::panic::resume_unwind(panic);
                }
            }
        }},
    }
}

/// Open a transaction that takes the `SQLite` write lock up front.
///
/// It begins through the transaction manager, so the depth counter goes 0 -> 1.
/// Reaching the inner `SqliteConnection` needs the concrete
/// `RuntimeConnection`, hence no generic connection here.
///
/// A concurrent writer queues here on `busy_timeout` instead of failing a
/// deferred snapshot upgrade. With the depth counter at 1, a nested
/// transaction/savepoint becomes a SAVEPOINT (Postgres parity) instead of a raw
/// nested BEGIN.
#[cfg(feature = "sqlite")]
async fn begin_immediate(conn: &mut RuntimeConnection) -> Result<(), diesel::result::Error> {
    conn.spawn_blocking(|inner| {
        diesel::connection::AnsiTransactionManager::begin_transaction_sql(inner, "BEGIN IMMEDIATE")
    })
    .await
}

/// Commit or roll back the transaction that [`begin_immediate`] opened.
///
/// A rollback failure is logged and not returned, because the caller has the
/// original error.
#[cfg(feature = "sqlite")]
async fn end_immediate(
    conn: &mut RuntimeConnection,
    end: TxEnd,
) -> Result<(), diesel::result::Error> {
    use diesel::connection::{AnsiTransactionManager, TransactionManager};

    match end {
        // Commit through the manager. If `COMMIT` fails (e.g. a deferred-FK
        // violation) the connection stays marked in-transaction, so deadpool
        // discards it instead of recycling an open write transaction.
        TxEnd::Commit => {
            conn.spawn_blocking(|inner| {
                <AnsiTransactionManager as TransactionManager<
                    diesel::SqliteConnection,
                >>::commit_transaction(inner)
            })
            .await
        }
        TxEnd::Rollback => {
            if let Err(e) = rollback_immediate(conn).await {
                tracing::warn!("failed to roll back immediate transaction after error: {e}");
            }
            Ok(())
        }
    }
}

/// Roll back after the closure panicked. A failure is logged, because the
/// caller resumes the panic.
#[cfg(feature = "sqlite")]
async fn rollback_after_panic(conn: &mut RuntimeConnection) {
    if let Err(e) = rollback_immediate(conn).await {
        tracing::error!("failed to roll back immediate transaction during panic: {e}");
    }
}

#[cfg(feature = "sqlite")]
async fn rollback_immediate(conn: &mut RuntimeConnection) -> Result<(), diesel::result::Error> {
    use diesel::connection::{AnsiTransactionManager, TransactionManager};

    conn.spawn_blocking(|inner| {
        <AnsiTransactionManager as TransactionManager<
            diesel::SqliteConnection,
        >>::rollback_transaction(inner)
    })
    .await
}

/// Run `f` inside a Postgres `SAVEPOINT` on a connection already inside a
/// transaction.
///
/// Pass the `conn` handed to a [`Db::tx`] / [`Db::tx_with`] closure. The
/// savepoint is released when `f` returns `Ok`, or rolled back (`ROLLBACK TO
/// SAVEPOINT`) when it returns `Err` — leaving the surrounding transaction
/// intact.
///
/// This is the supported way to get a nested, partially-rollbackable unit of
/// work: `Db::tx` itself cannot be re-entered on the same connection (its
/// closure receives `&mut PooledConnection`, not `&mut Db`), so a same-connection
/// savepoint can only live here, inside the closure.
///
/// # Caveat
///
/// After-commit callbacks registered inside the savepoint via
/// [`register_after_commit`] fire when the **outer** transaction commits,
/// regardless of whether this savepoint rolled back — the callback registry is
/// transaction-scoped, not savepoint-scoped.
///
/// # Errors
///
/// Returns the error from `f`, or a `diesel::result::Error` if the savepoint
/// itself cannot be established or released.
pub async fn savepoint<'a, C, T, E, F>(conn: &'a mut C, f: F) -> Result<T, E>
where
    // Generic so it takes both the `tx` closure's `&mut PooledConnection` and the
    // `tx_with` closure's `&mut AsyncPgConnection`.
    C: diesel_async::AsyncConnection + Send,
    T: Send + 'a,
    E: From<diesel::result::Error> + Send + 'a,
    F: for<'r> FnOnce(&'r mut C) -> scoped_futures::ScopedBoxFuture<'a, 'r, Result<T, E>>
        + Send
        + 'a,
{
    // `conn` is already in a transaction, so the manager issues SAVEPOINT, then
    // RELEASE or ROLLBACK TO.
    scoped_transaction(conn, f).await
}

// ── Db extractor ─────────────────────────────────────────────

/// Connection type managed by the deadpool pool.
pub type PooledConnection = diesel_async::pooled_connection::deadpool::Object<RuntimeConnection>;

/// Replica lag query (issue #3065).
///
/// - Not in recovery (a primary, or a plain database): lag is `0`.
/// - The WAL receiver runs, it got a message from the primary within the lag
///   limit (`$1`, in ms), and all received WAL is replayed: lag is `0`. An
///   idle primary writes no new transactions, so the replay timestamp alone
///   would grow without limit. A disconnected or stalled receiver keeps its
///   last receive LSN, so the LSN check alone would read as fresh. A message
///   older than the limit proves nothing within the limit, so then the branch
///   below applies. A role
///   without `pg_read_all_stats` sees `last_msg_receipt_time` as `NULL`. That
///   is not proof of freshness, so the branch below applies.
/// - Else: time since the last replayed transaction. `NULL` when nothing has
///   been replayed yet, which means "unknown". The `NULL` check comes before
///   `GREATEST`, because `GREATEST(0, NULL)` is `0` in Postgres.
#[cfg(not(feature = "sqlite"))]
const REPLICA_LAG_SQL: &str = "SELECT CASE \
     WHEN NOT pg_is_in_recovery() THEN 0::BIGINT \
     WHEN EXISTS (SELECT 1 FROM pg_stat_wal_receiver \
          WHERE last_msg_receipt_time > clock_timestamp() - make_interval(secs => $1::DOUBLE PRECISION / 1000)) \
          AND pg_last_wal_receive_lsn() IS NOT NULL \
          AND pg_last_wal_replay_lsn() >= pg_last_wal_receive_lsn() THEN 0::BIGINT \
     WHEN pg_last_xact_replay_timestamp() IS NULL THEN NULL \
     ELSE GREATEST(0, FLOOR(EXTRACT(EPOCH FROM \
          (clock_timestamp() - pg_last_xact_replay_timestamp())) * 1000))::BIGINT \
     END AS lag_ms";

/// Measure the replica lag on `conn`, for the lag limit `max_lag`. See
/// [`REPLICA_LAG_SQL`].
#[cfg(not(feature = "sqlite"))]
pub(crate) async fn measure_replica_lag(
    conn: &mut PooledConnection,
    max_lag: std::time::Duration,
) -> Result<std::time::Duration, String> {
    use diesel_async::RunQueryDsl as _;

    #[derive(diesel::QueryableByName)]
    struct LagRow {
        #[diesel(sql_type = diesel::sql_types::Nullable<diesel::sql_types::BigInt>)]
        lag_ms: Option<i64>,
    }

    let window_ms = i64::try_from(max_lag.as_millis()).unwrap_or(i64::MAX);
    let row: LagRow = diesel::sql_query(REPLICA_LAG_SQL)
        .bind::<diesel::sql_types::BigInt, _>(window_ms)
        .get_result(&mut **conn)
        .await
        .map_err(|error| error.to_string())?;
    let lag_ms = row
        .lag_ms
        .ok_or_else(|| "replica has not replayed a transaction yet".to_owned())?;
    Ok(std::time::Duration::from_millis(
        u64::try_from(lag_ms).unwrap_or(0),
    ))
}

#[cfg(all(test, not(feature = "sqlite")))]
mod replica_lag_sql_tests {
    #[test]
    fn the_receiver_window_is_the_lag_limit() {
        let sql = super::REPLICA_LAG_SQL;
        assert!(
            !sql.contains("60 seconds"),
            "a fixed window lets a stalled receiver read as fresh past the limit"
        );
        assert!(
            sql.contains("last_msg_receipt_time > clock_timestamp() - make_interval(secs => $1"),
            "the receiver must have heard from the primary within the lag limit: {sql}"
        );
    }

    #[test]
    fn unknown_replay_time_stays_null() {
        let sql = super::REPLICA_LAG_SQL;
        let null_check = sql
            .find("pg_last_xact_replay_timestamp() IS NULL THEN NULL")
            .expect("a replica with no replayed transaction must read as unknown");
        let greatest = sql.find("GREATEST(").expect("negative lag is clamped");
        assert!(
            null_check < greatest,
            "GREATEST(0, NULL) is 0, so the NULL check must come first"
        );
    }
}

/// `SQLite` has no replicas, so the lag is always `0`.
#[cfg(feature = "sqlite")]
#[allow(
    clippy::unused_async,
    reason = "same signature as the Postgres variant"
)]
pub(crate) async fn measure_replica_lag(
    _conn: &mut PooledConnection,
    _max_lag: std::time::Duration,
) -> Result<std::time::Duration, String> {
    Ok(std::time::Duration::ZERO)
}

/// A pooled connection that closes, not returns to the pool, when it drops
/// inside an open transaction (#3844).
///
/// [`Db`] holds one. Framework code that takes a raw connection from the pool
/// and opens a transaction on it wraps it in one too.
pub(crate) struct HeldConnection(Option<PooledConnection>);

impl HeldConnection {
    pub(crate) const fn new(conn: PooledConnection) -> Self {
        Self(Some(conn))
    }

    /// Return the connection to the pool, or close it if
    /// [`discard_on_release`] is true. Returns `true` if it closed it.
    fn release(&mut self, test_tx: bool) -> bool {
        let Some(mut conn) = self.0.take() else {
            return false;
        };
        if discard_on_release(test_tx, tx_broken(&mut conn)) {
            drop(PooledConnection::take(conn));
            true
        } else {
            false
        }
    }
}

impl Drop for HeldConnection {
    fn drop(&mut self) {
        if self.release(false) {
            tracing::warn!("{DISCARDED_MESSAGE}");
        }
    }
}

impl std::ops::Deref for HeldConnection {
    type Target = PooledConnection;

    fn deref(&self) -> &PooledConnection {
        // Only `release` takes the connection, and nothing reads it after that.
        self.0
            .as_ref()
            .expect("the connection is present until release")
    }
}

impl std::ops::DerefMut for HeldConnection {
    fn deref_mut(&mut self) -> &mut PooledConnection {
        self.0
            .as_mut()
            .expect("the connection is present until release")
    }
}

/// Logged when a connection closes instead of going back to the pool.
const DISCARDED_MESSAGE: &str =
    "database connection dropped inside a transaction; closed, not returned to the pool";

/// diesel reports an open app transaction, an error state, or a cancelled
/// `BEGIN`/`COMMIT`/`ROLLBACK`.
fn tx_broken(conn: &mut PooledConnection) -> bool {
    use diesel_async::TransactionManager as _;
    type Manager = <RuntimeConnection as diesel_async::AsyncConnection>::TransactionManager;

    // The `SQLite` probe panics while a cancelled blocking task still holds
    // the connection. A panic in an unwind aborts, so keep the old behaviour:
    // the pool checks the connection at its next checkout.
    if cfg!(feature = "sqlite") && std::thread::panicking() {
        return false;
    }
    // A probe that panics leaves the state unknown, so close the connection.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        Manager::is_broken_transaction_manager(&mut **conn)
    }))
    .unwrap_or(true)
}

/// `true` when the connection must close, not go back to the pool (#3844).
///
/// An idle pooled connection in an open transaction keeps its locks until the
/// pool gives it to a different request. A transactional test keeps its
/// connection: all its data is in that one transaction.
///
/// Verus shadow: `verification/db_release.rs`.
const fn discard_on_release(test_tx: bool, tx_broken: bool) -> bool {
    !test_tx && tx_broken
}

struct TxDepthGuard<'a> {
    depth: &'a mut usize,
    poisoned: &'a mut bool,
    disarmed: bool,
}

impl Drop for TxDepthGuard<'_> {
    fn drop(&mut self) {
        *self.depth -= 1;
        if !self.disarmed {
            *self.poisoned = true;
        }
    }
}

/// Async database connection extractor.
///
/// Declare `db: Db` in a handler signature to get a pooled database
/// connection. The connection is returned to the pool when `Db` is dropped
/// at the end of the request. A `Db` dropped inside a transaction (for
/// example, a cancelled [`Db::tx`]) closes its connection instead. Postgres
/// then rolls back and releases the locks (#3844).
///
/// `Db` implements [`Deref`](std::ops::Deref) and
/// [`DerefMut`](std::ops::DerefMut) to [`RuntimeConnection`], so you can use it
/// directly with Diesel query methods. That alias is
/// `diesel_async::AsyncPgConnection` by default and a `SQLite` connection under
/// the crate's `sqlite` feature — one extractor, two backends.
///
/// If no database is configured (i.e., `database.primary_url` and legacy
/// `database.url` are absent),
/// requests that use `Db` will receive a `503 Service Unavailable`
/// response.
///
/// A handler that also takes a body extractor (`Form`, `Json`, `Multipart`,
/// ...) should take [`LazyDb`] instead. `Db` checks out a connection before
/// axum reads the body. It holds that connection for as long as the client
/// takes to send the body.
///
/// # Examples
///
/// ```rust,no_run
/// use autumn_web::prelude::*;
///
/// #[get("/ping-db")]
/// async fn ping_db(db: Db) -> AutumnResult<&'static str> {
///     // `db` dereferences to the active RuntimeConnection
///     Ok("database is reachable")
/// }
/// ```
/// Extension/extractor struct for route-level statement timeout override.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatementTimeout(pub std::time::Duration);

pub struct Db {
    conn: HeldConnection,
    /// Span covering the full checkout-to-release window. Dropped when
    /// `Db` is dropped at the end of the request, so span duration
    /// reflects real connection hold time rather than just `pool.get()`
    /// latency. Exposed via [`Db::span`] so handlers can attach
    /// per-query spans as children with
    /// [`tracing::Instrument::instrument`].
    span: tracing::Span,
    tx_depth: usize,
    tx_poisoned: bool,
    route_key: Option<RouteKey>,
    metrics: Option<crate::middleware::MetricsCollector>,
    slow_query_threshold: std::time::Duration,
    /// Checkout instant on the injected clock's monotonic timeline; `Drop`
    /// subtracts it from a fresh reading to get the connection-hold duration.
    start_time: crate::time::MonotonicInstant,
    /// The app's injected clock, kept so `Drop` can take the closing reading
    /// from the same timeline `start_time` came from.
    clock: std::sync::Arc<dyn crate::time::ClockSource>,
    is_test_tx: bool,
    /// Set with `SET LOCAL` at the start of each transaction (#3057).
    tx_timeouts: TxTimeouts,
    /// Keeps the devtools link of this checkout's query timer valid. Released
    /// before the connection returns to the pool, so a timer left on it stops
    /// recording into this request. `None` off a devtools request.
    devtools_lease: Option<Arc<()>>,
    /// The tenant's `tenancy.max_db_connections` permit (#3072). Last, so it
    /// drops after the connection.
    _tenant_permit: Option<crate::bulkhead::TenantPermit>,
}

impl Db {
    /// Connection-scoped span. Instrument a query future with this to
    /// emit a child span tagged under the connection checkout window.
    ///
    /// ```rust,no_run
    /// use autumn_web::prelude::*;
    /// use tracing::Instrument as _;
    ///
    /// # async fn example(mut db: Db) -> AutumnResult<()> {
    /// let span = db.span().clone();
    /// // run a Diesel query here, e.g. users::table.load(&mut *db)
    /// async {
    ///     // ... diesel_async query ...
    ///     Ok::<_, AutumnError>(())
    /// }
    /// .instrument(span)
    /// .await
    /// # }
    /// ```
    #[must_use]
    pub const fn span(&self) -> &tracing::Span {
        &self.span
    }

    /// Run an async closure inside a database transaction at the default
    /// isolation level (READ COMMITTED).
    ///
    /// Commits when the closure returns `Ok(_)`, rolls back when it returns
    /// `Err(_)`. For a stronger isolation level and/or automatic
    /// serialization-failure retry, use [`Db::tx_with`]. For a write-heavy
    /// closure on `SQLite` — where a deferred read→write lock upgrade can fail
    /// with `SQLITE_BUSY_SNAPSHOT` instead of queueing — use
    /// [`Db::tx_immediate`], which takes the write lock up front
    /// (`BEGIN IMMEDIATE`). This method itself deliberately stays deferred so
    /// read-only transactions keep their read concurrency.
    ///
    /// # Errors
    ///
    /// Returns [`AutumnError`] when:
    ///
    /// - the underlying transaction returns an error,
    /// - the closure returns an error that converts into `AutumnError`,
    /// - this `Db` is already inside a transaction,
    /// - this `Db` has been poisoned by a previously cancelled/dropped
    ///   transaction future.
    pub async fn tx<'a, T, E, F>(&'a mut self, f: F) -> Result<T, crate::error::AutumnError>
    where
        T: Send + 'a,
        E: From<diesel::result::Error> + Send + Sync + 'a,
        crate::error::AutumnError: From<E>,
        F: for<'r> FnOnce(
                &'r mut PooledConnection,
            ) -> scoped_futures::ScopedBoxFuture<'a, 'r, Result<T, E>>
            + Send
            + 'a,
    {
        if self.tx_poisoned {
            return Err(crate::error::AutumnError::service_unavailable_msg(
                "Database connection is in an invalid transaction state",
            ));
        }
        if self.tx_depth > 0 {
            return Err(crate::error::AutumnError::bad_request_msg(
                NESTED_TX_MESSAGE,
            ));
        }
        reject_ambient_after_commit_registry_for_tx()?;
        self.tx_depth += 1;
        let mut guard = TxDepthGuard {
            depth: &mut self.tx_depth,
            poisoned: &mut self.tx_poisoned,
            disarmed: false,
        };

        // Shared with the task-local so code inside the closure (jobs, mailer,
        // hooks) can register callbacks without the `Db`.
        let registry: Arc<Mutex<Vec<CommitCallback>>> = Arc::new(Mutex::new(Vec::new()));

        // Not delegated to `tx_with`: that needs `build_transaction()`, which only
        // `AsyncPgConnection` has, while this closure gets `&mut PooledConnection`.
        let result = AFTER_COMMIT_REGISTRY
            .scope(
                registry.clone(),
                self.tx_timeouts
                    .scope(scoped_transaction::<T, E, _, _>(&mut *self.conn, f)),
            )
            .await
            .map_err(Into::into);

        guard.disarmed = true;

        // Callbacks run in registration order on a detached task; their errors never
        // affect the committed tx. A transactional test's outer transaction rolls back,
        // so its callbacks are dropped.
        if result.is_ok() {
            let callbacks: Vec<CommitCallback> = {
                let mut reg = registry
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                std::mem::take(&mut *reg)
            };

            if !callbacks.is_empty() && !self.is_test_tx {
                let _ = spawn_committed_after_commit_callbacks(callbacks);
            }
        }

        result
    }

    /// Run an async closure inside a database transaction that takes the
    /// `SQLite` write lock up front (`BEGIN IMMEDIATE`).
    ///
    /// This is the explicit, user-facing counterpart to [`Db::tx`] for
    /// write-heavy transactions. Commits when the closure returns `Ok(_)`,
    /// rolls back when it returns `Err(_)`. For a stronger isolation level
    /// and/or automatic serialization-failure retry, use [`Db::tx_with`].
    ///
    /// # When to use this instead of [`Db::tx`]
    ///
    /// On Postgres this behaves exactly like [`Db::tx`]. On `SQLite` it begins
    /// the transaction with `BEGIN IMMEDIATE`, taking the database write lock
    /// before the closure runs. A concurrent writer then queues on the
    /// connection's `busy_timeout` instead of failing its deferred read→write
    /// snapshot upgrade with `SQLITE_BUSY_SNAPSHOT` (which bypasses the busy
    /// handler — see issue #2885). Reach for this when the closure is
    /// write-heavy: read-modify-write cycles, queue claims, session writes,
    /// outbox/idempotency inserts.
    ///
    /// On a shared-cache target (`cache=shared`) it only stops the
    /// participating writers from all reading before their read→write upgrade
    /// attempts. It is not a completion guarantee — a concurrent reader's
    /// table lock can still fail the write with `SQLITE_LOCKED_SHAREDCACHE` —
    /// and it does **not** make other writers queue: their `BEGIN IMMEDIATE`
    /// fails at once, because `SQLite` never consults the busy handler for
    /// `SQLITE_LOCKED`. Serialize shared-cache
    /// writers in the application or retry each through `tx_immediate` with
    /// backoff — or move to a WAL-mode file database.
    ///
    /// The tradeoff is deliberate: an immediate transaction holds the write
    /// lock for its whole lifetime, so a long-running `tx_immediate` serializes
    /// other writers for longer than the equivalent deferred transaction
    /// would. Keep the closure short, and keep pure reads on [`Db::tx`], which
    /// stays deferred precisely so read-only transactions keep their read
    /// concurrency.
    ///
    /// The `BEGIN IMMEDIATE` is issued through diesel's transaction manager
    /// (see [`scoped_immediate_transaction`]), so nested [`savepoint`] calls
    /// inside the closure become `SAVEPOINT`s — matching Postgres — rather than
    /// failing with "cannot start a transaction within a transaction".
    ///
    /// The closure receives `&mut RuntimeConnection` (the bare runtime
    /// connection), like the generated immediate-transaction paths — not the
    /// `&mut PooledConnection` that [`Db::tx`] hands out. Repository methods
    /// take `&mut RuntimeConnection`, so call sites read the same either way.
    ///
    /// # Errors
    ///
    /// Returns [`AutumnError`] when:
    ///
    /// - the underlying transaction returns an error,
    /// - the closure returns an error that converts into `AutumnError`,
    /// - this `Db` is already inside a transaction,
    /// - this `Db` has been poisoned by a previously cancelled/dropped
    ///   transaction future.
    pub async fn tx_immediate<'a, T, E, F>(
        &'a mut self,
        f: F,
    ) -> Result<T, crate::error::AutumnError>
    where
        T: Send + 'a,
        E: From<diesel::result::Error> + Send + Sync + 'a,
        crate::error::AutumnError: From<E>,
        F: for<'r> FnOnce(
                &'r mut RuntimeConnection,
            ) -> scoped_futures::ScopedBoxFuture<'a, 'r, Result<T, E>>
            + Send
            + 'a,
    {
        if self.tx_poisoned {
            return Err(crate::error::AutumnError::service_unavailable_msg(
                "Database connection is in an invalid transaction state",
            ));
        }
        if self.tx_depth > 0 {
            return Err(crate::error::AutumnError::bad_request_msg(
                NESTED_TX_MESSAGE,
            ));
        }
        reject_ambient_after_commit_registry_for_tx()?;
        self.tx_depth += 1;
        let mut guard = TxDepthGuard {
            depth: &mut self.tx_depth,
            poisoned: &mut self.tx_poisoned,
            disarmed: false,
        };

        // Shared with the task-local so code inside the closure (jobs, mailer,
        // hooks) can register callbacks without the `Db`.
        let registry: Arc<Mutex<Vec<CommitCallback>>> = Arc::new(Mutex::new(Vec::new()));

        // Mirrors `tx`, but begins IMMEDIATE instead of deferred.
        let result = AFTER_COMMIT_REGISTRY
            .scope(
                registry.clone(),
                self.tx_timeouts
                    .scope(scoped_immediate_transaction(&mut self.conn, f)),
            )
            .await
            .map_err(Into::into);

        guard.disarmed = true;

        // Callbacks run in registration order on a detached task; their errors never
        // affect the committed tx. A transactional test's outer transaction rolls back,
        // so its callbacks are dropped.
        if result.is_ok() {
            let callbacks: Vec<CommitCallback> = {
                let mut reg = registry
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                std::mem::take(&mut *reg)
            };

            if !callbacks.is_empty() && !self.is_test_tx {
                let _ = spawn_committed_after_commit_callbacks(callbacks);
            }
        }

        result
    }

    /// Run an async closure inside a database transaction with explicit
    /// [`TxOptions`] — isolation level, read-only/deferrable mode, and automatic
    /// retry of transient serialization failures (`40001`) and deadlocks
    /// (`40P01`).
    ///
    /// Commits when the closure returns `Ok(_)`, rolls back when it returns
    /// `Err(_)`. On a retryable failure with attempts remaining, the whole
    /// closure is re-run after a capped exponential backoff with jitter.
    ///
    /// # The closure must be re-runnable
    ///
    /// **Because the closure can run more than once, it must be free of
    /// side effects that are not themselves transactional (or must be
    /// idempotent).** Database work is rolled back between attempts, and
    /// after-commit callbacks from failed attempts are discarded — but any
    /// non-database side effect in the closure body (logging aside — external
    /// API calls, channel sends, in-memory mutation) will re-execute on each
    /// retry. Keep such effects out of the closure, or gate them on the final
    /// success.
    ///
    /// # Observability
    ///
    /// The transaction runs under a `db.transaction` span carrying
    /// `db.isolation` and the final `db.tx.attempts` count. Each retry also
    /// increments [`TX_RETRIES_TOTAL`]; an exhausted retry budget increments
    /// [`TX_RETRY_EXHAUSTED_TOTAL`].
    ///
    /// # Errors
    ///
    /// Returns [`AutumnError`] under the same conditions as [`Db::tx`]. A
    /// non-retryable error is returned immediately; when the retry budget is
    /// exhausted, the **final** underlying error is returned (never swallowed).
    ///
    /// Under the `sqlite` feature there is no transaction builder that can
    /// enforce `READ ONLY`, so a request carrying [`TxOptions::read_only`]
    /// returns an unsupported-options error **before the closure runs** rather
    /// than silently executing a writable transaction (which would let writes
    /// commit under a read-only contract). A normal read-write transaction is
    /// unaffected. The Postgres path enforces read-only via the transaction
    /// builder and never rejects.
    #[allow(clippy::too_many_lines)]
    // The Postgres path re-borrows `f` per retry attempt (`&mut f`); the SQLite
    // path consumes it once, so `mut` is unused there.
    #[cfg_attr(feature = "sqlite", allow(unused_mut))]
    pub async fn tx_with<'a, T, E, F>(
        &'a mut self,
        opts: TxOptions,
        mut f: F,
    ) -> Result<T, crate::error::AutumnError>
    where
        T: Send + 'a,
        E: From<diesel::result::Error> + Send + Sync + 'a,
        crate::error::AutumnError: From<E>,
        // `&mut RuntimeConnection`, not `&mut PooledConnection`: isolation levels need
        // `build_transaction()`, which only `AsyncPgConnection` has.
        F: for<'r> FnMut(
                &'r mut RuntimeConnection,
            ) -> scoped_futures::ScopedBoxFuture<'a, 'r, Result<T, E>>
            + Send
            + 'a,
    {
        if self.tx_poisoned {
            return Err(crate::error::AutumnError::service_unavailable_msg(
                "Database connection is in an invalid transaction state",
            ));
        }
        if self.tx_depth > 0 {
            return Err(crate::error::AutumnError::bad_request_msg(
                NESTED_TX_MESSAGE,
            ));
        }
        reject_ambient_after_commit_registry_for_tx()?;

        // SQLite cannot enforce `READ ONLY` here: the arm below runs a plain writable
        // transaction, so writes would commit under a read-only contract. Reject instead.
        // `PRAGMA query_only` is not an option: `custom_setup` runs only on create, so a
        // leaked `query_only = ON` would poison the pooled connection for its lifetime.
        #[cfg(feature = "sqlite")]
        if opts.read_only {
            return Err(crate::error::AutumnError::bad_request_msg(
                "SQLite runtime does not support read-only transactions \
                 (TxOptions::read_only); this build cannot enforce read-only \
                 semantics on SQLite. Remove the read_only option or run on \
                 Postgres.",
            ));
        }

        self.tx_depth += 1;
        let mut guard = TxDepthGuard {
            depth: &mut self.tx_depth,
            poisoned: &mut self.tx_poisoned,
            disarmed: false,
        };

        let span = tracing::info_span!(
            "db.transaction",
            db.system = DB_SYSTEM,
            db.isolation = opts.isolation.as_str(),
            db.tx.attempts = tracing::field::Empty,
        );

        if self.is_test_tx {
            // A transactional `TestApp` is already inside the harness's outer transaction,
            // and Postgres rejects `SET TRANSACTION ISOLATION LEVEL` in a subtransaction.
            // Nest via `SAVEPOINT` like `Db::tx` and run the closure once; the isolation,
            // read-only, deferrable and retry options do not apply inside it.
            let registry: Arc<Mutex<Vec<CommitCallback>>> = Arc::new(Mutex::new(Vec::new()));
            let timeouts = self.tx_timeouts;
            let conn: &mut RuntimeConnection = &mut self.conn;
            let result = AFTER_COMMIT_REGISTRY
                .scope(
                    registry,
                    timeouts.scope(scoped_transaction::<T, E, _, _>(conn, f)),
                )
                .instrument(span.clone())
                .await
                .map_err(Into::into);

            span.record("db.tx.attempts", 1u32);
            guard.disarmed = true;
            // As in `Db::tx`, a test transaction drops its after-commit callbacks.
            return result;
        }

        // SQLite has no isolation-level builder and no serialization-failure retry, so
        // the closure runs once in a plain transaction. Those options are Postgres-only.
        #[cfg(feature = "sqlite")]
        {
            let registry: Arc<Mutex<Vec<CommitCallback>>> = Arc::new(Mutex::new(Vec::new()));
            let timeouts = self.tx_timeouts;
            let conn: &mut RuntimeConnection = &mut self.conn;
            let result: Result<T, E> = AFTER_COMMIT_REGISTRY
                .scope(
                    registry.clone(),
                    timeouts.scope(scoped_transaction::<T, E, _, _>(conn, f)),
                )
                .instrument(span.clone())
                .await;
            span.record("db.tx.attempts", 1u32);
            guard.disarmed = true;
            // The Postgres loop below is cfg'd out, so this `match` is the tail expression.
            match result {
                Ok(value) => {
                    let callbacks: Vec<CommitCallback> = {
                        let mut reg = registry
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        std::mem::take(&mut *reg)
                    };
                    if !callbacks.is_empty() {
                        let _ = spawn_committed_after_commit_callbacks(callbacks);
                    }
                    Ok(value)
                }
                Err(user_error) => Err(crate::error::AutumnError::from(user_error)),
            }
        }

        #[cfg(not(feature = "sqlite"))]
        {
            let max_attempts = opts.effective_max_attempts();
            let mut attempt: u32 = 0;

            let outcome: Result<T, crate::error::AutumnError> = loop {
                attempt += 1;

                // Fresh per attempt: a rolled-back attempt's callbacks drop with it.
                let registry: Arc<Mutex<Vec<CommitCallback>>> = Arc::new(Mutex::new(Vec::new()));

                let attempt_result: Result<T, E> = {
                    // Borrow `f` before `build_transaction()`: `TransactionBuilder::run`
                    // bounds the closure by the connection borrow, so `&mut f` must start
                    // first or this fails to compile.
                    let f_ref = &mut f;

                    let mut builder = self.conn.build_transaction();
                    builder = match opts.isolation {
                        IsolationLevel::ReadCommitted => builder.read_committed(),
                        IsolationLevel::RepeatableRead => builder.repeatable_read(),
                        IsolationLevel::Serializable => builder.serializable(),
                    };
                    if opts.read_only {
                        builder = builder.read_only();
                    }
                    if opts.deferrable {
                        builder = builder.deferrable();
                    }

                    // The builder sends its own `BEGIN ...`, so the timeouts go
                    // first inside the closure (#3057).
                    let set_local = self.tx_timeouts.set_local_sql();
                    AFTER_COMMIT_REGISTRY
                        .scope(
                            registry.clone(),
                            builder.run::<T, E, _>(async move |conn| {
                                if let Some(sql) = set_local {
                                    session_timeout::send_without_reply(conn, &sql).await?;
                                }
                                f_ref(conn).await
                            }),
                        )
                        .instrument(span.clone())
                        .await
                };

                match attempt_result {
                    Ok(value) => {
                        // `is_test_tx` returned above, so these callbacks always spawn.
                        let callbacks: Vec<CommitCallback> = {
                            let mut reg = registry
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            std::mem::take(&mut *reg)
                        };
                        if !callbacks.is_empty() {
                            let _ = spawn_committed_after_commit_callbacks(callbacks);
                        }
                        break Ok(value);
                    }
                    Err(e) => {
                        let ae = crate::error::AutumnError::from(e);
                        let retryable = is_retryable_txn_error(&ae);
                        match retry_decision(attempt, max_attempts, retryable) {
                            RetryDecision::Retry => {
                                let retries_total = record_tx_retry();
                                let delay = retry_backoff_delay(
                                    opts.initial_backoff,
                                    opts.max_backoff,
                                    attempt,
                                );
                                tracing::debug!(
                                    parent: &span,
                                    attempt,
                                    max_attempts,
                                    delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                                    autumn.tx.retries_total = retries_total,
                                    "retrying transaction after serialization/deadlock failure"
                                );
                                tokio::time::sleep(delay).await;
                            }
                            RetryDecision::Stop => {
                                if retryable {
                                    let exhausted_total = record_tx_retry_exhausted();
                                    tracing::warn!(
                                        parent: &span,
                                        attempt,
                                        max_attempts,
                                        autumn.tx.retry_exhausted_total = exhausted_total,
                                        "transaction retry budget exhausted; returning final error"
                                    );
                                }
                                break Err(ae);
                            }
                        }
                    }
                }
            };

            span.record("db.tx.attempts", attempt);
            guard.disarmed = true;
            outcome
        }
    }
}

impl std::ops::Deref for Db {
    type Target = RuntimeConnection;
    fn deref(&self) -> &Self::Target {
        assert!(
            !self.tx_poisoned,
            "Db connection is poisoned due to a cancelled/dropped transaction"
        );
        &self.conn
    }
}

impl std::ops::DerefMut for Db {
    fn deref_mut(&mut self) -> &mut Self::Target {
        assert!(
            !self.tx_poisoned,
            "Db connection is poisoned due to a cancelled/dropped transaction"
        );
        &mut self.conn
    }
}

/// The per-route DB metrics key, `"METHOD /matched/path"`.
///
/// A matched route keeps the request's method and axum's shared
/// [`MatchedPath`](axum::extract::MatchedPath) (an `Arc<str>`) and is composed
/// only when written — at record time, into a stack buffer — instead of a fresh
/// `String` per `Db` extraction. Anything already composed (an unmatched
/// request's raw path, a shard-tagged label) is kept as-is.
#[derive(Clone)]
pub(crate) enum RouteKey {
    /// A route axum matched: the method plus its shared matched-path template.
    Matched {
        method: axum::http::Method,
        path: axum::extract::MatchedPath,
    },
    /// A key composed up front, written verbatim.
    Composed(String),
}

impl std::fmt::Display for RouteKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Matched { method, path } => write!(f, "{method} {}", path.as_str()),
            Self::Composed(key) => f.pad(key),
        }
    }
}

/// The OpenTelemetry `db.system` value of the runtime backend. The `sqlite`
/// feature makes the whole runtime `SQLite`.
const DB_SYSTEM: &str = if cfg!(feature = "sqlite") {
    "sqlite"
} else {
    "postgresql"
};

/// Everything required to check out and instrument a pooled connection.
///
/// Shared by the plain [`Db`] extractor and shard-routed checkouts so that
/// every connection — regardless of which pool it came from — gets the same
/// span, interceptor, statement-timeout, and slow-query treatment.
pub(crate) struct DbCheckoutParams<'a> {
    /// Pool to check the connection out of.
    pub pool: &'a Pool<RuntimeConnection>,
    /// Role label surfaced to [`DbConnectionInterceptor`]s, e.g. `"primary"`
    /// or `"shard:<name>:primary"`.
    pub pool_name: &'a str,
    /// Shard name recorded on the `db.connection` span, when routed.
    pub shard: Option<&'a str>,
    /// Resolved statement timeout (route override already merged with the
    /// global config). `None` sends `DEFAULT`, so the timeout of the role or
    /// the database applies. Zero turns the timeout off.
    pub statement_timeout: Option<std::time::Duration>,
    /// `idle_in_transaction_session_timeout` for this connection's
    /// transactions. `None` disables it.
    pub idle_in_transaction_timeout: Option<std::time::Duration>,
    /// `"METHOD /matched/path"` key used for per-route DB metrics.
    pub route_key: Option<RouteKey>,
    pub metrics: Option<crate::middleware::MetricsCollector>,
    pub slow_query_threshold: std::time::Duration,
    pub interceptors: Vec<std::sync::Arc<dyn crate::interceptor::DbConnectionInterceptor>>,
    /// Why this app's pools cannot record capture traffic, from the state's
    /// topology (see [`DatabaseTopology::capture_gap`]); `None` when they can.
    #[cfg(all(feature = "reporting", not(feature = "sqlite")))]
    pub capture_gap: Option<std::sync::Arc<str>>,
    /// The app's injected clock, supplying the checkout-to-release timing and
    /// the per-statement query timer. Threaded through so connection latency is
    /// virtual (and reproducible) under a `#[sim_test]` instead of being read
    /// from a raw `std::time::Instant`.
    pub clock: std::sync::Arc<dyn crate::time::ClockSource>,
}

/// The capsule attribution marker to merge into the checkout round trip, or
/// `None` when this checkout has nothing to attribute.
///
/// Scope presence is per-request, per-app truth: a scope only exists under a
/// capture-enabled router's `CaptureLayer`, so two apps with different capture
/// settings in one process cannot disturb each other. A scope-free checkout
/// sends nothing — stale bindings are cleared by the recording pool's own
/// create/recycle hooks, which run before any borrower's first statement
/// (#1598, F2). An id that would not survive interpolation yields `None`
/// rather than a quoted-string escape (F24).
///
/// `capture_gap` is the app's own pool truth: when the topology could not be
/// built with recording pools (TLS, a custom provider), the scope is noted
/// and truncated instead — there is no recorder on the wire for a marker to
/// reach.
#[cfg(not(feature = "sqlite"))]
fn capsule_checkout_marker(capture_gap: Option<&str>) -> Option<String> {
    #[cfg(feature = "reporting")]
    {
        let scope = crate::capsule::current_scope()?;
        if let Some(reason) = capture_gap {
            // Record why the capsule has no DB tape for this app.
            crate::capsule::record_db::note_db_capture_unavailable(&scope, reason);
            return None;
        }
        Some(scope.id().to_owned())
            .filter(|id| crate::capsule::is_valid_scope_id(id))
            .and_then(|id| crate::capsule::wire::marker_set_sql(&id))
    }
    #[cfg(not(feature = "reporting"))]
    {
        let _ = capture_gap;
        None
    }
}

/// Await a pool checkout and record its wait time (issue #3064). The wait runs
/// from the checkout request to a connection or an error. A checkout timeout
/// is the most important signal, so the code records a failed checkout too.
async fn timed_pool_wait<T>(
    clock: &dyn crate::time::ClockSource,
    metrics: Option<&crate::middleware::MetricsCollector>,
    checkout: impl std::future::Future<Output = T>,
) -> T {
    let start = clock.monotonic();
    let result = checkout.await;
    if let Some(metrics) = metrics {
        metrics.record_db_pool_wait(clock.monotonic().saturating_duration_since(start));
    }
    result
}

impl Db {
    /// Check a connection out of `params.pool` with full instrumentation.
    ///
    /// This is the single code path behind the [`Db`] extractor and all
    /// shard-routed checkouts: span creation, checkout interceptors,
    /// `SET statement_timeout`, and the metrics captured for the
    /// long-hold warning on `Drop`.
    #[allow(
        clippy::too_many_lines,
        reason = "one checkout sequence; the deadline wait (#3058) is one more step"
    )]
    pub(crate) async fn checkout(params: DbCheckoutParams<'_>) -> Result<Self, AutumnError> {
        // `SET statement_timeout` is a Postgres GUC. SQLite rejects it, which would
        // 503 every `Db` route, so everything around it is gated off under `sqlite`.

        // The span lasts until `Db` drops, so it measures the whole connection hold,
        // not just `pool.get()`.
        let span = tracing::info_span!(
            "db.connection",
            // In order of name: the JSON log then writes them without sorting.
            db.pool = params.pool_name,
            db.shard = tracing::field::Empty,
            db.system = DB_SYSTEM,
            otel.kind = "client",
        );
        if let Some(shard) = params.shard {
            span.record("db.shard", shard);
        }

        // Capsule capture covers only the control topology's pools (#1598); shard pools
        // bypass the capture factory. Flag the gap before checkout so replay refuses the
        // capsule whether or not a connection is obtained.
        #[cfg(all(feature = "reporting", not(feature = "sqlite")))]
        if params.shard.is_some() {
            crate::capsule::record_db::note_shard_capture_gap();
        }

        // SQLite has no wire capture, so a capsule for a DB-using request is incomplete.
        #[cfg(all(feature = "reporting", feature = "sqlite"))]
        crate::capsule::note_backend_capture_gap();

        // The tenant's share of the pool (#3072). Take it before the pool
        // checkout, so a tenant at its cap does not hold a connection.
        let tenant_permit = crate::bulkhead::acquire_db_permit().inspect_err(|_| {
            if let Some(metrics) = &params.metrics {
                metrics.record_tenant_db_rejection();
            }
        })?;

        let pool = params.pool;
        let mut checkout_future: std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<PooledConnection, AutumnError>> + Send + '_,
            >,
        > = Box::pin(async move {
            // Staging fault injection (#3071). Inert outside a fault scope.
            crate::fault_injection::inject(crate::fault_injection::FaultTarget::Database)
                .await
                .map_err(|fault| AutumnError::service_unavailable_msg(fault.to_string()))?;
            POOL_CHECKOUT.scope((), pool.get()).await.map_err(|e| {
                tracing::error!("Failed to acquire database connection: {e}");
                AutumnError::service_unavailable_msg(e.to_string())
            })
        });
        for interceptor in &params.interceptors {
            let ctx = crate::interceptor::DbCheckoutContext {
                pool_name: params.pool_name.to_string(),
            };
            checkout_future = interceptor.intercept_checkout(ctx, checkout_future);
        }

        // The request deadline (#3058) bounds only the wait for a connection, not
        // `statement_timeout`: a session setting would leak to the connection's next user.
        // `bounded` checks the deadline before each poll, so an expired request never
        // takes an idle connection.
        let mut conn = timed_pool_wait(
            params.clock.as_ref(),
            params.metrics.as_ref(),
            crate::deadline::bounded(checkout_future.instrument(span.clone())),
        )
        .await
        .map_err(|crate::deadline::DeadlineExceeded| {
            AutumnError::service_unavailable(crate::deadline::DeadlineStopped(
                "request deadline exceeded while waiting for a database connection",
            ))
        })??;

        #[cfg(not(feature = "sqlite"))]
        let timeout_ms = params.statement_timeout.map(pg_timeout_ms);

        // A devtools request leases its sink to this checkout's timer; see `Db::devtools_lease`.
        let devtools_lease = REQUEST_DEVTOOLS_CAPTURE.try_with(|_| Arc::new(())).ok();

        // Install the timer only when a lane (Server-Timing, test capture, cost metering)
        // is active: `set_instrumentation` replaces the connection's instrumentation and
        // would clobber an app's `set_default_instrumentation`. A fresh timer also replaces
        // a stale one from a prior request (deadpool never resets it on recycle), and goes
        // in before the `SET` below so a stale timer cannot record it into another request.
        // A stale timer on an unobserved request is a no-op: `on_start` probes the lanes.
        #[cfg(feature = "db")]
        {
            use diesel_async::AsyncConnection as _;
            if request_db_lane_active() {
                conn.set_instrumentation(RequestQueryTimer::with_clock(
                    std::sync::Arc::clone(&params.clock),
                    devtools_lease.as_ref(),
                ));
            }
        }

        // The `SET` is on the wire ahead of the handler's first statement; nothing waits for
        // its reply. With capsule capture armed (#1598), the attribution marker rides in the
        // same message, and the reply is awaited so that the recorder has filed it before the
        // handler's own statements.
        #[cfg(not(feature = "sqlite"))]
        {
            use diesel_async::SimpleAsyncConnection as _;
            #[cfg(feature = "reporting")]
            let capture_gap = params.capture_gap.as_deref();
            #[cfg(not(feature = "reporting"))]
            let capture_gap = None;
            let set = match capsule_checkout_marker(capture_gap) {
                Some(marker) => {
                    conn.batch_execute(&format!(
                        "SET statement_timeout = {}; {marker}",
                        PgTimeout(timeout_ms)
                    ))
                    .await
                }
                None => set_session_timeout(&mut conn, timeout_ms).await,
            };
            set.map_err(|e| {
                tracing::error!(
                    "Failed to set database statement_timeout to {}: {e}",
                    PgTimeout(timeout_ms)
                );
                AutumnError::service_unavailable_msg(format!("Database initialization error: {e}"))
            })?;
        }

        let start_time = params.clock.monotonic();
        let is_test_tx = params
            .interceptors
            .iter()
            .any(|i| i.is_transactional_test());

        Ok(Self {
            conn: HeldConnection::new(conn),
            span,
            tx_depth: 0,
            tx_poisoned: false,
            route_key: params.route_key,
            metrics: params.metrics,
            slow_query_threshold: params.slow_query_threshold,
            start_time,
            clock: params.clock,
            is_test_tx,
            tx_timeouts: TxTimeouts::new(
                params.statement_timeout,
                params.idle_in_transaction_timeout,
            ),
            devtools_lease,
            _tenant_permit: tenant_permit,
        })
    }

    /// Check a plain, uninstrumented connection out of `pool` for use in tests.
    ///
    /// Unlike the request extractor, this applies no interceptors, statement
    /// timeout, or route metrics — it exists so integration tests can drive
    /// [`Db::tx`] / [`Db::tx_with`] directly against a [`crate::test::TestDb`]
    /// pool without spinning up a full `TestApp`.
    ///
    /// # Errors
    ///
    /// Returns [`AutumnError`] if a connection cannot be acquired from `pool`.
    #[cfg(feature = "test-support")]
    pub async fn connect_for_test(pool: &Pool<RuntimeConnection>) -> Result<Self, AutumnError> {
        Self::checkout(DbCheckoutParams {
            pool,
            pool_name: "test",
            shard: None,
            statement_timeout: None,
            idle_in_transaction_timeout: None,
            route_key: None,
            metrics: None,
            slow_query_threshold: std::time::Duration::from_millis(500),
            interceptors: Vec::new(),
            #[cfg(all(feature = "reporting", not(feature = "sqlite")))]
            capture_gap: None,
            // Test-only path against a bare pool, with no `AppState` to supply a clock.
            clock: std::sync::Arc::clone(&DEFAULT_SYSTEM_CLOCK),
        })
        .await
    }
}

/// Request-derived context shared by every `Db`-producing extractor.
///
/// Captures the route-override statement timeout, the matched-path metrics
/// key, and the state-held instrumentation handles so shard-routed
/// checkouts behave identically to the plain [`Db`] extractor.
#[derive(Clone)]
pub(crate) struct RequestDbContext {
    pub statement_timeout: Option<std::time::Duration>,
    pub idle_in_transaction_timeout: Option<std::time::Duration>,
    pub route_key: Option<RouteKey>,
    pub metrics: Option<crate::middleware::MetricsCollector>,
    pub slow_query_threshold: std::time::Duration,
    pub interceptors: Vec<std::sync::Arc<dyn crate::interceptor::DbConnectionInterceptor>>,
    /// The app's injected clock, carried so a shard-routed checkout times on
    /// the same seam the plain `Db` extractor does.
    pub clock: std::sync::Arc<dyn crate::time::ClockSource>,
}

impl RequestDbContext {
    pub(crate) fn from_parts<S: DbState>(parts: &axum::http::request::Parts, state: &S) -> Self {
        note_route_statement_timeout(parts);
        let timeout_override = parts.extensions.get::<StatementTimeout>().copied();
        // A matched route reuses axum's shared `MatchedPath`, so no `String` is built per
        // extraction. Only an unmatched (fallback) request formats its raw path.
        let route_key = parts
            .extensions
            .get::<axum::extract::MatchedPath>()
            .map_or_else(
                || RouteKey::Composed(format!("{} {}", parts.method, parts.uri.path())),
                |path| RouteKey::Matched {
                    method: parts.method.clone(),
                    path: path.clone(),
                },
            );
        let limits = state.checkout_limits();
        Self {
            statement_timeout: timeout_override.map(|t| t.0).or(limits.statement_timeout),
            idle_in_transaction_timeout: limits.idle_in_transaction_timeout,
            route_key: Some(route_key),
            metrics: state.metrics().cloned(),
            slow_query_threshold: limits.slow_query_threshold,
            interceptors: state.db_interceptors(),
            clock: state.clock(),
        }
    }
}

/// A database checkout that is *prepared* but not yet *taken*.
///
/// `Db` is a `FromRequestParts` extractor. Axum runs it before the
/// `FromRequest` body extractor (`Form`, `Json`, `Multipart`, ...). A handler
/// that takes `Db` before a body extractor holds a pooled connection for as
/// long as the client takes to send its body. The client controls that
/// delay. A few slow uploads can pin every connection in `pool_size` and
/// stop all other database work.
///
/// `LazyDb` fixes this. Use it instead of `Db` in a handler that also takes a
/// body extractor, in the same argument position:
///
/// ```rust,no_run
/// use autumn_web::prelude::*;
///
/// #[post("/comments")]
/// async fn post_comment(
///     lazy_db: LazyDb,
///     axum::extract::Form(form): axum::extract::Form<CommentForm>,
/// ) -> AutumnResult<&'static str> {
///     let mut db = lazy_db.checkout().await?;
///     save_comment(&mut db, &form.body).await?;
///     Ok("posted")
/// }
///
/// # #[derive(serde::Deserialize)]
/// # struct CommentForm { body: String }
/// # async fn save_comment(_db: &mut Db, _body: &str) -> AutumnResult<()> { Ok(()) }
/// ```
///
/// Axum still runs `LazyDb::from_request_parts` before the body is read. But
/// extraction only records what a checkout will need: the pool handle,
/// statement timeout, route key, metrics, interceptors, clock. No connection
/// is taken until the handler calls [`LazyDb::checkout`], after the body
/// extractor has already run.
///
/// That guarantee assumes the body extractor actually reads the body during
/// extraction — true for `Form` and `Json`, which buffer the whole body
/// before the handler runs. It is **not** true for [`Multipart`]: extracting
/// it does not read anything, and each field only streams in as the handler
/// calls [`Multipart::next_field`] and reads from the returned field. Calling
/// `checkout()` before that loop, the way the example above calls it right
/// after a `Form` extractor, checks out a connection and then holds it for
/// the loop's whole duration — exactly the pinning `LazyDb` exists to avoid.
/// Call `checkout()` only after every field this handler needs has been
/// fully read (buffered to memory or staged to disk), not before the loop
/// that reads them.
///
/// [`Multipart`]: crate::extract::Multipart
/// [`Multipart::next_field`]: crate::extract::Multipart::next_field
pub struct LazyDb {
    pool: Pool<RuntimeConnection>,
    ctx: RequestDbContext,
    #[cfg(all(feature = "reporting", not(feature = "sqlite")))]
    capture_gap: Option<std::sync::Arc<str>>,
}

impl LazyDb {
    /// Take the connection. Call this once the request body has been read.
    ///
    /// # Errors
    ///
    /// Returns [`AutumnError`] when the pool cannot hand out a connection —
    /// the same failure [`Db`]'s own extractor would return, just reported
    /// here instead of at extraction time.
    pub async fn checkout(self) -> Result<Db, AutumnError> {
        let result = Db::checkout(DbCheckoutParams {
            pool: &self.pool,
            pool_name: "primary",
            shard: None,
            statement_timeout: self.ctx.statement_timeout,
            idle_in_transaction_timeout: self.ctx.idle_in_transaction_timeout,
            route_key: self.ctx.route_key,
            metrics: self.ctx.metrics,
            slow_query_threshold: self.ctx.slow_query_threshold,
            interceptors: self.ctx.interceptors,
            #[cfg(all(feature = "reporting", not(feature = "sqlite")))]
            capture_gap: self.capture_gap,
            clock: self.ctx.clock,
        })
        .await;
        // Same read-your-writes bookkeeping as the eager extractor, done when the
        // connection is actually taken.
        if result.is_ok() {
            crate::read_your_writes::mark_write();
        }
        result
    }
}

impl<S> FromRequestParts<S> for LazyDb
where
    S: DbState + Send + Sync,
{
    type Rejection = AutumnError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        // The pool is resolved here, so a misconfigured app still fails at
        // extraction exactly as it does with `Db`. Only the checkout moves.
        let pool = state
            .pool()
            .ok_or_else(|| AutumnError::service_unavailable_msg("Database not configured"))?
            .clone();
        Ok(Self {
            pool,
            ctx: RequestDbContext::from_parts(parts, state),
            #[cfg(all(feature = "reporting", not(feature = "sqlite")))]
            capture_gap: state.db_capture_gap(),
        })
    }
}

impl<S> FromRequestParts<S> for Db
where
    S: DbState + Send + Sync,
{
    type Rejection = AutumnError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        let pool = state
            .pool()
            .ok_or_else(|| AutumnError::service_unavailable_msg("Database not configured"))?;
        let ctx = RequestDbContext::from_parts(parts, state);

        let result = Self::checkout(DbCheckoutParams {
            pool,
            pool_name: "primary",
            shard: None,
            statement_timeout: ctx.statement_timeout,
            idle_in_transaction_timeout: ctx.idle_in_transaction_timeout,
            route_key: ctx.route_key,
            metrics: ctx.metrics,
            slow_query_threshold: ctx.slow_query_threshold,
            interceptors: ctx.interceptors,
            #[cfg(all(feature = "reporting", not(feature = "sqlite")))]
            capture_gap: state.db_capture_gap(),
            clock: ctx.clock,
        })
        .await;
        // Marks the read-your-writes task-local; a no-op when `read_your_writes = "off"`.
        if result.is_ok() {
            crate::read_your_writes::mark_write();
        }
        result
    }
}

/// Why a capsule is not complete when a request uses a role pool.
#[cfg(all(feature = "reporting", not(feature = "sqlite")))]
const BOUNDARY_CAPTURE_GAP: &str = "a [database.roles] pool does not record capture traffic";

/// A [`Db`] connection as the database role of boundary `B`.
///
/// The connection comes from
/// [`AppState::pool_for::<B>()`](crate::state::AppState::pool_for). With
/// `[database.roles.<B::NAME>]` set, the database refuses a query on a table
/// outside the grant of that role. With no `[database.roles]`, it is the
/// primary connection.
///
/// ```rust,no_run
/// use autumn_web::db::BoundaryDb;
/// use autumn_web::db_roles::Boundary;
/// use autumn_web::prelude::*;
///
/// pub struct Marketing;
///
/// impl Boundary for Marketing {
///     const NAME: &'static str = "marketing";
/// }
///
/// #[get("/campaigns/count")]
/// async fn count(mut db: BoundaryDb<Marketing>) -> AutumnResult<String> {
///     let _conn: &mut Db = &mut db;
///     Ok("ok".to_owned())
/// }
/// ```
pub struct BoundaryDb<B> {
    db: Db,
    boundary: std::marker::PhantomData<fn() -> B>,
}

impl<B> BoundaryDb<B> {
    /// The inner connection.
    #[must_use]
    pub fn into_inner(self) -> Db {
        self.db
    }
}

impl<B> std::ops::Deref for BoundaryDb<B> {
    type Target = Db;

    fn deref(&self) -> &Db {
        &self.db
    }
}

impl<B> std::ops::DerefMut for BoundaryDb<B> {
    fn deref_mut(&mut self) -> &mut Db {
        &mut self.db
    }
}

impl<S, B> FromRequestParts<S> for BoundaryDb<B>
where
    S: DbState + Send + Sync,
    B: crate::db_roles::Boundary,
{
    type Rejection = AutumnError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        let pool = state.boundary_pool(B::NAME).ok_or_else(|| {
            AutumnError::service_unavailable_msg(format!(
                "Database role for boundary `{}` not configured",
                B::NAME
            ))
        })?;
        let ctx = RequestDbContext::from_parts(parts, state);
        let db = Db::checkout(DbCheckoutParams {
            pool: &pool,
            pool_name: B::NAME,
            shard: None,
            statement_timeout: ctx.statement_timeout,
            idle_in_transaction_timeout: ctx.idle_in_transaction_timeout,
            route_key: ctx.route_key,
            metrics: ctx.metrics,
            slow_query_threshold: ctx.slow_query_threshold,
            interceptors: ctx.interceptors,
            #[cfg(all(feature = "reporting", not(feature = "sqlite")))]
            capture_gap: if state.boundary_roles_configured() {
                Some(std::sync::Arc::from(BOUNDARY_CAPTURE_GAP))
            } else {
                state.db_capture_gap()
            },
            clock: ctx.clock,
        })
        .await?;
        crate::read_your_writes::mark_write();
        Ok(Self {
            db,
            boundary: std::marker::PhantomData,
        })
    }
}

impl Db {
    /// Return the connection to the pool, or close it if it is in a
    /// transaction (#3844).
    ///
    /// Postgres rolls back when the socket closes and releases the locks. A
    /// connection returned to the pool would keep them.
    fn release_connection(&mut self) {
        // First, so no statement on the pooled connection reaches this request.
        self.devtools_lease = None;
        if !self.conn.release(self.is_test_tx) {
            return;
        }
        if let Some(metrics) = &self.metrics {
            metrics.record_db_connection_discarded();
        }
        let _entered = self.span.enter();
        if let Some(route) = &self.route_key {
            tracing::warn!(route = %route, "{DISCARDED_MESSAGE}");
        } else {
            tracing::warn!("{DISCARDED_MESSAGE}");
        }
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        self.release_connection();
        if let (Some(route_key), Some(metrics)) = (&self.route_key, &self.metrics) {
            let elapsed = self
                .clock
                .monotonic()
                .saturating_duration_since(self.start_time);
            let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);

            // The hold is not a query, so it is recorded under the route alone. The
            // `"<route> SELECT"` query key is deprecated and gets the same sample. Remove it
            // next release; dashboards should move to `db_connection_holds`. Keys are built on
            // the stack: this runs once per `Db`.
            match route_key {
                RouteKey::Matched { method, path } => {
                    metrics.record_db_release(method.as_str(), path.as_str(), elapsed_ms);
                }
                RouteKey::Composed(key) => {
                    metrics.record_db_connection_hold_fmt(format_args!("{key}"), elapsed_ms);
                    metrics.record_db_query_fmt(format_args!("{key} SELECT"), elapsed_ms);
                }
            }
            // Not recorded in the Server-Timing accumulator: `elapsed` is the whole
            // checkout-to-release window, not one query. It would inflate `db;dur` and the
            // query count, and double-count queries `run_instrumented` already records.

            // A long hold covers all work in it (a fan-out, say), not one query, so it gets
            // its own message and no `sql` field. The span adds `db.pool` and `db.shard`.
            if elapsed >= self.slow_query_threshold {
                let _entered = self.span.enter();
                tracing::warn!(
                    route = %route_key,
                    held_ms = elapsed_ms,
                    "database connection held past slow_query_threshold"
                );
            }
        }
    }
}

// ----------------------------------------------------------------------------
// DatabasePoolProvider — tier-1 boot-time replaceable pool factory
// ----------------------------------------------------------------------------

/// Pluggable boot-time database pool factory.
///
/// Replace the default `deadpool + diesel-async` factory with a custom
/// strategy (custom metrics wrapper, circuit breaker, separate pools per
/// shard, etc.) by implementing this trait and installing it on the
/// [`AppBuilder`](crate::app::AppBuilder) via
/// [`with_pool_provider`](crate::app::AppBuilder::with_pool_provider).
///
/// The trait abstracts the *factory*, not the pool *type* — the return type is
/// fixed at `Pool<AsyncPgConnection>` for now. Swapping to a different backend
/// (e.g. `MySQL`, `SQLite`) would require generic `Pool<C>` propagation through
/// `Db` / `DbState` / `AppState` and is intentionally out of scope.
///
/// Providers that only implement [`DatabasePoolProvider::create_pool`] still
/// participate in primary/replica topology: the default
/// [`DatabasePoolProvider::create_topology`] uses the custom primary pool and
/// builds the configured replica role with Autumn's deadpool factory. Override
/// `create_topology` when both roles need custom construction.
///
/// # Example
///
/// ```rust,no_run
/// use autumn_web::config::DatabaseConfig;
/// use autumn_web::db::{DatabasePoolProvider, PoolError};
/// use diesel_async::AsyncPgConnection;
/// use diesel_async::pooled_connection::deadpool::Pool;
///
/// pub struct MetricsPoolProvider;
///
/// impl DatabasePoolProvider for MetricsPoolProvider {
///     async fn create_pool(
///         &self,
///         config: &DatabaseConfig,
///     ) -> Result<Option<Pool<AsyncPgConnection>>, PoolError> {
///         // Wrap the default pool with custom metrics, then return it.
///         autumn_web::db::create_pool(config)
///     }
/// }
/// ```
pub trait DatabasePoolProvider: Send + Sync + 'static {
    /// Create a connection pool from the resolved [`DatabaseConfig`].
    ///
    /// Returning `Ok(None)` signals that the application should run without a
    /// database — useful for static-site / API-gateway use cases or for
    /// disabling the DB in test contexts.
    fn create_pool(
        &self,
        config: &DatabaseConfig,
    ) -> impl std::future::Future<Output = Result<Option<Pool<RuntimeConnection>>, PoolError>> + Send;

    /// Create primary and optional replica pools from the resolved
    /// [`DatabaseConfig`].
    ///
    /// The default implementation preserves the provider's custom primary pool
    /// and builds a replica pool when `database.replica_url` is configured.
    ///
    /// # Errors
    ///
    /// Returns [`PoolError`] if either configured role cannot be built.
    fn create_topology(
        &self,
        config: &DatabaseConfig,
    ) -> impl std::future::Future<Output = Result<Option<DatabaseTopology>, PoolError>> + Send {
        async move {
            let Some(primary) = self.create_pool(config).await? else {
                return Ok(None);
            };

            // A provider that overrides only `create_pool` still gets its replica built
            // here, so enforce the SQLite-replica rule too: a distinct or in-memory
            // `replica_url` would boot two unrelated databases and route reads to an empty
            // replica. A pool for a `None` primary URL has nothing to compare, so skip it.
            #[cfg(feature = "sqlite")]
            if let (Some(primary_url), Some(replica_url)) = (
                config.effective_primary_url(),
                config.replica_url.as_deref(),
            ) {
                reject_unusable_sqlite_replica(primary_url, replica_url)?;
            }

            let replica = config
                .replica_url
                .as_deref()
                .map(|url| {
                    build_pool(
                        url,
                        config.effective_replica_pool_size(),
                        config.connect_timeout_secs,
                        config.sqlite_tuning(),
                    )
                })
                .transpose()?;

            Ok(Some(DatabaseTopology::from_pools(primary, replica)))
        }
    }

    /// Create one shard's [`DatabaseTopology`] from its
    /// `[[database.shards]]` entry.
    ///
    /// The default implementation uses Autumn's deadpool factory for both
    /// roles. Override to decorate per-shard pools (metrics wrappers,
    /// circuit breakers) the same way `create_pool` decorates the control
    /// role.
    ///
    /// # Errors
    ///
    /// Returns [`PoolError`] if either configured role cannot be built.
    fn create_shard_topology(
        &self,
        shard: &crate::config::ShardConfig,
        defaults: &DatabaseConfig,
    ) -> impl std::future::Future<Output = Result<DatabaseTopology, PoolError>> + Send {
        async move { create_shard_topology(shard, defaults) }
    }
}

/// Default [`DatabasePoolProvider`] — the `deadpool + diesel-async` factory.
///
/// Delegates to the free function [`create_pool`]. This is the provider used
/// when no override is installed via
/// [`with_pool_provider`](crate::app::AppBuilder::with_pool_provider).
#[derive(Debug, Default, Clone, Copy)]
pub struct DieselDeadpoolPoolProvider;

impl DieselDeadpoolPoolProvider {
    /// Construct a new default provider.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl DatabasePoolProvider for DieselDeadpoolPoolProvider {
    async fn create_pool(
        &self,
        config: &DatabaseConfig,
    ) -> Result<Option<Pool<RuntimeConnection>>, PoolError> {
        create_pool(config)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn positive_timeouts_never_disable_the_limit() {
        use std::time::Duration;
        assert_eq!(super::pg_timeout_ms(Duration::ZERO), 0);
        assert_eq!(super::pg_timeout_ms(Duration::from_nanos(1)), 1);
        assert_eq!(
            super::pg_timeout_ms(Duration::MAX),
            super::PG_TIMEOUT_MAX_MS
        );
    }

    /// Each case of the release rule (#3844).
    #[test]
    fn discard_on_release_closes_only_an_app_transaction() {
        use super::discard_on_release;
        assert!(
            discard_on_release(false, true),
            "an open app transaction closes"
        );
        assert!(
            !discard_on_release(false, false),
            "a clean connection goes back"
        );
        assert!(
            !discard_on_release(true, true),
            "a transactional test keeps its connection"
        );
        assert!(!discard_on_release(true, false));
    }

    /// A `SQLite` pool and a `Db` from it that records into `metrics`.
    #[cfg(feature = "sqlite")]
    async fn sqlite_db(
        metrics: &crate::middleware::MetricsCollector,
    ) -> (super::Pool<super::RuntimeConnection>, super::Db) {
        let pool = super::create_pool(&crate::config::DatabaseConfig {
            primary_url: Some("sqlite::memory:".into()),
            ..Default::default()
        })
        .expect("sqlite pool builds")
        .expect("url configured");
        let db = super::Db::checkout(super::DbCheckoutParams {
            pool: &pool,
            pool_name: "primary",
            shard: None,
            statement_timeout: None,
            idle_in_transaction_timeout: None,
            route_key: Some(super::RouteKey::Composed("POST /cancel".to_owned())),
            metrics: Some(metrics.clone()),
            slow_query_threshold: std::time::Duration::from_secs(60),
            interceptors: Vec::new(),
            clock: std::sync::Arc::clone(&super::DEFAULT_SYSTEM_CLOCK),
        })
        .await
        .expect("checkout");
        (pool, db)
    }

    /// A `Db` dropped inside a cancelled `Db::tx` closes its connection (#3844).
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_cancelled_tx_closes_its_connection() {
        use diesel_async::RunQueryDsl as _;
        use scoped_futures::ScopedFutureExt as _;

        let metrics = crate::middleware::MetricsCollector::new();
        let (pool, mut db) = sqlite_db(&metrics).await;
        let (started, on_started) = tokio::sync::oneshot::channel::<()>();
        let tx = db.tx(move |conn| {
            async move {
                diesel::sql_query("SELECT 1").execute(conn).await?;
                let _ = started.send(());
                std::future::pending::<()>().await;
                Ok::<_, diesel::result::Error>(())
            }
            .scope_boxed()
        });
        tokio::select! {
            result = tx => panic!("the transaction must not finish: {result:?}"),
            _ = on_started => {}
        }
        drop(db);

        assert_eq!(pool.status().size, 0, "the connection must not go back");
        assert_eq!(metrics.snapshot().db_connections_discarded_total, 1);
    }

    /// A cancelled `Db::tx_immediate` closes its connection too.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_cancelled_tx_immediate_closes_its_connection() {
        use diesel_async::RunQueryDsl as _;
        use scoped_futures::ScopedFutureExt as _;

        let metrics = crate::middleware::MetricsCollector::new();
        let (pool, mut db) = sqlite_db(&metrics).await;
        let (started, on_started) = tokio::sync::oneshot::channel::<()>();
        let tx = db.tx_immediate(move |conn| {
            async move {
                diesel::sql_query("SELECT 1").execute(conn).await?;
                let _ = started.send(());
                std::future::pending::<()>().await;
                Ok::<_, diesel::result::Error>(())
            }
            .scope_boxed()
        });
        tokio::select! {
            result = tx => panic!("the transaction must not finish: {result:?}"),
            _ = on_started => {}
        }
        drop(db);

        assert_eq!(pool.status().size, 0, "the connection must not go back");
        assert_eq!(metrics.snapshot().db_connections_discarded_total, 1);
    }

    /// A poisoned `Db` whose transaction rolled back keeps its connection.
    /// Closing it would delete an in-memory `SQLite` database.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_rolled_back_panic_keeps_its_connection() {
        use futures::FutureExt as _;
        use scoped_futures::ScopedFutureExt as _;

        let metrics = crate::middleware::MetricsCollector::new();
        let (pool, mut db) = sqlite_db(&metrics).await;
        let panicked = std::panic::AssertUnwindSafe(db.tx_immediate(|_conn| {
            async move {
                assert!(!std::hint::black_box(true), "closure panics");
                Ok::<_, diesel::result::Error>(())
            }
            .scope_boxed()
        }))
        .catch_unwind()
        .await;
        assert!(panicked.is_err(), "the panic goes on after the rollback");
        drop(db);

        assert_eq!(pool.status().size, 1, "a clean connection goes back");
        assert_eq!(metrics.snapshot().db_connections_discarded_total, 0);
    }

    /// A raw pooled connection in [`super::HeldConnection`] gets the same
    /// check: an open diesel transaction closes it on drop.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_held_connection_closes_an_open_transaction() {
        use diesel_async::AsyncConnection as _;

        let metrics = crate::middleware::MetricsCollector::new();
        let (pool, db) = sqlite_db(&metrics).await;
        drop(db);
        assert_eq!(pool.status().size, 1);

        let mut held = super::HeldConnection::new(pool.get().await.expect("checkout"));
        let (started, on_started) = tokio::sync::oneshot::channel::<()>();
        let tx = held.transaction(async move |_conn| {
            let _ = started.send(());
            std::future::pending::<()>().await;
            Ok::<_, diesel::result::Error>(())
        });
        tokio::select! {
            result = tx => panic!("the transaction must not finish: {result:?}"),
            _ = on_started => {}
        }
        drop(held);

        assert_eq!(pool.status().size, 0, "the connection must not go back");
    }

    /// A `Db` whose transaction finished returns its connection.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_finished_tx_returns_its_connection() {
        use diesel_async::RunQueryDsl as _;
        use scoped_futures::ScopedFutureExt as _;

        let metrics = crate::middleware::MetricsCollector::new();
        let (pool, mut db) = sqlite_db(&metrics).await;
        db.tx(|conn| {
            async move {
                diesel::sql_query("SELECT 1").execute(conn).await?;
                Ok::<_, diesel::result::Error>(())
            }
            .scope_boxed()
        })
        .await
        .expect("commit");
        drop(db);

        assert_eq!(pool.status().size, 1, "the connection goes back");
        assert_eq!(metrics.snapshot().db_connections_discarded_total, 0);
    }

    /// The logs of one `Db` that `route` holds for `held` on a ticking clock,
    /// with a `500ms` slow-query threshold.
    #[cfg(feature = "sqlite")]
    async fn logs_after_a_hold(
        route: &str,
        held: std::time::Duration,
    ) -> Vec<crate::log::capture::CapturedLogEntry> {
        hold_with_metrics(route, held, crate::middleware::MetricsCollector::new()).await
    }

    /// As [`logs_after_a_hold`], but the `Db` records into `metrics`.
    #[cfg(feature = "sqlite")]
    async fn hold_with_metrics(
        route: &str,
        held: std::time::Duration,
        metrics: crate::middleware::MetricsCollector,
    ) -> Vec<crate::log::capture::CapturedLogEntry> {
        use crate::log::capture::{LogBuffer, LogCaptureLayer};
        use crate::log::filter::ParameterFilter;
        use tracing_subscriber::layer::SubscriberExt as _;

        let pool = super::create_pool(&crate::config::DatabaseConfig {
            primary_url: Some("sqlite::memory:".into()),
            ..Default::default()
        })
        .expect("sqlite pool builds")
        .expect("url configured");
        let clock = crate::time::TickingClock::starting_at(jiff::Timestamp::UNIX_EPOCH);
        let logs = LogBuffer::new(16, ParameterFilter::default());
        let subscriber = tracing_subscriber::registry().with(LogCaptureLayer::new(logs.clone()));
        let _guard = tracing::dispatcher::set_default(&tracing::Dispatch::new(subscriber));

        let db = super::Db::checkout(super::DbCheckoutParams {
            pool: &pool,
            pool_name: "primary",
            shard: None,
            statement_timeout: None,
            idle_in_transaction_timeout: None,
            route_key: Some(super::RouteKey::Composed(route.to_owned())),
            metrics: Some(metrics),
            slow_query_threshold: std::time::Duration::from_millis(500),
            interceptors: Vec::new(),
            clock: std::sync::Arc::new(clock.clone()),
        })
        .await
        .expect("checkout");
        clock.advance(held);
        drop(db);
        logs.snapshot(None, None)
    }

    /// The hold goes in `db_connection_holds` under the route. The old
    /// `"<route> SELECT"` query key stays for one release, with the same
    /// sample. It is deprecated.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_connection_hold_is_recorded_as_a_hold() {
        let metrics = crate::middleware::MetricsCollector::new();
        hold_with_metrics(
            "POST /census",
            std::time::Duration::from_millis(6653),
            metrics.clone(),
        )
        .await;

        let snap = metrics.snapshot();
        assert_eq!(
            snap.db_connection_holds.len(),
            1,
            "{:?}",
            snap.db_connection_holds
        );
        let hold = &snap.db_connection_holds["POST /census"];
        assert_eq!(hold.count, 1);
        assert_eq!(hold.p50_ms, 6653);

        let legacy = &snap.db_queries["POST /census SELECT"];
        assert_eq!(legacy.count, 1, "the deprecated key stays one release");
        assert_eq!(legacy.p50_ms, 6653);
        assert_eq!(snap.db_queries.len(), 1, "{:?}", snap.db_queries);
    }

    /// The metric records a short hold too. Only the log uses the threshold.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_short_connection_hold_is_recorded() {
        let metrics = crate::middleware::MetricsCollector::new();
        hold_with_metrics(
            "GET /fast",
            std::time::Duration::from_millis(3),
            metrics.clone(),
        )
        .await;
        assert_eq!(
            metrics.snapshot().db_connection_holds["GET /fast"].p50_ms,
            3
        );
    }

    /// A handler that holds `Db` across a long fan-out must not log the hold as
    /// one query with `sql: "SELECT ?"`. The hold gets its own event.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_long_connection_hold_is_not_logged_as_a_query() {
        let entries =
            logs_after_a_hold("POST /census", std::time::Duration::from_millis(6653)).await;
        assert!(
            entries.iter().all(|e| e.message != "slow database query"),
            "a hold is not a query: {entries:?}"
        );
        let held: Vec<_> = entries
            .iter()
            .filter(|e| e.message.contains("connection held"))
            .collect();
        assert_eq!(held.len(), 1, "{entries:?}");
        let event = held[0];
        assert_eq!(event.level, "WARN");
        assert_eq!(event.fields["route"], "POST /census");
        assert_eq!(event.fields["held_ms"], 6653);
        assert!(!event.fields.contains_key("sql"), "{event:?}");
    }

    /// Spans name the backend that runs. A `SQLite` fleet said `postgresql`.
    #[test]
    fn db_system_names_the_runtime_backend() {
        let expected = if cfg!(feature = "sqlite") {
            "sqlite"
        } else {
            "postgresql"
        };
        assert_eq!(super::DB_SYSTEM, expected);
    }

    /// A hold under the threshold logs nothing.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_short_connection_hold_logs_nothing() {
        let entries = logs_after_a_hold("GET /fast", std::time::Duration::from_millis(499)).await;
        assert!(
            entries
                .iter()
                .all(|e| !e.message.contains("connection held")),
            "{entries:?}"
        );
    }

    /// An unset timeout is `DEFAULT`, so a role or database value applies. A
    /// configured zero is `0`, which turns the timeout off.
    #[test]
    fn tx_timeouts_send_default_for_an_unset_timeout() {
        use std::time::Duration;
        let sql = |statement, idle| super::TxTimeouts::new(statement, idle).set_local_sql();
        assert_eq!(sql(None, None), None);
        assert_eq!(
            sql(None, Some(Duration::from_secs(60))).as_deref(),
            Some(
                "SET LOCAL statement_timeout = DEFAULT; \
                 SET LOCAL idle_in_transaction_session_timeout = 60000"
            )
        );
        assert_eq!(
            sql(Some(Duration::ZERO), Some(Duration::MAX)).as_deref(),
            Some(
                "SET LOCAL statement_timeout = 0; \
                 SET LOCAL idle_in_transaction_session_timeout = 2147483647"
            )
        );
        assert_eq!(
            sql(Some(Duration::from_secs(30)), None).as_deref(),
            Some(
                "SET LOCAL statement_timeout = 30000; \
                 SET LOCAL idle_in_transaction_session_timeout = DEFAULT"
            )
        );
    }

    /// The request defaults are in scope for the synchronous inner call and
    /// for the inner future. A route override in the future changes them.
    #[tokio::test]
    async fn tx_timeouts_layer_scopes_the_inner_call_and_future() {
        use std::time::Duration;
        use tower::{Layer as _, Service as _, ServiceExt as _};

        let defaults = super::TxTimeouts::new(Some(Duration::from_secs(30)), None);
        let mut svc = super::TxTimeoutsLayer::new(defaults).layer(tower::service_fn(
            |_req: axum::extract::Request| {
                let at_call = super::TxTimeouts::current();
                async move {
                    let before = super::TxTimeouts::current();
                    super::note_statement_timeout(super::StatementTimeout(Duration::from_secs(90)));
                    Ok::<_, std::convert::Infallible>((
                        at_call,
                        before,
                        super::TxTimeouts::current(),
                    ))
                }
            },
        ));

        let request = axum::extract::Request::new(axum::body::Body::empty());
        let (at_call, before, after) = svc.ready().await.unwrap().call(request).await.unwrap();

        assert_eq!(at_call, Some(defaults), "in scope for the inner call");
        assert_eq!(before, Some(defaults), "in scope for the inner future");
        assert_eq!(
            after,
            Some(super::TxTimeouts::new(Some(Duration::from_secs(90)), None)),
            "a route override changes the request value"
        );
        assert_eq!(
            super::TxTimeouts::current(),
            None,
            "no scope after the request"
        );
    }

    /// A `database` fault fails the checkout before the pool dials.
    #[cfg(not(feature = "sqlite"))]
    #[tokio::test]
    async fn an_injected_database_fault_fails_the_checkout() {
        use crate::fault_injection::{FaultKind, FaultRule, FaultTarget, with_faults};

        let config = crate::config::DatabaseConfig {
            primary_url: Some("postgres://127.0.0.1:1/faults".to_owned()),
            connect_timeout_secs: 1,
            ..Default::default()
        };
        let pool = super::create_pool(&config)
            .expect("a lazy pool builds")
            .expect("a URL is set");
        let checkout = super::Db::checkout(super::DbCheckoutParams {
            pool: &pool,
            pool_name: "primary",
            shard: None,
            statement_timeout: None,
            idle_in_transaction_timeout: None,
            route_key: None,
            metrics: None,
            slow_query_threshold: std::time::Duration::from_millis(500),
            interceptors: Vec::new(),
            #[cfg(feature = "reporting")]
            capture_gap: None,
            clock: std::sync::Arc::clone(&super::DEFAULT_SYSTEM_CLOCK),
        });
        let rules = [FaultRule::new(FaultTarget::Database, FaultKind::Error, 1.0)];
        let Err(error) = with_faults(&rules, checkout).await else {
            panic!("the injected fault must fail the checkout");
        };
        assert!(error.to_string().contains("fault injection"), "{error}");
    }

    /// A scheduled task or a job has no request scope. The background scope
    /// gives its framework transactions the app's configured timeouts.
    #[tokio::test]
    async fn background_work_gets_the_configured_tx_timeouts() {
        use std::time::Duration;
        struct Configured;
        impl super::DbState for Configured {
            fn pool(&self) -> Option<&super::Pool<super::RuntimeConnection>> {
                None
            }
            fn statement_timeout(&self) -> Option<Duration> {
                Some(Duration::from_secs(30))
            }
            fn idle_in_transaction_timeout(&self) -> Option<Duration> {
                Some(Duration::from_secs(60))
            }
        }
        assert_eq!(super::TxTimeouts::current(), None);
        let inside = super::scope_background_tx_timeouts(&Configured, async {
            super::TxTimeouts::current()
        })
        .await;
        assert_eq!(
            inside,
            Some(super::TxTimeouts::new(
                Some(Duration::from_secs(30)),
                Some(Duration::from_secs(60))
            ))
        );
    }

    /// After-commit callbacks run on a spawned task, which inherits no
    /// task-locals. The spawner carries the timeouts in scope into it.
    #[tokio::test]
    async fn after_commit_callbacks_keep_the_tx_timeouts() {
        use std::time::Duration;
        struct Configured;
        impl super::DbState for Configured {
            fn pool(&self) -> Option<&super::Pool<super::RuntimeConnection>> {
                None
            }
            fn statement_timeout(&self) -> Option<Duration> {
                Some(Duration::from_secs(30))
            }
        }
        let seen = std::sync::Arc::new(std::sync::Mutex::new(None));
        let seen_in_callback = std::sync::Arc::clone(&seen);
        let callback: super::CommitCallback = Box::new(move || {
            Box::pin(async move {
                *seen_in_callback.lock().expect("lock") = super::TxTimeouts::current();
                Ok(())
            })
        });
        let drain = super::scope_background_tx_timeouts(&Configured, async move {
            super::spawn_committed_after_commit_callbacks(vec![callback])
        })
        .await
        .expect("a callback was registered");
        drain.await.expect("callback task");
        assert_eq!(
            *seen.lock().expect("lock"),
            Some(super::TxTimeouts::new(Some(Duration::from_secs(30)), None))
        );
    }

    /// #2351 item 3: a callback the application registers runs on a detached
    /// task. Capture cannot see its effects, so the capsule says so.
    #[cfg(feature = "reporting")]
    #[tokio::test]
    async fn a_registered_after_commit_callback_marks_the_capsule_incomplete() {
        let scope = std::sync::Arc::new(crate::capsule::CaptureScope::new(
            "after-commit".to_owned(),
            std::sync::Arc::new(crate::capsule::CaptureSettings::default()),
            std::sync::Arc::new(crate::log::filter::ParameterFilter::default()),
        ));
        let registry: std::sync::Arc<std::sync::Mutex<Vec<super::CommitCallback>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        crate::capsule::capture::with_capture_scope(
            std::sync::Arc::clone(&scope),
            super::AFTER_COMMIT_REGISTRY.scope(std::sync::Arc::clone(&registry), async {
                super::register_after_commit(|| async { Ok(()) }).await;
            }),
        )
        .await;
        // A registration alone is not detached work: a rolled-back transaction drops
        // its callbacks.
        assert!(!scope.is_truncated());
        let callbacks = std::mem::take(&mut *registry.lock().expect("registry"));
        let drain =
            crate::capsule::capture::with_capture_scope(std::sync::Arc::clone(&scope), async {
                super::spawn_committed_after_commit_callbacks(callbacks)
            })
            .await;
        drain.expect("a callback was spawned").await.expect("runs");
        assert!(scope.is_truncated(), "the commit spawns detached work");
    }

    /// Codex review on #3222: a callback is built only after the one before
    /// it completes, inside the drain task.
    #[tokio::test]
    async fn after_commit_callbacks_are_built_in_order_after_the_last_one_ran() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let callback = |name: &'static str| -> super::CommitCallback {
            let log = std::sync::Arc::clone(&log);
            Box::new(move || {
                log.lock().expect("log").push(format!("build {name}"));
                Box::pin(async move {
                    tokio::task::yield_now().await;
                    log.lock().expect("log").push(format!("run {name}"));
                    Ok(())
                })
            })
        };
        let drain =
            super::spawn_committed_after_commit_callbacks(vec![callback("one"), callback("two")]);
        drain.expect("a drain task").await.expect("runs");
        assert_eq!(
            *log.lock().expect("log"),
            ["build one", "run one", "build two", "run two"]
        );
    }

    /// Codex review on #3222: a rolled-back `register_after_commit` callback
    /// does not mark a later commit's capsule incomplete.
    #[cfg(feature = "reporting")]
    #[tokio::test]
    async fn a_rolled_back_registration_does_not_mark_a_later_commit() {
        let scope = std::sync::Arc::new(crate::capsule::CaptureScope::new(
            "after-commit".to_owned(),
            std::sync::Arc::new(crate::capsule::CaptureSettings::default()),
            std::sync::Arc::new(crate::log::filter::ParameterFilter::default()),
        ));
        let registry: std::sync::Arc<std::sync::Mutex<Vec<super::CommitCallback>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        crate::capsule::capture::with_capture_scope(
            std::sync::Arc::clone(&scope),
            super::AFTER_COMMIT_REGISTRY.scope(std::sync::Arc::clone(&registry), async {
                super::register_after_commit(|| async { Ok(()) }).await;
            }),
        )
        .await;
        // The rollback drops the callback.
        drop(std::mem::take(&mut *registry.lock().expect("registry")));
        let framework: super::CommitCallback = Box::new(|| Box::pin(async { Ok(()) }));
        let drain =
            crate::capsule::capture::with_capture_scope(std::sync::Arc::clone(&scope), async {
                super::spawn_committed_after_commit_callbacks(vec![framework])
            })
            .await;
        drain.expect("a drain task").await.expect("runs");
        assert!(!scope.is_truncated());
    }

    /// Codex review on #3222: `Mailer::deliver_later` and the
    /// `*_after_commit` job calls record their effect at registration and
    /// push their callback directly. A commit with only such callbacks keeps
    /// the capsule complete.
    #[cfg(feature = "reporting")]
    #[tokio::test]
    async fn a_recorded_framework_callback_keeps_the_capsule_complete() {
        let scope = std::sync::Arc::new(crate::capsule::CaptureScope::new(
            "after-commit".to_owned(),
            std::sync::Arc::new(crate::capsule::CaptureSettings::default()),
            std::sync::Arc::new(crate::log::filter::ParameterFilter::default()),
        ));
        let ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ran_in_callback = std::sync::Arc::clone(&ran);
        let callback: super::CommitCallback = Box::new(move || {
            Box::pin(async move {
                ran_in_callback.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            })
        });
        let drain =
            crate::capsule::capture::with_capture_scope(std::sync::Arc::clone(&scope), async {
                super::spawn_committed_after_commit_callbacks(vec![callback])
            })
            .await;
        drain.expect("a callback was spawned").await.expect("runs");
        assert!(ran.load(std::sync::atomic::Ordering::SeqCst));
        assert!(!scope.is_truncated());
    }

    /// #2351 item 3: during a replay, the callbacks get the replay tape, so
    /// their effects are served or refused and never reach live services.
    #[cfg(feature = "reporting")]
    #[tokio::test]
    async fn after_commit_callbacks_keep_the_replay_tape() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(false));
        let seen_in_callback = std::sync::Arc::clone(&seen);
        let callback: super::CommitCallback = Box::new(move || {
            Box::pin(async move {
                *seen_in_callback.lock().expect("lock") =
                    crate::capsule::effects::current_tape().is_some();
                Ok(())
            })
        });
        let tape = std::sync::Arc::new(crate::capsule::ReplayEffects::new(
            crate::capsule::CapsuleEffects::default(),
        ));
        let drain = crate::capsule::with_effect_tape(tape, async move {
            super::spawn_committed_after_commit_callbacks(vec![callback])
        })
        .await
        .expect("a callback was registered");
        drain.await.expect("callback task");
        assert!(*seen.lock().expect("lock"));
    }

    #[test]
    fn replication_adds_the_auto_checkpoint_lock_to_the_pooled_pragmas() {
        // Continuous replication (#1628) needs the replicator to be the only
        // component that ever checkpoints.
        let plain =
            super::sqlite_connection_pragmas(super::SqliteAccess::ReadWrite, SqliteTuning::OFF);
        let replicating =
            super::sqlite_connection_pragmas(super::SqliteAccess::Replicated, SqliteTuning::OFF);
        assert!(!plain.contains("wal_autocheckpoint"));
        assert!(replicating.contains("PRAGMA wal_autocheckpoint = 0"));
        for pragmas in [&plain, &replicating] {
            assert!(pragmas.contains("journal_mode = WAL"));
            assert!(pragmas.contains("foreign_keys = ON"));
            assert!(pragmas.contains("busy_timeout = 5000"));
        }

        // A read-only target still gets no writing pragmas — including under
        // replication, which cannot apply to a database nothing writes to.
        let read_only =
            super::sqlite_connection_pragmas(super::SqliteAccess::ReadOnly, SqliteTuning::OFF);
        assert!(!read_only.contains("journal_mode"));
        assert!(!read_only.contains("wal_autocheckpoint"));
        assert!(read_only.contains("foreign_keys = ON"));
    }

    /// The pragma batch of each variant: default, replicating, read-only.
    fn pragma_variants(tuning: SqliteTuning) -> [String; 3] {
        [
            super::sqlite_connection_pragmas(super::SqliteAccess::ReadWrite, tuning),
            super::sqlite_connection_pragmas(super::SqliteAccess::Replicated, tuning),
            super::sqlite_connection_pragmas(super::SqliteAccess::ReadOnly, tuning),
        ]
    }

    #[test]
    fn the_tuning_pragmas_are_absent_when_off() {
        assert_eq!(SqliteTuning::default(), SqliteTuning::OFF);
        for pragmas in pragma_variants(SqliteTuning::OFF) {
            assert!(!pragmas.contains("mmap_size"), "{pragmas}");
            assert!(!pragmas.contains("cache_size"), "{pragmas}");
        }
    }

    #[test]
    fn mmap_size_is_in_every_variant_only_when_set() {
        let tuning = SqliteTuning {
            mmap_size: 268_435_456,
            cache_size_kib: 0,
        };
        for pragmas in pragma_variants(tuning) {
            assert!(
                pragmas.contains("PRAGMA mmap_size = 268435456;"),
                "{pragmas}"
            );
            assert!(!pragmas.contains("cache_size"), "{pragmas}");
            // `busy_timeout` stays first: it covers the statements after it.
            assert!(
                pragmas.starts_with("PRAGMA busy_timeout = 5000;"),
                "{pragmas}"
            );
        }
    }

    #[test]
    fn cache_size_kib_is_a_negative_cache_size_only_when_set() {
        let tuning = SqliteTuning {
            mmap_size: 0,
            cache_size_kib: 524_288,
        };
        for pragmas in pragma_variants(tuning) {
            // A negative `cache_size` is in KiB, not in pages.
            assert!(
                pragmas.contains("PRAGMA cache_size = -524288;"),
                "{pragmas}"
            );
            assert!(!pragmas.contains("mmap_size"), "{pragmas}");
        }
    }

    #[test]
    fn the_tuning_pragmas_clamp_values_sqlite_cannot_read() {
        // A config built in code skips validation. SQLite reads `cache_size`
        // as a 32-bit integer and sets 0 on overflow, so clamp it.
        let tuning = SqliteTuning {
            mmap_size: u64::MAX,
            cache_size_kib: u64::MAX,
        };
        for pragmas in pragma_variants(tuning) {
            assert!(
                pragmas.contains(&format!("PRAGMA mmap_size = {};", i64::MAX)),
                "{pragmas}"
            );
            assert!(
                pragmas.contains(&format!("PRAGMA cache_size = -{};", i32::MAX)),
                "{pragmas}"
            );
        }
    }

    #[cfg(not(feature = "sqlite"))]
    #[test]
    fn a_postgres_pool_warns_only_when_sqlite_tuning_is_set() {
        assert!(!warn_if_sqlite_tuning_on_postgres(SqliteTuning::OFF));
        assert!(warn_if_sqlite_tuning_on_postgres(SqliteTuning {
            mmap_size: 1,
            cache_size_kib: 0,
        }));
        assert!(warn_if_sqlite_tuning_on_postgres(SqliteTuning {
            mmap_size: 0,
            cache_size_kib: 1,
        }));
    }

    #[test]
    fn the_tuning_pragmas_run_on_a_real_connection() {
        use diesel::connection::{Connection as _, SimpleConnection as _};

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("tuned.db");
        let mut conn = diesel::SqliteConnection::establish(&path.display().to_string()).unwrap();
        let tuning = SqliteTuning {
            mmap_size: 64 * 1024 * 1024,
            cache_size_kib: 4096,
        };
        conn.batch_execute(&super::sqlite_connection_pragmas(
            super::SqliteAccess::ReadWrite,
            tuning,
        ))
        .unwrap();
        assert_eq!(
            sqlite_pragma_value(&mut conn, "mmap_size"),
            64 * 1024 * 1024
        );
        assert_eq!(sqlite_pragma_value(&mut conn, "cache_size"), -4096);
    }

    /// Read `mmap_size` or `cache_size` from a plain connection.
    fn sqlite_pragma_value(conn: &mut diesel::SqliteConnection, pragma: &str) -> i64 {
        use diesel::RunQueryDsl as _;
        #[derive(diesel::QueryableByName)]
        struct MmapSize {
            #[diesel(sql_type = diesel::sql_types::BigInt)]
            mmap_size: i64,
        }
        #[derive(diesel::QueryableByName)]
        struct CacheSize {
            #[diesel(sql_type = diesel::sql_types::BigInt)]
            cache_size: i64,
        }
        let query = diesel::sql_query(format!("PRAGMA {pragma}"));
        match pragma {
            "mmap_size" => query.get_result::<MmapSize>(conn).unwrap().mmap_size,
            "cache_size" => query.get_result::<CacheSize>(conn).unwrap().cache_size,
            other => panic!("no reader for PRAGMA {other}"),
        }
    }

    /// Continuous replication with mmap on. The replicator checkpoints, which
    /// writes the main file, while the app connection has it mapped. The app
    /// must read the checkpointed rows, and a restore must hold every row.
    #[test]
    fn replication_ships_and_restores_with_mmap_on() {
        use crate::replication::{
            FileDestination, ReplicaDestination, ReplicationSettings, ReplicationStatus,
            Replicator, restore, segment,
        };
        use diesel::RunQueryDsl as _;
        use diesel::connection::{Connection as _, SimpleConnection as _};

        #[derive(diesel::QueryableByName)]
        struct Row {
            #[diesel(sql_type = diesel::sql_types::Text)]
            v: String,
        }
        fn rows(conn: &mut diesel::SqliteConnection) -> Vec<String> {
            diesel::sql_query("SELECT v FROM t ORDER BY id")
                .load::<Row>(conn)
                .unwrap()
                .into_iter()
                .map(|r| r.v)
                .collect()
        }

        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("app.db");
        let tuning = SqliteTuning {
            mmap_size: 256 * 1024 * 1024,
            cache_size_kib: 0,
        };
        let mut app = diesel::SqliteConnection::establish(&db.display().to_string()).unwrap();
        app.batch_execute(&super::sqlite_connection_pragmas(
            super::SqliteAccess::Replicated,
            tuning,
        ))
        .unwrap();
        assert_eq!(
            sqlite_pragma_value(&mut app, "mmap_size"),
            256 * 1024 * 1024
        );
        app.batch_execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT NOT NULL);")
            .unwrap();

        let destination: Arc<dyn ReplicaDestination> =
            Arc::new(FileDestination::new(tmp.path().join("replica")).unwrap());
        let settings = ReplicationSettings {
            database_path: db,
            root: segment::root_prefix(None, "mmap"),
            sync_interval: Duration::from_secs(1),
            snapshot_interval: Duration::from_secs(3600),
            // Checkpoint often: each one writes the mapped main file.
            max_wal_bytes: 4096,
            retention: Duration::from_hours(24),
            verify_interval: None,
        };
        let root = settings.root.clone();
        let status = Arc::new(ReplicationStatus::new(destination.describe()));
        let mut replicator = Replicator::new(settings, Arc::clone(&destination), status);

        let mut expected = Vec::new();
        let mut checkpoints = 0;
        for round in 0..40 {
            let value = format!("row-{round}-{}", "x".repeat(200));
            diesel::sql_query(format!("INSERT INTO t (v) VALUES ('{value}')"))
                .execute(&mut app)
                .unwrap();
            expected.push(value);
            if replicator.tick().unwrap().checkpointed {
                checkpoints += 1;
            }
        }
        assert!(
            checkpoints > 0,
            "no checkpoint ran; the test proves nothing"
        );
        // The mapped connection reads what the checkpoints wrote.
        assert_eq!(rows(&mut app), expected);

        drop(app);
        drop(replicator);
        let restored = tmp.path().join("restored.db");
        restore::restore(destination.as_ref(), &root, None, &restored).unwrap();
        let mut conn =
            diesel::SqliteConnection::establish(&restored.display().to_string()).unwrap();
        conn.batch_execute(&super::sqlite_connection_pragmas(
            super::SqliteAccess::ReadWrite,
            tuning,
        ))
        .unwrap();
        assert_eq!(rows(&mut conn), expected);
    }

    use super::*;
    use crate::config::DatabaseConfig;

    /// A failed checkout still records its pool wait (issue #3064): a
    /// checkout timeout is the overload signal operators need most.
    #[cfg(not(feature = "sqlite"))]
    #[tokio::test]
    async fn checkout_records_pool_wait_even_on_failure() {
        let manager = diesel_async::pooled_connection::AsyncDieselConnectionManager::<
            RuntimeConnection,
        >::new("postgres://autumn:autumn@127.0.0.1:1/nothing");
        let pool = Pool::builder(manager).max_size(1).build().unwrap();
        let metrics = crate::middleware::MetricsCollector::new();

        let result = Db::checkout(DbCheckoutParams {
            pool: &pool,
            pool_name: "primary",
            shard: None,
            statement_timeout: None,
            idle_in_transaction_timeout: None,
            route_key: None,
            metrics: Some(metrics.clone()),
            slow_query_threshold: std::time::Duration::from_millis(500),
            interceptors: Vec::new(),
            #[cfg(feature = "reporting")]
            capture_gap: None,
            clock: std::sync::Arc::clone(&DEFAULT_SYSTEM_CLOCK),
        })
        .await;

        assert!(result.is_err(), "nothing listens on port 1");
        assert_eq!(metrics.db_pool_wait().count(), 1);
    }
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::time::Duration;

    // ── RequestQueryTimer / Server-Timing db accumulator tests ───

    /// The connection instrumentation records one query per completed
    /// `StartQuery`/`FinishQuery` pair into the request accumulator, summing
    /// elapsed time. Drives the extracted `on_start`/`on_finish` accounting
    /// (the `InstrumentationEvent` itself is non-exhaustive and its
    /// constructors are gated behind an unstable diesel feature, so it cannot
    /// be built in a test). Deterministic: derives finish instants from the
    /// start via `Instant + Duration`, no sleeps.
    #[cfg(feature = "db")]
    #[tokio::test]
    async fn request_query_timer_accumulates_finished_queries() {
        let timings = Arc::new(RequestDbTimings::default());
        REQUEST_DB_TIMINGS
            .scope(Arc::clone(&timings), async {
                let mut timer = RequestQueryTimer::default();

                let t0 = crate::time::MonotonicInstant::ORIGIN;
                timer.on_start(t0, || "SELECT 1".to_string());
                timer.on_finish(t0.saturating_add(Duration::from_micros(1_200)));

                let t1 = crate::time::MonotonicInstant::ORIGIN;
                timer.on_start(t1, || "UPDATE users SET name = $1".to_string());
                timer.on_finish(t1.saturating_add(Duration::from_micros(800)));

                // A stray FinishQuery with no matching StartQuery is ignored.
                timer.on_finish(crate::time::MonotonicInstant::ORIGIN);
            })
            .await;

        assert_eq!(
            timings.query_count.load(Ordering::Relaxed),
            2,
            "only completed StartQuery/FinishQuery pairs are counted"
        );
        assert_eq!(
            timings.total_us.load(Ordering::Relaxed),
            2_000,
            "elapsed times accumulate (1200µs + 800µs)"
        );
    }

    /// Issue #4301: an `UPDATE` that sets no column has no SQL. The timer does
    /// not panic on it, and does not count it.
    #[cfg(feature = "db")]
    #[tokio::test]
    async fn request_query_timer_skips_a_statement_with_no_sql() {
        use diesel::prelude::*;

        diesel::table! {
            timer_notes (id) {
                id -> Int8,
                body -> Text,
            }
        }
        let update = |body: Option<&'static str>| {
            let statement =
                diesel::update(timer_notes::table).set(body.map(|b| timer_notes::body.eq(b)));
            statement_sql(&diesel::debug_query::<RuntimeBackend, _>(&statement))
        };
        assert!(update(Some("y")).starts_with("UPDATE"));

        let timings = Arc::new(RequestDbTimings::default());
        REQUEST_DB_TIMINGS
            .scope(Arc::clone(&timings), async {
                let mut timer = RequestQueryTimer::default();
                timer.on_start(crate::time::MonotonicInstant::ORIGIN, || update(None));
                timer.on_finish(crate::time::MonotonicInstant::ORIGIN);
            })
            .await;
        assert_eq!(timings.query_count.load(Ordering::Relaxed), 0);
    }

    /// Outside a `REQUEST_DB_TIMINGS` scope the timer records nothing and does
    /// not panic — the off-request / middleware-disabled path.
    #[cfg(feature = "db")]
    #[tokio::test]
    async fn request_query_timer_is_noop_off_request() {
        let mut timer = RequestQueryTimer::default();
        let t0 = crate::time::MonotonicInstant::ORIGIN;
        timer.on_start(t0, || "SELECT 1".to_string());
        timer.on_finish(t0.saturating_add(Duration::from_micros(500)));
    }

    /// Approach-(b) guarantee: when no `REQUEST_DB_TIMINGS` scope is active,
    /// `on_start` must be a cheap no-op — it must not invoke the (allocating)
    /// SQL-formatting closure, and must leave no in-flight statement. This is
    /// what makes it safe to leave a `RequestQueryTimer` installed on a pooled
    /// connection that a later opted-out request reuses.
    #[cfg(feature = "db")]
    #[cfg(feature = "db")]
    #[test]
    fn split_bind_annotation_finds_diesels_marker_among_lookalikes() {
        // A literal marker before, and a bind marker after, the real one.
        assert_eq!(
            split_bind_annotation(r#"SELECT '-- binds: [1]' || $1 -- binds: ["x -- binds: [2]"]"#),
            (
                "SELECT '-- binds: [1]' || $1",
                Some(r#"["x -- binds: [2]"]"#)
            )
        );
        // Brackets and quotes inside values do not end the list early.
        assert_eq!(
            split_bind_annotation(r#"SELECT $1, $2 -- binds: [[1, 2], Some("]\" [")]"#),
            ("SELECT $1, $2", Some(r#"[[1, 2], Some("]\" [")]"#))
        );
        // No well-formed list: split at the first marker, which can only cut
        // the statement short.
        assert_eq!(
            split_bind_annotation("SELECT 1 -- binds: oops -- binds: [x"),
            ("SELECT 1", Some("oops -- binds: [x"))
        );
        assert_eq!(split_bind_annotation("SELECT 1"), ("SELECT 1", None));
    }

    /// A `SQLite` statement runs on a blocking thread, which sees none of the
    /// request's task-locals. The timer carries the request's devtools sink
    /// there, and stops recording once the request dropped it.
    #[cfg(feature = "db")]
    #[tokio::test]
    async fn request_query_timer_reaches_the_devtools_sink_off_task() {
        let sink = Arc::new(crate::devtools::QuerySink::for_test(false));
        let lease = Arc::new(());
        let timer = REQUEST_DEVTOOLS_CAPTURE
            .scope(Arc::clone(&sink), async {
                RequestQueryTimer::with_clock(Arc::new(crate::time::SystemClock), Some(&lease))
            })
            .await;
        let t0 = crate::time::MonotonicInstant::ORIGIN;
        let mut timer = std::thread::spawn(move || {
            let mut timer = timer;
            timer.on_start(t0, || "SELECT * FROM posts -- binds: []".to_owned());
            timer.on_finish(t0.saturating_add(Duration::from_millis(3)));
            timer
        })
        .join()
        .expect("blocking thread");
        let (queries, _, total) = sink.take_for_test();
        assert_eq!(queries.len(), 1);
        assert_eq!(queries[0].sql, "SELECT * FROM posts");
        assert_eq!(total, Duration::from_millis(3));

        // The request is over: a timer left on the pooled connection is inert.
        drop(sink);
        timer.on_start(t0, || {
            panic!("an unobserved statement must not be formatted")
        });
        timer.on_finish(t0);
    }

    /// The `Db` returned its connection while the request still runs. Another
    /// task that reuses the connection must not record into the request.
    #[cfg(feature = "db")]
    #[tokio::test]
    async fn a_released_lease_stops_the_timer_while_the_request_runs() {
        let sink = Arc::new(crate::devtools::QuerySink::for_test(false));
        let lease = Arc::new(());
        let mut timer = REQUEST_DEVTOOLS_CAPTURE
            .scope(Arc::clone(&sink), async {
                RequestQueryTimer::with_clock(Arc::new(crate::time::SystemClock), Some(&lease))
            })
            .await;
        drop(lease);
        let t0 = crate::time::MonotonicInstant::ORIGIN;
        timer.on_start(t0, || {
            panic!("a statement after release must not be formatted")
        });
        timer.on_finish(t0.saturating_add(Duration::from_millis(1)));
        let (queries, _, _) = sink.take_for_test();
        assert!(
            queries.is_empty(),
            "the sink is still alive but the lease is gone"
        );
    }

    #[tokio::test]
    async fn request_query_timer_on_start_is_cheap_noop_off_request() {
        let mut timer = RequestQueryTimer::default();
        let invoked = std::cell::Cell::new(false);
        let t0 = crate::time::MonotonicInstant::ORIGIN;
        timer.on_start(t0, || {
            invoked.set(true);
            "SELECT 1".to_string()
        });
        assert!(
            !invoked.get(),
            "off-request, on_start must not format the SQL (no allocation)"
        );
        // No in-flight statement was recorded, so on_finish is a no-op.
        timer.on_finish(t0.saturating_add(Duration::from_micros(500)));
    }

    /// The pool's recycle ping runs inside `pool.get()`, on a connection that
    /// may still carry a previous request's timer. Inside [`POOL_CHECKOUT`]
    /// the timer must not record it, or a reused connection reports one
    /// query more than the request ran.
    #[cfg(feature = "db")]
    #[tokio::test]
    async fn request_query_timer_ignores_the_pool_recycle_ping() {
        let captured = Arc::new(std::sync::Mutex::new(Vec::new()));
        let timings = Arc::new(RequestDbTimings::default());
        REQUEST_QUERY_CAPTURE
            .scope(
                Arc::clone(&captured),
                REQUEST_DB_TIMINGS.scope(Arc::clone(&timings), async {
                    // The stale timer a previous request left on the connection.
                    let mut timer = RequestQueryTimer::default();
                    let t0 = crate::time::MonotonicInstant::ORIGIN;
                    POOL_CHECKOUT
                        .scope((), async {
                            timer.on_start(t0, || "SELECT $1 -- binds: [1]".to_string());
                            timer.on_finish(t0.saturating_add(Duration::from_millis(1)));
                        })
                        .await;
                    assert_eq!(
                        timings.query_count.load(Ordering::Relaxed),
                        0,
                        "the recycle ping is not an application query"
                    );

                    timer.on_start(t0, || "SELECT * FROM users".to_string());
                    timer.on_finish(t0.saturating_add(Duration::from_millis(1)));
                    assert_eq!(timings.query_count.load(Ordering::Relaxed), 1);
                }),
            )
            .await;
        let sql: Vec<String> = captured
            .lock()
            .expect("capture lock")
            .iter()
            .map(|q| q.sql.clone())
            .collect();
        assert_eq!(sql, vec!["SELECT * FROM users".to_owned()]);
    }

    /// Regression for the stale-timer / housekeeping-`SET` bug: a pooled
    /// connection reused across requests keeps a `RequestQueryTimer` installed,
    /// and `Db::checkout` runs a `SET statement_timeout` before handing the
    /// connection over. That housekeeping `SET` must NOT be counted, or every
    /// `Server-Timing` request would report a bogus `+1 query` before any app
    /// SQL. After the `SET`, the first real `SELECT` increments the count to
    /// exactly 1 and only its latency accumulates.
    #[cfg(feature = "db")]
    #[tokio::test]
    async fn request_query_timer_excludes_checkout_statement_timeout_set() {
        let timings = Arc::new(RequestDbTimings::default());
        REQUEST_DB_TIMINGS
            .scope(Arc::clone(&timings), async {
                // A timer as it would be freshly installed at checkout.
                let mut timer = RequestQueryTimer::default();

                let t0 = crate::time::MonotonicInstant::ORIGIN;
                timer.on_start(t0, || "SET statement_timeout = 5000".to_string());
                timer.on_finish(t0.saturating_add(Duration::from_millis(3)));

                assert_eq!(
                    timings.query_count.load(Ordering::Relaxed),
                    0,
                    "the checkout SET statement_timeout must not be counted"
                );
                assert_eq!(
                    timings.total_us.load(Ordering::Relaxed),
                    0,
                    "the checkout SET contributes no latency to db;dur"
                );

                let t1 = crate::time::MonotonicInstant::ORIGIN;
                timer.on_start(t1, || "SELECT * FROM users".to_string());
                timer.on_finish(t1.saturating_add(Duration::from_micros(600)));

                assert_eq!(
                    timings.query_count.load(Ordering::Relaxed),
                    1,
                    "the real SELECT is the first counted query"
                );
                assert_eq!(
                    timings.total_us.load(Ordering::Relaxed),
                    600,
                    "only the SELECT's 600µs accumulates; the SET is excluded"
                );
            })
            .await;
    }

    /// `request_db_timing_active` — the predicate `RequestQueryTimer::on_start`
    /// probes to decide whether to record — must report `false` outside a
    /// `REQUEST_DB_TIMINGS` scope (the production / `server_timing` disabled
    /// default) and `true` inside one (the `ServerTimingLayer`-scoped request).
    /// This predicate gates two things: whether `Db::checkout` installs the
    /// timer at all (skipped off-scope so an app's own instrumentation is not
    /// clobbered), and whether a stale timer left on a reused connection does
    /// any work — with the probe `false`, `on_start` is a cheap no-op.
    ///
    /// NOTE: the real `Db::checkout` path needs a live Postgres connection,
    /// which the sandbox cannot provide, so this exercises the predicate
    /// directly.
    #[cfg(feature = "db")]
    #[tokio::test]
    async fn request_db_timing_active_reflects_scope() {
        assert!(
            !request_db_timing_active(),
            "no REQUEST_DB_TIMINGS scope active outside the ServerTimingLayer: \
             the timer records nothing"
        );

        let timings = Arc::new(RequestDbTimings::default());
        REQUEST_DB_TIMINGS
            .scope(Arc::clone(&timings), async {
                assert!(
                    request_db_timing_active(),
                    "inside a REQUEST_DB_TIMINGS scope the probe is active: \
                     the timer records queries"
                );
            })
            .await;

        assert!(
            !request_db_timing_active(),
            "the gate is false again once the scope is dropped"
        );
    }

    /// A transaction wraps its inner statements in `BEGIN`/`COMMIT`, which
    /// diesel-async runs through `batch_execute` — emitting a
    /// `StartQuery`/`FinishQuery` pair with that transaction-control SQL, just
    /// like a real query. The timer must skip those so a transaction with one
    /// real `SELECT` reports `desc="1 query"`, not `"3 queries"`, and excludes
    /// begin/commit latency from `db;dur`.
    #[cfg(feature = "db")]
    #[tokio::test]
    async fn request_query_timer_excludes_transaction_control_statements() {
        let timings = Arc::new(RequestDbTimings::default());
        REQUEST_DB_TIMINGS
            .scope(Arc::clone(&timings), async {
                let mut timer = RequestQueryTimer::default();

                // 10ms: it would dominate the total if it were counted.
                let t0 = crate::time::MonotonicInstant::ORIGIN;
                timer.on_start(t0, || "BEGIN".to_string());
                timer.on_finish(t0.saturating_add(Duration::from_millis(10)));

                let t1 = crate::time::MonotonicInstant::ORIGIN;
                timer.on_start(t1, || "SELECT * FROM users".to_string());
                timer.on_finish(t1.saturating_add(Duration::from_micros(700)));

                let t2 = crate::time::MonotonicInstant::ORIGIN;
                timer.on_start(t2, || "COMMIT".to_string());
                timer.on_finish(t2.saturating_add(Duration::from_millis(10)));
            })
            .await;

        assert_eq!(
            timings.query_count.load(Ordering::Relaxed),
            1,
            "only the real SELECT is counted; BEGIN/COMMIT are excluded"
        );
        assert_eq!(
            timings.total_us.load(Ordering::Relaxed),
            700,
            "only the SELECT's 700µs accumulates; begin/commit latency is excluded"
        );
    }

    /// The checkout install gate: `Db::checkout` calls `set_instrumentation`
    /// (which WHOLESALE REPLACES the connection's instrumentation — clobbering
    /// any app-registered `diesel::connection::set_default_instrumentation`)
    /// ONLY when `request_db_timing_active()` is true. Outside a
    /// `REQUEST_DB_TIMINGS` scope (the `server_timing`-disabled production
    /// default) the gate is false, so the guarded install is skipped and a
    /// pre-existing sentinel instrumentation is left intact. Inside a scope the
    /// timer is installed.
    ///
    /// NOTE: the real `Db::checkout` path needs a live Postgres connection the
    /// sandbox cannot provide, so this models the connection's single
    /// instrumentation slot and drives the exact gate expression from
    /// `Db::checkout`.
    #[cfg(feature = "db")]
    #[tokio::test]
    async fn checkout_installs_timer_only_when_scope_active() {
        // The connection's single instrumentation slot: "app" is an app-registered
        // `set_default_instrumentation`, "timer" is `RequestQueryTimer`. Same gate as
        // `Db::checkout`.
        fn run_checkout_gate(slot: &mut &'static str) {
            if request_db_timing_active() {
                *slot = "timer";
            }
        }

        assert!(!request_db_timing_active());
        let mut slot = "app";
        run_checkout_gate(&mut slot);
        assert_eq!(
            slot, "app",
            "off-scope checkout must NOT clobber the app's instrumentation"
        );

        let timings = Arc::new(RequestDbTimings::default());
        REQUEST_DB_TIMINGS
            .scope(Arc::clone(&timings), async {
                let mut slot = "app";
                run_checkout_gate(&mut slot);
                assert_eq!(
                    slot, "timer",
                    "inside a REQUEST_DB_TIMINGS scope autumn installs its timer"
                );
            })
            .await;
    }

    /// Unit coverage for the uncounted-statement classifier used by the timer:
    /// leading-token match is case-insensitive and covers savepoint/release, the
    /// two-word `START TRANSACTION` form, and any leading `SET` (both
    /// `SET TRANSACTION` and the checkout `SET statement_timeout` housekeeping),
    /// while real application queries are counted. `UPDATE ... SET ...` is
    /// counted because `SET` is not its leading token.
    #[cfg(feature = "db")]
    #[test]
    fn is_uncounted_statement_classifies_statements() {
        for sql in [
            "BEGIN",
            "begin",
            "  COMMIT",
            "ROLLBACK",
            "ROLLBACK TO SAVEPOINT diesel_savepoint_0",
            "SAVEPOINT diesel_savepoint_1",
            "RELEASE SAVEPOINT diesel_savepoint_0",
            "start transaction",
            "SET TRANSACTION ISOLATION LEVEL SERIALIZABLE",
            "SET statement_timeout = 5000",
            "set statement_timeout = 0",
        ] {
            assert!(
                RequestQueryTimer::is_uncounted_statement(sql),
                "{sql:?} should be treated as an uncounted housekeeping/tx statement"
            );
        }

        for sql in [
            "SELECT 1",
            "UPDATE users SET name = $1",
            "INSERT INTO t VALUES (1)",
            "DELETE FROM t WHERE id = 1",
            "",
        ] {
            assert!(
                !RequestQueryTimer::is_uncounted_statement(sql),
                "{sql:?} should be treated as a countable query"
            );
        }
    }

    /// Finding-1 regression: the capture path stores the parameterised
    /// statement WITHOUT diesel's trailing `-- binds: [...]` annotation, so the
    /// per-row executions of an N+1 pattern (which differ only in their bind
    /// values) collapse to a single template and `detect_n_plus_one` catches
    /// them. Without the strip, each `-- binds: [N]` would normalise to a
    /// distinct template and the N+1 would go undetected. Locks the fix with no
    /// live database.
    #[cfg(feature = "db")]
    #[test]
    fn strip_bind_annotation_lets_detect_n_plus_one_see_per_row_repetition() {
        use crate::inspector::{QueryRecord, detect_n_plus_one};

        // Built as `record_request_db_query` builds them: diesel's `DebugQuery`
        // output run through `strip_bind_annotation`.
        fn record(diesel_display: &str) -> QueryRecord {
            QueryRecord {
                sql: strip_bind_annotation(diesel_display).to_owned(),
                params: Vec::new(),
                elapsed_ms: 1,
                location: String::new(),
            }
        }

        // The marker and the whitespace before it go; the `$N` placeholder stays.
        assert_eq!(
            strip_bind_annotation("SELECT * FROM books WHERE author_id = $1 -- binds: [1]"),
            "SELECT * FROM books WHERE author_id = $1"
        );
        // Zero-bind annotation is stripped too.
        assert_eq!(
            strip_bind_annotation("SELECT * FROM authors -- binds: []"),
            "SELECT * FROM authors"
        );
        // No marker (transaction-control / synthetic input) → unchanged.
        assert_eq!(strip_bind_annotation("SELECT 1"), "SELECT 1");
        // A bind value holding the marker text stays out of the statement.
        assert_eq!(
            strip_bind_annotation(r#"SELECT $1 -- binds: ["a -- binds: b"]"#),
            "SELECT $1"
        );
        // The marker inside a SQL literal is part of the statement.
        assert_eq!(
            strip_bind_annotation("SELECT '-- binds: example' -- binds: []"),
            "SELECT '-- binds: example'"
        );
        assert_eq!(strip_bind_annotation("BEGIN"), "BEGIN");

        // A classic N+1: one parent query, then the same per-row child query
        // executed once per row with a different bind value each time.
        let n_plus_one = vec![
            record("SELECT * FROM authors -- binds: []"),
            record("SELECT * FROM books WHERE author_id = $1 -- binds: [1]"),
            record("SELECT * FROM books WHERE author_id = $1 -- binds: [2]"),
            record("SELECT * FROM books WHERE author_id = $1 -- binds: [3]"),
        ];
        let warning = detect_n_plus_one(&n_plus_one, 3)
            .expect("three identical per-row templates should trip the N+1 detector");
        assert_eq!(
            warning.count, 3,
            "all three per-row executions collapse to a single template"
        );
        assert_eq!(
            warning.sql_template, "select * from books where author_id = $1",
            "the reported template is the parameterised statement, bind-free"
        );

        let distinct = vec![
            record("SELECT * FROM authors -- binds: []"),
            record("SELECT * FROM books WHERE id = $1 -- binds: [1]"),
            record("UPDATE users SET name = $1 WHERE id = $2 -- binds: [\"x\", 2]"),
        ];
        assert!(
            detect_n_plus_one(&distinct, 3).is_none(),
            "three distinct query templates must not be reported as N+1"
        );
    }

    // ── after_commit tests ───────────────────────────────────────

    #[tokio::test]
    async fn register_after_commit_outside_tx_runs_eagerly() {
        let counter = Arc::new(AtomicUsize::new(0));
        let c = counter.clone();
        register_after_commit(move || async move {
            c.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .await;
        assert_eq!(counter.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn register_after_commit_eager_failure_increments_failure_counter() {
        let before = AFTER_COMMIT_FAILURES_TOTAL.load(Ordering::Relaxed);

        register_after_commit(|| async {
            Err(crate::AutumnError::internal_server_error_msg(
                "deliberate eager after-commit failure",
            ))
        })
        .await;

        let after = AFTER_COMMIT_FAILURES_TOTAL.load(Ordering::Relaxed);
        assert!(
            after > before,
            "eager after_commit failures should be counted for recovery signals"
        );
    }

    #[tokio::test]
    async fn register_after_commit_inside_scope_defers_until_drained() {
        let counter = Arc::new(AtomicUsize::new(0));
        let c = counter.clone();

        let registry = Arc::new(std::sync::Mutex::new(Vec::<CommitCallback>::new()));

        // The task-local scope stands in for `Db::tx`.
        AFTER_COMMIT_REGISTRY
            .scope(registry.clone(), async {
                register_after_commit(move || async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
                .await;
            })
            .await;

        assert_eq!(counter.load(Ordering::SeqCst), 0);

        // Stands in for the post-commit drain.
        let callbacks: Vec<CommitCallback> = {
            let mut reg = registry.lock().unwrap();
            std::mem::take(&mut *reg)
        };
        for cb in callbacks {
            cb().await.unwrap();
        }

        assert_eq!(counter.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn register_after_commit_on_rollback_callbacks_dropped() {
        let counter = Arc::new(AtomicUsize::new(0));
        let c = counter.clone();

        let registry = Arc::new(std::sync::Mutex::new(Vec::<CommitCallback>::new()));

        AFTER_COMMIT_REGISTRY
            .scope(registry.clone(), async {
                register_after_commit(move || async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
                .await;
            })
            .await;

        // A rollback drops the callbacks unrun.
        drop(registry);

        assert_eq!(counter.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn register_after_commit_callbacks_run_in_registration_order() {
        let order = Arc::new(std::sync::Mutex::new(Vec::<u32>::new()));
        let registry = Arc::new(std::sync::Mutex::new(Vec::<CommitCallback>::new()));

        let o1 = order.clone();
        let o2 = order.clone();
        let o3 = order.clone();

        AFTER_COMMIT_REGISTRY
            .scope(registry.clone(), async {
                register_after_commit(move || async move {
                    o1.lock().unwrap().push(1);
                    Ok(())
                })
                .await;
                register_after_commit(move || async move {
                    o2.lock().unwrap().push(2);
                    Ok(())
                })
                .await;
                register_after_commit(move || async move {
                    o3.lock().unwrap().push(3);
                    Ok(())
                })
                .await;
            })
            .await;

        let callbacks: Vec<CommitCallback> = {
            let mut reg = registry.lock().unwrap();
            std::mem::take(&mut *reg)
        };
        for cb in callbacks {
            cb().await.unwrap();
        }

        assert_eq!(*order.lock().unwrap(), vec![1, 2, 3]);
    }

    #[tokio::test]
    async fn production_after_commit_drain_preserves_registration_order() {
        let order = Arc::new(std::sync::Mutex::new(Vec::<u32>::new()));
        let (release_first, wait_first) = tokio::sync::oneshot::channel::<()>();

        let first_order = order.clone();
        let second_order = order.clone();
        let callbacks: Vec<CommitCallback> = vec![
            Box::new(move || {
                Box::pin(async move {
                    wait_first
                        .await
                        .expect("test should release first callback");
                    first_order.lock().unwrap().push(1);
                    Ok(())
                })
            }),
            Box::new(move || {
                Box::pin(async move {
                    second_order.lock().unwrap().push(2);
                    Ok(())
                })
            }),
        ];

        let drain = spawn_committed_after_commit_callbacks(callbacks)
            .expect("non-empty callback list should spawn a drain task");
        tokio::task::yield_now().await;

        assert_eq!(
            *order.lock().unwrap(),
            Vec::<u32>::new(),
            "later callbacks must wait for earlier callbacks to finish"
        );

        release_first
            .send(())
            .expect("first callback receiver alive");
        drain.await.expect("drain task should not panic");

        assert_eq!(*order.lock().unwrap(), vec![1, 2]);
    }

    #[tokio::test]
    async fn production_after_commit_drain_isolates_panicking_callbacks() {
        let before = AFTER_COMMIT_FAILURES_TOTAL.load(Ordering::Relaxed);
        let ran_later = Arc::new(AtomicU64::new(0));
        let later = ran_later.clone();

        let callbacks: Vec<CommitCallback> = vec![
            Box::new(|| Box::pin(async { panic!("deliberate after_commit panic") })),
            Box::new(move || {
                Box::pin(async move {
                    later.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            }),
        ];

        let drain = spawn_committed_after_commit_callbacks(callbacks)
            .expect("non-empty callback list should spawn a drain task");
        drain.await.expect("panicking callback should be isolated");

        assert_eq!(
            ran_later.load(Ordering::SeqCst),
            1,
            "later callbacks must still run after an earlier callback panics"
        );
        let after = AFTER_COMMIT_FAILURES_TOTAL.load(Ordering::Relaxed);
        assert!(
            after > before,
            "panicking after_commit callbacks must increment the failure counter"
        );
    }

    #[tokio::test]
    async fn db_tx_rejects_ambient_after_commit_registry() {
        let registry = Arc::new(std::sync::Mutex::new(Vec::<CommitCallback>::new()));

        let err = AFTER_COMMIT_REGISTRY
            .scope(registry, async {
                reject_ambient_after_commit_registry_for_tx().expect_err(
                    "starting Db::tx inside an ambient transaction registry should fail",
                )
            })
            .await;

        assert!(
            err.to_string().contains("Nested Db::tx calls"),
            "unexpected nested transaction error: {err}"
        );
    }

    #[tokio::test]
    async fn register_after_commit_callback_error_is_swallowed() {
        let registry = Arc::new(std::sync::Mutex::new(Vec::<CommitCallback>::new()));

        AFTER_COMMIT_REGISTRY
            .scope(registry.clone(), async {
                register_after_commit(|| async {
                    Err(crate::AutumnError::internal_server_error_msg(
                        "deliberate error",
                    ))
                })
                .await;
            })
            .await;

        let callbacks: Vec<CommitCallback> = {
            let mut reg = registry.lock().unwrap();
            std::mem::take(&mut *reg)
        };
        for cb in callbacks {
            let _ = cb().await;
        }
    }

    // ── Pool provider trait tests ────────────────────────────────

    /// No-op provider for tests — always returns `Ok(None)` regardless of the
    /// supplied config. Verifies the trait actually overrides the default
    /// (which would otherwise build a pool from the URL).
    struct NoOpPoolProvider;

    impl DatabasePoolProvider for NoOpPoolProvider {
        async fn create_pool(
            &self,
            _config: &DatabaseConfig,
        ) -> Result<Option<Pool<crate::db::RuntimeConnection>>, PoolError> {
            Ok(None)
        }
    }

    #[tokio::test]
    async fn pool_provider_trait_returns_supplied_pool() {
        let config = DatabaseConfig {
            url: Some("postgres://localhost/ignored".to_owned()),
            ..Default::default()
        };
        let provider = NoOpPoolProvider;
        let pool = provider
            .create_pool(&config)
            .await
            .expect("no-op provider should succeed");
        assert!(
            pool.is_none(),
            "no-op provider must override default behaviour"
        );
    }

    #[tokio::test]
    async fn default_pool_provider_matches_free_function() {
        let config = DatabaseConfig::default();
        let via_provider = DieselDeadpoolPoolProvider::new()
            .create_pool(&config)
            .await
            .expect("default provider should succeed");
        let via_function = create_pool(&config).expect("free fn should succeed");
        assert_eq!(via_provider.is_none(), via_function.is_none());
    }

    // ── Backend-neutral test targets ─────────────────────────────
    //
    // The pool/topology mechanics below are backend-independent, so they must hold on
    // whichever backend `RuntimeConnection` resolves to. `crate::test_urls::primary`
    // spells the target per backend.
    use crate::test_urls::primary as test_primary_url;

    /// A replica target to pair with `primary`.
    ///
    /// Postgres-only, and deliberately so: `database_backend_consistency`
    /// refuses any `replica_url` alongside a `SQLite` primary, so every caller is
    /// `#[cfg(not(feature = "sqlite"))]` and there is no `SQLite` spelling to
    /// give. The `SQLite` side of the replica contract lives in the
    /// `create_topology_*_sqlite_replica` tests.
    #[cfg(not(feature = "sqlite"))]
    fn test_replica_url(_primary: &str, name: &str) -> String {
        format!("postgres://localhost/{name}")
    }

    // ── Pool creation tests ──────────────────────────────────────

    // The pool checks an idle connection itself (`idle_check_hook`), so it skips the
    // round trip that deadpool's default `Verified` recycling adds to each checkout (#2485).
    #[cfg(not(feature = "sqlite"))]
    #[test]
    fn pg_manager_config_uses_fast_recycling_without_tls() {
        let config = pg_manager_config("postgres://user:pass@localhost/app");
        assert!(matches!(config.recycling_method, RecyclingMethod::Fast));
    }

    #[cfg(not(feature = "sqlite"))]
    #[test]
    fn pg_manager_config_uses_fast_recycling_with_tls() {
        let config = pg_manager_config("postgres://user:pass@localhost/app?sslmode=require");
        assert!(matches!(config.recycling_method, RecyclingMethod::Fast));
    }

    #[tokio::test]
    async fn default_pool_provider_respects_url_config() {
        let config = DatabaseConfig {
            url: Some(test_primary_url("test")),
            ..Default::default()
        };
        let provider = DieselDeadpoolPoolProvider::new();
        let pool = provider
            .create_pool(&config)
            .await
            .expect("default provider should succeed");
        assert!(
            pool.is_some(),
            "default provider should return Some when url is provided"
        );
    }

    #[test]
    fn create_pool_with_no_url_returns_none() {
        let config = DatabaseConfig::default();
        let pool = create_pool(&config).expect("should not fail with no URL");
        assert!(pool.is_none());
    }

    #[test]
    fn create_pool_with_url_returns_some() {
        let config = DatabaseConfig {
            url: Some(test_primary_url("test")),
            ..Default::default()
        };
        let pool = create_pool(&config).expect("should build pool from valid config");
        assert!(pool.is_some());
    }

    // The default (Postgres) build has no SQLite runtime pool, so a SQLite target
    // refuses at boot with a message naming the `--features sqlite` build.
    #[cfg(not(feature = "sqlite"))]
    #[test]
    fn create_pool_with_sqlite_url_fails_fast() {
        let config = DatabaseConfig {
            url: Some("sqlite:///var/lib/app.db".into()),
            ..Default::default()
        };
        // The Ok variant (`Option<Pool>`) is not `Debug`, so match rather than
        // use `expect_err`.
        let Err(err) = create_pool(&config) else {
            panic!("sqlite target must refuse at pool build");
        };
        assert!(
            matches!(err, PoolError::UnsupportedBackend(_)),
            "expected UnsupportedBackend, got: {err:?}"
        );
        let msg = err.to_string();
        assert!(
            msg.contains("SQLite") && msg.contains("--features sqlite"),
            "message must be actionable and name the sqlite build, got: {msg}"
        );
    }

    #[cfg(not(feature = "sqlite"))]
    #[test]
    fn create_topology_with_sqlite_url_fails_fast() {
        let config = DatabaseConfig {
            primary_url: Some("sqlite::memory:".into()),
            ..Default::default()
        };
        let Err(err) = create_topology(&config) else {
            panic!("sqlite target must refuse at topology build");
        };
        assert!(matches!(err, PoolError::UnsupportedBackend(_)), "{err:?}");
    }

    // Under `--features sqlite` the same targets that refuse above instead build
    // a real pool/topology over `SyncConnectionWrapper<SqliteConnection>`.
    #[cfg(feature = "sqlite")]
    #[test]
    fn create_pool_with_sqlite_url_builds_under_feature() {
        let config = DatabaseConfig {
            primary_url: Some("sqlite::memory:".into()),
            ..Default::default()
        };
        let pool = create_pool(&config).expect("sqlite pool builds under the feature");
        assert!(pool.is_some(), "a configured sqlite url yields a pool");
    }

    // A Postgres URL in a sqlite build is a misconfiguration and must refuse.
    #[cfg(feature = "sqlite")]
    #[test]
    fn create_pool_with_postgres_url_refuses_under_sqlite_feature() {
        let config = DatabaseConfig {
            url: Some("postgres://localhost/test".into()),
            ..Default::default()
        };
        let Err(err) = create_pool(&config) else {
            panic!("a Postgres url must refuse under the sqlite feature");
        };
        assert!(matches!(err, PoolError::UnsupportedBackend(_)), "{err:?}");
    }

    // The end-to-end contract the helper exists for: no refusal this module
    // produces may carry a password into the boot log.
    #[cfg(feature = "sqlite")]
    #[test]
    fn pool_refusals_never_echo_a_password() {
        for url in [
            "postgres://user:hunter2@localhost/app",
            "mysql://user:hunter2@localhost/app",
            // The secret in the query string rather than the userinfo.
            "mysql://localhost/app?password=hunter2",
            "postgres://localhost/app?sslpassword=hunter2",
            // The libpq keyword/value form: no URL shape at all.
            "host=db user=app password=hunter2",
            // ...and the same, malformed, so neither parser accepts it.
            "host=db user=app password='hunter2",
        ] {
            let config = DatabaseConfig {
                url: Some(url.into()),
                ..Default::default()
            };
            let Err(err) = create_pool(&config) else {
                panic!("a non-sqlite target must refuse: {url}");
            };
            let msg = err.to_string();
            assert!(
                !msg.contains("hunter2"),
                "refusal leaked the password: {msg}"
            );
            assert!(msg.contains("****"), "refusal must show it masked: {msg}");
        }
    }

    // A target that names neither backend must refuse, not be opened as a file named
    // after the URL: `normalize_sqlite_target` passes anything but the `sqlite:` schemes
    // through verbatim, while the tooling (`DatabaseBackend::detect`) sees no backend.
    #[cfg(feature = "sqlite")]
    #[test]
    fn create_pool_with_unrecognized_url_refuses_under_sqlite_feature() {
        for url in [
            "mysql://localhost/app",
            "mysql:app.db",
            // A near-miss typo of the sqlite scheme.
            "sqllite:///var/lib/app.db",
            // A bare filesystem path: deliberately NOT a recognized target (see
            // `DatabaseBackend`), so it must not silently become one here.
            "/var/lib/app.db",
        ] {
            let config = DatabaseConfig {
                url: Some(url.into()),
                ..Default::default()
            };
            let Err(err) = create_pool(&config) else {
                panic!("an unrecognized url must refuse under the sqlite feature: {url}");
            };
            assert!(
                matches!(err, PoolError::UnsupportedBackend(_)),
                "expected UnsupportedBackend for {url}, got: {err:?}"
            );
            let msg = err.to_string();
            assert!(
                msg.contains("sqlite:") && msg.contains(url),
                "message must name the offending target and the accepted scheme, got: {msg}"
            );
        }
    }

    // A connection setup that passes `create_timeout` must give an error, not a panic.
    // deadpool drops the setup future at the limit; each query in it is a diesel-async
    // `CancelWrapper` whose `Drop` calls `block_in_place`, which panics on the
    // current-thread runtime `#[tokio::test]` uses.
    // A second connection holds an exclusive lock, so `journal_mode = WAL` retries for
    // about 225 ms: the setup is still in flight when the zero limit passes.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_setup_timeout_is_an_error_on_a_current_thread_runtime() {
        use diesel::connection::{Connection as _, SimpleConnection as _};

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("slow.db");
        let url = format!("sqlite://{}", path.display());
        let mut holder = diesel::SqliteConnection::establish(&path.display().to_string())
            .expect("open the lock holder");
        holder
            .batch_execute("BEGIN EXCLUSIVE")
            .expect("take the exclusive lock");
        let pool = build_sqlite_pool_with(
            &url,
            1,
            0,
            SqliteCheckpointOwner::ProcessLatch,
            SqliteTuning::OFF,
        )
        .expect("the pool builds");
        let Err(err) = pool.get().await else {
            panic!("a zero create limit must time out");
        };
        assert!(
            matches!(
                err,
                deadpool::managed::PoolError::Timeout(deadpool::managed::TimeoutType::Create)
            ),
            "expected a create timeout, got: {err:?}"
        );
        // The setup finishes on its own thread. When the lock is gone, the
        // next connection, with a real limit, opens the same file.
        holder.batch_execute("COMMIT").expect("release the lock");
        drop(holder);
        let pool = build_sqlite_pool_with(
            &url,
            1,
            5,
            SqliteCheckpointOwner::ProcessLatch,
            SqliteTuning::OFF,
        )
        .expect("the pool builds");
        drop(pool.get().await.expect("a real limit opens the file"));
    }

    // The bundled SQLite has FTS5, so the probe never fails here. The error
    // must still name FTS5, the issue and the fix.
    #[cfg(feature = "sqlite")]
    #[test]
    fn sqlite_fts5_missing_error_names_the_module_and_the_fix() {
        let probe = diesel::result::Error::QueryBuilderError("no such module: fts5".into());
        let message = sqlite_fts5_missing(&probe).to_string();
        for needle in [
            "FTS5",
            "#1910",
            "`sqlite`",
            "libsqlite3-sys/bundled",
            "no such module: fts5",
        ] {
            assert!(
                message.contains(needle),
                "{needle} is missing from: {message}"
            );
        }
        assert!(matches!(
            sqlite_fts5_missing(&probe),
            diesel::ConnectionError::CouldntSetupConfiguration(_)
        ));
    }

    // TestApp runs a plugin startup hook so: a helper thread calls
    // `Handle::block_on`, and the runtime thread waits in `join()`. Then
    // nothing polls a task spawned on this current-thread runtime, and no
    // tokio timer fires. A connection setup must not need either.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_setup_finishes_while_the_runtime_thread_is_blocked() {
        let tmp = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", tmp.path().join("hook.db").display());
        let pool = build_sqlite_pool_with(
            &url,
            1,
            5,
            SqliteCheckpointOwner::ProcessLatch,
            SqliteTuning::OFF,
        )
        .expect("the pool builds");
        let handle = tokio::runtime::Handle::current();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let got = handle
                .block_on(pool.get())
                .map(drop)
                .map_err(|e| e.to_string());
            let _ = tx.send(got);
        });
        // This blocks the runtime thread on purpose, as TestApp does.
        let got = rx
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("the setup hung: it needs the blocked runtime thread");
        got.expect("the connection opens");
    }

    /// One connection from a control-database pool over `url`, as an error text.
    #[cfg(feature = "sqlite")]
    async fn sqlite_control_checkout(url: &str) -> Result<(), String> {
        let pool = build_sqlite_pool(url, 1, 5, SqliteTuning::OFF).expect("the pool builds");
        pool.get().await.map(drop).map_err(|e| e.to_string())
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_control_pool_creates_the_database_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let plain = tmp.path().join("plain/nested/app.db");
        sqlite_control_checkout(&format!("sqlite://{}", plain.display()))
            .await
            .expect("a plain path");
        assert!(plain.is_file());

        // The directory name is percent-decoded, as `SQLite` decodes it.
        let uri = tmp.path().join("a dir/app.db");
        let target = crate::replication::file_uri(&uri).unwrap();
        assert!(target.contains("%20"), "{target}");
        sqlite_control_checkout(&format!("{target}?mode=rwc"))
            .await
            .expect("a file: URI");
        assert!(uri.is_file());
    }

    // `sqlite:////x/app.db` normalizes to `//x/app.db`, an absolute path.
    #[cfg(all(feature = "sqlite", unix))]
    #[test]
    fn sqlite_double_slash_path_keeps_its_root() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("data/app.db");
        let target = normalize_sqlite_target(&format!("sqlite:///{}", path.display()));
        assert!(target.starts_with("//"), "{target}");
        assert_eq!(sqlite_target_label(&target), target);
        create_sqlite_directory(&target).expect("the directory is created");
        assert!(path.parent().unwrap().is_dir());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_control_pool_build_does_not_touch_the_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("data");
        let url = format!("sqlite://{}", dir.join("app.db").display());
        let _pool = build_sqlite_pool(&url, 1, 5, SqliteTuning::OFF).expect("the pool builds");
        assert!(!dir.exists());
    }

    // `mode=rw`, `mode=ro` and `immutable` ask for an existing file.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_no_create_target_leaves_the_directory_missing_and_names_the_path() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("missing/app.db");
        let uri = crate::replication::file_uri(&path).unwrap();
        for query in ["mode=rw", "mode=ro", "mode=rwc&mode=rw", "immutable=1"] {
            let error = sqlite_control_checkout(&format!("{uri}?{query}"))
                .await
                .expect_err("the file does not exist");
            assert!(error.contains("missing/app.db"), "{query}: {error}");
            assert!(!path.parent().unwrap().exists(), "{query}");
        }
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_directory_that_cannot_be_created_names_the_path() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("blocker"), b"").unwrap();
        let path = tmp.path().join("blocker").join("app.db");
        let url = format!("sqlite://{}", path.display());
        let shown = path.display().to_string();

        let error = sqlite_control_checkout(&url).await.expect_err("a file");
        assert!(error.contains(&shown), "{error}");
        let error = crate::migrate::run_pending_sqlite(&url, crate::migrate::FRAMEWORK_MIGRATIONS)
            .expect_err("a file")
            .to_string();
        assert!(error.contains(&shown), "{error}");
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_fleet_pool_does_not_create_a_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("tenant");
        let url = format!("sqlite://{}", dir.join("app.db").display());
        let owner = SqliteCheckpointOwner::Fleet(false);
        let pool = build_sqlite_pool_with(&url, 1, 5, owner, SqliteTuning::OFF).unwrap();
        assert!(pool.get().await.is_err());
        assert!(!dir.exists());
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn sqlite_migrations_create_the_database_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("data/nested/app.db");
        let url = format!("sqlite://{}", path.display());
        crate::migrate::run_pending_sqlite(&url, crate::migrate::FRAMEWORK_MIGRATIONS)
            .expect("migrations run");
        assert!(path.is_file());

        let path = tmp.path().join("report/app.db");
        let url = format!("sqlite://{}", path.display());
        let pending =
            crate::migrate::pending_migrations_sqlite(&url, crate::migrate::FRAMEWORK_MIGRATIONS)
                .expect("status reads");
        assert!(!pending.is_empty());
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn sqlite_open_error_masks_credentials() {
        let shown = sqlite_target_label("user:hunter2@host/app.db");
        assert_eq!(shown, "****@host/app.db");
        let shown = sqlite_target_label("file:app.db?mode=ro&password=hunter2");
        assert!(!shown.contains("hunter2"), "{shown}");
    }

    /// Read `mmap_size` and `cache_size` from one pooled connection.
    #[cfg(feature = "sqlite")]
    async fn pooled_tuning(pool: &Pool<RuntimeConnection>) -> (i64, i64) {
        use diesel_async::RunQueryDsl as _;
        #[derive(diesel::QueryableByName)]
        struct MmapSize {
            #[diesel(sql_type = diesel::sql_types::BigInt)]
            mmap_size: i64,
        }
        #[derive(diesel::QueryableByName)]
        struct CacheSize {
            #[diesel(sql_type = diesel::sql_types::BigInt)]
            cache_size: i64,
        }
        let mut conn = pool.get().await.expect("a pooled connection");
        let mmap = diesel::sql_query("PRAGMA mmap_size")
            .get_result::<MmapSize>(&mut *conn)
            .await
            .expect("read mmap_size")
            .mmap_size;
        let cache = diesel::sql_query("PRAGMA cache_size")
            .get_result::<CacheSize>(&mut *conn)
            .await
            .expect("read cache_size")
            .cache_size;
        (mmap, cache)
    }

    /// `[database] mmap_size` and `cache_size_kib` reach the primary and the
    /// replica pool. A role pool is Postgres only.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_pools_apply_the_configured_tuning() {
        let tmp = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", tmp.path().join("tuned.db").display());
        let config = DatabaseConfig {
            url: Some(url.clone()),
            replica_url: Some(url.clone()),
            mmap_size: 128 * 1024 * 1024,
            cache_size_kib: 8192,
            ..Default::default()
        };
        let expected = (128 * 1024 * 1024, -8192);

        let pool = create_pool(&config).unwrap().expect("a primary pool");
        assert_eq!(pooled_tuning(&pool).await, expected);

        let topology = create_topology(&config).unwrap().expect("a topology");
        assert_eq!(pooled_tuning(topology.primary()).await, expected);
        let replica = topology.replica().expect("a replica pool");
        assert_eq!(pooled_tuning(replica).await, expected);

        // A shard takes the `[database]` values.
        let shard = crate::config::ShardConfig {
            name: "shard0".into(),
            primary_url: url.clone(),
            replica_url: Some(url.clone()),
            ..Default::default()
        };
        let topology = create_shard_topology(&shard, &config).unwrap();
        assert_eq!(pooled_tuning(topology.primary()).await, expected);
        let replica = topology.replica().expect("a shard replica pool");
        assert_eq!(pooled_tuning(replica).await, expected);
    }

    /// With the defaults, a pool keeps SQLite's own values: no mmap, and the
    /// default page cache.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_pools_keep_sqlite_defaults_when_tuning_is_off() {
        let tmp = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", tmp.path().join("plain.db").display());
        let pool = create_pool(&DatabaseConfig {
            url: Some(url),
            ..Default::default()
        })
        .unwrap()
        .expect("a primary pool");
        let (mmap, cache) = pooled_tuning(&pool).await;
        assert_eq!(mmap, 0, "mmap is off by default");
        assert_eq!(cache, -2000, "SQLite's default cache_size");
    }

    /// A read-only target gets the tuning pragmas too: they do not write.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_read_only_pools_apply_the_tuning() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("ref.db");
        drop(
            build_sqlite_pool_with(
                &format!("sqlite://{}", path.display()),
                1,
                5,
                SqliteCheckpointOwner::ProcessLatch,
                SqliteTuning::OFF,
            )
            .unwrap()
            .get()
            .await
            .expect("create the file"),
        );
        let tuning = SqliteTuning {
            mmap_size: 32 * 1024 * 1024,
            cache_size_kib: 1024,
        };
        let url = format!("sqlite://file:{}?mode=ro", path.display());
        let pool = build_sqlite_pool_with(&url, 1, 5, SqliteCheckpointOwner::ProcessLatch, tuning)
            .unwrap();
        assert_eq!(pooled_tuning(&pool).await, (32 * 1024 * 1024, -1024));
    }

    /// SQLite caps `mmap_size` at its compile-time limit and does not fail.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_caps_an_mmap_size_above_its_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", tmp.path().join("big.db").display());
        let tuning = SqliteTuning {
            mmap_size: 1 << 40,
            cache_size_kib: 0,
        };
        let pool = build_sqlite_pool_with(&url, 1, 5, SqliteCheckpointOwner::ProcessLatch, tuning)
            .unwrap();
        let (mmap, _) = pooled_tuning(&pool).await;
        assert_eq!(
            mmap, 0x7fff_0000,
            "SQLITE_MAX_MMAP_SIZE of the bundled build"
        );
    }

    // The same blocked runtime thread on a sim runtime, with a sim alive. The
    // runtime thread cannot park, so gated blocking work waits for the 2 s
    // give-up and counts a give-up, and the run is then not sure to replay.
    // The connection setup touches no sim state, so it must not be gated.
    #[cfg(feature = "sqlite")]
    #[test]
    fn sim_sqlite_setup_is_not_gated_while_the_runtime_thread_is_blocked() {
        let tmp = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", tmp.path().join("sim.db").display());
        let rt = crate::sim::gate::runtime().unwrap();
        let seat = crate::sim::gate::SimSeat::default();
        seat.take();
        let before = crate::sim::gate::give_ups();
        rt.block_on(async {
            let pool = build_sqlite_pool_with(
                &url,
                1,
                5,
                SqliteCheckpointOwner::ProcessLatch,
                SqliteTuning::OFF,
            )
            .expect("the pool builds");
            let handle = tokio::runtime::Handle::current();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let got = handle
                    .block_on(pool.get())
                    .map(drop)
                    .map_err(|e| e.to_string());
                let _ = tx.send(got);
            });
            rx.recv_timeout(std::time::Duration::from_secs(30))
                .expect("the setup hung")
                .expect("the connection opens");
        });
        let after = crate::sim::gate::give_ups();
        seat.leave();
        assert_eq!(after, before, "the connection setup waited for the gate");
    }

    // The scheme-less spellings `normalize_sqlite_target` maps to `:memory:` carry no
    // scheme for `DatabaseBackend::detect`, but are not unrecognized: `run_pending_sqlite`
    // and `TestApp::with_transactional_db` use them. Neither can become a stray file.
    #[cfg(feature = "sqlite")]
    #[test]
    fn create_pool_still_accepts_bare_in_memory_spellings() {
        for url in [":memory:", ""] {
            let config = DatabaseConfig {
                url: Some(url.into()),
                ..Default::default()
            };
            let pool = create_pool(&config)
                .unwrap_or_else(|e| panic!("bare in-memory target {url:?} must build: {e}"));
            assert!(
                pool.is_some(),
                "bare in-memory target {url:?} must yield a pool"
            );
            // Private in-memory: every connection is its own database, so the pool
            // stays single-slot, as for the scheme-spelled forms.
            assert_eq!(
                pool.expect("pool").status().max_size,
                1,
                "bare in-memory target {url:?} must be single-slot"
            );
        }
    }

    // SQLite has no primary/replica replication here, so a separate replica pool would
    // serve reads from an empty database. `create_topology` rejects an in-memory or
    // distinct-file replica at boot.
    #[cfg(feature = "sqlite")]
    #[test]
    fn create_topology_rejects_in_memory_sqlite_replica() {
        let config = DatabaseConfig {
            primary_url: Some("sqlite:///var/lib/app.db".into()),
            replica_url: Some("sqlite::memory:".into()),
            ..Default::default()
        };
        let Err(err) = create_topology(&config) else {
            panic!("an in-memory sqlite replica must be rejected");
        };
        assert!(matches!(err, PoolError::UnsupportedBackend(_)), "{err:?}");
        let msg = err.to_string();
        assert!(
            msg.contains("separate read replica") && msg.contains("primary"),
            "message must be actionable: {msg}"
        );
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn create_topology_rejects_distinct_file_sqlite_replica() {
        let config = DatabaseConfig {
            primary_url: Some("sqlite:///var/lib/primary.db".into()),
            replica_url: Some("sqlite:///var/lib/replica.db".into()),
            ..Default::default()
        };
        let Err(err) = create_topology(&config) else {
            panic!("a distinct-file sqlite replica must be rejected");
        };
        assert!(matches!(err, PoolError::UnsupportedBackend(_)), "{err:?}");
    }

    // A replica that normalizes to the SAME file as the primary is the same
    // database — harmless — so it is allowed and the topology builds.
    #[cfg(feature = "sqlite")]
    #[test]
    fn create_topology_allows_same_file_sqlite_replica() {
        let config = DatabaseConfig {
            primary_url: Some("sqlite:///var/lib/app.db".into()),
            replica_url: Some("sqlite:///var/lib/app.db".into()),
            ..Default::default()
        };
        let topology = create_topology(&config)
            .expect("same-file sqlite replica must be allowed")
            .expect("a configured primary yields a topology");
        assert!(
            topology.replica().is_some(),
            "same-file replica pool should be built"
        );
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn create_topology_sqlite_primary_only_builds() {
        let config = DatabaseConfig {
            primary_url: Some("sqlite::memory:".into()),
            ..Default::default()
        };
        let topology = create_topology(&config)
            .expect("sqlite primary-only topology builds")
            .expect("a configured primary yields a topology");
        assert!(topology.replica().is_none(), "no replica configured");
    }

    // Overrides only `create_pool`, so its replica comes from the trait-default
    // `create_topology`, which must apply the same SQLite-replica rule as the free
    // `create_topology` / `create_shard_topology`.
    #[cfg(feature = "sqlite")]
    struct PrimaryOnlyProvider;

    #[cfg(feature = "sqlite")]
    impl DatabasePoolProvider for PrimaryOnlyProvider {
        async fn create_pool(
            &self,
            config: &DatabaseConfig,
        ) -> Result<Option<Pool<RuntimeConnection>>, PoolError> {
            create_pool(config)
        }
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn default_provider_topology_rejects_distinct_file_sqlite_replica() {
        let config = DatabaseConfig {
            primary_url: Some("sqlite:///var/lib/primary.db".into()),
            replica_url: Some("sqlite:///var/lib/replica.db".into()),
            ..Default::default()
        };
        let Err(err) = PrimaryOnlyProvider.create_topology(&config).await else {
            panic!("the default-topology path must reject a distinct-file sqlite replica");
        };
        assert!(matches!(err, PoolError::UnsupportedBackend(_)), "{err:?}");
        let msg = err.to_string();
        assert!(
            msg.contains("separate read replica") && msg.contains("primary"),
            "message must be actionable: {msg}"
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn default_provider_topology_rejects_in_memory_sqlite_replica() {
        let config = DatabaseConfig {
            primary_url: Some("sqlite:///var/lib/app.db".into()),
            replica_url: Some("sqlite::memory:".into()),
            ..Default::default()
        };
        let Err(err) = PrimaryOnlyProvider.create_topology(&config).await else {
            panic!("an in-memory sqlite replica must be rejected by the default topology");
        };
        assert!(matches!(err, PoolError::UnsupportedBackend(_)), "{err:?}");
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn default_provider_topology_allows_same_file_and_primary_only() {
        let same_file = DatabaseConfig {
            primary_url: Some("sqlite:///var/lib/app.db".into()),
            replica_url: Some("sqlite:///var/lib/app.db".into()),
            ..Default::default()
        };
        let topology = PrimaryOnlyProvider
            .create_topology(&same_file)
            .await
            .expect("same-file replica must be allowed by the default topology")
            .expect("a configured primary yields a topology");
        assert!(
            topology.replica().is_some(),
            "same-file replica pool should be built"
        );

        let primary_only = DatabaseConfig {
            primary_url: Some("sqlite::memory:".into()),
            ..Default::default()
        };
        let topology = PrimaryOnlyProvider
            .create_topology(&primary_only)
            .await
            .expect("primary-only default topology builds")
            .expect("a configured primary yields a topology");
        assert!(topology.replica().is_none(), "no replica configured");
    }

    // A shard replica follows the same SQLite-replica rule as the control database:
    // in-memory or distinct-file is rejected; primary-only or same-file builds.
    #[cfg(feature = "sqlite")]
    #[test]
    fn create_shard_topology_rejects_in_memory_sqlite_replica() {
        let defaults = DatabaseConfig::default();
        let shard = crate::config::ShardConfig {
            name: "shard0".into(),
            primary_url: "sqlite:///var/lib/shard0.db".into(),
            replica_url: Some("sqlite::memory:".into()),
            ..Default::default()
        };
        let Err(err) = create_shard_topology(&shard, &defaults) else {
            panic!("an in-memory sqlite shard replica must be rejected");
        };
        assert!(matches!(err, PoolError::UnsupportedBackend(_)), "{err:?}");
        let msg = err.to_string();
        assert!(
            msg.contains("separate read replica") && msg.contains("primary"),
            "message must be actionable: {msg}"
        );
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn create_shard_topology_rejects_distinct_file_sqlite_replica() {
        let defaults = DatabaseConfig::default();
        let shard = crate::config::ShardConfig {
            name: "shard0".into(),
            primary_url: "sqlite:///var/lib/shard0-primary.db".into(),
            replica_url: Some("sqlite:///var/lib/shard0-replica.db".into()),
            ..Default::default()
        };
        let Err(err) = create_shard_topology(&shard, &defaults) else {
            panic!("a distinct-file sqlite shard replica must be rejected");
        };
        assert!(matches!(err, PoolError::UnsupportedBackend(_)), "{err:?}");
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn create_shard_topology_allows_same_file_sqlite_replica() {
        let defaults = DatabaseConfig::default();
        let shard = crate::config::ShardConfig {
            name: "shard0".into(),
            primary_url: "sqlite:///var/lib/shard0.db".into(),
            replica_url: Some("sqlite:///var/lib/shard0.db".into()),
            ..Default::default()
        };
        let topology = create_shard_topology(&shard, &defaults)
            .expect("same-file sqlite shard replica must be allowed");
        assert!(
            topology.replica().is_some(),
            "same-file shard replica pool should be built"
        );
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn create_shard_topology_sqlite_primary_only_builds() {
        let defaults = DatabaseConfig::default();
        let shard = crate::config::ShardConfig {
            name: "shard0".into(),
            primary_url: "sqlite::memory:".into(),
            ..Default::default()
        };
        let topology = create_shard_topology(&shard, &defaults)
            .expect("sqlite primary-only shard topology builds");
        assert!(topology.replica().is_none(), "no shard replica configured");
    }

    // `file::memory:` (and its query-string form) is a private in-memory target and
    // must be forced single-slot; a shared-cache in-memory DB is shareable and is not.
    #[cfg(feature = "sqlite")]
    #[test]
    fn sqlite_target_is_memory_covers_file_memory() {
        assert!(sqlite_target_is_memory(":memory:"));
        assert!(sqlite_target_is_memory("file::memory:"));
        assert!(sqlite_target_is_memory("file::memory:?foo=bar"));
        assert!(sqlite_target_is_memory("file:app?mode=memory"));
        // Shared-cache in-memory databases are shareable across connections.
        assert!(!sqlite_target_is_memory("file::memory:?cache=shared"));
        assert!(!sqlite_target_is_memory(
            "file:app?mode=memory&cache=shared"
        ));
        assert!(!sqlite_target_is_memory("/var/lib/app.db"));
    }

    // This predicate scopes the `statement_timeout` rejection message (#2881): it must
    // catch every `cache=shared` spelling, file targets included, and nothing else.
    #[cfg(feature = "sqlite")]
    #[test]
    fn sqlite_target_is_shared_cache_covers_query_spellings() {
        // Shared-cache in-memory spellings.
        assert!(sqlite_target_is_shared_cache("file::memory:?cache=shared"));
        assert!(sqlite_target_is_shared_cache(
            "file:app?mode=memory&cache=shared"
        ));
        // Shared-cache also applies to file-backed targets.
        assert!(sqlite_target_is_shared_cache(
            "file:/srv/ref.db?cache=shared&mode=ro"
        ));
        // Private in-memory targets are NOT shared-cache.
        assert!(!sqlite_target_is_shared_cache(":memory:"));
        assert!(!sqlite_target_is_shared_cache("file::memory:"));
        assert!(!sqlite_target_is_shared_cache("file::memory:?foo=bar"));
        assert!(!sqlite_target_is_shared_cache("file:app?mode=memory"));
        // Plain file targets are NOT shared-cache.
        assert!(!sqlite_target_is_shared_cache("file:/srv/ref.db"));
        assert!(!sqlite_target_is_shared_cache("/var/lib/app.db"));
        // Text that merely contains `cache=shared` outside an exact query
        // pair is NOT shared-cache.
        assert!(!sqlite_target_is_shared_cache("/srv/cache=shared.db"));
        assert!(!sqlite_target_is_shared_cache("/var/lib/cache=shared.db"));
        assert!(!sqlite_target_is_shared_cache(
            "file:/srv/app.db?note=cache=shared"
        ));
        assert!(!sqlite_target_is_shared_cache("file:app?cache=sharedly"));
        // A URI fragment is not part of the query (SQLite ignores it).
        assert!(sqlite_target_is_shared_cache(
            "file:mem?mode=memory&cache=shared#tag"
        ));
        // Percent-encoded names and values decode as SQLite decodes them.
        assert!(sqlite_target_is_shared_cache("file:app.db?%63ache=shared"));
        assert!(sqlite_target_is_shared_cache("file:app.db?cache=%73hared"));
        // A raw configured URL is normalized first.
        assert!(sqlite_target_is_shared_cache(
            "sqlite:file:app?mode=memory&cache=shared"
        ));
        // Only a `file:` URI has query parameters; elsewhere `?` is part of
        // an ordinary filename.
        assert!(!sqlite_target_is_shared_cache("app.db?cache=shared"));
        assert!(!sqlite_target_is_shared_cache("sqlite:app.db?cache=shared"));
        // A repeated parameter takes its last value.
        assert!(!sqlite_target_is_shared_cache(
            "file:app.db?cache=shared&cache=private"
        ));
        assert!(sqlite_target_is_shared_cache(
            "file:app.db?cache=private&cache=shared"
        ));
    }

    // Issue #3032. A decoded NUL (`%00`) ends only the name or value being
    // read. SQLite keeps parsing the next pair. Checked with Python's
    // `sqlite3` (SQLite 3.45).
    #[cfg(feature = "sqlite")]
    #[test]
    fn percent_decode_stops_at_decoded_nul() {
        assert_eq!(percent_decode("a%00b"), b"a");
        assert_eq!(percent_decode("%00"), b"");
        assert_eq!(percent_decode("a%0"), b"a%0");
        assert_eq!(percent_decode("%53hared"), b"Shared");
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn sqlite_shared_cache_nul_ends_only_current_component() {
        // NUL in a value: the text after it is dropped.
        assert!(sqlite_target_is_shared_cache("file:a?cache=shared%00"));
        assert!(sqlite_target_is_shared_cache("file:a?cache=shared%00x"));
        assert!(!sqlite_target_is_shared_cache("file:a?cache=shar%00ed"));
        // NUL in the last value: the last value still wins.
        assert!(!sqlite_target_is_shared_cache(
            "file::memory:?cache=shared&cache=private%00"
        ));
        assert!(sqlite_target_is_shared_cache(
            "file:a?cache=private%00&cache=shared"
        ));
        assert!(!sqlite_target_is_shared_cache(
            "file:a?cache=shared%00&cache=private"
        ));
        // NUL at the start of a name: the name is empty, so the pair is no
        // `cache` pair.
        assert!(sqlite_target_is_shared_cache(
            "file:a?cache=shared&%00cache=private"
        ));
        // NUL inside a name: the name is cut there.
        assert!(!sqlite_target_is_shared_cache("file:a?ca%00che=shared"));
        assert!(sqlite_target_is_shared_cache("file:a?cache%00x=shared"));
        assert!(!sqlite_target_is_shared_cache("file:a?cache=a%00b=shared"));
        // Text after a NUL cannot start a new pair.
        assert!(sqlite_target_is_shared_cache(
            "file:a?cache=shared%00x=y&cache=shared"
        ));
        // NUL in the path does not stop the query.
        assert!(sqlite_target_is_shared_cache("file:a%00?cache=shared"));
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn reject_sqlite_unsupported_timeouts_checks_both_settings() {
        let idle_only = DatabaseConfig {
            idle_in_transaction_timeout: Some(Duration::from_secs(60)),
            ..Default::default()
        };
        assert!(reject_sqlite_unsupported_timeouts(&idle_only, "file:/srv/app.db").is_err());
        let statement_only = DatabaseConfig {
            statement_timeout: Some(Duration::from_secs(30)),
            ..Default::default()
        };
        assert!(reject_sqlite_unsupported_timeouts(&statement_only, "file:/srv/app.db").is_err());
        assert!(
            reject_sqlite_unsupported_timeouts(&DatabaseConfig::default(), "file:/srv/app.db")
                .is_ok()
        );
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn create_shard_topology_refuses_sqlite_idle_timeout() {
        let shard = crate::config::ShardConfig {
            name: "s0".to_owned(),
            primary_url: ":memory:".to_owned(),
            ..Default::default()
        };
        let defaults = DatabaseConfig {
            idle_in_transaction_timeout: Some(Duration::from_secs(60)),
            ..Default::default()
        };
        match create_shard_topology(&shard, &defaults) {
            Err(PoolError::UnsupportedBackend(message)) => {
                assert!(message.contains("idle_in_transaction_timeout"), "{message}");
            }
            Err(other) => panic!("expected UnsupportedBackend, got {other:?}"),
            Ok(_) => panic!("expected UnsupportedBackend, got a topology"),
        }
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn reject_sqlite_idle_in_transaction_timeout_refuses_a_nonzero_value() {
        let err = reject_sqlite_idle_in_transaction_timeout(Some(Duration::from_secs(60)))
            .expect_err("SQLite cannot enforce it");
        match err {
            PoolError::UnsupportedBackend(message) => {
                assert!(message.contains("idle_in_transaction_timeout"), "{message}");
            }
            other => panic!("expected UnsupportedBackend, got {other:?}"),
        }
        assert!(reject_sqlite_idle_in_transaction_timeout(None).is_ok());
        assert!(reject_sqlite_idle_in_transaction_timeout(Some(Duration::ZERO)).is_ok());
    }

    // For `cache=shared` targets the `statement_timeout` rejection must not claim
    // `busy_timeout` bounds lock waits (#2881): shared-cache table-lock conflicts return
    // `SQLITE_LOCKED` without invoking the busy handler.
    #[cfg(feature = "sqlite")]
    #[test]
    fn reject_sqlite_statement_timeout_scopes_lock_wait_claim() {
        let timeout = Some(std::time::Duration::from_millis(100));

        let shared = reject_sqlite_statement_timeout(timeout, "file:app?mode=memory&cache=shared");
        let message = match shared {
            Err(PoolError::UnsupportedBackend(message)) => message,
            other => panic!("expected UnsupportedBackend, got {other:?}"),
        };
        assert!(
            message.contains("does NOT bound"),
            "shared-cache message must disclaim the busy_timeout bound, got: {message}"
        );
        assert!(
            message.contains("SQLITE_LOCKED"),
            "shared-cache message must name the failure mode, got: {message}"
        );
        assert!(
            message.contains("#2881"),
            "shared-cache message must point at the issue, got: {message}"
        );
        assert!(
            !message.contains("already bounds lock waits"),
            "shared-cache message must not make the unqualified claim, got: {message}"
        );

        let plain = reject_sqlite_statement_timeout(timeout, "file:/srv/app.db");
        let message = match plain {
            Err(PoolError::UnsupportedBackend(message)) => message,
            other => panic!("expected UnsupportedBackend, got {other:?}"),
        };
        assert!(
            message.contains("(`busy_timeout` already bounds lock waits)"),
            "non-shared-cache message keeps the original claim, got: {message}"
        );

        // No configured timeout asks for no guarantee and boots cleanly on
        // either target shape.
        assert!(reject_sqlite_statement_timeout(None, "file:app?mode=memory&cache=shared").is_ok());
        assert!(reject_sqlite_statement_timeout(None, "file:/srv/app.db").is_ok());
    }

    // The startup-migration reject treats every in-memory spelling, shared-cache
    // included, as in-memory: none survives the migration connection closing (#1614).
    // Pool sizing (`sqlite_target_is_memory`) differs exactly on `cache=shared`, so a
    // shared-cache DB is never forced single-slot.
    #[cfg(feature = "sqlite")]
    #[test]
    fn sqlite_target_is_any_in_memory_covers_shared_cache() {
        // Private in-memory spellings — in-memory for BOTH predicates.
        assert!(sqlite_target_is_any_in_memory(":memory:"));
        assert!(sqlite_target_is_any_in_memory("sqlite::memory:"));
        assert!(sqlite_target_is_any_in_memory("sqlite://:memory:"));
        assert!(sqlite_target_is_any_in_memory("sqlite://"));
        assert!(sqlite_target_is_any_in_memory("file::memory:"));
        assert!(sqlite_target_is_any_in_memory("file::memory:?foo=bar"));
        // Shared-cache in-memory: rejected for migrations, but not forced single-slot.
        assert!(sqlite_target_is_any_in_memory("file::memory:?cache=shared"));
        assert!(sqlite_target_is_any_in_memory(
            "file:app?mode=memory&cache=shared"
        ));
        assert!(!sqlite_target_is_memory("file::memory:?cache=shared"));
        assert!(!sqlite_target_is_memory(
            "file:app?mode=memory&cache=shared"
        ));
        // File-backed targets are never in-memory under either predicate.
        assert!(!sqlite_target_is_any_in_memory("sqlite:///var/lib/app.db"));
        assert!(!sqlite_target_is_any_in_memory("/var/lib/app.db"));
        assert!(!sqlite_target_is_any_in_memory("file:/var/lib/app.db"));
    }

    // The migration connection carries `PRAGMA busy_timeout`, like the runtime pool, so a
    // concurrent migrator or a held write lock waits instead of failing with SQLITE_BUSY
    // and aborting `auto_migrate_sqlite`.
    #[cfg(feature = "sqlite")]
    #[test]
    fn sqlite_migration_connection_sets_busy_timeout() {
        use diesel::RunQueryDsl as _;

        #[derive(diesel::QueryableByName)]
        struct BusyTimeout {
            #[diesel(sql_type = diesel::sql_types::Integer)]
            timeout: i32,
        }

        // A tempfile-backed target (not `:memory:`) so the connection maps to a
        // real database the pragma read reflects.
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let db_path = tmp.path().join("migration.db");
        let url = format!("sqlite://{}", db_path.display());

        let mut conn = super::establish_sqlite_migration_connection(&url)
            .expect("establish sqlite migration connection");
        let rows: Vec<BusyTimeout> = diesel::sql_query("PRAGMA busy_timeout")
            .load(&mut conn)
            .expect("read busy_timeout pragma");
        let timeout = rows
            .into_iter()
            .next()
            .expect("busy_timeout pragma returns a row")
            .timeout;
        assert_eq!(
            timeout, 5000,
            "the migration connection must carry the configured busy_timeout (ms) \
             so concurrent/locked migrators wait rather than hitting SQLITE_BUSY"
        );
    }

    // A read-only target (`mode=ro` / `immutable`) must skip `journal_mode = WAL`, which
    // fails with "attempt to write a readonly database" and would 503 the whole pool.
    #[cfg(feature = "sqlite")]
    #[test]
    fn sqlite_target_is_read_only_detects_ro_and_immutable() {
        assert!(sqlite_target_is_read_only("file:/srv/ref.db?mode=ro"));
        // Case-insensitive key/value.
        assert!(sqlite_target_is_read_only("file:/srv/ref.db?MODE=RO"));
        assert!(sqlite_target_is_read_only("file:/srv/ref.db?immutable=1"));
        assert!(sqlite_target_is_read_only(
            "file:/srv/ref.db?immutable=true"
        ));
        assert!(sqlite_target_is_read_only(
            "file:/srv/ref.db?immutable=TRUE"
        ));
        // Read-only marker alongside other params.
        assert!(sqlite_target_is_read_only(
            "file:/srv/ref.db?cache=shared&mode=ro"
        ));

        assert!(!sqlite_target_is_read_only("/var/lib/app.db"));
        assert!(!sqlite_target_is_read_only(":memory:"));
        assert!(!sqlite_target_is_read_only("file::memory:?cache=shared"));
        assert!(!sqlite_target_is_read_only("file:app?mode=memory"));
        assert!(!sqlite_target_is_read_only("file:/srv/ref.db?mode=rwc"));
        assert!(!sqlite_target_is_read_only("file:/srv/ref.db?immutable=0"));
        // A value that merely CONTAINS `ro` must not trip the substring trap.
        assert!(!sqlite_target_is_read_only("file:/srv/ro-data.db"));
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn file_memory_sqlite_pool_is_single_slot() {
        let config = DatabaseConfig {
            primary_url: Some("file::memory:".into()),
            pool_size: 5,
            ..Default::default()
        };
        let pool = create_pool(&config)
            .expect("file::memory: sqlite pool builds")
            .expect("a configured url yields a pool");
        assert_eq!(
            pool.status().max_size,
            1,
            "a private in-memory target must be forced single-slot"
        );
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn shared_cache_in_memory_sqlite_pool_is_not_forced_single_slot() {
        let config = DatabaseConfig {
            primary_url: Some("file::memory:?cache=shared".into()),
            pool_size: 5,
            ..Default::default()
        };
        let pool = create_pool(&config)
            .expect("shared-cache in-memory sqlite pool builds")
            .expect("a configured url yields a pool");
        assert_eq!(
            pool.status().max_size,
            5,
            "a shared-cache in-memory target must respect the configured size"
        );
    }

    // The SQLite runtime is wired (#1905); each phrase below would tell a reader it is
    // not. A "planned" claim about a subsystem (sessions #1908, jobs #1907, backup #1909)
    // can still be accurate and is not matched.
    #[test]
    fn no_source_doc_still_calls_the_sqlite_runtime_unwired() {
        let mut sources: Vec<(String, String)> = [
            ("crates/autumn-web/src/db.rs", include_str!("db.rs")),
            ("crates/autumn-web/src/config.rs", include_str!("config.rs")),
            (
                "crates/autumn-web/Cargo.toml",
                include_str!("../Cargo.toml"),
            ),
            (
                "docs/guide/sqlite-in-production.md",
                include_str!("../../../docs/guide/sqlite-in-production.md"),
            ),
        ]
        .into_iter()
        .map(|(name, text)| (name.to_owned(), text.to_owned()))
        .collect();
        // The config module keeps its sections in `src/config/`.
        let config_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/config");
        for entry in std::fs::read_dir(&config_dir).expect("read src/config") {
            let path = entry.expect("dir entry").path();
            if path.extension().is_some_and(|ext| ext == "rs") {
                let name = format!(
                    "crates/autumn-web/src/config/{}",
                    path.file_name().expect("file name").to_string_lossy()
                );
                let text = std::fs::read_to_string(&path).expect("read config source");
                sources.push((name, text));
            }
        }
        // Split, because this file is one of the files scanned: a phrase
        // written whole here would be a finding against itself.
        let stale = [
            ["until the pool", "rework lands"].join(" "),
            ["the runtime pool", "is not yet wired"].join(" "),
            ["recognized-but", "not-yet-wired"].join("-"),
            ["PR1 is", "a no-op refactor"].join(" "),
            ["Update (this", "release)"].join(" "),
        ];
        for (name, text) in sources {
            for phrase in &stale {
                assert!(
                    !text.contains(phrase.as_str()),
                    "{name} still says {phrase:?}: the SQLite runtime is wired"
                );
            }
        }
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn normalize_sqlite_target_strips_schemes() {
        assert_eq!(normalize_sqlite_target("sqlite::memory:"), ":memory:");
        assert_eq!(normalize_sqlite_target("sqlite://:memory:"), ":memory:");
        assert_eq!(normalize_sqlite_target("sqlite://"), ":memory:");
        assert_eq!(
            normalize_sqlite_target("sqlite:///var/lib/app.db"),
            "/var/lib/app.db"
        );
        assert_eq!(normalize_sqlite_target("sqlite:app.db"), "app.db");
        assert_eq!(
            normalize_sqlite_target("file:/var/lib/app.db"),
            "file:/var/lib/app.db"
        );
    }

    #[test]
    fn pool_respects_max_size() {
        let config = DatabaseConfig {
            url: Some(test_primary_url("test")),
            pool_size: 5,
            ..Default::default()
        };
        let pool = create_pool(&config)
            .expect("should build pool")
            .expect("should be Some");
        assert_eq!(pool.status().max_size, 5);
    }

    #[test]
    fn pool_clamps_size_to_one_if_zero() {
        let config = DatabaseConfig {
            url: Some(test_primary_url("test")),
            pool_size: 0,
            ..Default::default()
        };
        let pool = create_pool(&config)
            .expect("should build pool")
            .expect("should be Some");
        assert_eq!(
            pool.status().max_size,
            1,
            "Pool size should be clamped to 1"
        );
    }

    // ── Db extractor tests ───────────────────────────────────────

    // Postgres-only: `database_backend_consistency` refuses any `replica_url` alongside
    // a SQLite primary. The `create_topology_*_sqlite_replica` tests cover SQLite.
    #[cfg(not(feature = "sqlite"))]
    #[test]
    fn database_topology_builds_primary_and_replica_pools() {
        let primary = test_primary_url("primary");
        let config = DatabaseConfig {
            primary_url: Some(primary.clone()),
            replica_url: Some(test_replica_url(&primary, "replica")),
            primary_pool_size: Some(6),
            replica_pool_size: Some(2),
            ..Default::default()
        };

        let topology = create_topology(&config)
            .expect("topology should build")
            .expect("topology should be configured");

        assert_eq!(topology.primary().status().max_size, 6);
        assert_eq!(
            topology.replica().expect("replica pool").status().max_size,
            2
        );
        assert_eq!(topology.read().status().max_size, 2);
    }

    #[test]
    fn database_topology_single_url_builds_only_primary_pool() {
        let config = DatabaseConfig {
            url: Some(test_primary_url("single")),
            pool_size: 5,
            ..Default::default()
        };

        let topology = create_topology(&config)
            .expect("topology should build")
            .expect("topology should be configured");

        assert_eq!(topology.primary().status().max_size, 5);
        assert!(topology.replica().is_none());
        assert_eq!(topology.read().status().max_size, 5);
    }

    #[test]
    fn config_runtime_drift_pool_applies_connect_timeout_to_wait_and_create() {
        let config = DatabaseConfig {
            url: Some(test_primary_url("test")),
            connect_timeout_secs: 7,
            ..Default::default()
        };
        let pool = create_pool(&config)
            .expect("should build pool")
            .expect("should be Some");

        let timeouts = pool.timeouts();
        assert_eq!(timeouts.wait, Some(Duration::from_secs(7)));
        assert_eq!(timeouts.create, Some(Duration::from_secs(7)));
    }

    #[derive(Clone)]
    struct TestDbState;

    impl DbState for TestDbState {
        fn pool(&self) -> Option<&Pool<crate::db::RuntimeConnection>> {
            None
        }
    }

    #[derive(Clone)]
    struct TestReadState {
        primary: Pool<crate::db::RuntimeConnection>,
    }

    impl DbState for TestReadState {
        fn pool(&self) -> Option<&Pool<crate::db::RuntimeConnection>> {
            Some(&self.primary)
        }
    }

    #[test]
    fn database_topology_read_pool_falls_back_to_primary() {
        let config = DatabaseConfig {
            url: Some(test_primary_url("read-fallback")),
            pool_size: 3,
            ..Default::default()
        };
        let primary = create_pool(&config).unwrap().unwrap();
        let state = TestReadState { primary };

        assert_eq!(state.read_pool().expect("read pool").status().max_size, 3);
    }

    #[tokio::test]
    async fn db_extractor_rejects_when_no_pool() {
        use axum::Router;
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use axum::routing::get;
        use tower::ServiceExt;

        async fn handler(_db: Db) -> &'static str {
            "ok"
        }

        let app = Router::new()
            .route("/", get(handler))
            .with_state(TestDbState);

        let response = app
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    /// The per-route DB metrics key is `"METHOD /matched/path"` byte for byte,
    /// and a matched route keeps axum's shared `MatchedPath` instead of a
    /// `String` composed per extraction. An unmatched request keys by raw path.
    #[tokio::test]
    async fn request_db_context_keys_by_method_and_matched_path() {
        use axum::Router;
        use axum::body::Body;
        use axum::http::Request;
        use axum::routing::{any, get};
        use tower::ServiceExt;

        /// Answers with the context's route key, then the two metric keys
        /// `Db`'s drop records: the deprecated query key and the hold key.
        async fn handler(parts: axum::http::request::Parts) -> String {
            let ctx = RequestDbContext::from_parts(&parts, &TestDbState);
            assert!(
                matches!(ctx.route_key, Some(RouteKey::Matched { .. })),
                "a matched route must not compose a String per extraction"
            );
            let route_key = ctx
                .route_key
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default();
            let metrics = crate::middleware::MetricsCollector::new();
            if let Some(key) = &ctx.route_key {
                metrics.record_db_query_fmt(format_args!("{key} SELECT"), 1);
                metrics.record_db_connection_hold_fmt(format_args!("{key}"), 1);
            }
            let snapshot = metrics.snapshot();
            let query_key = snapshot.db_queries.into_keys().next().unwrap_or_default();
            let hold_key = snapshot
                .db_connection_holds
                .into_keys()
                .next()
                .unwrap_or_default();
            format!("{route_key}\n{query_key}\n{hold_key}")
        }

        async fn body_of(app: Router, request: Request<Body>) -> String {
            let response = app.oneshot(request).await.unwrap();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            String::from_utf8(body.to_vec()).unwrap()
        }

        let app = Router::new()
            .route("/users/{id}", get(handler))
            .route("/dav/{*rest}", any(handler));

        let request = Request::builder()
            .uri("/users/7")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            body_of(app.clone(), request).await,
            "GET /users/{id}\nGET /users/{id} SELECT\nGET /users/{id}"
        );

        // An extension method too long for `Method`'s inline storage is written in full.
        let request = Request::builder()
            .method("X-LONG-EXTENSION-VERB")
            .uri("/dav/a/b")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            body_of(app, request).await,
            "X-LONG-EXTENSION-VERB /dav/{*rest}\n\
             X-LONG-EXTENSION-VERB /dav/{*rest} SELECT\n\
             X-LONG-EXTENSION-VERB /dav/{*rest}"
        );

        let (parts, ()) = Request::builder()
            .method("POST")
            .uri("/no/route?q=1")
            .body(())
            .unwrap()
            .into_parts();
        let ctx = RequestDbContext::from_parts(&parts, &TestDbState);
        assert!(
            matches!(ctx.route_key, Some(RouteKey::Composed(_))),
            "a request no route matched composes its raw path"
        );
        assert_eq!(
            ctx.route_key.as_ref().map(ToString::to_string).as_deref(),
            Some("POST /no/route")
        );
    }

    /// A composed key (a shard-tagged label, an unmatched path) is written
    /// verbatim into both the metric key and the held-connection `route` field.
    #[test]
    fn route_key_composed_writes_verbatim() {
        let key = RouteKey::Composed("GET /notes shard=shard0".to_owned());
        assert_eq!(key.to_string(), "GET /notes shard=shard0");
        assert_eq!(format!("{key} SELECT"), "GET /notes shard=shard0 SELECT");
    }

    /// #2264: `Db` is a `FromRequestParts` extractor. Axum runs it before a
    /// body extractor (`Form`, `Json`, ...) reads the request body. A handler
    /// that takes both holds a pooled connection for as long as the client
    /// takes to send its body.
    ///
    /// `LazyDb` must not touch the pool during extraction. It defers the
    /// checkout to `LazyDb::checkout`, called once the body is already read.
    /// The pool here can never complete a checkout (`test_urls::unreachable`).
    /// So `Db` extraction fails right away, while `LazyDb` extraction still
    /// succeeds. Only its later `checkout()` call sees the same failure.
    #[tokio::test]
    async fn lazy_db_extraction_does_not_check_out_a_connection() {
        use axum::http::Request;

        let config = DatabaseConfig {
            url: Some(crate::test_urls::unreachable("lazy-db-no-checkout")),
            connect_timeout_secs: 1,
            ..Default::default()
        };
        let pool = create_pool(&config).unwrap().unwrap();
        let state = TestReadState { primary: pool };

        let (mut parts, ()) = Request::builder().body(()).unwrap().into_parts();
        assert!(
            Db::from_request_parts(&mut parts, &state).await.is_err(),
            "sanity check: the eager extractor must fail against a pool \
             that can never complete a checkout"
        );

        let (mut parts, ()) = Request::builder().body(()).unwrap().into_parts();
        let lazy = LazyDb::from_request_parts(&mut parts, &state)
            .await
            .expect("LazyDb must extract without touching the pool");
        assert!(
            lazy.checkout().await.is_err(),
            "the checkout failure is deferred, not avoided"
        );
    }

    #[tokio::test]
    async fn database_topology_primary_only_has_no_replica() {
        let config = DatabaseConfig {
            primary_url: Some(test_primary_url("db")),
            ..DatabaseConfig::default()
        };
        let topology = create_topology(&config).unwrap().unwrap();

        let primary = topology.primary().clone();

        let new_topology = DatabaseTopology::primary_only(primary);
        assert!(
            new_topology.replica().is_none(),
            "primary_only must set replica to None"
        );
    }

    // Postgres-only: `database_backend_consistency` refuses any `replica_url` alongside
    // a SQLite primary. The `create_topology_*_sqlite_replica` tests cover SQLite.
    #[cfg(not(feature = "sqlite"))]
    #[tokio::test]
    async fn database_topology_from_pools_retains_replica() {
        let primary = test_primary_url("primary");
        let config = DatabaseConfig {
            primary_url: Some(primary.clone()),
            replica_url: Some(test_replica_url(&primary, "db_replica")),
            ..DatabaseConfig::default()
        };
        let topology = create_topology(&config).unwrap().unwrap();

        let primary = topology.primary().clone();
        let replica = topology.replica().cloned();

        let new_topology = DatabaseTopology::from_pools(primary, replica);
        assert!(
            new_topology.replica().is_some(),
            "from_pools must preserve the replica pool"
        );
    }

    // ── scrub_sql tests ───────────────────────────────────────────────────────

    #[test]
    fn scrub_sql_strips_string_literals() {
        assert_eq!(
            super::scrub_sql("SELECT * FROM users WHERE name = 'Alice'"),
            "SELECT * FROM users WHERE name = '?'"
        );
    }

    #[test]
    fn scrub_sql_strips_numeric_literals() {
        assert_eq!(
            super::scrub_sql("SELECT * FROM orders WHERE id = 42"),
            "SELECT * FROM orders WHERE id = ?"
        );
    }

    #[test]
    fn scrub_sql_preserves_pg_positional_params() {
        assert_eq!(
            super::scrub_sql("SELECT * FROM t WHERE x = $1 AND y = $2"),
            "SELECT * FROM t WHERE x = $1 AND y = $2"
        );
    }

    #[test]
    fn scrub_sql_does_not_stomp_identifiers() {
        // "table1" should not be replaced because it's not preceded by a separator
        assert_eq!(
            super::scrub_sql("SELECT * FROM table1 WHERE active = true"),
            "SELECT * FROM table1 WHERE active = true"
        );
    }

    #[test]
    fn scrub_sql_multiple_literals_in_one_query() {
        assert_eq!(
            super::scrub_sql("INSERT INTO users (name, age) VALUES ('Bob', 30)"),
            "INSERT INTO users (name, age) VALUES ('?', ?)"
        );
    }

    #[test]
    fn scrub_sql_handles_escaped_single_quotes() {
        assert_eq!(
            super::scrub_sql("SELECT * FROM t WHERE s = 'it''s a test'"),
            "SELECT * FROM t WHERE s = '?'"
        );
    }

    #[test]
    fn scrub_sql_empty_string() {
        assert_eq!(super::scrub_sql(""), "");
    }

    // ── scrub_sql: exponents, dollar-quoted strings, E-string escapes ──

    #[test]
    fn scrub_sql_scientific_notation_integer_exponent() {
        assert_eq!(
            super::scrub_sql("SELECT * FROM t WHERE n = 1e6"),
            "SELECT * FROM t WHERE n = ?"
        );
    }

    #[test]
    fn scrub_sql_scientific_notation_float_exponent() {
        assert_eq!(
            super::scrub_sql("SELECT * FROM t WHERE n = 2.5E-4"),
            "SELECT * FROM t WHERE n = ?"
        );
    }

    #[test]
    fn scrub_sql_scientific_notation_uppercase_positive_exponent() {
        assert_eq!(
            super::scrub_sql("SELECT * FROM t WHERE n = 3E+10"),
            "SELECT * FROM t WHERE n = ?"
        );
    }

    #[test]
    fn scrub_sql_dollar_quoted_anonymous() {
        assert_eq!(super::scrub_sql("SELECT $$secret value$$"), "SELECT '?'");
    }

    #[test]
    fn scrub_sql_dollar_quoted_with_tag() {
        assert_eq!(
            super::scrub_sql("SELECT $body$hello world$body$"),
            "SELECT '?'"
        );
    }

    #[test]
    fn scrub_sql_dollar_quoted_does_not_affect_positional_params() {
        assert_eq!(
            super::scrub_sql("SELECT $1, $2 FROM $$secret$$ WHERE id = $3"),
            "SELECT $1, $2 FROM '?' WHERE id = $3"
        );
    }

    #[test]
    fn scrub_sql_estring_backslash_escaped_quote() {
        assert_eq!(
            super::scrub_sql(r"SELECT E'it\'s secret' FROM t"),
            "SELECT '?' FROM t"
        );
    }

    #[test]
    fn scrub_sql_estring_uppercase() {
        assert_eq!(
            super::scrub_sql("SELECT E'hello world' FROM t"),
            "SELECT '?' FROM t"
        );
    }

    #[test]
    fn scrub_sql_estring_multiple_backslash_escapes() {
        assert_eq!(
            super::scrub_sql(r"SELECT E'line1\nline2' FROM t"),
            "SELECT '?' FROM t"
        );
    }

    #[test]
    fn scrub_sql_leading_dot_numeric_literals() {
        assert_eq!(super::scrub_sql("SELECT .5"), "SELECT ?");
        assert_eq!(super::scrub_sql("SELECT .25 + .75"), "SELECT ? + ?");
        assert_eq!(super::scrub_sql("SELECT t.col"), "SELECT t.col");
        assert_eq!(
            super::scrub_sql("SELECT schema.table.col"),
            "SELECT schema.table.col"
        );
    }

    #[test]
    fn scrub_sql_estring_doubled_quote_escape() {
        assert_eq!(
            super::scrub_sql("SELECT E'it''s secret' FROM t"),
            "SELECT '?' FROM t"
        );
    }

    #[test]
    fn scrub_sql_numeric_literal_underscore_grouping() {
        assert_eq!(super::scrub_sql("SELECT 5_432_000"), "SELECT ?");
        assert_eq!(super::scrub_sql("SELECT 1_000.5_0"), "SELECT ?");
        assert_eq!(super::scrub_sql("SELECT col_5_val"), "SELECT col_5_val");
        assert_eq!(super::scrub_sql("SELECT col_5"), "SELECT col_5");
    }

    // ── Transaction isolation + retry (issue #1202) ─────────────────

    #[derive(Debug)]
    struct FakeDbErrorInfo {
        message: &'static str,
        sqlstate: Option<&'static str>,
    }

    impl diesel::result::DatabaseErrorInformation for FakeDbErrorInfo {
        fn message(&self) -> &str {
            self.message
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
            self.sqlstate.and_then(|code| code.parse().ok())
        }
    }

    fn diesel_db_error_with_state(
        message: &'static str,
        sqlstate: &'static str,
    ) -> diesel::result::Error {
        diesel::result::Error::DatabaseError(
            diesel::result::DatabaseErrorKind::Unknown,
            Box::new(FakeDbErrorInfo {
                message,
                sqlstate: Some(sqlstate),
            }),
        )
    }

    fn diesel_db_error(
        kind: diesel::result::DatabaseErrorKind,
        message: &'static str,
    ) -> diesel::result::Error {
        diesel::result::Error::DatabaseError(
            kind,
            Box::new(FakeDbErrorInfo {
                message,
                sqlstate: None,
            }),
        )
    }

    // ── TxOptions builder ────────────────────────────────────────

    #[test]
    fn tx_options_default_is_read_committed_no_retry() {
        let opts = TxOptions::default();
        assert_eq!(opts.isolation, IsolationLevel::ReadCommitted);
        assert!(!opts.read_only);
        assert!(!opts.deferrable);
        assert_eq!(
            opts.max_attempts, 1,
            "default must behave exactly like today's tx(): one attempt, no retry"
        );
    }

    #[test]
    fn tx_options_serializable_enables_retry() {
        let opts = TxOptions::serializable();
        assert_eq!(opts.isolation, IsolationLevel::Serializable);
        assert!(
            opts.max_attempts > 1,
            "serializable() should default to retrying since retry is the point"
        );
    }

    #[test]
    fn tx_options_repeatable_read_enables_retry() {
        let opts = TxOptions::repeatable_read();
        assert_eq!(opts.isolation, IsolationLevel::RepeatableRead);
        assert!(opts.max_attempts > 1);
    }

    #[test]
    fn tx_options_builder_chains() {
        let opts = TxOptions::serializable()
            .read_only()
            .deferrable()
            .max_attempts(9)
            .initial_backoff(Duration::from_millis(3))
            .max_backoff(Duration::from_millis(30));
        assert!(opts.read_only);
        assert!(opts.deferrable);
        assert_eq!(opts.max_attempts, 9);
        assert_eq!(opts.initial_backoff, Duration::from_millis(3));
        assert_eq!(opts.max_backoff, Duration::from_millis(30));
    }

    #[test]
    fn tx_options_max_attempts_clamps_to_at_least_one() {
        // A zero here must never produce a loop that skips the closure entirely.
        assert_eq!(TxOptions::default().max_attempts(0).max_attempts, 1);
    }

    #[test]
    fn tx_options_effective_max_attempts_clamps_struct_literal_bypass() {
        // A struct literal can set the public field to 0, bypassing the builder's clamp.
        // The retry loop must still run once.
        let opts = TxOptions {
            max_attempts: 0,
            ..TxOptions::default()
        };
        assert_eq!(opts.max_attempts, 0, "the raw field is not itself clamped");
        assert_eq!(
            opts.effective_max_attempts(),
            1,
            "the retry loop's accessor must clamp a struct-literal 0 to 1"
        );
    }

    // ── Backoff ──────────────────────────────────────────────────

    #[test]
    fn retry_backoff_base_doubles_per_attempt() {
        let initial = Duration::from_millis(5);
        let max = Duration::from_secs(60);
        assert_eq!(
            retry_backoff_base(initial, max, 1),
            Duration::from_millis(5)
        );
        assert_eq!(
            retry_backoff_base(initial, max, 2),
            Duration::from_millis(10)
        );
        assert_eq!(
            retry_backoff_base(initial, max, 3),
            Duration::from_millis(20)
        );
        assert_eq!(
            retry_backoff_base(initial, max, 4),
            Duration::from_millis(40)
        );
    }

    #[test]
    fn retry_backoff_base_caps_at_max() {
        let initial = Duration::from_millis(5);
        let max = Duration::from_millis(50);
        // 5,10,20,40 then capped at 50 for all higher attempts.
        assert_eq!(
            retry_backoff_base(initial, max, 5),
            Duration::from_millis(50)
        );
        assert_eq!(retry_backoff_base(initial, max, 40), max);
        // Huge attempt must not panic on shift overflow.
        assert_eq!(retry_backoff_base(initial, max, u32::MAX), max);
    }

    #[test]
    fn retry_backoff_delay_stays_within_jitter_bounds_and_cap() {
        let initial = Duration::from_millis(100);
        let max = Duration::from_secs(10);
        for attempt in 1..=6u32 {
            let base = retry_backoff_base(initial, max, attempt);
            for _ in 0..64 {
                let d = retry_backoff_delay(initial, max, attempt);
                // Jitter is +/-20% of base, never exceeding the cap.
                assert!(
                    d >= base.mul_f64(0.8) && d <= base.mul_f64(1.2),
                    "delay {d:?} out of jitter bounds for base {base:?}"
                );
                assert!(d <= max, "delay {d:?} exceeded cap {max:?}");
            }
        }
    }

    // ── Retryable-error classification ───────────────────────────

    #[cfg(feature = "postgres")]
    #[test]
    fn only_serialization_failure_and_deadlock_sqlstates_are_retryable() {
        use tokio_postgres::error::SqlState;
        assert!(is_retryable_sqlstate(&SqlState::T_R_SERIALIZATION_FAILURE));
        assert!(is_retryable_sqlstate(&SqlState::T_R_DEADLOCK_DETECTED));
        assert!(!is_retryable_sqlstate(&SqlState::UNIQUE_VIOLATION));
        assert!(!is_retryable_sqlstate(&SqlState::QUERY_CANCELED));
    }

    #[test]
    fn a_plain_diesel_error_is_not_a_cancelled_query() {
        // No timeout text and no SQLSTATE in the chain.
        assert!(!is_query_canceled(&diesel::result::Error::NotFound));
        assert!(is_query_canceled(&diesel_db_error(
            diesel::result::DatabaseErrorKind::Unknown,
            "canceling statement due to statement timeout",
        )));
    }

    #[test]
    fn query_canceled_reads_the_sqlstate_not_the_digits() {
        // SQLSTATE 57014 in any language is a cancelled statement.
        assert!(is_query_canceled(&diesel_db_error_with_state(
            "Abbruch der Anweisung wegen Zeitüberschreitung",
            "57014",
        )));
        // The digits in a message are not the code.
        assert!(!is_query_canceled(&diesel_db_error_with_state(
            "value 57014 is out of range",
            "22003",
        )));
        assert!(!is_query_canceled(&diesel_db_error(
            diesel::result::DatabaseErrorKind::Unknown,
            "no row for id 57014",
        )));
        // Words about the setting are not the Postgres cancel message.
        assert!(!is_query_canceled(&diesel_db_error(
            diesel::result::DatabaseErrorKind::Unknown,
            "statement timeout must be positive",
        )));
    }

    #[test]
    fn serialization_failure_is_retryable() {
        let err: AutumnError = AutumnError::internal_server_error(diesel_db_error(
            diesel::result::DatabaseErrorKind::SerializationFailure,
            "could not serialize access due to read/write dependencies among transactions",
        ));
        assert!(is_retryable_txn_error(&err));
    }

    #[test]
    fn deadlock_is_retryable() {
        // 40P01 has no dedicated `DatabaseErrorKind`, so it is matched exactly against
        // Postgres's invariant primary message.
        let err: AutumnError = AutumnError::internal_server_error(diesel_db_error(
            diesel::result::DatabaseErrorKind::Unknown,
            "deadlock detected",
        ));
        assert!(is_retryable_txn_error(&err));
    }

    #[test]
    fn deadlock_message_is_matched_case_and_whitespace_insensitively() {
        let err: AutumnError = AutumnError::internal_server_error(diesel_db_error(
            diesel::result::DatabaseErrorKind::Unknown,
            "  Deadlock Detected  ",
        ));
        assert!(is_retryable_txn_error(&err));
    }

    #[test]
    fn unknown_kind_message_merely_mentioning_deadlock_is_not_retryable() {
        // An `Unknown`-kind error from application SQL (e.g. `RAISE EXCEPTION`) that only
        // mentions "deadlock detected" or "40001" is not retried: only an exact match of
        // Postgres's own message counts.
        let err: AutumnError = AutumnError::internal_server_error(diesel_db_error(
            diesel::result::DatabaseErrorKind::Unknown,
            "order 40001 could not be processed: deadlock detected in workflow",
        ));
        assert!(!is_retryable_txn_error(&err));
    }

    #[test]
    fn unknown_kind_40001_text_alone_is_not_retryable() {
        // A real 40001 arrives as `DatabaseErrorKind::SerializationFailure` (diesel-async
        // maps the SQLSTATE), so the text "40001" alone is not a retry signal.
        let err: AutumnError = AutumnError::internal_server_error(diesel_db_error(
            diesel::result::DatabaseErrorKind::Unknown,
            "ERROR: 40001: could not serialize access",
        ));
        assert!(!is_retryable_txn_error(&err));
    }

    #[test]
    fn unique_violation_is_not_retryable() {
        let err: AutumnError = AutumnError::internal_server_error(diesel_db_error(
            diesel::result::DatabaseErrorKind::UniqueViolation,
            "duplicate key value violates unique constraint",
        ));
        assert!(!is_retryable_txn_error(&err));
    }

    #[test]
    fn unique_violation_with_magic_substring_in_message_is_not_retryable() {
        // A non-retryable kind is never retried because its text contains "40001" or
        // "deadlock detected".
        let err: AutumnError = AutumnError::internal_server_error(diesel_db_error(
            diesel::result::DatabaseErrorKind::UniqueViolation,
            "duplicate key value violates unique constraint \"orders_40001_key\"",
        ));
        assert!(!is_retryable_txn_error(&err));
    }

    #[test]
    fn plain_internal_error_is_not_retryable() {
        let err = AutumnError::internal_server_error_msg("something unrelated broke");
        assert!(!is_retryable_txn_error(&err));
    }

    #[test]
    fn domain_error_with_magic_substring_and_no_db_error_is_not_retryable() {
        // With no database error in its chain, an error is never retried on its message
        // text: retry needs a structured signal.
        let err = AutumnError::bad_request_msg(
            "order 40001 could not be processed: deadlock detected in workflow",
        );
        assert!(!is_retryable_txn_error(&err));
    }

    #[derive(Debug, thiserror::Error)]
    #[error("app error")]
    struct WrappedDbError(#[source] diesel::result::Error);

    #[test]
    fn serialization_failure_wrapped_in_custom_error_is_retryable() {
        // An app error wrapping a diesel error is not itself one; `downcast_chain_ref`
        // walks `source()` so it is still classified structurally.
        let err: AutumnError = AutumnError::internal_server_error(WrappedDbError(diesel_db_error(
            diesel::result::DatabaseErrorKind::SerializationFailure,
            "could not serialize access due to read/write dependencies among transactions",
        )));
        assert!(is_retryable_txn_error(&err));
    }

    #[test]
    fn unique_violation_wrapped_in_custom_error_is_not_retryable() {
        let err: AutumnError = AutumnError::internal_server_error(WrappedDbError(diesel_db_error(
            diesel::result::DatabaseErrorKind::UniqueViolation,
            "duplicate key value violates unique constraint",
        )));
        assert!(!is_retryable_txn_error(&err));
    }

    // ── Attempt accounting ───────────────────────────────────────

    #[test]
    fn retry_decision_retries_until_attempts_exhausted() {
        let max = 3;
        assert_eq!(retry_decision(1, max, true), RetryDecision::Retry);
        assert_eq!(retry_decision(2, max, true), RetryDecision::Retry);
        assert_eq!(
            retry_decision(3, max, true),
            RetryDecision::Stop,
            "the final attempt must stop even when the error is retryable (exhausted)"
        );
    }

    #[test]
    fn retry_decision_stops_immediately_on_non_retryable() {
        assert_eq!(retry_decision(1, 5, false), RetryDecision::Stop);
    }

    #[test]
    fn retry_decision_single_attempt_never_retries() {
        assert_eq!(retry_decision(1, 1, true), RetryDecision::Stop);
    }
}

// ── Postgres TLS (sslmode) support ───────────────────────────────────────────

/// TLS support for the Postgres pool, driven by `sslmode` in the database URL.
///
/// diesel-async's default `AsyncPgConnection::establish` hardcodes
/// `tokio_postgres::NoTls`, which makes `sslmode=require` fail on every
/// connection with "no TLS implementation configured". This module plugs a
/// rustls-backed connector into the pool via
/// [`diesel_async::pooled_connection::ManagerConfig::custom_setup`] when the
/// URL asks for TLS. Both URL (`postgres://…?sslmode=require`) and
/// keyword/value (`host=… sslmode=require`) connection strings are
/// recognized. The synchronous migration/startup-wait path shares the same
/// connector through [`super::establish_migration_connection`] — the
/// bundled libpq has no SSL support, so the native `PgConnection` path
/// cannot reach TLS-only servers at all.
///
/// | `sslmode`                     | behavior |
/// | ----------------------------- | -------- |
/// | absent, `disable`, `prefer`   | unchanged: the default `NoTls` path (plaintext), exactly as before this module existed |
/// | `require`                     | TLS. The connection is encrypted and the handshake signatures are verified, but the server's certificate **chain/identity is not** — matching what `libpq`/`psql` do for `require` (self-signed and private-CA servers work) |
/// | `verify-full`                 | TLS with full chain **and** hostname verification against the Mozilla root store (`webpki-roots`), plus any `sslrootcert=<PEM file>` from the URL |
/// | `verify-ca`                   | rejected with guidance: chain-only verification is not implemented; use `verify-full` (stricter) or `require` |
///
/// `require` combined with `sslrootcert` is also rejected rather than
/// silently ignoring the CA file: `libpq` documents that combination as
/// upgrading to certificate verification, so dropping the file would
/// silently weaken what the operator asked for.
// `pub(crate)` so the failure-capsule recording pool reuses this `sslmode` classification
// to decide whether a database URL can be teed (#1598).
#[cfg(feature = "postgres")]
pub(crate) mod tls {
    use std::sync::Arc;

    use diesel::{ConnectionError, ConnectionResult};
    use diesel_async::pooled_connection::SetupCallback;
    use diesel_async::{AsyncConnection as _, AsyncPgConnection};
    use futures::FutureExt as _;
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::crypto::CryptoProvider;
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use rustls::{DigitallySignedStruct, SignatureScheme};
    use tokio_postgres_rustls::MakeRustlsConnect;

    /// TLS posture derived from the connection string's `sslmode` (and
    /// `sslrootcert`). See the [module docs](self) for the full table.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum TlsPosture {
        /// No TLS machinery: keep diesel-async's default `NoTls` setup path.
        Off,
        /// Encrypt without verifying the server certificate chain
        /// (`libpq` parity for `sslmode=require`).
        Require,
        /// Encrypt and fully verify the certificate chain + hostname.
        VerifyFull {
            /// Optional `sslrootcert` PEM file to trust in addition to the
            /// Mozilla root store.
            root_cert: Option<String>,
        },
        /// A recognized-but-unsupported combination; every connection attempt
        /// fails loudly with this reason instead of silently downgrading.
        Unsupported { reason: String },
    }

    impl TlsPosture {
        /// Classify a database URL / keyword-value connection string.
        pub fn from_database_url(database_url: &str) -> Self {
            let params = ssl_params(database_url);
            // Last occurrence wins, matching libpq/tokio-postgres semantics.
            let get = |key: &str| {
                params
                    .iter()
                    .rev()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v.as_str())
            };
            let root_cert = get("sslrootcert").map(str::to_owned);
            match get("sslmode") {
                Some("require") => {
                    if root_cert.is_some() {
                        Self::Unsupported {
                            reason: "sslmode=require with sslrootcert is not supported: \
                                     PostgreSQL treats that combination as requiring \
                                     certificate verification against the CA file, which \
                                     this pool implements only for sslmode=verify-full. \
                                     Use sslmode=verify-full to verify the certificate, or \
                                     sslmode=require without sslrootcert to encrypt without \
                                     verifying it."
                                .to_owned(),
                        }
                    } else {
                        Self::Require
                    }
                }
                Some("verify-full") => Self::VerifyFull { root_cert },
                Some("verify-ca") => Self::Unsupported {
                    reason: "sslmode=verify-ca is not supported: chain-only verification \
                             (without hostname checking) is not implemented. Use \
                             sslmode=verify-full (stricter) or sslmode=require (encrypts \
                             without verifying the certificate)."
                        .to_owned(),
                },
                // Absent, `disable`, `prefer`, or unrecognized: the stock `NoTls` path, so
                // tokio-postgres still raises its own error for an invalid value.
                _ => Self::Off,
            }
        }
    }

    /// Build the pool's custom connection-setup callback for a TLS posture.
    // Only the Postgres `build_pool` arm installs this; SQLite has no TLS transport.
    #[cfg_attr(feature = "sqlite", allow(dead_code))]
    pub(super) fn setup_callback(posture: TlsPosture) -> SetupCallback<AsyncPgConnection> {
        Box::new(move |url: &str| {
            let posture = posture.clone();
            let url = url.to_owned();
            async move { establish(&url, posture).await }.boxed()
        })
    }

    /// Establish an [`AsyncPgConnection`] honoring `posture` — the single
    /// connect path shared by the pool's setup callback and the synchronous
    /// migration/wait-check wrapper
    /// ([`super::establish_migration_connection`]).
    pub(super) async fn establish(
        url: &str,
        posture: TlsPosture,
    ) -> ConnectionResult<AsyncPgConnection> {
        match posture {
            // Defensive: `build_pool` never installs the callback for
            // `Off`, but fall back to the stock path if it ever does.
            TlsPosture::Off => AsyncPgConnection::establish(url).await,
            TlsPosture::Require => connect_with(url, relaxed_connector()?).await,
            TlsPosture::VerifyFull { root_cert } => {
                // tokio-postgres's own connection-string parser
                // rejects `verify-*` and `sslrootcert`, so hand it a
                // sanitized string; the real verification lives in
                // the rustls config.
                let sanitized = sanitize_for_verify_full(url);
                connect_with(&sanitized, verifying_connector(root_cert.as_deref())?).await
            }
            TlsPosture::Unsupported { reason } => {
                Err(ConnectionError::InvalidConnectionUrl(reason))
            }
        }
    }

    async fn connect_with(
        url: &str,
        tls: MakeRustlsConnect,
    ) -> ConnectionResult<AsyncPgConnection> {
        let (client, connection) = tokio_postgres::connect(url, tls).await.map_err(|e| {
            // tokio_postgres's Display gives only the error kind ("error
            // performing TLS handshake"); append the source so operators see
            // the actionable cause ("server does not support TLS", a
            // certificate verification failure, …).
            let msg = std::error::Error::source(&e)
                .map_or_else(|| e.to_string(), |source| format!("{e}: {source}"));
            ConnectionError::BadConnection(msg)
        })?;
        AsyncPgConnection::try_from_client_and_connection(client, connection).await
    }

    /// Encrypt-only connector for `sslmode=require`: handshake signatures are
    /// verified but the certificate chain/identity is not, mirroring
    /// `libpq`/`psql` behavior for `require` (which self-signed and
    /// private-CA deployments rely on).
    fn relaxed_connector() -> Result<MakeRustlsConnect, ConnectionError> {
        let provider = crate::tls_provider::provider();
        let config = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .map_err(|e| {
                ConnectionError::BadConnection(format!("failed to build TLS config: {e}"))
            })?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoServerCertVerification(
                (*provider).clone(),
            )))
            .with_no_client_auth();
        Ok(MakeRustlsConnect::new(config))
    }

    /// Fully verifying connector for `sslmode=verify-full`: certificate chain
    /// and hostname are checked against the Mozilla root store plus any
    /// `sslrootcert` PEM file from the connection string. `webpki-roots` is
    /// used (rather than the platform store) so behavior is deterministic on
    /// every target, including mobile, where no native store is reachable.
    fn verifying_connector(root_cert: Option<&str>) -> Result<MakeRustlsConnect, ConnectionError> {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        if let Some(path) = root_cert {
            use rustls_pki_types::pem::PemObject as _;
            let certs = CertificateDer::pem_file_iter(path).map_err(|e| {
                ConnectionError::BadConnection(format!("failed to read sslrootcert {path}: {e}"))
            })?;
            for cert in certs {
                let cert = cert.map_err(|e| {
                    ConnectionError::BadConnection(format!(
                        "failed to parse sslrootcert {path}: {e}"
                    ))
                })?;
                roots.add(cert).map_err(|e| {
                    ConnectionError::BadConnection(format!(
                        "failed to trust sslrootcert {path}: {e}"
                    ))
                })?;
            }
        }
        let provider = crate::tls_provider::provider();
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| {
                ConnectionError::BadConnection(format!("failed to build TLS config: {e}"))
            })?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(MakeRustlsConnect::new(config))
    }

    /// Whether tokio-postgres would parse this connection string as a URL —
    /// see [`crate::pg_conn_str::is_url`]. Getting this wrong would send
    /// keyword strings whose values embed URL-like tokens
    /// (`password=https://…`) down the URL path, where `url::Url::parse`
    /// fails and the TLS posture silently falls back to [`TlsPosture::Off`].
    /// Shared with config validation so the two never disagree about which
    /// strings are reachable.
    use crate::pg_conn_str::is_url as is_url_connection_string;
    /// Parse a libpq-style `key = value` connection string, mirroring
    /// tokio-postgres's (private) parser — see
    /// [`crate::pg_conn_str::keyword_value_pairs`]. Naive whitespace
    /// splitting would miss `sslmode` in quoted/spaced strings and silently
    /// downgrade the TLS posture to [`TlsPosture::Off`].
    use crate::pg_conn_str::keyword_value_pairs;

    /// Extract query/keyword parameters relevant to TLS from either a
    /// `postgres://…` URL or a `key=value …` connection string.
    fn ssl_params(database_url: &str) -> Vec<(String, String)> {
        if is_url_connection_string(database_url) {
            url::Url::parse(database_url)
                .map(|u| {
                    u.query_pairs()
                        .map(|(k, v)| (k.into_owned(), v.into_owned()))
                        .collect()
                })
                .unwrap_or_default()
        } else {
            keyword_value_pairs(database_url).unwrap_or_default()
        }
    }

    /// Serialize one value of a keyword/value connection string, quoting it
    /// whenever it would not survive re-parsing as a bare token.
    fn quote_keyword_value(value: &str) -> String {
        if !value.is_empty()
            && !value.contains(|c: char| c.is_whitespace() || c == '\'' || c == '\\')
        {
            return value.to_owned();
        }
        let mut quoted = String::with_capacity(value.len() + 2);
        quoted.push('\'');
        for c in value.chars() {
            if c == '\'' || c == '\\' {
                quoted.push('\\');
            }
            quoted.push(c);
        }
        quoted.push('\'');
        quoted
    }

    /// Rewrite a `verify-full` connection string into one tokio-postgres can
    /// parse: `sslmode` downgraded to `require` (the handshake decision), and
    /// `sslrootcert` removed (consumed by [`verifying_connector`] instead).
    fn sanitize_for_verify_full(database_url: &str) -> String {
        if is_url_connection_string(database_url) {
            let Ok(mut parsed) = url::Url::parse(database_url) else {
                return database_url.to_owned();
            };
            // Rewrite only sslmode/sslrootcert and keep every other component byte-for-byte:
            // `query_pairs()`/`append_pair()` form-encode spaces as `+`, which libpq and
            // tokio-postgres reject, so `options=-c%20search_path%3Dtenant` would break.
            let raw = parsed
                .query()
                .unwrap_or("")
                .split('&')
                .filter(|component| !component.is_empty())
                .filter_map(|component| {
                    let key = component.split('=').next().unwrap_or(component);
                    match key {
                        "sslmode" => Some("sslmode=require"),
                        "sslrootcert" => None,
                        _ => Some(component),
                    }
                })
                .collect::<Vec<_>>()
                .join("&");
            if raw.is_empty() {
                parsed.set_query(None);
            } else {
                parsed.set_query(Some(&raw));
            }
            parsed.to_string()
        } else {
            let Some(pairs) = keyword_value_pairs(database_url) else {
                // Malformed: pass through so tokio-postgres reports its own
                // parse error instead of us inventing a different string.
                return database_url.to_owned();
            };
            pairs
                .into_iter()
                .filter_map(|(k, v)| match k.as_str() {
                    "sslmode" => Some("sslmode=require".to_owned()),
                    "sslrootcert" => None,
                    _ => Some(format!("{k}={}", quote_keyword_value(&v))),
                })
                .collect::<Vec<_>>()
                .join(" ")
        }
    }

    /// Accepts any server certificate without validating its chain or
    /// hostname, while still cryptographically verifying the TLS handshake
    /// signatures (the connection is genuinely encrypted to *some* holder of
    /// the presented key — "no identity check", not "no security"). This is
    /// exactly `libpq`/`psql`'s posture for `sslmode=require`; identity
    /// verification is `sslmode=verify-full`'s job.
    #[derive(Debug)]
    struct NoServerCertVerification(CryptoProvider);

    impl ServerCertVerifier for NoServerCertVerification {
        fn verify_server_cert(
            &self,
            _end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _server_name: &ServerName<'_>,
            _ocsp_response: &[u8],
            _now: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            Ok(ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls12_signature(
                message,
                cert,
                dss,
                &self.0.signature_verification_algorithms,
            )
        }

        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls13_signature(
                message,
                cert,
                dss,
                &self.0.signature_verification_algorithms,
            )
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.0.signature_verification_algorithms.supported_schemes()
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn absent_disable_and_prefer_keep_the_default_notls_path() {
            for url in [
                "postgres://user:pass@db.example.com:5432/app",
                "postgres://user:pass@db.example.com:5432/app?sslmode=disable",
                "postgres://user:pass@db.example.com:5432/app?sslmode=prefer",
                "host=db.example.com user=user",
                "host=db.example.com user=user sslmode=disable",
            ] {
                assert_eq!(
                    TlsPosture::from_database_url(url),
                    TlsPosture::Off,
                    "{url} must keep the default NoTls path"
                );
            }
        }

        #[test]
        fn unrecognized_sslmode_values_keep_the_default_path_and_its_errors() {
            // tokio-postgres itself rejects these at connect time; the pool
            // must not mask that with a different TLS decision.
            assert_eq!(
                TlsPosture::from_database_url("postgres://u@h/db?sslmode=allow"),
                TlsPosture::Off
            );
            assert_eq!(
                TlsPosture::from_database_url("postgres://u@h/db?sslmode=bogus"),
                TlsPosture::Off
            );
        }

        #[test]
        fn require_selects_the_relaxed_tls_connector() {
            assert_eq!(
                TlsPosture::from_database_url(
                    "postgres://user:pass@db.example.com:5432/app?sslmode=require"
                ),
                TlsPosture::Require
            );
            assert_eq!(
                TlsPosture::from_database_url("host=db.example.com sslmode=require"),
                TlsPosture::Require
            );
        }

        #[test]
        fn verify_full_selects_the_verifying_connector_with_optional_root() {
            assert_eq!(
                TlsPosture::from_database_url("postgres://u@h/db?sslmode=verify-full"),
                TlsPosture::VerifyFull { root_cert: None }
            );
            assert_eq!(
                TlsPosture::from_database_url(
                    "postgres://u@h/db?sslmode=verify-full&sslrootcert=/etc/ca.pem"
                ),
                TlsPosture::VerifyFull {
                    root_cert: Some("/etc/ca.pem".to_owned())
                }
            );
        }

        #[test]
        fn keyword_strings_with_spaces_around_equals_are_parsed() {
            // Splitting on whitespace alone misses `sslmode` here and falls back to
            // plaintext.
            assert_eq!(
                TlsPosture::from_database_url("host=db user=u sslmode = require"),
                TlsPosture::Require
            );
            assert_eq!(
                TlsPosture::from_database_url("sslmode = require"),
                TlsPosture::Require
            );
            assert_eq!(
                TlsPosture::from_database_url("host = db sslmode\t=\nverify-full user=u"),
                TlsPosture::VerifyFull { root_cert: None }
            );
        }

        #[test]
        fn keyword_strings_with_quoted_values_are_parsed() {
            assert_eq!(
                TlsPosture::from_database_url("sslmode='verify-full'"),
                TlsPosture::VerifyFull { root_cert: None }
            );
            assert_eq!(
                TlsPosture::from_database_url(
                    "host=db sslmode='verify-full' sslrootcert='/path with space/ca.pem'"
                ),
                TlsPosture::VerifyFull {
                    root_cert: Some("/path with space/ca.pem".to_owned())
                }
            );
            // Backslash escapes work inside and outside quotes, as in
            // tokio-postgres/libpq.
            assert_eq!(
                TlsPosture::from_database_url(r"sslmode=verify-full sslrootcert='/pki/it\'s.pem'"),
                TlsPosture::VerifyFull {
                    root_cert: Some("/pki/it's.pem".to_owned())
                }
            );
            assert_eq!(
                TlsPosture::from_database_url(r"sslmode=verify-full sslrootcert=/pki/my\ ca.pem"),
                TlsPosture::VerifyFull {
                    root_cert: Some("/pki/my ca.pem".to_owned())
                }
            );
        }

        #[test]
        fn malformed_keyword_strings_keep_the_default_path_and_its_errors() {
            // tokio-postgres rejects these at connect time; the posture must
            // not guess a different TLS decision for them.
            for url in [
                "host=db sslmode",            // missing `=` and value
                "host=db sslmode=",           // empty unquoted value
                "host=db sslmode='require",   // unterminated quote
                r"host=db sslmode='require\", // EOF right after escape
            ] {
                assert_eq!(
                    TlsPosture::from_database_url(url),
                    TlsPosture::Off,
                    "{url:?} must keep the default NoTls path"
                );
            }
        }

        #[test]
        fn keyword_strings_with_url_like_values_stay_on_the_keyword_path() {
            // A `contains("://")` check would send these to `url::Url::parse`, which fails,
            // falling back to plaintext. Only `postgres://`/`postgresql://` prefixes are
            // URLs, as in tokio-postgres.
            assert_eq!(
                TlsPosture::from_database_url("host=db password=https://secret sslmode=require"),
                TlsPosture::Require
            );
            assert_eq!(
                TlsPosture::from_database_url(
                    "host=db options='-c foo=bar://baz' sslmode='verify-full'"
                ),
                TlsPosture::VerifyFull { root_cert: None }
            );
            // The alternate scheme spelling is still parsed as a URL.
            assert_eq!(
                TlsPosture::from_database_url("postgresql://u@h/db?sslmode=require"),
                TlsPosture::Require
            );
        }

        #[test]
        fn verify_ca_and_require_with_rootcert_fail_loudly() {
            assert!(matches!(
                TlsPosture::from_database_url("postgres://u@h/db?sslmode=verify-ca"),
                TlsPosture::Unsupported { .. }
            ));
            assert!(matches!(
                TlsPosture::from_database_url(
                    "postgres://u@h/db?sslmode=require&sslrootcert=/etc/ca.pem"
                ),
                TlsPosture::Unsupported { .. }
            ));
        }

        #[test]
        fn last_sslmode_occurrence_wins() {
            assert_eq!(
                TlsPosture::from_database_url("postgres://u@h/db?sslmode=disable&sslmode=require"),
                TlsPosture::Require
            );
        }

        #[test]
        fn sanitize_rewrites_verify_full_and_drops_sslrootcert() {
            let sanitized = sanitize_for_verify_full(
                "postgres://u@h:5432/db?application_name=app&sslmode=verify-full&sslrootcert=/etc/ca.pem",
            );
            assert!(sanitized.contains("sslmode=require"), "{sanitized}");
            assert!(!sanitized.contains("verify-full"), "{sanitized}");
            assert!(!sanitized.contains("sslrootcert"), "{sanitized}");
            assert!(sanitized.contains("application_name=app"), "{sanitized}");

            // Percent-encoded components survive byte-for-byte: form
            // re-encoding would turn %20 into `+`, which libpq and
            // tokio-postgres do not accept as a space in URI parameters.
            let sanitized = sanitize_for_verify_full(
                "postgres://u@h/db?options=-c%20search_path%3Dtenant&sslmode=verify-full&sslrootcert=/etc/ca.pem",
            );
            assert_eq!(
                sanitized, "postgres://u@h/db?options=-c%20search_path%3Dtenant&sslmode=require",
                "raw components must be preserved verbatim"
            );
            // Dropping the only params leaves a clean URL with no `?`.
            assert_eq!(
                sanitize_for_verify_full("postgres://u@h/db?sslrootcert=/etc/ca.pem"),
                "postgres://u@h/db"
            );

            let kv = sanitize_for_verify_full(
                "host=h user=u sslmode=verify-full sslrootcert=/etc/ca.pem dbname=db",
            );
            assert_eq!(kv, "host=h user=u sslmode=require dbname=db");

            // Whitespace/quoting variants normalize to a string
            // tokio-postgres parses to the same parameters.
            let kv = sanitize_for_verify_full(
                r"host=h sslmode = 'verify-full' sslrootcert='/path with space/ca.pem' password='it\'s'",
            );
            assert_eq!(kv, r"host=h sslmode=require password='it\'s'");

            // URL-like values must not push a keyword string onto the URL
            // branch (which would pass it through unsanitized).
            let kv = sanitize_for_verify_full(
                "host=h password=https://secret sslmode=verify-full sslrootcert=/etc/ca.pem",
            );
            assert_eq!(kv, "host=h password=https://secret sslmode=require");
        }

        #[test]
        fn verifying_connector_builds_with_and_without_root_cert_file() {
            assert!(verifying_connector(None).is_ok());
            assert!(
                verifying_connector(Some("/nonexistent/ca.pem")).is_err(),
                "an unreadable sslrootcert must fail loudly"
            );
        }

        #[test]
        fn relaxed_connector_builds() {
            assert!(relaxed_connector().is_ok());
        }
    }
}

// ── Synchronous TLS-aware connections (migrations, wait checks) ───────────────

/// A synchronous diesel Pg connection for migrations and startup wait
/// checks, honoring the connection string's `sslmode` (issue #1585 review).
///
/// diesel's native [`diesel::PgConnection`] connects through libpq, and the
/// workspace bundles libpq **without** SSL support (`pq-sys`'s
/// `bundled_without_openssl`) — so with `sslmode=require`/`verify-full` the
/// async pool (rustls) connects fine while the sync migration path fails at
/// startup before the app ever serves. For those postures this wraps an
/// [`AsyncPgConnection`] established through the pool's own rustls connector
/// in diesel-async's [`AsyncConnectionWrapper`], which provides the full
/// sync diesel API including `MigrationHarness`. With TLS off the native
/// `PgConnection` path is kept byte-identical to the historical behavior.
///
/// [`AsyncConnectionWrapper`]:
///     diesel_async::async_connection_wrapper::AsyncConnectionWrapper
#[cfg(feature = "postgres")]
#[allow(clippy::large_enum_variant)] // short-lived, one per migration target
pub(crate) enum MigrationConnection {
    /// The historical libpq-backed connection (TLS posture `Off`).
    Native(diesel::PgConnection),
    /// rustls-backed sync wrapper (TLS posture `Require`/`VerifyFull`).
    Rustls {
        /// Dedicated runtime owning the connection's tokio driver task —
        /// always present, never the caller's ambient runtime (see
        /// [`establish_migration_connection`] for why). Callers must keep
        /// this alive as long as `conn` — dropping it kills the driver and
        /// every query after that hangs or errors. It is safe to drop
        /// normally (no deferred-shutdown wrapper needed): every caller of
        /// [`establish_migration_connection`] reaches it only from a thread
        /// that has never entered any runtime (see that function's doc
        /// comment), and stays off any runtime's "entered" state except
        /// during each individual `block_on` call this connection or `conn`
        /// makes — so a drop between those calls is never "from within an
        /// asynchronous context" the way tokio forbids.
        runtime: tokio::runtime::Runtime,
        conn: diesel_async::async_connection_wrapper::AsyncConnectionWrapper<AsyncPgConnection>,
    },
}

/// Whether migrations/wait checks for `database_url` must go through the
/// rustls wrapper rather than the native libpq path. Split out of
/// [`establish_migration_connection`] so the path selection is unit-testable
/// without a server.
#[cfg(feature = "postgres")]
fn migration_connection_needs_rustls(database_url: &str) -> bool {
    !matches!(
        tls::TlsPosture::from_database_url(database_url),
        tls::TlsPosture::Off
    )
}

/// Establish a [`MigrationConnection`] for `database_url`.
///
/// # Thread-safety contract — read before adding a new caller
///
/// This function itself is unconditionally safe to call from any thread: it
/// only ever enters/exits a runtime it just built, on the thread it is
/// running on, never touching an ambient one. But the connection it returns
/// is NOT fully self-contained for the rustls arm — the returned
/// [`AsyncConnectionWrapper`] bridges every subsequent sync diesel call
/// (`MigrationHarness::run_pending_migrations`, plain queries, ...) through
/// its OWN internal `block_on`, and that bridging still panics
/// ("Cannot start a runtime from within a runtime") if invoked from a thread
/// that is itself already inside some OTHER ambient runtime's context — the
/// exact shape of an app's own `.on_startup(|state| async move { ... })`
/// hook calling a migration function directly (TLS-enabled migrations used
/// to panic in production this way; TLS off never hit this arm, so it never
/// surfaced in dev). So this function alone does not make that case safe —
/// **every caller must ensure the connection is established AND used
/// entirely on a thread that has never entered any runtime**, e.g. via
/// [`with_migration_connection!`]/`with_sync_pg_connection!`, which dispatch
/// their whole body (this call plus every query `$body` makes) onto a
/// freshly spawned [`std::thread::scope`] thread. [`hold_migration_lock`]'s
/// caller (the CLI's `autumn migrate`) satisfies this by construction — it
/// never runs inside a tokio runtime at all.
///
/// [`AsyncConnectionWrapper`]:
///     diesel_async::async_connection_wrapper::AsyncConnectionWrapper
/// [`with_migration_connection!`]: crate::migrate
///
/// # Errors
///
/// Returns the underlying [`diesel::ConnectionError`] when the connection
/// cannot be established (including [`TlsPosture::Unsupported`] postures,
/// which fail with their documented guidance).
///
/// [`TlsPosture::Unsupported`]: tls::TlsPosture::Unsupported
#[cfg(feature = "postgres")]
pub(crate) fn establish_migration_connection(
    database_url: &str,
) -> Result<MigrationConnection, diesel::ConnectionError> {
    use diesel::Connection as _;
    if !migration_connection_needs_rustls(database_url) {
        return diesel::PgConnection::establish(database_url).map(MigrationConnection::Native);
    }
    let posture = tls::TlsPosture::from_database_url(database_url);
    // Callers guarantee this thread has never entered a runtime (see the contract above),
    // so entering a dedicated one here is safe. It drives the connection's I/O task, so it
    // lives alongside `conn` in [`MigrationConnection::Rustls`]. Dropping it is safe for
    // the same reason: this thread is never inside `block_on` when it drops.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .map_err(|e| {
            diesel::ConnectionError::BadConnection(format!(
                "failed to build a tokio runtime for the TLS migration connection: {e}"
            ))
        })?;
    let inner = runtime.block_on(tls::establish(database_url, posture))?;
    Ok(MigrationConnection::Rustls {
        runtime,
        conn: diesel_async::async_connection_wrapper::AsyncConnectionWrapper::from(inner),
    })
}

/// Establish a synchronous diesel [`diesel::SqliteConnection`] for the `SQLite`
/// startup-migration path (issue #1614, PR3).
///
/// The `SQLite` counterpart to [`establish_migration_connection`], and much
/// thinner: `SQLite` is a single-writer local database, so there is no TLS
/// negotiation and no advisory-lock connection wrapper — diesel's
/// `MigrationHarness` runs directly on a plain `SqliteConnection`. The URL is
/// normalized through the same [`normalize_sqlite_target`] the runtime pool
/// uses, so the migration connection and the pool open the same database file.
///
/// The connection sets `PRAGMA busy_timeout = 5000` right after opening,
/// mirroring the runtime pool's per-connection `custom_setup` (see
/// [`build_sqlite_pool`]): without it, a second concurrent migrator — or a write
/// lock briefly held by the runtime pool — makes this connection fail
/// *immediately* with `SQLITE_BUSY`, and `auto_migrate_sqlite` exits the process.
/// With the timeout, migration statements WAIT up to 5s for the lock to clear
/// instead of aborting; diesel migrations are idempotent, so a migrator that
/// waits and then finds migrations already applied is fine.
///
/// Only `busy_timeout` is set here — NOT `foreign_keys`/`journal_mode`, because
/// `foreign_keys = ON` can break table-recreating migrations.
///
/// # Errors
///
/// Returns the underlying [`diesel::ConnectionError`] when the database cannot
/// be opened, or [`diesel::ConnectionError::CouldntSetupConfiguration`] if the
/// `busy_timeout` pragma cannot be applied.
#[cfg(feature = "sqlite")]
pub(crate) fn establish_sqlite_migration_connection(
    database_url: &str,
) -> Result<diesel::SqliteConnection, diesel::ConnectionError> {
    use diesel::connection::SimpleConnection as _;
    let mut conn = open_sqlite(&normalize_sqlite_target(database_url))?;
    conn.batch_execute("PRAGMA busy_timeout = 5000;")
        .map_err(diesel::ConnectionError::CouldntSetupConfiguration)?;
    Ok(conn)
}

/// [`establish_sqlite_migration_connection`] for the control database: it also
/// creates the missing directory of the database file.
///
/// # Errors
///
/// The errors of [`establish_sqlite_migration_connection`], and
/// [`diesel::ConnectionError::BadConnection`] when the directory cannot be
/// created.
#[cfg(feature = "sqlite")]
pub(crate) fn establish_sqlite_control_migration_connection(
    database_url: &str,
) -> Result<diesel::SqliteConnection, diesel::ConnectionError> {
    create_sqlite_directory(&normalize_sqlite_target(database_url))?;
    establish_sqlite_migration_connection(database_url)
}

#[cfg(all(test, feature = "postgres"))]
mod migration_connection_tests {
    use super::migration_connection_needs_rustls;

    #[test]
    fn migration_path_selection_follows_the_tls_posture() {
        // NoTls strings stay on the native libpq path.
        for url in [
            "postgres://u@h/db",
            "postgres://u@h/db?sslmode=disable",
            "postgres://u@h/db?sslmode=prefer",
            "host=db user=u",
        ] {
            assert!(
                !migration_connection_needs_rustls(url),
                "must stay on the native path: {url}"
            );
        }
        // TLS strings go through the rustls wrapper, and so do unsupported postures, so
        // they fail with the TLS module's guidance instead of libpq's.
        for url in [
            "postgres://u@h/db?sslmode=require",
            "postgres://u@h/db?sslmode=verify-full",
            "postgres://u@h/db?sslmode=verify-full&sslrootcert=/etc/ca.pem",
            "postgres://u@h/db?sslmode=verify-ca",
            "host=db user=u sslmode=require",
            "host=db sslmode = 'verify-full'",
        ] {
            assert!(
                migration_connection_needs_rustls(url),
                "must use the rustls wrapper: {url}"
            );
        }
    }

    // An app's async `on_startup` hook that calls a migration function directly runs on a
    // runtime worker thread. The rustls arm must not `block_on` there, or it panics with
    // "Cannot start a runtime from within a runtime". Only TLS postures take that arm.
    //
    // This calls `crate::migrate::pending_migrations`, the entry point apps use:
    // `establish_migration_connection` alone is safe only on a thread that never entered a
    // runtime, which `with_migration_connection!` provides.
    #[tokio::test(flavor = "multi_thread")]
    async fn migration_functions_do_not_panic_from_an_async_caller() {
        const MIGRATIONS: crate::migrate::EmbeddedMigrations =
            diesel_migrations::embed_migrations!("tests/fixtures/plugin_migrations_ok");
        // Called from an `async fn` body without `spawn_blocking`, on a multi-thread
        // runtime, as an app's `on_startup` hook calls `autumn_web::migrate::run_pending`.
        let url = "postgres://invalid_user:invalid_password@0.0.0.0:1/invalid_db?sslmode=require";
        let result = crate::migrate::pending_migrations(url, MIGRATIONS);
        assert!(
            result.is_err(),
            "an unreachable TLS-requiring host must fail with a connection error \
             (not panic on nested block_on)"
        );
    }

    // `#[tokio::test]` is current-thread, so the one thread driving I/O is the one calling
    // the migration function. If `with_migration_connection!` ran the connect or the query
    // on the calling thread instead of a `thread::scope` thread, this would deadlock. A
    // stuck OS thread cannot be cancelled, so the watchdog hard-exits instead of hanging.
    #[tokio::test]
    async fn migration_functions_do_not_hang_on_a_current_thread_runtime() {
        const MIGRATIONS: crate::migrate::EmbeddedMigrations =
            diesel_migrations::embed_migrations!("tests/fixtures/plugin_migrations_ok");
        // A channel lets the watchdog stand down once the call returns. A detached
        // sleep-then-exit would keep counting and could exit the shared test binary
        // during a later test.
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let watchdog = std::thread::spawn(move || {
            if done_rx
                .recv_timeout(std::time::Duration::from_secs(20))
                .is_err()
            {
                eprintln!(
                    "migration_functions_do_not_hang_on_a_current_thread_runtime: \
                     timed out after 20s -- the TLS connect hung instead of failing fast"
                );
                std::process::exit(101);
            }
        });

        let url = "postgres://invalid_user:invalid_password@0.0.0.0:1/invalid_db?sslmode=require";
        let result = crate::migrate::pending_migrations(url, MIGRATIONS);
        assert!(
            result.is_err(),
            "an unreachable TLS-requiring host must fail with a connection error"
        );

        let _ = done_tx.send(());
        let _ = watchdog.join();
    }
}
