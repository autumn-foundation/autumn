//! The Postgres backend: rows, lifecycle records and enqueue.

#[cfg(feature = "postgres")]
use serde_json::Value;

#[cfg(feature = "db")]
use crate::AppState;
#[cfg(feature = "postgres")]
use crate::AutumnError;
#[cfg(feature = "db")]
use crate::AutumnResult;
#[cfg(feature = "postgres")]
use crate::time::Timestamp;

#[cfg(feature = "db")]
use super::admin::JobAdminMemoryBackend;
#[cfg(feature = "postgres")]
use super::admin::JobAdminRecord;
#[cfg(feature = "postgres")]
use super::admin::JobAdminStatus;
#[cfg(feature = "postgres")]
use super::admin::format_job_admin_time;
#[cfg(feature = "postgres")]
use super::admin::job_payload_identity;
#[cfg(feature = "postgres")]
use super::enqueue::RelativeDelay;
#[cfg(feature = "postgres")]
use super::execution::BatchEnqueueRow;
#[cfg(feature = "postgres")]
use super::execution::EnqueueOutcome;
#[cfg(feature = "postgres")]
use super::execution::ResolvedJobConstraints;
#[cfg(all(feature = "postgres", feature = "telemetry-otlp"))]
use super::handler::capture_job_trace_context;
#[cfg(feature = "postgres")]
use super::info::JobUniquenessWindow;
#[cfg(feature = "db")]
use super::local::JobMaxBackoff;
#[cfg(feature = "db")]
use super::local::job_retry_delay_ms;
#[cfg(feature = "postgres")]
use super::queues::normalize_queue_name;

// ─────────────────────────────────────────────────────────────────────────────
// Postgres job backend (feature = "postgres")
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(feature = "postgres")]
pub(super) type PgPool =
    diesel_async::pooled_connection::deadpool::Pool<diesel_async::AsyncPgConnection>;

#[cfg(feature = "postgres")]
pub(super) const PG_STATUS_ENQUEUED: &str = "enqueued";
#[cfg(feature = "postgres")]
pub(super) const PG_STATUS_RUNNING: &str = "running";
#[cfg(feature = "postgres")]
pub(super) const PG_STATUS_COMPLETED: &str = "completed";
#[cfg(feature = "postgres")]
pub(super) const PG_STATUS_FAILED: &str = "failed";

#[cfg(feature = "db")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PgLifecycleRecord<'a> {
    Success,
    /// A non-final failure that the DB requeued with `run_at = NOW() + backoff`.
    /// `ready_at_ms` carries that scheduled ready time (epoch ms) when the
    /// backoff is nonzero, so the local gauge records the retry as *scheduled*
    /// (not ready) until it becomes claimable; `None` means an immediate
    /// (backoff==0 / due-now) retry that counts toward ready depth right away.
    Retry {
        error: &'a str,
        attempt: u32,
        ready_at_ms: Option<u64>,
    },
    Failure {
        error: &'a str,
    },
}

#[cfg(feature = "postgres")]
pub(super) const fn pg_claim_transition_applied(rows_affected: usize) -> bool {
    rows_affected > 0
}

#[cfg(feature = "db")]
pub(super) fn record_pg_lifecycle_after_ack(
    ack_applied: bool,
    job_name: &str,
    job_id: &str,
    attempt: u32,
    lifecycle: PgLifecycleRecord<'_>,
    state: &AppState,
    job_admin: &JobAdminMemoryBackend,
) -> bool {
    // The worker is done with this claim. The note shows if something else
    // already balanced its start.
    let started_here = job_admin.take_local_claim(job_id, attempt);
    if ack_applied && !started_here {
        // A newer attempt balanced this start. The `record_*` call below
        // decrements again.
        state.job_registry.restore_in_flight(job_name);
    }
    if !ack_applied {
        // Stale-claim recovery evicted the claim before this ack ran and already requeued the
        // row (attempt < max_attempts) or dead-lettered it. Recovery owns the dead-letter
        // accounting, so record none here. Balance this worker's `record_start` once, and only
        // while this process still holds the note for this attempt (#3051, #3166): recovery in
        // this process, or a replacement attempt started here, already took the note (see
        // `record_lease_lost`). `record_retry` decrements `in_flight` without touching the
        // failure counters.
        let error = match lifecycle {
            PgLifecycleRecord::Failure { error } => error,
            _ => "visibility timeout expired",
        };
        if started_here {
            state.job_registry.record_retry(job_name, error, 0);
        }
        if job_admin.settle_lease_lost(job_id, attempt, error)
            && matches!(lifecycle, PgLifecycleRecord::Failure { .. })
        {
            job_admin.record_failure(job_id, error.to_owned());
        }
        return false;
    }

    match lifecycle {
        PgLifecycleRecord::Success => {
            state.job_registry.record_success(job_name);
            job_admin.record_success(job_id);
        }
        PgLifecycleRecord::Retry {
            error,
            attempt,
            ready_at_ms,
        } => {
            state.job_registry.record_retry(job_name, error, attempt);
            job_admin.record_retrying(job_id, error);
            // A backed-off retry has `run_at = NOW() + backoff` and is not claimable until then,
            // so record it as scheduled at that time; counting it ready would inflate the queue
            // depth and oldest-waiting age. A zero backoff is due now.
            //
            // `record_pg_enqueue` also refreshes this job id's entry in `pg_marks_by_job_id`, so a
            // cancel racing this retry removes the retry's mark, not the consumed original mark,
            // which could equal another job's mark.
            //
            // `Registry` timeline: `ready_at_ms` comes from this registry's clock, so eviction
            // must judge it against that clock, not real time.
            state.job_registry.record_pg_enqueue(
                job_name,
                job_id,
                ready_at_ms,
                crate::actuator::PgMarkTimeline::Registry,
            );
            job_admin.record_requeued(job_id, attempt.saturating_add(1));
        }
        PgLifecycleRecord::Failure { error } => {
            state
                .job_registry
                .record_failure(job_name, error.to_owned(), true);
            crate::alerts::notify_dead_lettered_job(state, job_name, job_id, error);
            job_admin.record_failure(job_id, error.to_owned());
        }
    }

    true
}

#[cfg(feature = "db")]
#[allow(clippy::too_many_arguments)]
pub(super) fn record_pg_lifecycle_ack_result(
    ack_result: AutumnResult<bool>,
    job_name: &str,
    job_id: &str,
    attempt: u32,
    outcome: &str,
    lifecycle: PgLifecycleRecord<'_>,
    state: &AppState,
    job_admin: &JobAdminMemoryBackend,
) -> bool {
    match ack_result {
        Ok(applied) => {
            let recorded = record_pg_lifecycle_after_ack(
                applied, job_name, job_id, attempt, lifecycle, state, job_admin,
            );
            if !recorded {
                tracing::warn!(
                    job = %job_name,
                    job_id = %job_id,
                    outcome = %outcome,
                    "postgres job ack skipped because claim changed"
                );
            }
            recorded
        }
        Err(error) => {
            tracing::warn!(
                job = %job_name,
                job_id = %job_id,
                outcome = %outcome,
                error = %error,
                "postgres job ack failed"
            );
            false
        }
    }
}

#[cfg(feature = "postgres")]
pub(super) fn record_pg_row_lifecycle_ack_result(
    ack_result: AutumnResult<bool>,
    row: &PgJobRow,
    outcome: &str,
    lifecycle: PgLifecycleRecord<'_>,
    state: &AppState,
    job_admin: &JobAdminMemoryBackend,
) -> bool {
    let attempt = u32::try_from(row.attempt).unwrap_or(0);
    record_pg_lifecycle_ack_result(
        ack_result, &row.name, &row.id, attempt, outcome, lifecycle, state, job_admin,
    )
}

#[cfg(feature = "db")]
pub(super) fn record_pg_cancel_after_ack(
    ack_result: AutumnResult<bool>,
    job_name: &str,
    job_id: &str,
    state: &AppState,
) -> bool {
    match ack_result {
        Ok(true) => {
            state.job_registry.record_cancel(job_name);
            true
        }
        Ok(false) => {
            tracing::warn!(
                job = %job_name,
                job_id = %job_id,
                "postgres job cancel ack skipped because claim changed"
            );
            false
        }
        Err(error) => {
            tracing::warn!(
                job = %job_name,
                job_id = %job_id,
                error = %error,
                "postgres job cancel ack failed"
            );
            false
        }
    }
}

#[cfg(feature = "postgres")]
pub(super) fn record_pg_row_cancel_after_ack(
    ack_result: AutumnResult<bool>,
    row: &PgJobRow,
    state: &AppState,
) -> bool {
    record_pg_cancel_after_ack(ack_result, &row.name, &row.id, state)
}

/// How long an idle Postgres worker waits before it polls for a job again.
///
/// The Postgres runtime has no `LISTEN`/`NOTIFY` wake-up. A new job waits
/// for the next poll. `docs/guide/jobs.md` states this value.
#[cfg(feature = "postgres")]
pub(super) const PG_WORKER_IDLE_SLEEP: std::time::Duration = std::time::Duration::from_millis(200);
#[cfg(feature = "postgres")]
pub(super) const PG_MAINTENANCE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);
/// How often to sweep expired rows out of `autumn_job_tracking`. Much
/// slower than [`PG_MAINTENANCE_INTERVAL`] (which recovers stale claims —
/// a latency-sensitive concern) since tracking-row expiry has no such
/// urgency: the row is already invisible to reads/writes the moment it
/// expires (`PgJobTrackingStore` filters on `expires_at` lazily), so this
/// sweep exists only to bound table growth over time, not correctness.
#[cfg(feature = "postgres")]
pub(super) const PG_TRACKING_CLEANUP_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(300);

/// Columns returned by every SELECT from `autumn_jobs` when OTLP is disabled.
#[cfg(all(feature = "postgres", not(feature = "telemetry-otlp")))]
pub(super) const PG_JOB_SELECT_COLS: &str = "id, name, queue, payload::TEXT AS payload, status, attempt, \
    max_attempts, initial_backoff_ms, enqueued_at, run_at, started_at, finished_at, \
    claimed_by, claimed_at, last_error";

/// Columns returned by every SELECT from `autumn_jobs` when OTLP is enabled.
/// Includes the nullable `traceparent` and `tracestate` columns added by the
/// `add_trace_context_to_jobs` migration.
#[cfg(all(feature = "postgres", feature = "telemetry-otlp"))]
pub(super) const PG_JOB_SELECT_COLS: &str = "id, name, queue, payload::TEXT AS payload, status, attempt, \
    max_attempts, initial_backoff_ms, enqueued_at, run_at, started_at, finished_at, \
    claimed_by, claimed_at, last_error, traceparent, tracestate";

/// A job row read from the `autumn_jobs` Postgres table.
#[cfg(feature = "postgres")]
#[derive(diesel::QueryableByName, Debug, Clone)]
#[allow(dead_code)]
pub(super) struct PgJobRow {
    #[diesel(sql_type = diesel::sql_types::Text)]
    pub(super) id: String,
    #[diesel(sql_type = diesel::sql_types::Text)]
    pub(super) name: String,
    #[diesel(sql_type = diesel::sql_types::Text)]
    pub(super) queue: String,
    #[diesel(sql_type = diesel::sql_types::Text)]
    pub(super) payload: String,
    #[diesel(sql_type = diesel::sql_types::Text)]
    pub(super) status: String,
    #[diesel(sql_type = diesel::sql_types::Integer)]
    pub(super) attempt: i32,
    #[diesel(sql_type = diesel::sql_types::Integer)]
    pub(super) max_attempts: i32,
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    pub(super) initial_backoff_ms: i64,
    #[diesel(sql_type = diesel::sql_types::Nullable<diesel::sql_types::Timestamptz>)]
    #[diesel(deserialize_as = crate::db::SqlNullableTimestamp)]
    pub(super) enqueued_at: Option<Timestamp>,
    #[diesel(sql_type = diesel::sql_types::Nullable<diesel::sql_types::Timestamptz>)]
    #[diesel(deserialize_as = crate::db::SqlNullableTimestamp)]
    pub(super) run_at: Option<Timestamp>,
    #[diesel(sql_type = diesel::sql_types::Nullable<diesel::sql_types::Timestamptz>)]
    #[diesel(deserialize_as = crate::db::SqlNullableTimestamp)]
    pub(super) started_at: Option<Timestamp>,
    #[diesel(sql_type = diesel::sql_types::Nullable<diesel::sql_types::Timestamptz>)]
    #[diesel(deserialize_as = crate::db::SqlNullableTimestamp)]
    pub(super) finished_at: Option<Timestamp>,
    #[diesel(sql_type = diesel::sql_types::Nullable<diesel::sql_types::Text>)]
    pub(super) claimed_by: Option<String>,
    #[diesel(sql_type = diesel::sql_types::Nullable<diesel::sql_types::Timestamptz>)]
    #[diesel(deserialize_as = crate::db::SqlNullableTimestamp)]
    pub(super) claimed_at: Option<Timestamp>,
    #[diesel(sql_type = diesel::sql_types::Nullable<diesel::sql_types::Text>)]
    pub(super) last_error: Option<String>,
    /// W3C `traceparent` captured at enqueue time.
    #[cfg(feature = "telemetry-otlp")]
    #[diesel(sql_type = diesel::sql_types::Nullable<diesel::sql_types::Text>)]
    pub(super) traceparent: Option<String>,
    /// W3C `tracestate` captured at enqueue time.
    #[cfg(feature = "telemetry-otlp")]
    #[diesel(sql_type = diesel::sql_types::Nullable<diesel::sql_types::Text>)]
    pub(super) tracestate: Option<String>,
}

#[cfg(feature = "postgres")]
impl PgJobRow {
    pub(super) fn to_admin_record(&self, status: JobAdminStatus) -> JobAdminRecord {
        let payload = serde_json::from_str::<Value>(&self.payload).unwrap_or(Value::Null);
        let (principal_id, correlation_id) = job_payload_identity(&payload);
        JobAdminRecord {
            id: super::JobId::new(self.id.clone()),
            name: self.name.clone(),
            queue: normalize_queue_name(&self.queue),
            status,
            enqueued_at: self.enqueued_at.map(format_job_admin_time),
            scheduled_for: if status == JobAdminStatus::Scheduled {
                self.run_at.map(format_job_admin_time)
            } else {
                None
            },
            started_at: self.started_at.map(format_job_admin_time),
            finished_at: self.finished_at.map(format_job_admin_time),
            attempt: u32::try_from(self.attempt).unwrap_or(0),
            max_attempts: u32::try_from(self.max_attempts).unwrap_or(1),
            last_error: self.last_error.clone(),
            principal_id,
            correlation_id,
            blocked_on_concurrency: false,
        }
    }
}

/// A simple count row for admin queries.
#[cfg(feature = "postgres")]
#[derive(diesel::QueryableByName)]
pub(super) struct PgCount {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    pub(super) count: i64,
}

#[cfg(feature = "postgres")]
#[derive(diesel::QueryableByName)]
pub(super) struct PgEnqueuedCounts {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    pub(super) enqueued_count: i64,
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    pub(super) scheduled_count: i64,
}

/// The cap for a stale-claim requeue in SQL, in ms.
///
/// Claims that expire together (handlers that hung on one dependency) must
/// not all run again at once (issue #3054). The SQL draws a per-row jitter in
/// `[0, min(cap, initial_backoff_ms * 2^(attempt-1))]`, as the recovery
/// updates many rows in one statement. Postgres uses its own `random()`.
/// `SQLite` mixes the row id with one draw from the app's entropy, so a sim
/// replays it (issue #3067). The cap is clamped like a relative enqueue, so
/// the SQL cannot overflow.
#[cfg(feature = "db")]
pub fn stale_requeue_cap_ms(state: &AppState) -> i64 {
    let cap = state
        .extension::<JobMaxBackoff>()
        .map_or(crate::backoff::DEFAULT_JOB_MAX_BACKOFF_MS, |cap| cap.0);
    pg_interval_ms(cap)
}

/// [`job_retry_delay_ms`] for a durable SQL row, whose columns are signed.
#[cfg(feature = "db")]
pub fn sql_row_retry_delay_ms(state: &AppState, initial_backoff_ms: i64, attempt: i32) -> u64 {
    job_retry_delay_ms(
        state,
        u64::try_from(initial_backoff_ms).unwrap_or(0),
        u32::try_from(attempt).unwrap_or(0),
    )
}

#[cfg(feature = "postgres")]
pub(super) async fn pg_evict_expired_unique_key(
    conn: &mut diesel_async::AsyncPgConnection,
    name: &str,
    key: &str,
    ttl_ms: i64,
) {
    use diesel_async::RunQueryDsl as _;
    let _ = diesel::sql_query(
        "UPDATE autumn_jobs \
         SET unique_key = NULL \
         WHERE name = $1 AND unique_key = $2 \
           AND unique_window = 'ttl' \
           AND enqueued_at <= NOW() - ($3::BIGINT * INTERVAL '1 millisecond') \
           AND status IN ('enqueued', 'running')",
    )
    .bind::<diesel::sql_types::Text, _>(name)
    .bind::<diesel::sql_types::Text, _>(key)
    .bind::<diesel::sql_types::BigInt, _>(ttl_ms)
    .execute(conn)
    .await;
}

/// A failed job INSERT. It keeps the diesel error as its source, so
/// [`pg_refused_the_row`] can read the SQLSTATE.
#[cfg(feature = "postgres")]
#[derive(Debug, thiserror::Error)]
#[error("pg job enqueue failed: {0}")]
struct PgEnqueueError(#[source] diesel::result::Error);

/// Whether a healthy Postgres refused this enqueue because of its own row or
/// its own transaction. Such an error is not an outage, so the `job_queue`
/// breaker must not count it as one (issue #3995).
///
/// The classes are data errors (22), constraint violations (23) and program
/// limits (54, for example a unique key too long for its index). `25P02` is
/// a caller's transaction that an earlier statement aborted. Every other
/// error is a possible outage, also one with no SQLSTATE.
#[cfg(feature = "postgres")]
pub(super) fn pg_refused_the_row(error: &AutumnError) -> bool {
    let Some(diesel::result::Error::DatabaseError(_, info)) =
        error.downcast_chain_ref::<diesel::result::Error>()
    else {
        return false;
    };
    info.sqlstate().is_some_and(|state| {
        matches!(state.class().as_str(), "22" | "23" | "54") || state.as_str() == "25P02"
    })
}

/// A job's due time as it reaches the Postgres INSERT.
///
/// `RelativeMs` keeps a relative delay distinct from an absolute instant so
/// the database computes `run_at` on its own clock (`NOW() + delay`) — the
/// "natural follow-up" named in [`JobClient::due_origin`], closing the
/// app-vs-database clock skew that stamping from `Timestamp::now()` and
/// binding the result would carry. `Absolute` is a real-world deadline the
/// caller chose (`enqueue_at`); it is inserted unchanged, exactly as before.
#[cfg(feature = "postgres")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PgDueAt {
    /// Run as soon as possible.
    Immediate,
    /// Run at this absolute instant.
    Absolute(Timestamp),
    /// Run this many milliseconds after the database's own `NOW()`.
    RelativeMs(i64),
}

/// A safe upper bound for a relative delay bound to Postgres as milliseconds.
///
/// `run_at_delay_ms * 1000` must fit inside Postgres's own `INTERVAL`/
/// `timestamptz` range or the INSERT errors instead of saturating — and that
/// range is narrower than a raw `i64` millisecond count in two ways: the
/// `bigint * interval` multiply runs through a `float8` cast, and
/// `timestamptz`'s own ceiling (294276 AD) is closer to "now" every day this
/// binary runs. Rather than chase either boundary, this stays a fixed 292
/// years — far more delay than any real caller requests, and far short of
/// both limits for as long as this code exists.
#[cfg(feature = "db")]
pub(super) const PG_MAX_RELATIVE_DELAY_MS: i64 = i64::MAX / 1_000_000;

/// A millisecond count that Postgres can multiply into an interval and add to
/// or subtract from `NOW()`. A larger count becomes
/// [`PG_MAX_RELATIVE_DELAY_MS`], which is forever in practice.
#[cfg(feature = "db")]
pub(super) fn pg_interval_ms(ms: u64) -> i64 {
    i64::try_from(ms)
        .unwrap_or(i64::MAX)
        .min(PG_MAX_RELATIVE_DELAY_MS)
}

/// Resolves the [`PgDueAt`] a Postgres enqueue should use.
///
/// `relative_delay` wins when present: it is the original delay `enqueue_in`
/// (or a transactional/after-commit sibling) was called with, so it is
/// measured from the database's clock. Otherwise `due_at` is either an
/// explicit `enqueue_at` instant or `None` (immediate).
#[cfg(feature = "postgres")]
pub(super) fn pg_due_from(
    relative_delay: Option<std::time::Duration>,
    due_at: Option<Timestamp>,
) -> PgDueAt {
    relative_delay.map_or_else(
        || due_at.map_or(PgDueAt::Immediate, PgDueAt::Absolute),
        |delay| {
            // Round up: `as_millis` truncates, so a 1.9ms delay would bind as 1ms and `run_at`
            // could become claimable before the delay elapsed.
            let ceil_delay = delay
                .checked_add(std::time::Duration::from_nanos(999_999))
                .unwrap_or(delay);
            let ms = i64::try_from(ceil_delay.as_millis()).unwrap_or(i64::MAX);
            if ms > PG_MAX_RELATIVE_DELAY_MS {
                // Matches `due_at_from`'s own overflow fallback so both paths
                // clamp to the same, representable instant.
                PgDueAt::Absolute(Timestamp::MAX)
            } else {
                PgDueAt::RelativeMs(ms)
            }
        },
    )
}

/// Shared INSERT for new job rows, with uniqueness dedup applied in SQL.
///
/// The `WHERE ... NOT EXISTS` guard handles the common dedup paths (an
/// in-flight twin, or — for TTL windows — any twin enqueued within the
/// window), and the `ON CONFLICT DO NOTHING` against the partial unique index
/// `idx_autumn_jobs_unique_inflight` closes the race where two app instances
/// pass the guard simultaneously. Zero rows inserted for a unique job means
/// the enqueue was coalesced.
#[cfg(feature = "postgres")]
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(super) async fn pg_insert_job(
    conn: &mut diesel_async::AsyncPgConnection,
    id: String,
    name: &str,
    queue: &str,
    payload: Value,
    max_attempts: u32,
    initial_backoff_ms: u64,
    due_at: Option<Timestamp>,
    relative_delay: Option<RelativeDelay>,
    constraints: &ResolvedJobConstraints,
) -> AutumnResult<EnqueueOutcome> {
    use diesel_async::RunQueryDsl as _;

    // TTL-window jobs dedupe on the time window only, so a job that outlives its TTL does not
    // block replacements. Pending and running windows dedupe on status.
    //
    // Each window has its own SQL text rather than one `CASE WHEN $8 IS NOT NULL`. The statement
    // is cached (`cached_sql`), so from its sixth run Postgres may use a generic plan, which
    // cannot fold a `CASE` on a parameter. That plan probed `idx_autumn_jobs_unique_key_enqueued`
    // and filtered the key's whole finished history on every in-flight-window enqueue, instead of
    // probing `idx_autumn_jobs_unique_inflight`. See docs/perf/job-enqueue-plan-cache.
    const DEDUP_GUARD_INFLIGHT: &str = "($6::TEXT IS NULL OR NOT EXISTS ( \
           SELECT 1 FROM autumn_jobs dup \
           WHERE dup.name = $2 AND dup.unique_key = $6 \
             AND dup.status IN ('enqueued', 'running') \
         ))";
    // `$8` is the TTL in milliseconds. Both texts bind it; only this one reads it.
    const DEDUP_GUARD_TTL: &str = "($6::TEXT IS NULL OR NOT EXISTS ( \
           SELECT 1 FROM autumn_jobs dup \
           WHERE dup.name = $2 AND dup.unique_key = $6 \
             AND dup.enqueued_at > NOW() - ($8::BIGINT * INTERVAL '1 millisecond') \
         ))";
    const UNIQUE_CONFLICT: &str = "ON CONFLICT (name, unique_key) \
         WHERE unique_key IS NOT NULL AND status IN ('enqueued', 'running') DO NOTHING";

    let queue = normalize_queue_name(queue);
    #[cfg(feature = "telemetry-otlp")]
    let (traceparent, tracestate) = capture_job_trace_context();
    let payload_str = serde_json::to_string(&payload).map_err(|e| {
        AutumnError::internal_server_error_msg(format!("serialize job payload: {e}"))
    })?;
    let unique_ttl_ms = match constraints.unique_window {
        Some(JobUniquenessWindow::TtlMs(ms)) => Some(pg_interval_ms(ms)),
        _ => None,
    };
    let has_unique_key = constraints.unique_key.is_some();
    let dedup_guard = if unique_ttl_ms.is_some() {
        DEDUP_GUARD_TTL
    } else {
        DEDUP_GUARD_INFLIGHT
    };
    let concurrency_limit = constraints
        .concurrency_limit
        .map(|limit| i32::try_from(limit).unwrap_or(i32::MAX));
    // Scope the concurrency key to a canonical value only when a limit is set;
    // an unscoped limit shares one pool per job name (NULL concurrency_key).
    let concurrency_key = if constraints.concurrency_limit.is_some() {
        constraints.concurrency_scope.clone()
    } else {
        None
    };

    // Evict expired TTL holds first: a long-running job past its TTL still occupies
    // `idx_autumn_jobs_unique_inflight`, and `ON CONFLICT DO NOTHING` would silently drop the
    // replacement.
    if let (Some(ttl), Some(key)) = (unique_ttl_ms, &constraints.unique_key) {
        pg_evict_expired_unique_key(conn, name, key.as_str(), ttl).await;
    }

    // Resolve the delay as late as possible, after the connection is acquired and eviction has
    // run, so time spent waiting on the pool or an interceptor is subtracted from the delay. Use
    // the real monotonic clock: Postgres's `clock_timestamp()` below is real time even when the
    // app runs on a virtual clock.
    let pg_due = pg_due_from(
        relative_delay.map(|delay| delay.remaining(crate::time::monotonic_now())),
        due_at,
    );
    let (run_at, run_at_delay_ms) = match pg_due {
        PgDueAt::Immediate => (None, None),
        PgDueAt::Absolute(at) => (Some(at), None),
        PgDueAt::RelativeMs(ms) => (None, Some(ms)),
    };
    let run_at = crate::db::SqlNullableTimestamp(run_at);

    // `run_at` is an explicit instant (`enqueue_at`), else a relative delay from the database's
    // clock (`enqueue_in`), else now. Computing the delay in SQL removes app-vs-database clock
    // skew (see [`PgDueAt`]). It reads `clock_timestamp()`, not `NOW()`: `NOW()` is fixed at
    // transaction start, and `pg_enqueue_on_conn_at` runs inside the caller's transaction, so
    // the delay would shrink by however long that had been open. `enqueued_at` keeps `NOW()`.
    #[cfg(not(feature = "telemetry-otlp"))]
    let query = diesel::sql_query(format!(
        "INSERT INTO autumn_jobs \
         (id, name, queue, payload, status, attempt, max_attempts, initial_backoff_ms, \
          enqueued_at, run_at, unique_key, unique_window, concurrency_key, concurrency_limit) \
         SELECT $1, $2, $12, $3::JSONB, 'enqueued', 1, $4, $5, NOW(), \
                COALESCE($11, clock_timestamp() + (COALESCE($13, 0)::BIGINT * INTERVAL '1 millisecond')), \
                $6, $7, $9, $10 \
         WHERE {dedup_guard} \
         {UNIQUE_CONFLICT}"
    ))
    .bind::<diesel::sql_types::Text, _>(id)
    .bind::<diesel::sql_types::Text, _>(name)
    .bind::<diesel::sql_types::Text, _>(payload_str)
    .bind::<diesel::sql_types::Integer, _>(i32::try_from(max_attempts).unwrap_or(i32::MAX))
    .bind::<diesel::sql_types::BigInt, _>(i64::try_from(initial_backoff_ms).unwrap_or(i64::MAX))
    .bind::<diesel::sql_types::Nullable<diesel::sql_types::Text>, _>(constraints.unique_key.clone())
    .bind::<diesel::sql_types::Nullable<diesel::sql_types::Text>, _>(
        constraints.unique_window_tag().map(str::to_owned),
    )
    .bind::<diesel::sql_types::Nullable<diesel::sql_types::BigInt>, _>(unique_ttl_ms)
    .bind::<diesel::sql_types::Nullable<diesel::sql_types::Text>, _>(concurrency_key)
    .bind::<diesel::sql_types::Nullable<diesel::sql_types::Integer>, _>(concurrency_limit)
    .bind::<diesel::sql_types::Nullable<diesel::sql_types::Timestamptz>, _>(run_at)
    .bind::<diesel::sql_types::Text, _>(queue.clone())
    .bind::<diesel::sql_types::Nullable<diesel::sql_types::BigInt>, _>(run_at_delay_ms);
    #[cfg(feature = "telemetry-otlp")]
    let query = diesel::sql_query(format!(
        "INSERT INTO autumn_jobs \
         (id, name, queue, payload, status, attempt, max_attempts, initial_backoff_ms, \
          enqueued_at, run_at, unique_key, unique_window, concurrency_key, concurrency_limit, \
          traceparent, tracestate) \
         SELECT $1, $2, $14, $3::JSONB, 'enqueued', 1, $4, $5, NOW(), \
                COALESCE($13, clock_timestamp() + (COALESCE($15, 0)::BIGINT * INTERVAL '1 millisecond')), \
                $6, $7, $9, $10, $11, $12 \
         WHERE {dedup_guard} \
         {UNIQUE_CONFLICT}"
    ))
    .bind::<diesel::sql_types::Text, _>(id)
    .bind::<diesel::sql_types::Text, _>(name)
    .bind::<diesel::sql_types::Text, _>(payload_str)
    .bind::<diesel::sql_types::Integer, _>(i32::try_from(max_attempts).unwrap_or(i32::MAX))
    .bind::<diesel::sql_types::BigInt, _>(i64::try_from(initial_backoff_ms).unwrap_or(i64::MAX))
    .bind::<diesel::sql_types::Nullable<diesel::sql_types::Text>, _>(constraints.unique_key.clone())
    .bind::<diesel::sql_types::Nullable<diesel::sql_types::Text>, _>(
        constraints.unique_window_tag().map(str::to_owned),
    )
    .bind::<diesel::sql_types::Nullable<diesel::sql_types::BigInt>, _>(unique_ttl_ms)
    .bind::<diesel::sql_types::Nullable<diesel::sql_types::Text>, _>(concurrency_key)
    .bind::<diesel::sql_types::Nullable<diesel::sql_types::Integer>, _>(concurrency_limit)
    .bind::<diesel::sql_types::Nullable<diesel::sql_types::Text>, _>(traceparent)
    .bind::<diesel::sql_types::Nullable<diesel::sql_types::Text>, _>(tracestate)
    .bind::<diesel::sql_types::Nullable<diesel::sql_types::Timestamptz>, _>(run_at)
    .bind::<diesel::sql_types::Text, _>(queue.clone())
    .bind::<diesel::sql_types::Nullable<diesel::sql_types::BigInt>, _>(run_at_delay_ms);

    let inserted = crate::db::cached_sql::cached(query)
        .execute(conn)
        .await
        .map_err(|e| AutumnError::internal_server_error(PgEnqueueError(e)))?;
    if inserted == 0 && has_unique_key {
        return Ok(EnqueueOutcome::Deduplicated);
    }
    Ok(EnqueueOutcome::Queued)
}

/// Batched, multi-row form of [`pg_insert_job`]. Inserts every row in
/// `rows` in one round trip. Each row still goes through the same dedup
/// guard and partial unique index `ON CONFLICT DO NOTHING` a single-row
/// call would use, so the result is the same as if each row had called
/// `pg_insert_job` on its own. Returns the ids that were inserted. An id
/// missing from the result was deduplicated.
///
/// Every row shares `name`, `queue`, `max_attempts`, `initial_backoff_ms`
/// (one job type, one settings lookup), and the job's uniqueness window
/// tag. Only the id, payload, due time, unique key, and concurrency key
/// vary per row. Do not include a row whose job settings declare a TTL
/// uniqueness window: its expired-key eviction
/// (`pg_evict_expired_unique_key`) needs its own round trip per key, and
/// this batch does not run it. [`JobClient::can_batch_enqueue`] checks
/// this before any row reaches here.
#[cfg(feature = "postgres")]
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(super) async fn pg_insert_jobs_many(
    pool: &PgPool,
    name: &str,
    queue: &str,
    max_attempts: u32,
    initial_backoff_ms: u64,
    unique_window_tag: Option<&'static str>,
    concurrency_limit: Option<i32>,
    rows: &[BatchEnqueueRow],
) -> AutumnResult<Vec<String>> {
    use diesel_async::RunQueryDsl as _;

    // The batch form of `pg_insert_job`'s `DEDUP_GUARD`, with the TTL
    // branch removed. A TTL-windowed job never reaches this function (see
    // above), so every row here dedupes on status alone.
    const DEDUP_GUARD: &str = "(t.unique_key IS NULL OR NOT EXISTS ( \
           SELECT 1 FROM autumn_jobs dup \
           WHERE dup.name = $1 AND dup.unique_key = t.unique_key \
             AND dup.status IN ('enqueued', 'running') \
         ))";
    const UNIQUE_CONFLICT: &str = "ON CONFLICT (name, unique_key) \
         WHERE unique_key IS NOT NULL AND status IN ('enqueued', 'running') DO NOTHING";

    #[derive(diesel::QueryableByName)]
    struct InsertedId {
        #[diesel(sql_type = diesel::sql_types::Text)]
        id: String,
    }

    let mut conn = pool
        .get()
        .await
        .map_err(|e| AutumnError::internal_server_error_msg(format!("pg job pool error: {e}")))?;

    // Borrowed, not cloned: binding `&str` reuses the strings `rows` owns, payload JSON
    // included, instead of copying the batch again.
    let ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
    let payloads: Vec<&str> = rows.iter().map(|row| row.payload_json.as_str()).collect();
    let run_ats: Vec<crate::db::SqlNullableTimestamp> = rows
        .iter()
        .map(|row| crate::db::SqlNullableTimestamp(row.due_at))
        .collect();
    let unique_keys: Vec<Option<&str>> = rows.iter().map(|row| row.unique_key.as_deref()).collect();
    let concurrency_keys: Vec<Option<&str>> = rows
        .iter()
        .map(|row| row.concurrency_key.as_deref())
        .collect();

    #[cfg(not(feature = "telemetry-otlp"))]
    let inserted = diesel::sql_query(format!(
        "INSERT INTO autumn_jobs \
         (id, name, queue, payload, status, attempt, max_attempts, initial_backoff_ms, \
          enqueued_at, run_at, unique_key, unique_window, concurrency_key, concurrency_limit) \
         SELECT t.id, $1, $2, t.payload::JSONB, 'enqueued', 1, $3, $4, NOW(), \
                COALESCE(t.run_at, NOW()), t.unique_key, $5, t.concurrency_key, $6 \
         FROM UNNEST($7::TEXT[], $8::TEXT[], $9::TIMESTAMPTZ[], $10::TEXT[], $11::TEXT[]) \
           AS t(id, payload, run_at, unique_key, concurrency_key) \
         WHERE {DEDUP_GUARD} \
         {UNIQUE_CONFLICT} \
         RETURNING id"
    ))
    .bind::<diesel::sql_types::Text, _>(name)
    .bind::<diesel::sql_types::Text, _>(queue)
    .bind::<diesel::sql_types::Integer, _>(i32::try_from(max_attempts).unwrap_or(i32::MAX))
    .bind::<diesel::sql_types::BigInt, _>(i64::try_from(initial_backoff_ms).unwrap_or(i64::MAX))
    .bind::<diesel::sql_types::Nullable<diesel::sql_types::Text>, _>(unique_window_tag)
    .bind::<diesel::sql_types::Nullable<diesel::sql_types::Integer>, _>(concurrency_limit)
    .bind::<diesel::sql_types::Array<diesel::sql_types::Text>, _>(ids)
    .bind::<diesel::sql_types::Array<diesel::sql_types::Text>, _>(payloads)
    .bind::<diesel::sql_types::Array<diesel::sql_types::Nullable<diesel::sql_types::Timestamptz>>, _>(
        run_ats,
    )
    .bind::<diesel::sql_types::Array<diesel::sql_types::Nullable<diesel::sql_types::Text>>, _>(
        unique_keys,
    )
    .bind::<diesel::sql_types::Array<diesel::sql_types::Nullable<diesel::sql_types::Text>>, _>(
        concurrency_keys,
    )
    .get_results::<InsertedId>(&mut conn)
    .await
    .map_err(|e| AutumnError::internal_server_error(PgEnqueueError(e)))?;

    #[cfg(feature = "telemetry-otlp")]
    let inserted = {
        let traceparents: Vec<Option<&str>> =
            rows.iter().map(|row| row.traceparent.as_deref()).collect();
        let tracestates: Vec<Option<&str>> =
            rows.iter().map(|row| row.tracestate.as_deref()).collect();
        diesel::sql_query(format!(
            "INSERT INTO autumn_jobs \
             (id, name, queue, payload, status, attempt, max_attempts, initial_backoff_ms, \
              enqueued_at, run_at, unique_key, unique_window, concurrency_key, concurrency_limit, \
              traceparent, tracestate) \
             SELECT t.id, $1, $2, t.payload::JSONB, 'enqueued', 1, $3, $4, NOW(), \
                    COALESCE(t.run_at, NOW()), t.unique_key, $5, t.concurrency_key, $6, \
                    t.traceparent, t.tracestate \
             FROM UNNEST($7::TEXT[], $8::TEXT[], $9::TIMESTAMPTZ[], $10::TEXT[], $11::TEXT[], \
                         $12::TEXT[], $13::TEXT[]) \
               AS t(id, payload, run_at, unique_key, concurrency_key, traceparent, tracestate) \
             WHERE {DEDUP_GUARD} \
             {UNIQUE_CONFLICT} \
             RETURNING id"
        ))
        .bind::<diesel::sql_types::Text, _>(name)
        .bind::<diesel::sql_types::Text, _>(queue)
        .bind::<diesel::sql_types::Integer, _>(i32::try_from(max_attempts).unwrap_or(i32::MAX))
        .bind::<diesel::sql_types::BigInt, _>(i64::try_from(initial_backoff_ms).unwrap_or(i64::MAX))
        .bind::<diesel::sql_types::Nullable<diesel::sql_types::Text>, _>(unique_window_tag)
        .bind::<diesel::sql_types::Nullable<diesel::sql_types::Integer>, _>(concurrency_limit)
        .bind::<diesel::sql_types::Array<diesel::sql_types::Text>, _>(ids)
        .bind::<diesel::sql_types::Array<diesel::sql_types::Text>, _>(payloads)
        .bind::<diesel::sql_types::Array<diesel::sql_types::Nullable<diesel::sql_types::Timestamptz>>, _>(
            run_ats,
        )
        .bind::<diesel::sql_types::Array<diesel::sql_types::Nullable<diesel::sql_types::Text>>, _>(
            unique_keys,
        )
        .bind::<diesel::sql_types::Array<diesel::sql_types::Nullable<diesel::sql_types::Text>>, _>(
            concurrency_keys,
        )
        .bind::<diesel::sql_types::Array<diesel::sql_types::Nullable<diesel::sql_types::Text>>, _>(
            traceparents,
        )
        .bind::<diesel::sql_types::Array<diesel::sql_types::Nullable<diesel::sql_types::Text>>, _>(
            tracestates,
        )
        .get_results::<InsertedId>(&mut conn)
        .await
        .map_err(|e| {
            AutumnError::internal_server_error(PgEnqueueError(e))
        })?
    };

    Ok(inserted.into_iter().map(|row| row.id).collect())
}

/// Insert a new job row into `autumn_jobs` for immediate execution.
///
/// Thin wrapper over [`pg_enqueue_job_at`] with no delay; retained for the
/// Postgres backend's test suite, which exercises the immediate path directly.
#[cfg(all(feature = "postgres", test))]
#[allow(clippy::too_many_arguments)]
pub(super) async fn pg_enqueue_job(
    pool: &PgPool,
    id: String,
    name: &str,
    queue: &str,
    payload: Value,
    max_attempts: u32,
    initial_backoff_ms: u64,
    constraints: &ResolvedJobConstraints,
) -> AutumnResult<EnqueueOutcome> {
    pg_enqueue_job_at(
        pool,
        id,
        name,
        queue,
        payload,
        max_attempts,
        initial_backoff_ms,
        None,
        None,
        constraints,
    )
    .await
}

/// Insert a new job row into `autumn_jobs` with an explicit due time.
///
/// When `run_at` lands in the future the row is durable but invisible to the
/// claim query (`WHERE run_at <= NOW()`) until then — a crash-safe delayed
/// enqueue. `due_at`/`relative_delay` are resolved into a [`PgDueAt`] inside
/// [`pg_insert_job`], after this function's own `pool.get()` wait — see that
/// function's comment on why a relative delay must be resolved that late.
#[cfg(feature = "postgres")]
#[allow(clippy::too_many_arguments)]
pub(super) async fn pg_enqueue_job_at(
    pool: &PgPool,
    id: String,
    name: &str,
    queue: &str,
    payload: Value,
    max_attempts: u32,
    initial_backoff_ms: u64,
    due_at: Option<Timestamp>,
    relative_delay: Option<RelativeDelay>,
    constraints: &ResolvedJobConstraints,
) -> AutumnResult<EnqueueOutcome> {
    let mut conn = pool
        .get()
        .await
        .map_err(|e| AutumnError::internal_server_error_msg(format!("pg job pool error: {e}")))?;
    pg_insert_job(
        &mut conn,
        id,
        name,
        queue,
        payload,
        max_attempts,
        initial_backoff_ms,
        due_at,
        relative_delay,
        constraints,
    )
    .await
}

/// Insert a job into `autumn_jobs` using an **already-open connection**.
///
/// Unlike [`pg_enqueue_job_at`], this function does not acquire a new connection
/// from the pool. The INSERT participates in whatever transaction the caller
/// has open, so if the caller rolls back, the job row disappears atomically.
/// When `run_at` is in the future the row is also a crash-safe delayed enqueue:
/// invisible to workers until **both** the transaction commits **and** the due
/// time passes.
#[cfg(feature = "postgres")]
#[allow(clippy::too_many_arguments)]
pub(super) async fn pg_enqueue_on_conn_at(
    conn: &mut diesel_async::AsyncPgConnection,
    id: String,
    name: &str,
    queue: &str,
    payload: Value,
    max_attempts: u32,
    initial_backoff_ms: u64,
    due_at: Option<Timestamp>,
    relative_delay: Option<RelativeDelay>,
    constraints: &ResolvedJobConstraints,
) -> AutumnResult<EnqueueOutcome> {
    pg_insert_job(
        conn,
        id,
        name,
        queue,
        payload,
        max_attempts,
        initial_backoff_ms,
        due_at,
        relative_delay,
        constraints,
    )
    .await
}

/// Atomically claim the next ready job with `SELECT … FOR UPDATE SKIP LOCKED`.
///
/// Returns `None` if the queue is empty or all ready rows are locked by
/// competing workers.
/// Advisory lock key serializing claims when concurrency-limited jobs exist.
///
/// The claim query counts running jobs per concurrency group; without
/// serialization two workers could both observe a free slot and exceed the
/// cap. The lock is transaction-scoped and only taken when at least one
/// registered job declares a concurrency limit, so unconstrained deployments
/// keep fully parallel claims.
#[cfg(feature = "postgres")]
pub(super) const PG_CLAIM_ADVISORY_LOCK_KEY: i64 = 0x6175_7475_6d6e_6a62; // "autumnjb"

#[cfg(feature = "postgres")]
pub(super) fn pg_claim_sql() -> String {
    // `$2` is the worker's ordered queue list: ordering by position drains higher-priority queues
    // first, and a per-iteration rotation of the list gives weighted draining. `$3` is the
    // deferred job names (#1720), empty unless the cost signal is high; those rows stay enqueued
    // and keep their attempt. Single-queue claims use `pg_claim_sql_single_queue` instead.
    //
    // Each queue is probed in list order with its own `ORDER BY run_at LIMIT 1`, so
    // `idx_autumn_jobs_queue_ready (queue, run_at)` serves each queue head instead of sorting the
    // whole ready backlog (`ORDER BY array_position(..)` is opaque to the planner). `WITH
    // ORDINALITY` output is already sorted on `ord`, so Postgres stops at the first probe that
    // returns a row and locks only the row it claims (#3182). Do not add a second sort key: then
    // Postgres also runs the next probe and locks its row.
    format!(
        "UPDATE autumn_jobs \
         SET status = 'running', started_at = NOW(), claimed_by = $1, claimed_at = NOW(), \
             pending_unique_key = CASE WHEN unique_window = 'pending' THEN unique_key ELSE NULL END, \
             unique_key = CASE WHEN unique_window = 'pending' THEN NULL ELSE unique_key END \
         WHERE id = ( \
           SELECT picked.id \
           FROM unnest($2::text[]) WITH ORDINALITY AS q(queue, ord) \
           CROSS JOIN LATERAL ( \
             SELECT candidate.id FROM autumn_jobs candidate \
             WHERE candidate.status = 'enqueued' AND candidate.run_at <= NOW() \
               AND candidate.queue = q.queue \
               AND (candidate.concurrency_limit IS NULL OR ( \
                 SELECT COUNT(*) FROM autumn_jobs running \
                 WHERE running.status = 'running' \
                   AND running.name = candidate.name \
                   AND running.concurrency_key IS NOT DISTINCT FROM candidate.concurrency_key \
               ) < candidate.concurrency_limit) \
               AND NOT (candidate.name = ANY($3)) \
             ORDER BY candidate.run_at ASC \
             LIMIT 1 \
             FOR UPDATE SKIP LOCKED \
           ) picked \
           ORDER BY q.ord \
           LIMIT 1 \
         ) \
         RETURNING {PG_JOB_SELECT_COLS}"
    )
}

/// Claim query for the single-queue case (`queue_order` has exactly one
/// entry — no `[jobs] queues` priority config, the common case).
///
/// `pg_claim_sql`'s `ORDER BY array_position($2::text[], candidate.queue),
/// candidate.run_at` cannot be served by `idx_autumn_jobs_queue_ready (queue,
/// run_at)`: `array_position` is opaque to the planner at plan time (its
/// value depends on the bound array parameter), so even though it is
/// constant across every row that passes `queue = ANY($2)` when the array has
/// one element, the planner cannot prove that and falls back to a full
/// Bitmap-Heap-Scan-then-Sort of the *entire* ready backlog for the queue
/// before `LIMIT 1` picks one row (measured: O(backlog) buffers, external
/// merge sort spill past ~400k ready rows).
///
/// Dropping `array_position` from `ORDER BY` and using `queue = $2` (scalar)
/// instead of `queue = ANY($2)` is exactly equivalent when there is only one
/// queue to consider — `array_position` was constant for every candidate row
/// anyway — but lets the planner recognize `(queue, run_at)` index order and
/// do an `Index Scan` + `Limit 1`, touching O(1) buffers regardless of
/// backlog size.
///
/// The concurrency check reads the running counts from one uncorrelated
/// subquery: a `jsonb` object keyed by `[name, concurrency_key]`, which keeps a
/// NULL key apart from every string key, as `IS NOT DISTINCT FROM` does.
/// Postgres plans it as an `InitPlan`, so it runs at most once per claim, and only
/// once the scan reaches a concurrency-limited row. A correlated `COUNT(*)` would
/// run once per scanned row instead. A saturated group's backlog is the oldest
/// ready work, so the scan passes every one of its rows on each claim, and the
/// per-row count was most of the claim's buffers (101,823 of them per claim
/// with 50,000 blocked rows; 1,825 with this check). The counts come from the
/// statement's snapshot either way.
#[cfg(feature = "postgres")]
pub(super) fn pg_claim_sql_single_queue() -> String {
    format!(
        "UPDATE autumn_jobs \
         SET status = 'running', started_at = NOW(), claimed_by = $1, claimed_at = NOW(), \
             pending_unique_key = CASE WHEN unique_window = 'pending' THEN unique_key ELSE NULL END, \
             unique_key = CASE WHEN unique_window = 'pending' THEN NULL ELSE unique_key END \
         WHERE id = ( \
           SELECT candidate.id FROM autumn_jobs candidate \
           WHERE candidate.status = 'enqueued' AND candidate.run_at <= NOW() \
             AND candidate.queue = $2 \
             AND (candidate.concurrency_limit IS NULL OR COALESCE(( ( \
               SELECT jsonb_object_agg(busy.k, busy.n) FROM ( \
                 SELECT jsonb_build_array(running.name, running.concurrency_key)::text AS k, \
                        COUNT(*) AS n \
                 FROM autumn_jobs running \
                 WHERE running.status = 'running' \
                 GROUP BY running.name, running.concurrency_key \
               ) busy \
             ) ->> jsonb_build_array(candidate.name, candidate.concurrency_key)::text \
             )::bigint, 0) < candidate.concurrency_limit) \
             AND NOT (candidate.name = ANY($3)) \
           ORDER BY candidate.run_at ASC \
           LIMIT 1 \
           FOR UPDATE SKIP LOCKED \
         ) \
         RETURNING {PG_JOB_SELECT_COLS}"
    )
}

/// Single-queue claim for the cost-deferral case (issue #1720): `deferred` is
/// non-empty, so some job names are parked at the head of the queue.
///
/// `pg_claim_sql_single_queue` walks `idx_autumn_jobs_queue_ready` in `run_at`
/// order and drops parked names with a heap-side filter, so a poll costs
/// O(parked backlog) buffers, and the backlog grows because nothing claims the
/// parked names. This variant instead skip-scans the distinct ready names on
/// `idx_autumn_jobs_queue_name_ready (queue, name, run_at)` (one index-only
/// probe per name), keeps the runnable ones with the `run_at` of their earliest
/// due row (`heads`), and walks them in that order. Each probe returns the
/// name's earliest concurrency-eligible row strictly earlier than the best found
/// so far, and the walk stops at the first name whose head cannot beat the best,
/// so a name with a large saturated backlog is never scanned past the point the
/// plain claim would have stopped at. The claimed row is the one
/// `pg_claim_sql_single_queue` would pick (ties on `run_at` stay unordered, as
/// before). Each probe locks one row. Postgres releases the locks when the
/// transaction ends.
///
/// `heads` is referenced twice (the walk's base term tests it) so Postgres 12+
/// materializes it instead of inlining it into every iteration; `AS MATERIALIZED`
/// is not used because Postgres 11, the test-container default, rejects it.
///
/// Used only when `deferred` is non-empty, so the common path is untouched.
#[cfg(feature = "postgres")]
pub(super) fn pg_claim_sql_single_queue_deferred() -> String {
    format!(
        "UPDATE autumn_jobs SET status = 'running', started_at = NOW(), claimed_by = $1, claimed_at = NOW(), \
         pending_unique_key = CASE WHEN unique_window = 'pending' THEN unique_key ELSE NULL END, \
         unique_key = CASE WHEN unique_window = 'pending' THEN NULL ELSE unique_key END \
         WHERE id = ( \
         WITH RECURSIVE names(n, skip) AS ( \
         (SELECT name, name = ANY($3) FROM autumn_jobs \
         WHERE status = 'enqueued' AND queue = $2 ORDER BY name LIMIT 1) \
         UNION ALL \
         SELECT nx.name, nx.name = ANY($3) FROM names \
         CROSS JOIN LATERAL (SELECT name FROM autumn_jobs \
         WHERE status = 'enqueued' AND queue = $2 AND name > names.n ORDER BY name LIMIT 1) nx \
         ), \
         heads AS ( \
         SELECT names.n, h.head, row_number() OVER (ORDER BY h.head, names.n) AS i FROM names \
         CROSS JOIN LATERAL (SELECT run_at AS head FROM autumn_jobs \
         WHERE status = 'enqueued' AND queue = $2 AND name = names.n AND run_at <= NOW() \
         ORDER BY run_at LIMIT 1) h \
         WHERE NOT names.skip \
         ), \
         walk(i, best_at, best_id) AS ( \
         SELECT 0::bigint, NULL::timestamptz, NULL::text WHERE EXISTS (SELECT 1 FROM heads) \
         UNION ALL \
         SELECT heads.i, COALESCE(p.run_at, walk.best_at), COALESCE(p.id, walk.best_id) \
         FROM walk \
         JOIN heads ON heads.i = walk.i + 1 AND (walk.best_at IS NULL OR heads.head < walk.best_at) \
         LEFT JOIN LATERAL ( \
         SELECT candidate.id, candidate.run_at FROM autumn_jobs candidate \
         WHERE candidate.status = 'enqueued' AND candidate.run_at <= NOW() \
         AND (walk.best_at IS NULL OR candidate.run_at < walk.best_at) \
         AND candidate.queue = $2 AND candidate.name = heads.n \
         AND (candidate.concurrency_limit IS NULL OR (SELECT COUNT(*) FROM autumn_jobs running \
         WHERE running.status = 'running' AND running.name = candidate.name \
         AND running.concurrency_key IS NOT DISTINCT FROM candidate.concurrency_key) < candidate.concurrency_limit) \
         ORDER BY candidate.run_at ASC LIMIT 1 FOR UPDATE SKIP LOCKED) p ON true \
         ) \
         SELECT best_id FROM walk WHERE best_id IS NOT NULL ORDER BY i DESC LIMIT 1) \
         RETURNING {PG_JOB_SELECT_COLS}"
    )
}

/// The single-queue claim text for this poll: the plain claim, or the
/// skip-scan variant while any job name is deferred.
#[cfg(feature = "postgres")]
pub(super) fn pg_single_queue_claim_sql(deferred: &[String]) -> String {
    if deferred.is_empty() {
        pg_claim_sql_single_queue()
    } else {
        pg_claim_sql_single_queue_deferred()
    }
}

#[cfg(all(feature = "postgres", test))]
pub(super) async fn pg_claim_next_job(
    pool: &PgPool,
    worker_id: &super::WorkerId,
    serialize_claims: bool,
    queue_order: &[String],
) -> Option<PgJobRow> {
    pg_claim_next_job_except(pool, worker_id, serialize_claims, queue_order, &[]).await
}

/// Claim the next ready job, but not a job named in `deferred` (issue #1720).
#[cfg(feature = "postgres")]
pub(super) async fn pg_claim_next_job_except(
    pool: &PgPool,
    worker_id: &super::WorkerId,
    serialize_claims: bool,
    queue_order: &[String],
    deferred: &[String],
) -> Option<PgJobRow> {
    use diesel::OptionalExtension as _;
    type Names = diesel::sql_types::Array<diesel::sql_types::Text>;
    use diesel_async::{AsyncConnection as _, RunQueryDsl as _};

    let mut conn = pool.get().await.ok()?;
    // Single-queue claims get their own query text; see `pg_claim_sql_single_queue`.
    let claimed = if let [only_queue] = queue_order {
        let sql = pg_single_queue_claim_sql(deferred);
        let only_queue = only_queue.clone();
        let deferred = deferred.to_vec();
        if serialize_claims {
            let worker_id = worker_id.clone();
            conn.transaction::<Option<PgJobRow>, diesel::result::Error, _>(async move |conn| {
                crate::db::cached_sql::cached(
                    diesel::sql_query("SELECT pg_advisory_xact_lock($1)")
                        .bind::<diesel::sql_types::BigInt, _>(PG_CLAIM_ADVISORY_LOCK_KEY),
                )
                .execute(conn)
                .await?;
                crate::db::cached_sql::cached(
                    diesel::sql_query(sql)
                        .bind::<diesel::sql_types::Text, _>(worker_id.as_str())
                        .bind::<diesel::sql_types::Text, _>(only_queue)
                        .bind::<Names, _>(deferred),
                )
                .get_result::<PgJobRow>(conn)
                .await
                .optional()
            })
            .await
        } else {
            crate::db::cached_sql::cached(
                diesel::sql_query(sql)
                    .bind::<diesel::sql_types::Text, _>(worker_id.as_str())
                    .bind::<diesel::sql_types::Text, _>(only_queue)
                    .bind::<Names, _>(deferred),
            )
            .get_result::<PgJobRow>(&mut *conn)
            .await
            .optional()
        }
    } else {
        let sql = pg_claim_sql();
        let queue_order = queue_order.to_vec();
        let deferred = deferred.to_vec();
        if serialize_claims {
            let worker_id = worker_id.clone();
            conn.transaction::<Option<PgJobRow>, diesel::result::Error, _>(async move |conn| {
                crate::db::cached_sql::cached(
                    diesel::sql_query("SELECT pg_advisory_xact_lock($1)")
                        .bind::<diesel::sql_types::BigInt, _>(PG_CLAIM_ADVISORY_LOCK_KEY),
                )
                .execute(conn)
                .await?;
                crate::db::cached_sql::cached(
                    diesel::sql_query(sql)
                        .bind::<diesel::sql_types::Text, _>(worker_id.as_str())
                        .bind::<diesel::sql_types::Array<diesel::sql_types::Text>, _>(queue_order)
                        .bind::<Names, _>(deferred),
                )
                .get_result::<PgJobRow>(conn)
                .await
                .optional()
            })
            .await
        } else {
            crate::db::cached_sql::cached(
                diesel::sql_query(sql)
                    .bind::<diesel::sql_types::Text, _>(worker_id.as_str())
                    .bind::<diesel::sql_types::Array<diesel::sql_types::Text>, _>(queue_order)
                    .bind::<Names, _>(deferred),
            )
            .get_result::<PgJobRow>(&mut *conn)
            .await
            .optional()
        }
    };
    claimed.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "postgres job claim query failed");
        None
    })
}
