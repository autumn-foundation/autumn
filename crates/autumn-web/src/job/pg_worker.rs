//! Postgres claims, gauges, settlement, maintenance and the worker loop.

#[cfg(feature = "db")]
use std::collections::HashMap;
#[cfg(feature = "postgres")]
use std::sync::Arc;
#[cfg(feature = "postgres")]
use std::sync::RwLock;

#[cfg(feature = "postgres")]
use serde_json::Value;

#[cfg(feature = "postgres")]
use crate::AppState;
#[cfg(feature = "postgres")]
use crate::AutumnError;
#[cfg(feature = "postgres")]
use crate::AutumnResult;
#[cfg(feature = "postgres")]
use crate::job_tracking::PendingSettle;
#[cfg(feature = "postgres")]
use crate::time::Timestamp;

#[cfg(feature = "postgres")]
use super::admin::JobAdminMemoryBackend;
#[cfg(feature = "postgres")]
use super::admin::JobAdminStartDecision;
#[cfg(feature = "postgres")]
use super::admin::is_final_attempt;
#[cfg(feature = "postgres")]
use super::admin::job_unique_key;
#[cfg(feature = "postgres")]
use super::execution::ExecutionBounds;
#[cfg(feature = "postgres")]
use super::execution::JobExecutionOutcome;
#[cfg(feature = "postgres")]
use super::execution::LeaseHeartbeat;
#[cfg(feature = "postgres")]
use super::execution::LeaseRenewal;
#[cfg(feature = "postgres")]
use super::execution::record_attempt_start;
#[cfg(feature = "postgres")]
use super::execution::record_lease_lost;
#[cfg(feature = "postgres")]
use super::execution::record_recovered_failure;
#[cfg(feature = "postgres")]
use super::execution::record_recovered_requeue;
#[cfg(feature = "postgres")]
use super::handler::build_job_consumer_span;
#[cfg(all(feature = "postgres", feature = "telemetry-otlp"))]
use super::handler::restore_job_trace_context;
#[cfg(feature = "postgres")]
use super::handler::run_claimed_job_handler;
#[cfg(feature = "postgres")]
use super::info::JobInfo;
#[cfg(feature = "postgres")]
use super::info::JobUniquenessWindow;
#[cfg(feature = "postgres")]
use super::local::deferred_job_names;
#[cfg(feature = "postgres")]
use super::local::durable_work_run;
#[cfg(feature = "postgres")]
use super::postgres::PgLifecycleRecord;
#[cfg(feature = "postgres")]
use super::postgres::pg_interval_ms;
#[cfg(feature = "postgres")]
use super::postgres::sql_row_retry_delay_ms;
#[cfg(feature = "postgres")]
use super::postgres::stale_requeue_cap_ms;
#[cfg(feature = "postgres")]
use super::postgres::{
    PG_MAINTENANCE_INTERVAL, PG_TRACKING_CLEANUP_INTERVAL, PG_WORKER_IDLE_SLEEP, PgJobRow, PgPool,
    pg_claim_next_job_except, pg_claim_transition_applied, record_pg_row_cancel_after_ack,
    record_pg_row_lifecycle_ack_result,
};
#[cfg(feature = "postgres")]
use super::queues::QueueSchedule;
#[cfg(feature = "postgres")]
use super::queues::QueueSlots;
#[cfg(feature = "postgres")]
use super::queues::normalized_queue_name;

/// Aggregated durable job gauges surveyed from the backend (issue #1752): the
/// two `/actuator/jobs` gauge families derived from one pass over the ready
/// enqueued rows.
#[cfg(feature = "db")]
#[derive(Debug, Default)]
pub(super) struct SurveyedJobGauges {
    /// Queue → (ready depth, oldest ready-at epoch ms).
    pub(super) per_queue: HashMap<String, (u64, Option<u64>)>,
    /// Job name → ready `queued` depth.
    pub(super) per_name: HashMap<String, u64>,
}

/// Fold surveyed `(queue, name, ready-count, oldest ready-at ms)` rows into the
/// per-queue and per-job-type actuator gauges.
///
/// Pure (no I/O) so the row→gauge mapping is unit-testable without a live
/// backend. Callers pass rows already filtered to ready work (`run_at <= now`
/// on Postgres); this only sums the per-queue and per-name depths and keeps the
/// oldest ready-at per queue.
#[cfg(feature = "db")]
pub(super) fn aggregate_surveyed_job_gauges<I>(rows: I) -> SurveyedJobGauges
where
    I: IntoIterator<Item = (String, String, u64, Option<u64>)>,
{
    let mut gauges = SurveyedJobGauges::default();
    for (queue, name, count, oldest_ready_at) in rows {
        let queue_entry = gauges.per_queue.entry(queue).or_insert((0, None));
        queue_entry.0 = queue_entry.0.saturating_add(count);
        if let Some(ts) = oldest_ready_at {
            queue_entry.1 = Some(queue_entry.1.map_or(ts, |cur| cur.min(ts)));
        }
        let name_entry = gauges.per_name.entry(name).or_insert(0);
        *name_entry = name_entry.saturating_add(count);
    }
    gauges
}

/// Row shape for per-name aggregate count queries.
#[cfg(feature = "postgres")]
#[derive(diesel::QueryableByName)]
pub(super) struct PgNameCount {
    #[diesel(sql_type = diesel::sql_types::Text)]
    name: String,
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    count: i64,
}

/// Survey enqueued jobs whose concurrency group is saturated and publish the
/// per-name counts as `blocked_on_concurrency` gauges.
///
/// The running counts come from one uncorrelated subquery, keyed by
/// `[name, concurrency_key]`, as in `pg_claim_sql_single_queue`. Postgres runs it
/// once per survey. A correlated `COUNT(*)` would run once per waiting row, and
/// each run would read every running row of that job name, because
/// `IS NOT DISTINCT FROM` cannot use the index. See `docs/perf/job-blocked-survey`.
#[cfg(feature = "postgres")]
pub(super) async fn pg_update_concurrency_blocked_gauges(pool: &PgPool, state: &AppState) {
    use diesel_async::RunQueryDsl as _;

    let Ok(mut conn) = pool.get().await else {
        return;
    };
    let rows = diesel::sql_query(
        "SELECT blocked.name AS name, COUNT(*) AS count \
         FROM autumn_jobs blocked \
         WHERE blocked.status = 'enqueued' \
           AND blocked.run_at <= NOW() \
           AND blocked.concurrency_limit IS NOT NULL \
           AND COALESCE(( ( \
             SELECT jsonb_object_agg(busy.k, busy.n) FROM ( \
               SELECT jsonb_build_array(running.name, running.concurrency_key)::text AS k, \
                      COUNT(*) AS n \
               FROM autumn_jobs running \
               WHERE running.status = 'running' \
               GROUP BY running.name, running.concurrency_key \
             ) busy \
           ) ->> jsonb_build_array(blocked.name, blocked.concurrency_key)::text \
           )::bigint, 0) >= blocked.concurrency_limit \
         GROUP BY blocked.name",
    )
    .load::<PgNameCount>(&mut *conn)
    .await;
    match rows {
        Ok(rows) => {
            let counts: HashMap<String, u64> = rows
                .into_iter()
                .map(|row| (row.name, u64::try_from(row.count).unwrap_or(0)))
                .collect();
            state.job_registry.set_concurrency_blocked_counts(&counts);
        }
        Err(error) => {
            tracing::warn!(error = %error, "postgres blocked-concurrency survey failed");
        }
    }
}

/// Row shape for the per-(queue, name) ready-depth survey.
#[cfg(feature = "postgres")]
#[derive(diesel::QueryableByName)]
pub(super) struct PgQueueDepthRow {
    #[diesel(sql_type = diesel::sql_types::Text)]
    queue: String,
    #[diesel(sql_type = diesel::sql_types::Text)]
    name: String,
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    count: i64,
    /// How long the group's oldest ready job has been waiting, in milliseconds,
    /// **computed by the database**: `NOW() - MIN(run_at)`.
    ///
    /// An age rather than a timestamp on purpose. `run_at` is stamped on the
    /// database clock and the readiness filter is the database's `NOW()`, so
    /// subtracting an app-side instant from `MIN(run_at)` mixes two timelines —
    /// with an injected clock pinned ahead of the database that reports years of
    /// waiting age, and pinned behind it saturates to zero. Doing the
    /// subtraction in SQL keeps both operands on the one clock; the caller then
    /// rebases the age onto the registry's timeline.
    ///
    /// `NULL` for an empty group (never returned by a `GROUP BY` with matching
    /// rows, but modelled nullable for safety).
    #[diesel(sql_type = diesel::sql_types::Nullable<diesel::sql_types::BigInt>)]
    oldest_wait_ms: Option<i64>,
}

/// Survey ready (claimable) enqueued jobs grouped by queue and name and publish
/// both actuator gauge families from the durable store (issue #1752).
///
/// One `GROUP BY queue, name` query (backed by `idx_autumn_jobs_queue_ready`)
/// feeds: per-queue ready depth + oldest-waiting age (the `queues` family) and
/// per-job-type `queued` depth (the `jobs` family). This makes the
/// `/actuator/jobs` gauges backend-derived and authoritative on every replica —
/// including enqueue-only web replicas, which previously reported ever-growing
/// phantom depth from their local enqueue marks.
#[cfg(feature = "postgres")]
pub(super) async fn pg_update_queue_depth_gauges(pool: &PgPool, state: &AppState) {
    use diesel_async::RunQueryDsl as _;

    let Ok(mut conn) = pool.get().await else {
        return;
    };
    let rows = diesel::sql_query(
        "SELECT queue, name, COUNT(*) AS count, \
                CAST(EXTRACT(EPOCH FROM (NOW() - MIN(run_at))) * 1000 AS BIGINT) \
                    AS oldest_wait_ms \
         FROM autumn_jobs \
         WHERE status = 'enqueued' AND run_at <= NOW() \
         GROUP BY queue, name",
    )
    .load::<PgQueueDepthRow>(&mut *conn)
    .await;
    match rows {
        Ok(rows) => {
            // Rebase the database-computed age onto the registry's clock: the registry stores
            // ready-at instants and computes age at read time against its own clock, so
            // `survey_now - age` keeps both sides on one timeline.
            let survey_now =
                u64::try_from(crate::time::clock_unix_duration(state.clock()).as_millis())
                    .unwrap_or(u64::MAX);
            let gauges = aggregate_surveyed_job_gauges(rows.into_iter().map(|row| {
                let oldest_ready_at = row
                    .oldest_wait_ms
                    .and_then(|ms| u64::try_from(ms).ok())
                    .map(|wait| crate::actuator::ready_at_from_age(survey_now, wait));
                (
                    row.queue,
                    row.name,
                    u64::try_from(row.count).unwrap_or(0),
                    oldest_ready_at,
                )
            }));
            state.job_registry.set_queue_depth_gauges(&gauges.per_queue);
            state.job_registry.set_queued_counts(&gauges.per_name);
        }
        Err(error) => {
            tracing::warn!(error = %error, "postgres queue-depth survey failed");
        }
    }
}

/// Mark a running job as completed.
#[cfg(feature = "postgres")]
pub(super) async fn pg_ack_success(
    pool: &PgPool,
    job_id: &str,
    worker_id: &super::WorkerId,
) -> AutumnResult<bool> {
    use diesel_async::RunQueryDsl as _;

    let mut conn = pool
        .get()
        .await
        .map_err(|e| AutumnError::internal_server_error_msg(format!("pg pool error: {e}")))?;
    crate::db::cached_sql::cached(
        diesel::sql_query(
            "UPDATE autumn_jobs \
         SET status = 'completed', finished_at = NOW(), \
             claimed_by = NULL, claimed_at = NULL, last_error = NULL \
         WHERE id = $1 AND claimed_by = $2 AND status = 'running'",
        )
        .bind::<diesel::sql_types::Text, _>(job_id)
        .bind::<diesel::sql_types::Text, _>(worker_id.as_str()),
    )
    .execute(&mut *conn)
    .await
    .map(pg_claim_transition_applied)
    .map_err(|e| AutumnError::internal_server_error_msg(format!("pg job ack failed: {e}")))
}

/// Handle a job failure: schedule a retry after `retry_delay_ms`, or
/// dead-letter.
#[cfg(feature = "postgres")]
#[allow(clippy::if_not_else)]
pub(super) async fn pg_nack_failure(
    pool: &PgPool,
    job_id: &str,
    worker_id: &super::WorkerId,
    error: &str,
    row: &PgJobRow,
    pending_unique_key: Option<&str>,
    retry_delay_ms: u64,
) -> AutumnResult<bool> {
    use diesel_async::RunQueryDsl as _;

    let mut conn = pool
        .get()
        .await
        .map_err(|e| AutumnError::internal_server_error_msg(format!("pg pool error: {e}")))?;

    if !is_final_attempt(&row.attempt, &row.max_attempts) {
        // Clamped like a relative enqueue, so a huge `max_backoff_ms` cannot
        // overflow the interval and fail the nack.
        let delay_ms = pg_interval_ms(retry_delay_ms);
        // Re-enqueue and restore the pending-window unique key in one UPDATE, so no moment has
        // status='enqueued' with unique_key=NULL for a concurrent enqueue to slip past the dedup
        // index. A pending-window job keeps NULL if a committed duplicate won the race;
        // running/ttl-window jobs keep their key: claim never cleared it, so $5 is NULL and the
        // ELSE branch applies.
        let applied = crate::db::cached_sql::cached(
            diesel::sql_query(
                "UPDATE autumn_jobs \
             SET status = 'enqueued', \
                 attempt = attempt + 1, \
                 run_at = NOW() + ($1::BIGINT * INTERVAL '1 millisecond'), \
                 started_at = NULL, \
                 finished_at = NULL, \
                 claimed_by = NULL, \
                 claimed_at = NULL, \
                 last_error = $2, \
                 unique_key = CASE \
                   WHEN $5::TEXT IS NOT NULL \
                        AND NOT EXISTS ( \
                            SELECT 1 FROM autumn_jobs dup \
                            WHERE dup.name = autumn_jobs.name \
                              AND dup.unique_key = $5::TEXT \
                              AND dup.id != autumn_jobs.id \
                              AND dup.status IN ('enqueued', 'running') \
                        ) \
                   THEN $5::TEXT \
                   ELSE unique_key \
                   END, \
                 pending_unique_key = NULL \
             WHERE id = $3 AND claimed_by = $4 AND status = 'running'",
            )
            .bind::<diesel::sql_types::BigInt, _>(delay_ms)
            .bind::<diesel::sql_types::Text, _>(error)
            .bind::<diesel::sql_types::Text, _>(job_id)
            .bind::<diesel::sql_types::Text, _>(worker_id.as_str())
            .bind::<diesel::sql_types::Nullable<diesel::sql_types::Text>, _>(pending_unique_key),
        )
        .execute(&mut *conn)
        .await
        .map(pg_claim_transition_applied)
        .map_err(|e| AutumnError::internal_server_error_msg(format!("pg job retry failed: {e}")))?;
        Ok(applied)
    } else {
        crate::db::cached_sql::cached(
            diesel::sql_query(
                "UPDATE autumn_jobs \
             SET status = 'failed', \
                 finished_at = NOW(), \
                 claimed_by = NULL, \
                 claimed_at = NULL, \
                 last_error = $1 \
             WHERE id = $2 AND claimed_by = $3 AND status = 'running'",
            )
            .bind::<diesel::sql_types::Text, _>(error)
            .bind::<diesel::sql_types::Text, _>(job_id)
            .bind::<diesel::sql_types::Text, _>(worker_id.as_str()),
        )
        .execute(&mut *conn)
        .await
        .map(pg_claim_transition_applied)
        .map_err(|e| {
            AutumnError::internal_server_error_msg(format!("pg job dead-letter failed: {e}"))
        })
    }
}

/// Dead-letter a job unconditionally, regardless of remaining attempts.
///
/// Used for panics, which are always terminal regardless of `max_attempts`.
#[cfg(feature = "postgres")]
pub(super) async fn pg_ack_dead_letter(
    pool: &PgPool,
    job_id: &str,
    worker_id: &super::WorkerId,
    error: &str,
) -> AutumnResult<bool> {
    use diesel_async::RunQueryDsl as _;

    let mut conn = pool
        .get()
        .await
        .map_err(|e| AutumnError::internal_server_error_msg(format!("pg pool error: {e}")))?;
    crate::db::cached_sql::cached(
        diesel::sql_query(
            "UPDATE autumn_jobs \
         SET status = 'failed', \
             finished_at = NOW(), \
             claimed_by = NULL, \
             claimed_at = NULL, \
             last_error = $1 \
         WHERE id = $2 AND claimed_by = $3 AND status = 'running'",
        )
        .bind::<diesel::sql_types::Text, _>(error)
        .bind::<diesel::sql_types::Text, _>(job_id)
        .bind::<diesel::sql_types::Text, _>(worker_id.as_str()),
    )
    .execute(&mut *conn)
    .await
    .map(pg_claim_transition_applied)
    .map_err(|e| AutumnError::internal_server_error_msg(format!("pg job dead-letter failed: {e}")))
}

#[cfg(feature = "postgres")]
#[derive(diesel::QueryableByName)]
pub(super) struct PgStaleRecoveryRow {
    #[diesel(sql_type = diesel::sql_types::Text)]
    id: String,
    #[diesel(sql_type = diesel::sql_types::Text)]
    name: String,
    #[diesel(sql_type = diesel::sql_types::Text)]
    payload: String,
    #[diesel(sql_type = diesel::sql_types::Text)]
    status: String,
    #[diesel(sql_type = diesel::sql_types::Integer)]
    attempt: i32,
}

/// Recover jobs whose visibility timeout has expired.
///
/// Uses a single `UPDATE … WHERE id IN (SELECT … FOR UPDATE SKIP LOCKED)` so
/// concurrent maintenance tasks from multiple replicas each recover disjoint
/// sets of stale jobs.
#[cfg(feature = "postgres")]
pub(super) async fn pg_recover_stale_claims(
    pool: &PgPool,
    visibility_timeout_ms: u64,
    state: &AppState,
    job_admin: &JobAdminMemoryBackend,
) {
    use diesel_async::RunQueryDsl as _;

    let Ok(mut conn) = pool.get().await else {
        tracing::warn!("postgres stale-claim recovery could not acquire connection");
        return;
    };
    // Restore pending-window unique keys in the same UPDATE as the status change, so no moment
    // has status='enqueued' with unique_key=NULL. If a committed duplicate exists the key stays
    // NULL, as in `pg_nack_failure`.
    let rows = diesel::sql_query(
        "UPDATE autumn_jobs \
         SET \
           status = CASE \
             WHEN attempt < max_attempts THEN 'enqueued'::TEXT \
             ELSE 'failed'::TEXT \
           END, \
           attempt = CASE \
             WHEN attempt < max_attempts THEN attempt + 1 \
             ELSE attempt \
           END, \
           run_at = CASE \
             WHEN attempt < max_attempts THEN NOW() + \
               floor(random() * (LEAST($2::BIGINT::FLOAT8, \
                 initial_backoff_ms::FLOAT8 * power(2::FLOAT8, LEAST(GREATEST(attempt - 1, 0), 62))) \
                 + 1)) * INTERVAL '1 millisecond' \
             ELSE run_at \
           END, \
           started_at = NULL, \
           finished_at = CASE \
             WHEN attempt >= max_attempts THEN NOW() \
             ELSE NULL \
           END, \
           claimed_by = NULL, \
           claimed_at = NULL, \
           last_error = 'visibility timeout expired', \
           unique_key = CASE \
             WHEN attempt < max_attempts \
                  AND pending_unique_key IS NOT NULL \
                  AND NOT EXISTS ( \
                    SELECT 1 FROM autumn_jobs dup \
                    WHERE dup.unique_key = autumn_jobs.pending_unique_key \
                      AND dup.name = autumn_jobs.name \
                      AND dup.id != autumn_jobs.id \
                      AND dup.status IN ('enqueued', 'running') \
                  ) \
             THEN pending_unique_key \
             ELSE unique_key \
           END, \
           pending_unique_key = CASE \
             WHEN attempt < max_attempts AND pending_unique_key IS NOT NULL \
             THEN NULL \
             ELSE pending_unique_key \
           END \
         WHERE id IN ( \
           SELECT id FROM autumn_jobs \
           WHERE status = 'running' \
             AND claimed_at < NOW() - ($1::BIGINT * INTERVAL '1 millisecond') \
           FOR UPDATE SKIP LOCKED \
           LIMIT 100 \
         ) \
         RETURNING id, name, payload::TEXT AS payload, status, attempt",
    )
    .bind::<diesel::sql_types::BigInt, _>(pg_interval_ms(visibility_timeout_ms))
    .bind::<diesel::sql_types::BigInt, _>(stale_requeue_cap_ms(state))
    .get_results::<PgStaleRecoveryRow>(&mut *conn)
    .await;

    // Rows flipped straight to 'failed' were on their final attempt and nothing else touches
    // them: settle their tracked status, or it stays "running" until TTL expiry.
    match rows {
        Ok(rows) => {
            for row in &rows {
                if row.status != "failed" {
                    let attempt = u32::try_from(row.attempt).unwrap_or(0);
                    record_recovered_requeue(&row.name, &row.id, attempt, state, job_admin);
                }
            }
            for row in rows.into_iter().filter(|row| row.status == "failed") {
                // A crashed worker never sees its ack return `Ok(false)`, so nothing else alerts
                // for these rows. Record the failure before alerting, as every dead-letter site
                // does: the alert points at `/actuator/jobs`, which reads
                // `JobRegistry::snapshot()`.
                record_recovered_failure(
                    &row.name,
                    &row.id,
                    u32::try_from(row.attempt).unwrap_or(0),
                    "visibility timeout expired",
                    state,
                    job_admin,
                );
                // Also tells a lease-lost worker in this process that the job
                // is already recorded (see `record_lease_lost`).
                job_admin.record_failure(&row.id, "visibility timeout expired".to_owned());
                crate::alerts::notify_dead_lettered_job(
                    state,
                    &row.name,
                    &row.id,
                    "visibility timeout expired",
                );
                let payload = serde_json::from_str::<Value>(&row.payload).unwrap_or(Value::Null);
                crate::job_tracking::settle_tracked_payload_as_failed(
                    state,
                    &payload,
                    crate::job_tracking::GENERIC_FAILURE_MESSAGE,
                )
                .await;
            }
        }
        Err(e) => tracing::warn!(error = %e, "postgres stale claim recovery failed"),
    }
}

/// Move a running job's claim expiry forward, if this worker still holds it.
#[cfg(feature = "postgres")]
pub(super) async fn pg_renew_claim(
    pool: &PgPool,
    job_id: &str,
    worker_id: &super::WorkerId,
) -> LeaseRenewal {
    use diesel_async::RunQueryDsl as _;

    let mut conn = match pool.get().await {
        Ok(conn) => conn,
        Err(error) => return LeaseRenewal::Failed(format!("pg pool error: {error}")),
    };
    match crate::db::cached_sql::cached(
        diesel::sql_query(
            "UPDATE autumn_jobs SET claimed_at = NOW() \
         WHERE id = $1 AND claimed_by = $2 AND status = 'running'",
        )
        .bind::<diesel::sql_types::Text, _>(job_id)
        .bind::<diesel::sql_types::Text, _>(worker_id.as_str()),
    )
    .execute(&mut *conn)
    .await
    {
        Ok(0) => LeaseRenewal::Lost,
        Ok(_) => LeaseRenewal::Renewed,
        Err(error) => LeaseRenewal::Failed(format!("pg claim renewal failed: {error}")),
    }
}

/// Start renewing `row`'s claim for `worker_id`.
#[cfg(feature = "postgres")]
pub(super) async fn pg_lease_heartbeat(
    pool: &PgPool,
    row: &PgJobRow,
    claimed_at: tokio::time::Instant,
    worker_id: &super::WorkerId,
    visibility_timeout_ms: u64,
) -> LeaseHeartbeat {
    let pool = pool.clone();
    let job_id = row.id.clone();
    let worker_id = worker_id.clone();
    LeaseHeartbeat::start(claimed_at, visibility_timeout_ms, move || {
        let pool = pool.clone();
        let job_id = job_id.clone();
        let worker_id = worker_id.clone();
        async move { pg_renew_claim(&pool, &job_id, &worker_id).await }
    })
    .await
}

/// Execute one claimed job and ack/nack based on the outcome.
#[cfg(feature = "postgres")]
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(super) async fn pg_execute_job(
    row: PgJobRow,
    claimed_at: tokio::time::Instant,
    jobs_by_name: &Arc<RwLock<HashMap<String, JobInfo>>>,
    pool: &PgPool,
    worker_id: &super::WorkerId,
    state: &AppState,
    job_admin: &JobAdminMemoryBackend,
    visibility_timeout_ms: u64,
) {
    let attempt = u32::try_from(row.attempt).unwrap_or(0);
    let max_attempts = u32::try_from(row.max_attempts).unwrap_or(1);

    if record_attempt_start(&row.name, &row.id, attempt, state, job_admin)
        == JobAdminStartDecision::Canceled
    {
        let delay_ms = sql_row_retry_delay_ms(state, row.initial_backoff_ms, row.attempt);
        let ack = pg_nack_failure(
            pool,
            &row.id,
            worker_id,
            "canceled by operator",
            &row,
            None,
            delay_ms,
        )
        .await;
        let applied = record_pg_row_cancel_after_ack(ack, &row, state);
        // `pg_nack_failure` makes the usual retry-or-dead-letter decision even for a cancel, so
        // settle the tracked record only on the final attempt; a retry settles it later. A
        // rejected ack means another attempt owns the job (#2583).
        if applied && is_final_attempt(&attempt, &max_attempts) {
            let payload = serde_json::from_str::<Value>(&row.payload).unwrap_or(Value::Null);
            crate::job_tracking::settle_tracked_payload_as_failed(
                state,
                &payload,
                "This job was canceled.",
            )
            .await;
        }
        return;
    }
    state.job_registry.record_pg_start(&row.name, &row.id);
    job_admin.note_local_claim(&row.id, attempt);

    let payload = serde_json::from_str::<Value>(&row.payload).unwrap_or(Value::Null);
    let job_info_snapshot = jobs_by_name
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&row.name)
        .map(|info| (info.handler, info.uniqueness.clone(), info.timeout));
    let pending_unique_key = job_info_snapshot
        .as_ref()
        .and_then(|(_, uniqueness, _)| uniqueness.as_ref())
        .filter(|unique| unique.window == JobUniquenessWindow::Pending)
        .map(|unique| job_unique_key(unique, &payload));
    let handler_opt = job_info_snapshot.map(|(handler, _, timeout)| (handler, timeout));

    let Some((handler, timeout)) = handler_opt else {
        // Dead-letter immediately: no handler will ever exist on this process,
        // so requeueing (pg_nack_failure) would cause every worker to
        // repeatedly claim and discard the job until attempts are exhausted.
        let error = format!("unknown job '{}'", row.name);
        let ack = pg_ack_dead_letter(pool, &row.id, worker_id, &error).await;
        let lifecycle = PgLifecycleRecord::Failure { error: &error };
        let applied = record_pg_row_lifecycle_ack_result(
            ack,
            &row,
            "unknown-type",
            lifecycle,
            state,
            job_admin,
        );
        if applied {
            crate::job_tracking::settle_tracked_payload_as_failed(
                state,
                &payload,
                crate::job_tracking::GENERIC_FAILURE_MESSAGE,
            )
            .await;
        }
        return;
    };

    let job_span = build_job_consumer_span(&row.name, attempt);
    #[cfg(feature = "telemetry-otlp")]
    if let Some(cx) =
        restore_job_trace_context(row.traceparent.as_deref(), row.tracestate.as_deref())
    {
        use tracing_opentelemetry::OpenTelemetrySpanExt as _;
        let _ = job_span.set_parent(cx);
    }
    let final_attempt = is_final_attempt(&attempt, &max_attempts);
    let heartbeat =
        pg_lease_heartbeat(pool, &row, claimed_at, worker_id, visibility_timeout_ms).await;
    let bounds = ExecutionBounds {
        timeout,
        lease_lost: Some(heartbeat.lost_token()),
    };
    let f = run_claimed_job_handler(
        &row.name,
        handler,
        state.clone(),
        payload,
        final_attempt,
        bounds,
        durable_work_run(state, row.run_at.map(Timestamp::as_millisecond)),
    );
    let (outcome, pending) = tracing::Instrument::instrument(f, job_span).await;
    heartbeat
        .stop_after(pg_settle_outcome(
            outcome,
            pending,
            &row,
            pool,
            worker_id,
            state,
            job_admin,
            pending_unique_key.as_deref(),
        ))
        .await;
}

/// Write a finished attempt back to `autumn_jobs` and record it.
///
/// The tracked record settles only when the ack applies (issue #2583).
#[cfg(feature = "postgres")]
#[allow(clippy::too_many_arguments)]
pub(super) async fn pg_settle_outcome(
    outcome: JobExecutionOutcome,
    pending: PendingSettle,
    row: &PgJobRow,
    pool: &PgPool,
    worker_id: &super::WorkerId,
    state: &AppState,
    job_admin: &JobAdminMemoryBackend,
    pending_unique_key: Option<&str>,
) {
    let attempt = u32::try_from(row.attempt).unwrap_or(0);
    let max_attempts = u32::try_from(row.max_attempts).unwrap_or(1);
    match outcome {
        JobExecutionOutcome::LeaseLost => {
            record_lease_lost(&row.name, &row.id, attempt, state, job_admin);
        }
        JobExecutionOutcome::Succeeded => {
            let ack = pg_ack_success(pool, &row.id, worker_id).await;
            let applied = record_pg_row_lifecycle_ack_result(
                ack,
                row,
                "success",
                PgLifecycleRecord::Success,
                state,
                job_admin,
            );
            if applied {
                pending.apply(&row.name).await;
            }
        }
        JobExecutionOutcome::Failed(error) => {
            // One draw for the gauge and the nack UPDATE, so both agree.
            let delay_ms = sql_row_retry_delay_ms(state, row.initial_backoff_ms, row.attempt);
            let lifecycle = if is_final_attempt(&attempt, &max_attempts) {
                PgLifecycleRecord::Failure { error: &error }
            } else {
                // Mirror the `run_at = NOW() + backoff` the nack UPDATE applies
                // so the local gauge tracks the retry as scheduled until it is
                // actually claimable. A zero backoff is due-now (`None`).
                let ready_at_ms = (delay_ms > 0).then(|| {
                    let now_ms = u64::try_from(state.clock().now().as_millisecond()).unwrap_or(0);
                    now_ms.saturating_add(delay_ms)
                });
                PgLifecycleRecord::Retry {
                    error: &error,
                    attempt,
                    ready_at_ms,
                }
            };
            let ack = pg_nack_failure(
                pool,
                &row.id,
                worker_id,
                &error,
                row,
                pending_unique_key,
                delay_ms,
            )
            .await;
            let applied = record_pg_row_lifecycle_ack_result(
                ack, row, "failure", lifecycle, state, job_admin,
            );
            if applied {
                pending.apply(&row.name).await;
            }
        }
        // Panics dead-letter immediately regardless of remaining attempts,
        // matching the local and redis backend behaviour.
        JobExecutionOutcome::Panicked(error) => {
            tracing::error!(job = %row.name, error = %error, "postgres job handler panicked");
            let ack = pg_ack_dead_letter(pool, &row.id, worker_id, &error).await;
            let lifecycle = PgLifecycleRecord::Failure { error: &error };
            let applied =
                record_pg_row_lifecycle_ack_result(ack, row, "panic", lifecycle, state, job_admin);
            if applied {
                pending.apply(&row.name).await;
            }
        }
    }
}

/// The database a maintenance loop runs on, which picks its extra duties.
#[cfg(feature = "postgres")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MaintenanceScope {
    /// A shard: stale-claim recovery only. The blocked-on-concurrency gauges
    /// and the tracking rows live on the control database.
    Shard,
    /// The control database: also clean up expired tracking rows, and
    /// refresh the blocked-on-concurrency gauges when `survey_blocked`.
    Control { survey_blocked: bool },
}

/// Dedicated maintenance task: runs stale-claim recovery on a fixed interval.
///
/// Spawned once per runtime rather than per-worker so maintenance always runs
/// even when all workers are occupied with long-running jobs.
#[cfg(feature = "postgres")]
pub(super) async fn pg_maintenance_loop(
    pool: PgPool,
    visibility_timeout_ms: u64,
    state: AppState,
    job_admin: JobAdminMemoryBackend,
    scope: MaintenanceScope,
    shutdown: tokio_util::sync::CancellationToken,
) {
    let survey_blocked = matches!(
        scope,
        MaintenanceScope::Control {
            survey_blocked: true
        }
    );
    let cleanup_tracking = matches!(scope, MaintenanceScope::Control { .. });
    let mut interval = tokio::time::interval(PG_MAINTENANCE_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut tracking_cleanup_interval = tokio::time::interval(PG_TRACKING_CLEANUP_INTERVAL);
    tracking_cleanup_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = interval.tick() => {
                pg_recover_stale_claims(&pool, visibility_timeout_ms, &state, &job_admin).await;
                if survey_blocked {
                    pg_update_concurrency_blocked_gauges(&pool, &state).await;
                }
            }
            _ = tracking_cleanup_interval.tick(), if cleanup_tracking => {
                pg_cleanup_expired_tracking_rows(&pool, &state).await;
            }
            () = shutdown.cancelled() => break,
        }
    }
}

/// Dedicated read-only survey task: refreshes the actuator queue-depth and
/// per-job-type `queued` gauges from the durable store on a fixed interval.
///
/// Spawned on **every** role — including enqueue-only web replicas that run no
/// worker or maintenance loop (issue #1752) — so the `/actuator/jobs` gauges on
/// a web replica reflect the shared durable backlog rather than that process's
/// local enqueue marks (which only grow, since it never pops). The survey
/// interval doubles as the gauge cache TTL: the endpoint reads the last surveyed
/// snapshot and never queries the backend per request.
#[cfg(feature = "postgres")]
pub(super) async fn pg_queue_depth_survey_loop(
    pool: PgPool,
    state: AppState,
    shutdown: tokio_util::sync::CancellationToken,
) {
    let mut interval = tokio::time::interval(PG_MAINTENANCE_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = interval.tick() => {
                pg_update_queue_depth_gauges(&pool, &state).await;
            }
            () = shutdown.cancelled() => break,
        }
    }
}

/// Delete `autumn_job_tracking` rows past their `expires_at`.
///
/// Expired rows are already invisible to `PgJobTrackingStore` reads/writes
/// (it filters on `expires_at` lazily), so this exists only to bound the
/// table's growth for high-volume tracked-job usage — every enqueue writes
/// a row here, and without a sweep those rows would otherwise accumulate
/// forever.
///
/// Skipped entirely while `autumn_job_tracking` is under a GDPR legal hold
/// (#1605). This cleanup predates the unified retention policy and is not
/// part of it, but it deletes from a table a hold can name — so without this
/// check a `ModelRegistration::retain("autumn_job_tracking", ...)` would be
/// honoured by `autumn db retention` and quietly violated here five minutes
/// later, which is worse than having no hold at all.
#[cfg(feature = "postgres")]
pub(super) async fn pg_cleanup_expired_tracking_rows(pool: &PgPool, state: &AppState) {
    use diesel_async::RunQueryDsl as _;

    let registry = state.extension::<crate::gdpr::GdprRegistry>();
    if let Some(reason) = crate::data_retention::legal_hold_for(
        crate::data_retention::RetentionDataset::JobTracking,
        registry.as_deref(),
    ) {
        tracing::debug!(
            reason = %reason,
            "job tracking cleanup skipped: autumn_job_tracking is under legal hold"
        );
        return;
    }

    let Ok(mut conn) = pool.get().await else {
        tracing::warn!("job tracking cleanup could not acquire connection");
        return;
    };
    if let Err(e) = diesel::sql_query("DELETE FROM autumn_job_tracking WHERE expires_at <= NOW()")
        .execute(&mut *conn)
        .await
    {
        tracing::warn!(error = %e, "job tracking cleanup failed");
    }
}

#[cfg(feature = "postgres")]
#[allow(clippy::too_many_arguments)]
pub(super) async fn pg_worker_loop(
    pool: PgPool,
    worker_id: super::WorkerId,
    jobs_by_name: Arc<RwLock<HashMap<String, JobInfo>>>,
    state: AppState,
    job_admin: JobAdminMemoryBackend,
    serialize_claims: bool,
    schedule: QueueSchedule,
    slots: Arc<QueueSlots>,
    visibility_timeout_ms: u64,
    shutdown: tokio_util::sync::CancellationToken,
) {
    let mut cursor = schedule.cursor();
    loop {
        if slots.is_active() {
            // Reserve a per-queue slot before claiming, then claim from that queue only
            // (`$2 = ARRAY[queue]`, #1623). This closes the check-then-claim race across the DB
            // round trip at the cost of up to one claim per queue per poll. The guard is held for
            // the whole job and released on drop.
            let order = cursor.next_order();
            let deferred = deferred_job_names(&state, &jobs_by_name);
            let mut handled = false;
            for queue in order.iter() {
                let Some(guard) = slots.try_reserve(queue) else {
                    continue;
                };
                // The claim stamps `claimed_at` inside the claim query.
                let claimed_at = tokio::time::Instant::now();
                match pg_claim_next_job_except(
                    &pool,
                    &worker_id,
                    serialize_claims,
                    std::slice::from_ref(queue),
                    &deferred,
                )
                .await
                {
                    Some(row) => {
                        pg_execute_job(
                            row,
                            claimed_at,
                            &jobs_by_name,
                            &pool,
                            &worker_id,
                            &state,
                            &job_admin,
                            visibility_timeout_ms,
                        )
                        .await;
                        drop(guard);
                        handled = true;
                        break;
                    }
                    None => drop(guard),
                }
            }
            if shutdown.is_cancelled() {
                break;
            }
            if !handled {
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    () = tokio::time::sleep(PG_WORKER_IDLE_SLEEP) => {}
                }
            }
            continue;
        }

        // No caps or reservations: one claim across the whole (possibly pinned) priority order.
        // Borrowed, not copied: this runs on every poll, idle ones included.
        let next = cursor.next_order();
        let queue_order = slots.claimable_borrowed(&next);
        if queue_order.is_empty() {
            tokio::select! {
                () = shutdown.cancelled() => break,
                () = tokio::time::sleep(PG_WORKER_IDLE_SLEEP) => {}
            }
            continue;
        }
        let deferred = deferred_job_names(&state, &jobs_by_name);
        // The claim stamps `claimed_at` inside the claim query.
        let claimed_at = tokio::time::Instant::now();
        match pg_claim_next_job_except(&pool, &worker_id, serialize_claims, &queue_order, &deferred)
            .await
        {
            Some(row) => {
                let _slot = slots.acquire(normalized_queue_name(&row.queue));
                pg_execute_job(
                    row,
                    claimed_at,
                    &jobs_by_name,
                    &pool,
                    &worker_id,
                    &state,
                    &job_admin,
                    visibility_timeout_ms,
                )
                .await;
                if shutdown.is_cancelled() {
                    break;
                }
            }
            None => {
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    () = tokio::time::sleep(PG_WORKER_IDLE_SLEEP) => {}
                }
            }
        }
    }
}
