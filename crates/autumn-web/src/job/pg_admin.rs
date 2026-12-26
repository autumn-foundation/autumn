//! The Postgres job admin backend.

#[cfg(feature = "postgres")]
use std::sync::Arc;

#[cfg(feature = "postgres")]
use serde_json::Value;

#[cfg(feature = "postgres")]
use crate::AutumnError;
#[cfg(feature = "postgres")]
use crate::AutumnResult;
#[cfg(feature = "postgres")]
use crate::time::Timestamp;

#[cfg(feature = "postgres")]
use super::JobId;
#[cfg(feature = "postgres")]
use super::admin::DEFAULT_JOB_ADMIN_HISTORY_LIMIT;
#[cfg(feature = "postgres")]
use super::admin::JobAdminBackend;
#[cfg(feature = "postgres")]
use super::admin::JobAdminCounts;
#[cfg(feature = "postgres")]
use super::admin::JobAdminFuture;
#[cfg(feature = "postgres")]
use super::admin::JobAdminPage;
#[cfg(feature = "postgres")]
use super::admin::JobAdminQuery;
#[cfg(feature = "postgres")]
use super::admin::JobAdminSnapshot;
#[cfg(feature = "postgres")]
use super::admin::JobAdminStatus;
#[cfg(feature = "postgres")]
use super::postgres::PG_JOB_SELECT_COLS;
#[cfg(feature = "postgres")]
use super::postgres::{
    PG_STATUS_COMPLETED, PG_STATUS_ENQUEUED, PG_STATUS_FAILED, PG_STATUS_RUNNING, PgCount,
    PgEnqueuedCounts, PgJobRow, PgPool,
};

/// Postgres-backed job admin dashboard.
#[cfg(feature = "postgres")]
#[derive(Clone)]
pub(super) struct PgJobAdminBackend {
    pub(super) pool: PgPool,
    /// Job registry whose per-queue waiting gauges the admin-cancel path must
    /// decrement, mirroring the redis backend.
    pub(super) registry: crate::actuator::JobRegistry,
    /// Injected clock source for the snapshot window boundaries. Defaults to
    /// [`crate::time::SystemClock`]; a simulation pins it for determinism.
    /// The admin-cancel scheduled/ready classification does not use this —
    /// see [`PgCancelRow`].
    pub(super) clock: Arc<dyn crate::time::ClockSource>,
}

/// Row returned when an admin-cancel transitions a still-enqueued Postgres job
/// to `discarded`. Carries the fields needed to settle the tracked record
/// (`payload`) and to decrement the correct per-queue waiting gauge (`name`
/// resolves the queue, `run_at`/`offset_ms` together locate the mark).
///
/// A canceled job's registry mark can live on any of three timelines
/// depending on how it was enqueued (see
/// [`crate::actuator::JobRegistry::record_cancel_at_backend_offset`] for how
/// each is reconstructed):
///
/// * `enqueue_at` (absolute) stamps the mark with the caller's own instant
///   verbatim — the same value `run_at` stores, no clock read in between —
///   so `run_at` matches it exactly;
/// * `enqueue_in` (relative delay) stamps the mark from `due_origin()`'s
///   real-time reading, reconstructed via `offset_ms`;
/// * an immediate enqueue stamps the mark from the registry's own injected
///   clock, also reconstructed via `offset_ms`, on that clock's timeline
///   instead.
///
/// `offset_ms` is `run_at - clock_timestamp()` in milliseconds, computed
/// entirely in SQL, never against `self.clock.now()`: comparing `run_at` to
/// the app's clock directly would reintroduce the same app-vs-database skew
/// this whole change exists to remove. A NULL `run_at` (never happens in
/// practice — it is stored as `COALESCE($run_at, NOW())`) coalesces
/// `offset_ms` to a very negative value, treating it as ready for safety.
#[cfg(feature = "postgres")]
#[derive(diesel::QueryableByName)]
pub(super) struct PgCancelRow {
    #[diesel(sql_type = diesel::sql_types::Text)]
    payload: String,
    #[diesel(sql_type = diesel::sql_types::Text)]
    name: String,
    #[diesel(sql_type = diesel::sql_types::Nullable<diesel::sql_types::Timestamptz>)]
    #[diesel(deserialize_as = crate::db::SqlNullableTimestamp)]
    run_at: Option<Timestamp>,
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    offset_ms: i64,
}

#[cfg(feature = "postgres")]
#[derive(diesel::QueryableByName)]
pub(super) struct PgPayloadRow {
    #[diesel(sql_type = diesel::sql_types::Text)]
    payload: String,
}

#[cfg(feature = "postgres")]
impl PgJobAdminBackend {
    async fn pg_snapshot(&self, query: &JobAdminQuery) -> AutumnResult<JobAdminSnapshot> {
        let mut conn = self.pool.get().await.map_err(|e| {
            AutumnError::internal_server_error_msg(format!("pg admin pool error: {e}"))
        })?;
        let per_page = i64::try_from(query.per_page.clamp(1, 100)).unwrap_or(10);
        let now = self.clock.now();

        let (enqueued, scheduled) = pg_enqueued_and_scheduled_pages(
            &mut conn,
            query.enqueued_page,
            query.scheduled_page,
            per_page,
        )
        .await?;
        let running = pg_admin_page(
            &mut conn,
            PG_STATUS_RUNNING,
            "started_at",
            None,
            query.running_page,
            per_page,
        )
        .await?;
        let completed = pg_admin_page(
            &mut conn,
            PG_STATUS_COMPLETED,
            "finished_at",
            Some(completed_since(now)),
            query.completed_page,
            per_page,
        )
        .await?;
        let failed = pg_admin_page(
            &mut conn,
            PG_STATUS_FAILED,
            "finished_at",
            Some(failed_since(now)),
            query.failed_page,
            per_page,
        )
        .await?;

        Ok(JobAdminSnapshot {
            enqueued,
            scheduled,
            running,
            completed,
            failed,
            schedules: Vec::new(),
            bounded_history_limit: DEFAULT_JOB_ADMIN_HISTORY_LIMIT,
        })
    }

    /// The totals of [`Self::pg_snapshot`], from the same count statements.
    async fn pg_counts(&self) -> AutumnResult<JobAdminCounts> {
        let mut conn = self.pool.get().await.map_err(|e| {
            AutumnError::internal_server_error_msg(format!("pg admin pool error: {e}"))
        })?;
        let now = self.clock.now();
        let queue = pg_queue_counts(&mut conn).await?;
        let running = pg_admin_count(&mut conn, PG_STATUS_RUNNING, "started_at", None).await?;
        let completed = pg_admin_count(
            &mut conn,
            PG_STATUS_COMPLETED,
            "finished_at",
            Some(completed_since(now)),
        )
        .await?;
        let failed = pg_admin_count(
            &mut conn,
            PG_STATUS_FAILED,
            "finished_at",
            Some(failed_since(now)),
        )
        .await?;
        Ok(JobAdminCounts {
            enqueued: u64::try_from(queue.enqueued_count).unwrap_or(0),
            scheduled: u64::try_from(queue.scheduled_count).unwrap_or(0),
            running: u64::try_from(running).unwrap_or(0),
            completed: u64::try_from(completed).unwrap_or(0),
            failed: u64::try_from(failed).unwrap_or(0),
        })
    }

    pub(super) async fn pg_retry_failed(&self, id: &str) -> AutumnResult<()> {
        use diesel::OptionalExtension as _;
        use diesel_async::RunQueryDsl as _;

        let mut conn = self.pool.get().await.map_err(|e| {
            AutumnError::internal_server_error_msg(format!("pg admin pool error: {e}"))
        })?;
        // Snapshot the tracking record before the UPDATE below makes the retry visible to
        // workers, so the reset can skip a retry that completes before this function returns.
        let pre_retry_row = diesel::sql_query(
            "SELECT payload::TEXT AS payload FROM autumn_jobs WHERE id = $1 AND status = 'failed'",
        )
        .bind::<diesel::sql_types::Text, _>(id)
        .get_result::<PgPayloadRow>(&mut *conn)
        .await
        .optional()
        .map_err(|e| {
            AutumnError::internal_server_error_msg(format!("pg admin retry failed: {e}"))
        })?;
        let retry_snapshot = match &pre_retry_row {
            Some(row) => {
                let payload = serde_json::from_str::<Value>(&row.payload).unwrap_or(Value::Null);
                crate::job_tracking::capture_retry_snapshot(&payload).await
            }
            None => None,
        };
        // The UPDATE also restores a `pending`-window dedup key: a claim moved
        // it to `pending_unique_key`. The `NOT EXISTS` guard leaves it alone
        // when a live twin holds the key. Same rule as `pg_nack_failure`.
        let updated = diesel::sql_query(
            "UPDATE autumn_jobs \
             SET status = 'enqueued', attempt = 1, run_at = NOW(), enqueued_at = NOW(), \
                 started_at = NULL, finished_at = NULL, \
                 claimed_by = NULL, claimed_at = NULL, last_error = NULL, \
                 unique_key = CASE \
                   WHEN pending_unique_key IS NOT NULL \
                        AND NOT EXISTS ( \
                            SELECT 1 FROM autumn_jobs dup \
                            WHERE dup.name = autumn_jobs.name \
                              AND dup.unique_key = autumn_jobs.pending_unique_key \
                              AND dup.id != autumn_jobs.id \
                              AND dup.status IN ('enqueued', 'running') \
                        ) \
                   THEN pending_unique_key \
                   ELSE unique_key \
                   END, \
                 pending_unique_key = NULL \
             WHERE id = $1 AND status = 'failed' \
             RETURNING payload::TEXT AS payload",
        )
        .bind::<diesel::sql_types::Text, _>(id)
        .get_result::<PgPayloadRow>(&mut *conn)
        .await
        .optional()
        .map_err(|e| {
            // The retried row keeps its unique_key, so an equivalent in-flight job trips the
            // partial unique index: report a conflict rather than drop uniqueness.
            if e.to_string().contains("idx_autumn_jobs_unique_inflight") {
                AutumnError::bad_request_msg(
                    "an equivalent unique job is already pending or running; \
                     retry after it settles",
                )
            } else {
                AutumnError::internal_server_error_msg(format!("pg admin retry failed: {e}"))
            }
        })?;
        let Some(row) = updated else {
            return Err(AutumnError::not_found_msg(format!(
                "job '{id}' not found or not in failed state"
            )));
        };
        // The record is `Failed` from the original run. Reset it to `Pending` so the retry's
        // mark_running/set_progress calls, which no-op on a terminal record, take effect.
        let payload = serde_json::from_str::<Value>(&row.payload).unwrap_or(Value::Null);
        crate::job_tracking::apply_retry_reset(&payload, retry_snapshot).await;
        Ok(())
    }

    async fn pg_discard_failed(&self, id: &str) -> AutumnResult<()> {
        use diesel_async::RunQueryDsl as _;

        let mut conn = self.pool.get().await.map_err(|e| {
            AutumnError::internal_server_error_msg(format!("pg admin pool error: {e}"))
        })?;
        let updated = diesel::sql_query(
            "UPDATE autumn_jobs \
             SET status = 'discarded', finished_at = NOW() \
             WHERE id = $1 AND status = 'failed'",
        )
        .bind::<diesel::sql_types::Text, _>(id)
        .execute(&mut *conn)
        .await
        .map_err(|e| {
            AutumnError::internal_server_error_msg(format!("pg admin discard failed: {e}"))
        })?;
        if updated == 0 {
            return Err(AutumnError::not_found_msg(format!(
                "job '{id}' not found or not in failed state"
            )));
        }
        Ok(())
    }

    async fn pg_cancel_enqueued(&self, id: &str) -> AutumnResult<()> {
        use diesel::OptionalExtension as _;
        use diesel_async::RunQueryDsl as _;

        let mut conn = self.pool.get().await.map_err(|e| {
            AutumnError::internal_server_error_msg(format!("pg admin pool error: {e}"))
        })?;
        // `WHERE status = 'enqueued'` only matches an unclaimed row (a claimed job is
        // `running`), so this decrement never double-counts the `record_cancel` a claimed job's
        // cancel does at ack time.
        let updated = diesel::sql_query(
            "UPDATE autumn_jobs \
             SET status = 'discarded', finished_at = NOW() \
             WHERE id = $1 AND status = 'enqueued' \
             RETURNING payload::TEXT AS payload, name, run_at, \
             COALESCE((EXTRACT(EPOCH FROM (run_at - clock_timestamp())) * 1000)::BIGINT, -1) \
             AS offset_ms",
        )
        .bind::<diesel::sql_types::Text, _>(id)
        .get_result::<PgCancelRow>(&mut *conn)
        .await
        .optional()
        .map_err(|e| {
            AutumnError::internal_server_error_msg(format!("pg admin cancel failed: {e}"))
        })?;
        let Some(row) = updated else {
            return Err(AutumnError::not_found_msg(format!(
                "job '{id}' not found or not in enqueued state"
            )));
        };
        // Remove the waiting mark this job pushed at enqueue, or a phantom queue depth and
        // oldest-waiting age linger on this process. `record_cancel_at_backend_offset` tries
        // the three timelines a mark can live on (see `PgCancelRow`). Read real time here, not
        // `self.clock` or the registry's clock, to match `JobClient::due_origin` for Postgres.
        #[allow(
            clippy::disallowed_methods,
            reason = "must match the real-time reference `due_origin()` stamped a relative-delay \
                      job's own registry mark from — see `JobClient::due_origin`."
        )]
        let real_reference_ms = u64::try_from(Timestamp::now().as_millisecond()).unwrap_or(0);
        let absolute_ms = row
            .run_at
            .and_then(|dt| u64::try_from(dt.as_millisecond()).ok());
        self.registry.record_cancel_at_backend_offset(
            &row.name,
            id,
            absolute_ms,
            real_reference_ms,
            row.offset_ms,
        );
        // A job canceled before any worker claims it never reaches `run_job_handler`: settle
        // the tracked record here, or it stays pending until TTL expiry.
        let payload = serde_json::from_str::<Value>(&row.payload).unwrap_or(Value::Null);
        crate::job_tracking::settle_tracked_payload_as_failed_globally(
            &payload,
            "This job was canceled.",
        )
        .await;
        Ok(())
    }
}

#[cfg(feature = "postgres")]
impl JobAdminBackend for PgJobAdminBackend {
    fn snapshot(&self, query: JobAdminQuery) -> JobAdminFuture<'_, JobAdminSnapshot> {
        Box::pin(async move { self.pg_snapshot(&query).await })
    }

    fn counts(&self) -> JobAdminFuture<'_, JobAdminCounts> {
        Box::pin(async move { self.pg_counts().await })
    }

    fn retry(&self, id: &JobId) -> JobAdminFuture<'_, ()> {
        let id = id.as_str().to_owned();
        Box::pin(async move { self.pg_retry_failed(&id).await })
    }

    fn discard(&self, id: &JobId) -> JobAdminFuture<'_, ()> {
        let id = id.as_str().to_owned();
        Box::pin(async move { self.pg_discard_failed(&id).await })
    }

    fn cancel(&self, id: &JobId) -> JobAdminFuture<'_, ()> {
        let id = id.as_str().to_owned();
        Box::pin(async move { self.pg_cancel_enqueued(&id).await })
    }
}

/// Start of the window of completed jobs that the dashboard shows.
#[cfg(feature = "postgres")]
fn completed_since(now: Timestamp) -> Timestamp {
    crate::time_math::saturating_ts_add(now, crate::time::SignedDuration::from_hours(-24))
}

/// Start of the window of failed jobs that the dashboard shows.
#[cfg(feature = "postgres")]
fn failed_since(now: Timestamp) -> Timestamp {
    crate::time_math::saturating_ts_add(now, crate::time::SignedDuration::from_hours(-168))
}

/// How many jobs [`pg_admin_page`] pages over for the same arguments.
#[cfg(feature = "postgres")]
async fn pg_admin_count(
    conn: &mut diesel_async::pooled_connection::deadpool::Object<diesel_async::AsyncPgConnection>,
    status: &str,
    sort_col: &'static str,
    since: Option<Timestamp>,
) -> AutumnResult<i64> {
    use diesel_async::RunQueryDsl as _;

    if let Some(since) = since {
        diesel::sql_query(format!(
            "SELECT COUNT(*) AS count FROM autumn_jobs \
             WHERE status = $1 AND {sort_col} >= $2"
        ))
        .bind::<diesel::sql_types::Text, _>(status)
        .bind::<diesel::sql_types::Timestamptz, _>(crate::db::SqlTimestamp(since))
        .get_result::<PgCount>(&mut **conn)
        .await
    } else {
        diesel::sql_query("SELECT COUNT(*) AS count FROM autumn_jobs WHERE status = $1")
            .bind::<diesel::sql_types::Text, _>(status)
            .get_result::<PgCount>(&mut **conn)
            .await
    }
    .map(|row| row.count)
    .map_err(|e| AutumnError::internal_server_error_msg(format!("pg admin count: {e}")))
}

/// Paginated query for one status group in the admin dashboard.
///
/// `sort_col` must be the literal column name that is indexed for this status
/// (e.g. `"enqueued_at"`, `"started_at"`, `"finished_at"`). It is a `&'static
/// str` from our own call sites — never user input — so embedding it via
/// `format!` is safe.
#[cfg(feature = "postgres")]
pub(super) async fn pg_admin_page(
    conn: &mut diesel_async::pooled_connection::deadpool::Object<diesel_async::AsyncPgConnection>,
    status: &str,
    sort_col: &'static str,
    since: Option<Timestamp>,
    page: u64,
    per_page: i64,
) -> AutumnResult<JobAdminPage> {
    use diesel_async::RunQueryDsl as _;

    let page = page.max(1);
    let offset = i64::try_from(
        page.saturating_sub(1)
            .saturating_mul(u64::try_from(per_page).unwrap_or(10)),
    )
    .unwrap_or(0);
    let admin_status = match status {
        PG_STATUS_ENQUEUED => JobAdminStatus::Enqueued,
        PG_STATUS_RUNNING => JobAdminStatus::Running,
        PG_STATUS_COMPLETED => JobAdminStatus::Completed,
        _ => JobAdminStatus::Failed,
    };

    let total = pg_admin_count(conn, status, sort_col, since).await?;
    let rows = if let Some(since) = since {
        diesel::sql_query(format!(
            "SELECT {PG_JOB_SELECT_COLS} FROM autumn_jobs \
             WHERE status = $1 AND {sort_col} >= $2 \
             ORDER BY {sort_col} DESC \
             LIMIT $3 OFFSET $4"
        ))
        .bind::<diesel::sql_types::Text, _>(status)
        .bind::<diesel::sql_types::Timestamptz, _>(crate::db::SqlTimestamp(since))
        .bind::<diesel::sql_types::BigInt, _>(per_page)
        .bind::<diesel::sql_types::BigInt, _>(offset)
        .load::<PgJobRow>(&mut **conn)
        .await
    } else {
        diesel::sql_query(format!(
            "SELECT {PG_JOB_SELECT_COLS} FROM autumn_jobs \
             WHERE status = $1 \
             ORDER BY {sort_col} DESC NULLS LAST \
             LIMIT $2 OFFSET $3"
        ))
        .bind::<diesel::sql_types::Text, _>(status)
        .bind::<diesel::sql_types::BigInt, _>(per_page)
        .bind::<diesel::sql_types::BigInt, _>(offset)
        .load::<PgJobRow>(&mut **conn)
        .await
    }
    .map_err(|e| AutumnError::internal_server_error_msg(format!("pg admin page: {e}")))?;

    let records = rows
        .iter()
        .map(|r| r.to_admin_record(admin_status))
        .collect();
    Ok(JobAdminPage::new(
        records,
        u64::try_from(total).unwrap_or(0),
        page,
        u64::try_from(per_page).unwrap_or(10),
    ))
}

/// How many enqueued jobs are ready, and how many wait for a later `run_at`.
#[cfg(feature = "postgres")]
async fn pg_queue_counts(
    conn: &mut diesel_async::pooled_connection::deadpool::Object<diesel_async::AsyncPgConnection>,
) -> AutumnResult<PgEnqueuedCounts> {
    use diesel_async::RunQueryDsl as _;

    diesel::sql_query(
        "SELECT \
           COALESCE(SUM(CASE WHEN run_at IS NULL OR run_at <= NOW() THEN 1 ELSE 0 END), 0) AS enqueued_count, \
           COALESCE(SUM(CASE WHEN run_at > NOW()  THEN 1 ELSE 0 END), 0) AS scheduled_count \
         FROM autumn_jobs WHERE status = 'enqueued'",
    )
    .get_result::<PgEnqueuedCounts>(&mut **conn)
    .await
    .map_err(|e| AutumnError::internal_server_error_msg(format!("pg admin count: {e}")))
}

/// Fetch both the ready-enqueued page and the scheduled page for the Postgres
/// admin dashboard in 3 queries (1 shared COUNT, 2 separate SELECTs) rather
/// than 4.
///
/// Ready rows surface as [`JobAdminStatus::Enqueued`] (newest-first); scheduled
/// rows surface as [`JobAdminStatus::Scheduled`] with their `run_at` due time,
/// soonest-due first.
#[cfg(feature = "postgres")]
pub(super) async fn pg_enqueued_and_scheduled_pages(
    conn: &mut diesel_async::pooled_connection::deadpool::Object<diesel_async::AsyncPgConnection>,
    enqueued_page: u64,
    scheduled_page: u64,
    per_page: i64,
) -> AutumnResult<(JobAdminPage, JobAdminPage)> {
    use diesel_async::RunQueryDsl as _;

    let counts = pg_queue_counts(conn).await?;

    let enq_page = enqueued_page.max(1);
    let enq_offset = i64::try_from(
        enq_page
            .saturating_sub(1)
            .saturating_mul(u64::try_from(per_page).unwrap_or(10)),
    )
    .unwrap_or(0);
    let enqueued_rows = diesel::sql_query(format!(
        "SELECT {PG_JOB_SELECT_COLS} FROM autumn_jobs \
         WHERE status = 'enqueued' AND (run_at IS NULL OR run_at <= NOW()) \
         ORDER BY enqueued_at DESC NULLS LAST \
         LIMIT $1 OFFSET $2"
    ))
    .bind::<diesel::sql_types::BigInt, _>(per_page)
    .bind::<diesel::sql_types::BigInt, _>(enq_offset)
    .load::<PgJobRow>(&mut **conn)
    .await
    .map_err(|e| AutumnError::internal_server_error_msg(format!("pg admin page: {e}")))?;

    let sch_page = scheduled_page.max(1);
    let sch_offset = i64::try_from(
        sch_page
            .saturating_sub(1)
            .saturating_mul(u64::try_from(per_page).unwrap_or(10)),
    )
    .unwrap_or(0);
    let scheduled_rows = diesel::sql_query(format!(
        "SELECT {PG_JOB_SELECT_COLS} FROM autumn_jobs \
         WHERE status = 'enqueued' AND run_at > NOW() \
         ORDER BY run_at ASC \
         LIMIT $1 OFFSET $2"
    ))
    .bind::<diesel::sql_types::BigInt, _>(per_page)
    .bind::<diesel::sql_types::BigInt, _>(sch_offset)
    .load::<PgJobRow>(&mut **conn)
    .await
    .map_err(|e| AutumnError::internal_server_error_msg(format!("pg admin page: {e}")))?;

    let enqueued = JobAdminPage::new(
        enqueued_rows
            .iter()
            .map(|r| r.to_admin_record(JobAdminStatus::Enqueued))
            .collect(),
        u64::try_from(counts.enqueued_count).unwrap_or(0),
        enq_page,
        u64::try_from(per_page).unwrap_or(10),
    );
    let scheduled = JobAdminPage::new(
        scheduled_rows
            .iter()
            .map(|r| r.to_admin_record(JobAdminStatus::Scheduled))
            .collect(),
        u64::try_from(counts.scheduled_count).unwrap_or(0),
        sch_page,
        u64::try_from(per_page).unwrap_or(10),
    );
    Ok((enqueued, scheduled))
}
