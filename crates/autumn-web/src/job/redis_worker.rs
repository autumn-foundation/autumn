//! Redis settlement, stale recovery, leases and the Redis worker runtime.

#[cfg(feature = "redis")]
use std::collections::HashMap;
#[cfg(feature = "redis")]
use std::sync::Arc;
#[cfg(feature = "redis")]
use std::sync::RwLock;

#[cfg(feature = "redis")]
use crate::AppState;
#[cfg(feature = "redis")]
use crate::AutumnError;
#[cfg(feature = "redis")]
use crate::job_tracking::PendingSettle;

#[cfg(feature = "redis")]
use super::admin::DEFAULT_JOB_ADMIN_HISTORY_LIMIT;
#[cfg(feature = "redis")]
use super::admin::JobAdminBackendEntry;
#[cfg(feature = "redis")]
use super::admin::JobAdminMemoryBackend;
#[cfg(feature = "redis")]
use super::admin::JobAdminStartDecision;
#[cfg(feature = "redis")]
use super::admin::is_final_attempt;
#[cfg(feature = "redis")]
use super::admin::job_admin_backend;
#[cfg(feature = "redis")]
use super::enqueue::install_job_client;
#[cfg(feature = "redis")]
use super::enqueue::job_client_entropy;
#[cfg(feature = "redis")]
use super::execution::ExecutionBounds;
#[cfg(feature = "redis")]
use super::execution::JobClient;
#[cfg(feature = "redis")]
use super::execution::JobExecutionOutcome;
#[cfg(feature = "redis")]
use super::execution::LeaseHeartbeat;
#[cfg(feature = "redis")]
use super::execution::LeaseRenewal;
#[cfg(feature = "redis")]
use super::execution::record_attempt_start;
#[cfg(feature = "redis")]
use super::execution::record_lease_lost;
#[cfg(feature = "redis")]
use super::execution::record_recovered_failure;
#[cfg(feature = "redis")]
use super::execution::runtime_visibility_timeout_ms;
#[cfg(feature = "redis")]
use super::execution::{record_redis_recovered_requeue, settle_redis_record};
#[cfg(feature = "redis")]
use super::handler::build_job_consumer_span;
#[cfg(all(feature = "redis", feature = "telemetry-otlp"))]
use super::handler::restore_job_trace_context;
#[cfg(feature = "redis")]
use super::handler::run_claimed_job_handler;
#[cfg(feature = "redis")]
use super::info::JobInfo;
#[cfg(feature = "redis")]
use super::local::background_task_queues;
#[cfg(feature = "redis")]
use super::local::deferred_job_names;
#[cfg(feature = "redis")]
use super::local::durable_work_run;
#[cfg(feature = "redis")]
use super::local::job_retry_delay_ms;
#[cfg(feature = "redis")]
use super::local::should_warn_pin_coverage;
#[cfg(feature = "redis")]
use super::local::warn_pinned_uncovered_queues;
#[cfg(feature = "redis")]
use super::pg_runtime::build_per_job_settings;
#[cfg(feature = "redis")]
use super::queues::QueueLimits;
#[cfg(feature = "redis")]
use super::queues::QueueSchedule;
#[cfg(feature = "redis")]
use super::queues::QueueSlots;
#[cfg(feature = "redis")]
use super::queues::normalize_queue_name;
#[cfg(feature = "redis")]
use super::queues::normalized_queue_name;
#[cfg(feature = "redis")]
use super::redis_admin::{RedisJobAdminBackend, new_redis_connection_manager};
#[cfg(feature = "redis")]
use super::redis_queue::{
    apply_claimed_redis_transition, claim_next_redis_job_except, expected_claim_args,
    promote_deferred_redis_jobs, promote_due_blocked_redis_jobs, promote_due_redis_retries,
    spawn_redis_queue_depth_survey, update_redis_blocked_gauges,
};
#[cfg(feature = "redis")]
use super::redis_records::{
    REDIS_BLOCKED_PROMOTION_INTERVAL, REDIS_STALE_MAINTENANCE_INTERVAL,
    REDIS_UNIQUE_LOCK_TTL_BACKSTOP_MS, RedisClient, RedisFailureAction, RedisJobRecord,
    RedisMaintenanceThrottle, RedisRetrySchedule, RedisStaleRecovery, RedisWorkerConfig,
    clear_redis_claim, encode_redis_record, now_unix_ms, prepare_redis_failure_action,
    prepare_redis_panic_dead_letter, recover_stale_redis_record, redis_queue_key, redis_record_key,
    redis_release_unique_on_settle, redis_requeue_unique_action, redis_retry_promotion_interval_ms,
    redis_running_lock_ttl_ms, redis_worker_idle_sleep,
};

#[cfg(feature = "redis")]
pub(super) async fn ack_redis_success(
    connection: &mut redis::aio::ConnectionManager,
    worker_config: &RedisWorkerConfig,
    record: &RedisJobRecord,
) -> Result<bool, redis::RedisError> {
    let mut completed = record.clone();
    clear_redis_claim(&mut completed);
    completed.finished_at_ms = Some(now_unix_ms(worker_config.clock.as_ref()));
    completed.last_error = None;
    let Ok(encoded) = encode_redis_record(&completed) else {
        tracing::warn!(job_id = %record.id, "failed to serialize redis completed record");
        return Ok(false);
    };
    let applied = apply_claimed_redis_transition(
        connection,
        worker_config,
        record,
        "success",
        Some(encoded),
        None,
    )
    .await?;
    Ok(applied.status == 1)
}

/// Outcome of [`schedule_redis_retry`], distinguishing an ordinary applied
/// retry from a pending-window unique job whose retry was silently dropped
/// because an equivalent job already claimed the unique slot while this one
/// ran — the two collapse to the same Lua return code as a plain "claim
/// changed" no-op would otherwise, but the caller needs to tell them apart:
/// a dropped retry settles a tracked record; a claim-changed no-op doesn't.
#[cfg(feature = "redis")]
pub(super) enum RedisRetryOutcome {
    /// The retry record was written normally.
    Applied,
    /// A duplicate already held the pending-window unique lock, so the
    /// record was deleted instead of retried (coalesced into the duplicate).
    DroppedByDuplicate,
    /// The claim no longer matched (another worker already settled this
    /// job), so nothing was changed.
    ClaimChanged,
}

#[cfg(feature = "redis")]
pub(super) async fn schedule_redis_retry(
    connection: &mut redis::aio::ConnectionManager,
    worker_config: &RedisWorkerConfig,
    expected: &RedisJobRecord,
    schedule: &RedisRetrySchedule,
) -> Result<RedisRetryOutcome, redis::RedisError> {
    let Ok(encoded) = encode_redis_record(&schedule.record) else {
        tracing::warn!(job_id = %schedule.record.id, "failed to serialize redis retry record");
        return Ok(RedisRetryOutcome::ClaimChanged);
    };
    let applied = apply_claimed_redis_transition(
        connection,
        worker_config,
        expected,
        "retry",
        Some(encoded),
        Some(schedule.due_at_ms),
    )
    .await?;
    Ok(match applied.status {
        1 => RedisRetryOutcome::Applied,
        2 => RedisRetryOutcome::DroppedByDuplicate,
        _ => RedisRetryOutcome::ClaimChanged,
    })
}

/// Maximum dead letters one script call removes. A longer backlog shrinks
/// over the next dead letters, so one call never blocks Redis for long.
#[cfg(feature = "redis")]
pub(super) const REDIS_DEAD_LETTER_TRIM_BATCH: usize = 1_000;

/// The worker's dead-letter limit from `jobs.redis.dead_letter_limit`.
///
/// A Redis list holds at most `u32::MAX` entries, so a larger limit never
/// trims. The clamp is necessary: Lua reads numbers as doubles, and `LRANGE`
/// rejects a value above `i64::MAX` after the script has written.
#[cfg(feature = "redis")]
pub(super) fn redis_dead_letter_limit(config: &crate::config::JobRedisConfig) -> usize {
    config
        .dead_letter_limit
        .min(usize::try_from(u32::MAX).unwrap_or(usize::MAX))
}

/// Make a dead-letter trim visible: log at warn level and count it.
#[cfg(feature = "redis")]
pub(super) fn report_redis_dead_letter_trim(
    registry: &crate::actuator::JobRegistry,
    dead_key: &str,
    limit: usize,
    trimmed: u64,
) {
    if trimmed == 0 {
        return;
    }
    tracing::warn!(
        trimmed,
        dead_letter_limit = limit,
        dead_key,
        "redis dead-letter list is longer than jobs.redis.dead_letter_limit; \
         deleted the oldest dead jobs and their metadata"
    );
    registry.record_dead_letter_trimmed(trimmed);
}

#[cfg(feature = "redis")]
pub(super) async fn dead_letter_redis_job(
    connection: &mut redis::aio::ConnectionManager,
    worker_config: &RedisWorkerConfig,
    registry: &crate::actuator::JobRegistry,
    expected: &RedisJobRecord,
    record: &RedisJobRecord,
) -> Result<bool, redis::RedisError> {
    let Ok(encoded) = encode_redis_record(record) else {
        tracing::warn!(job_id = %record.id, "failed to serialize redis dead-letter record");
        return Ok(false);
    };
    let applied = apply_claimed_redis_transition(
        connection,
        worker_config,
        expected,
        "dead",
        Some(encoded),
        None,
    )
    .await?;
    report_redis_dead_letter_trim(
        registry,
        &worker_config.dead_key,
        worker_config.dead_letter_limit,
        applied.dead_letters_trimmed,
    );
    Ok(applied.status == 1)
}

#[cfg(feature = "redis")]
pub(super) const STALE_REDIS_RECOVERY_SCRIPT: &str = r"
redis.replicate_commands()
-- Removes the oldest entries above `limit`, at most `batch` per call, so one
-- call never blocks Redis for a long backlog. Returns the number removed.
-- A limit of 0 keeps all entries.
local function trim_dead_history(dead_key, dead_record_prefix, limit, batch)
  if limit == nil or limit <= 0 then
    return 0
  end
  local excess = redis.call('LLEN', dead_key) - limit
  if excess <= 0 then
    return 0
  end
  if batch ~= nil and batch > 0 and excess > batch then
    excess = batch
  end
  local trimmed_records = redis.call('LRANGE', dead_key, -excess, -1)
  for _, encoded in ipairs(trimmed_records) do
    local trimmed_ok, trimmed = pcall(cjson.decode, encoded)
    if trimmed_ok and trimmed['id'] then
      redis.call('DEL', dead_record_prefix .. trimmed['id'])
    end
  end
  redis.call('LTRIM', dead_key, 0, -excess - 1)
  return #trimmed_records
end
-- Every return is {status, number of trimmed dead letters}.
local trimmed = 0
local key = KEYS[2] .. ARGV[1]
local body = redis.call('GET', key)
if not body then
  redis.call('ZREM', KEYS[1], ARGV[1])
  return {0, 0}
end
local ok, record = pcall(cjson.decode, body)
if not ok then
  redis.call('ZREM', KEYS[1], ARGV[1])
  return {0, 0}
end
if record['claimed_by'] ~= ARGV[2] then
  return {0, 0}
end
if record['claimed_at_ms'] ~= tonumber(ARGV[3]) then
  return {0, 0}
end
-- Stale only when the claim deadline is past on the Redis server clock. A
-- heartbeat can move the deadline after the caller read the processing set.
local deadline = redis.call('ZSCORE', KEYS[1], ARGV[1])
if not deadline then
  return {0, 0}
end
local server_time = redis.call('TIME')
local now = tonumber(server_time[1]) * 1000 + math.floor(tonumber(server_time[2]) / 1000)
if tonumber(deadline) > now then
  return {0, 0}
end
redis.call('ZREM', KEYS[1], ARGV[1])
if ARGV[8] == '1' then
  local slots = tonumber(redis.call('GET', KEYS[7]) or '0')
  if slots <= 1 then
    redis.call('DEL', KEYS[7])
  else
    redis.call('SET', KEYS[7], slots - 1)
  end
end
if ARGV[7] == '1' and redis.call('GET', KEYS[6]) == ARGV[1] then
  redis.call('DEL', KEYS[6])
end
if ARGV[4] == 'requeue' then
  if ARGV[9] == 'pending' then
    if not redis.call('SET', KEYS[6], ARGV[1], 'NX', 'PX', tonumber(ARGV[10])) then
      redis.call('DEL', key)
      return {1, 0}
    end
  end
  redis.call('SET', key, ARGV[5])
  if ARGV[12] ~= '' then
    redis.call('ZADD', KEYS[8], tonumber(ARGV[12]), ARGV[1])
  else
    redis.call('LPUSH', KEYS[3], ARGV[1])
  end
  if ARGV[9] == 'running' then
    redis.call('PEXPIRE', KEYS[6], tonumber(ARGV[10]))
  end
elseif ARGV[4] == 'dead' then
  redis.call('LPUSH', KEYS[4], ARGV[5])
  redis.call('SET', KEYS[5] .. ARGV[1], ARGV[5])
  trimmed = trim_dead_history(KEYS[4], KEYS[5], tonumber(ARGV[6]), tonumber(ARGV[11]))
  redis.call('DEL', key)
else
  return {0, 0}
end
return {1, trimmed}
";

#[cfg(feature = "redis")]
pub(super) async fn apply_stale_redis_recovery(
    connection: &mut redis::aio::ConnectionManager,
    worker_config: &RedisWorkerConfig,
    registry: &crate::actuator::JobRegistry,
    expected: &RedisJobRecord,
    action: &RedisStaleRecovery,
    requeue_due_at_ms: Option<u64>,
) -> Result<bool, redis::RedisError> {
    let Some((claimed_by, claimed_at_ms)) = expected_claim_args(expected) else {
        return Ok(false);
    };
    let (mode, record) = match action {
        RedisStaleRecovery::Requeue(record) => ("requeue", record),
        RedisStaleRecovery::DeadLetter(record) => ("dead", record),
    };
    let Ok(encoded) = encode_redis_record(record) else {
        tracing::warn!(job_id = %record.id, "failed to serialize stale redis record");
        return Ok(false);
    };

    // A reclaimed worker crash must free the concurrency slot in both modes
    // (the handler is gone either way); the unique lock is released only when
    // the job dead-letters — a requeued job is still logically in flight.
    let release_unique = if redis_release_unique_on_settle(expected, mode) {
        "1"
    } else {
        "0"
    };
    let decrement_slot = if expected.concurrency_limit.is_some() {
        "1"
    } else {
        "0"
    };
    // A requeued stale job returns to its own named queue, not the default one.
    let requeue_key = redis_queue_key(&worker_config.key_prefix, &record.queue);
    let (status, trimmed): (i64, u64) = redis::cmd("EVAL")
        .arg(STALE_REDIS_RECOVERY_SCRIPT)
        .arg(8)
        .arg(&worker_config.processing_key)
        .arg(&worker_config.record_prefix)
        .arg(&requeue_key)
        .arg(&worker_config.dead_key)
        .arg(&worker_config.dead_record_prefix)
        .arg(worker_config.unique_lock_key_for(expected))
        .arg(worker_config.concurrency_counter_key_for(expected))
        .arg(&worker_config.delayed_key)
        .arg(&expected.id)
        .arg(claimed_by)
        .arg(claimed_at_ms)
        .arg(mode)
        .arg(encoded)
        .arg(worker_config.dead_letter_limit)
        .arg(release_unique)
        .arg(decrement_slot)
        .arg(if mode == "requeue" {
            redis_requeue_unique_action(expected)
        } else {
            ""
        })
        .arg(REDIS_UNIQUE_LOCK_TTL_BACKSTOP_MS)
        .arg(REDIS_DEAD_LETTER_TRIM_BATCH)
        .arg(requeue_due_at_ms.map_or_else(String::new, |due| due.to_string()))
        .query_async(connection)
        .await?;

    report_redis_dead_letter_trim(
        registry,
        &worker_config.dead_key,
        worker_config.dead_letter_limit,
        trimmed,
    );
    Ok(status == 1)
}

/// Redis server time in Unix milliseconds.
#[cfg(feature = "redis")]
pub(super) async fn redis_server_time_ms(
    connection: &mut redis::aio::ConnectionManager,
) -> Result<u64, redis::RedisError> {
    let (secs, micros): (u64, u64) = redis::cmd("TIME").query_async(connection).await?;
    Ok(secs.saturating_mul(1_000).saturating_add(micros / 1_000))
}

/// Move a claim deadline forward if `ARGV[2]`/`ARGV[3]` still hold the claim.
/// The new deadline is Redis server time plus `ARGV[4]`. A `running`-window
/// unique lock (`KEYS[3]`) that this job holds gets the `ARGV[5]` TTL again
/// (`redis_running_lock_ttl_ms`), as at the claim, so it outlives a claim the
/// heartbeat keeps.
#[cfg(feature = "redis")]
pub(super) const RENEW_REDIS_CLAIM_SCRIPT: &str = r"
redis.replicate_commands()
local body = redis.call('GET', KEYS[2])
if not body then
  return 0
end
local ok, record = pcall(cjson.decode, body)
if not ok then
  return 0
end
if record['claimed_by'] ~= ARGV[2] or record['claimed_at_ms'] ~= tonumber(ARGV[3]) then
  return 0
end
if not redis.call('ZSCORE', KEYS[1], ARGV[1]) then
  return 0
end
local server_time = redis.call('TIME')
local now = tonumber(server_time[1]) * 1000 + math.floor(tonumber(server_time[2]) / 1000)
redis.call('ZADD', KEYS[1], 'XX', now + tonumber(ARGV[4]), ARGV[1])
if record['unique_window'] == 'running' and redis.call('GET', KEYS[3]) == ARGV[1] then
  redis.call('PEXPIRE', KEYS[3], tonumber(ARGV[5]))
end
return 1
";

/// Renew `record`'s claim: move its deadline in the processing set forward,
/// and refresh the TTL of the `running`-window unique lock it holds.
#[cfg(feature = "redis")]
pub(super) async fn renew_redis_claim(
    connection: &mut redis::aio::ConnectionManager,
    processing_key: &str,
    record_key: &str,
    unique_lock_key: &str,
    record: &RedisJobRecord,
    visibility_timeout_ms: u64,
) -> LeaseRenewal {
    let Some((claimed_by, claimed_at_ms)) = expected_claim_args(record) else {
        return LeaseRenewal::Lost;
    };
    let renewed: Result<i64, redis::RedisError> = redis::cmd("EVAL")
        .arg(RENEW_REDIS_CLAIM_SCRIPT)
        .arg(3)
        .arg(processing_key)
        .arg(record_key)
        .arg(unique_lock_key)
        .arg(&record.id)
        .arg(claimed_by)
        .arg(claimed_at_ms)
        .arg(visibility_timeout_ms)
        .arg(redis_running_lock_ttl_ms(visibility_timeout_ms))
        .query_async(connection)
        .await;
    match renewed {
        Ok(1) => LeaseRenewal::Renewed,
        Ok(_) => LeaseRenewal::Lost,
        Err(error) => LeaseRenewal::Failed(format!("redis claim renewal failed: {error}")),
    }
}

/// Start renewing `record`'s claim.
#[cfg(feature = "redis")]
pub(super) async fn redis_lease_heartbeat(
    connection: &redis::aio::ConnectionManager,
    worker_config: &RedisWorkerConfig,
    record: &RedisJobRecord,
    claimed_at: tokio::time::Instant,
) -> LeaseHeartbeat {
    let connection = connection.clone();
    let processing_key = worker_config.processing_key.clone();
    let record_key = redis_record_key(&worker_config.record_prefix, &record.id);
    let unique_lock_key = worker_config.unique_lock_key_for(record);
    let record = record.clone();
    let visibility_timeout_ms = worker_config.visibility_timeout_ms;
    LeaseHeartbeat::start(claimed_at, visibility_timeout_ms, move || {
        let mut connection = connection.clone();
        let processing_key = processing_key.clone();
        let record_key = record_key.clone();
        let unique_lock_key = unique_lock_key.clone();
        let record = record.clone();
        async move {
            renew_redis_claim(
                &mut connection,
                &processing_key,
                &record_key,
                &unique_lock_key,
                &record,
                visibility_timeout_ms,
            )
            .await
        }
    })
    .await
}

#[cfg(feature = "redis")]
#[allow(clippy::too_many_lines)]
pub(super) async fn recover_stale_redis_jobs(
    connection: &mut redis::aio::ConnectionManager,
    worker_config: &RedisWorkerConfig,
    state: &AppState,
    job_admin: &JobAdminMemoryBackend,
) -> Result<(), redis::RedisError> {
    // Compare claim deadlines to Redis server time, not the worker clock: a
    // worker with a fast clock must not see live claims as expired.
    let stale_ids: Vec<String> = redis::cmd("ZRANGEBYSCORE")
        .arg(&worker_config.processing_key)
        .arg("-inf")
        .arg(redis_server_time_ms(connection).await?)
        .arg("LIMIT")
        .arg(0)
        .arg(64)
        .query_async(connection)
        .await?;

    if stale_ids.is_empty() {
        return Ok(());
    }

    let keys: Vec<String> = stale_ids
        .iter()
        .map(|id| redis_record_key(&worker_config.record_prefix, id))
        .collect();
    let bodies: Vec<Option<String>> = redis::cmd("MGET")
        .arg(&keys)
        .query_async(connection)
        .await?;

    for (id, body) in stale_ids.into_iter().zip(bodies) {
        let Some(body) = body else {
            let _ = redis::cmd("ZREM")
                .arg(&worker_config.processing_key)
                .arg(&id)
                .query_async::<usize>(connection)
                .await?;
            continue;
        };
        let Ok(record) = serde_json::from_str::<RedisJobRecord>(&body) else {
            let _ = redis::cmd("ZREM")
                .arg(&worker_config.processing_key)
                .arg(&id)
                .query_async::<usize>(connection)
                .await?;
            continue;
        };
        let now_ms = now_unix_ms(worker_config.clock.as_ref());
        let Some(action) = recover_stale_redis_record(record.clone(), now_ms) else {
            continue;
        };
        // Claims that expire together (handlers that hung on one dependency)
        // must not all run again at once (issue #3054). A delayed requeue goes
        // through the `delayed` set; its promotion records the enqueue.
        let due_at_ms = match &action {
            RedisStaleRecovery::Requeue(_) => {
                let delay = job_retry_delay_ms(state, record.initial_backoff_ms, record.attempt);
                (delay > 0).then(|| now_ms.saturating_add(delay))
            }
            RedisStaleRecovery::DeadLetter(_) => None,
        };

        if apply_stale_redis_recovery(
            connection,
            worker_config,
            &state.job_registry,
            &record,
            &action,
            due_at_ms,
        )
        .await?
        {
            match &action {
                RedisStaleRecovery::Requeue(requeued) => {
                    record_redis_recovered_requeue(
                        &requeued.name,
                        &requeued.id,
                        requeued.attempt,
                        requeued
                            .last_error
                            .as_deref()
                            .unwrap_or("visibility timeout expired"),
                        due_at_ms.is_none(),
                        state,
                        job_admin,
                    );
                }
                RedisStaleRecovery::DeadLetter(dead) => {
                    let error = dead
                        .last_error
                        .clone()
                        .unwrap_or_else(|| "visibility timeout expired".to_string());
                    record_recovered_failure(
                        &dead.name,
                        &dead.id,
                        dead.attempt,
                        &error,
                        state,
                        job_admin,
                    );
                    crate::alerts::notify_dead_lettered_job(state, &dead.name, &dead.id, &error);
                    job_admin.record_failure(&dead.id, error);
                    // The job is dead-lettered and will never run again: settle its tracked record
                    // now, or it stays non-terminal until TTL expiry.
                    crate::job_tracking::settle_tracked_payload_as_failed(
                        state,
                        &dead.payload,
                        crate::job_tracking::GENERIC_FAILURE_MESSAGE,
                    )
                    .await;
                }
            }
        }
    }

    Ok(())
}

#[cfg(feature = "redis")]
#[allow(clippy::too_many_lines)]
pub(super) fn spawn_redis_worker(
    client: &redis::Client,
    jobs_by_name: Arc<RwLock<HashMap<String, JobInfo>>>,
    state: AppState,
    job_admin: JobAdminMemoryBackend,
    shutdown: tokio_util::sync::CancellationToken,
    worker_config: RedisWorkerConfig,
) -> Result<(), AutumnError> {
    let mut connection =
        new_redis_connection_manager(client, "jobs redis worker connection manager")?;

    tokio::spawn(async move {
        let mut retry_promotion_throttle = RedisMaintenanceThrottle::new(
            tokio::time::Instant::now(),
            worker_config.retry_promotion_interval,
        );
        let mut stale_recovery_throttle = RedisMaintenanceThrottle::new(
            tokio::time::Instant::now(),
            REDIS_STALE_MAINTENANCE_INTERVAL,
        );
        let mut blocked_promotion_throttle = RedisMaintenanceThrottle::new(
            tokio::time::Instant::now(),
            REDIS_BLOCKED_PROMOTION_INTERVAL,
        );
        let idle_sleep = redis_worker_idle_sleep(worker_config.retry_promotion_interval);
        let mut queue_cursor = worker_config.schedule.cursor();

        loop {
            if shutdown.is_cancelled() {
                break;
            }

            if retry_promotion_throttle.take_due(tokio::time::Instant::now()) {
                match promote_due_redis_retries(&mut connection, &worker_config, &state, &job_admin)
                    .await
                {
                    Ok(()) => {}
                    Err(error) => {
                        tracing::warn!(error = %error, "redis job worker retry promotion failed");
                    }
                }
            }

            if stale_recovery_throttle.take_due(tokio::time::Instant::now()) {
                match recover_stale_redis_jobs(&mut connection, &worker_config, &state, &job_admin)
                    .await
                {
                    Ok(()) => {}
                    Err(error) => {
                        tracing::warn!(error = %error, "redis job worker stale recovery failed");
                    }
                }
                if let Err(error) =
                    update_redis_blocked_gauges(&mut connection, &worker_config, &state).await
                {
                    tracing::warn!(error = %error, "redis blocked-concurrency survey failed");
                }
            }

            if blocked_promotion_throttle.take_due(tokio::time::Instant::now()) {
                if let Err(error) =
                    promote_due_blocked_redis_jobs(&mut connection, &worker_config).await
                {
                    tracing::warn!(error = %error, "redis blocked job promotion failed");
                }
                // Jobs parked for the cost signal go back when it is low,
                // even when this deploy no longer marks them deferrable.
                if !crate::cost::deferring_jobs(&state)
                    && let Err(error) =
                        promote_deferred_redis_jobs(&mut connection, &worker_config).await
                {
                    tracing::warn!(error = %error, "redis deferred job promotion failed");
                }
            }

            if worker_config.slots.is_active() {
                // Reserve a per-queue slot before claiming, then claim from that queue only
                // (#1623). This closes the check-then-claim race across the Redis round trip at
                // the cost of up to one claim per queue per poll. The guard is held for the whole
                // job and released on drop.
                let order = queue_cursor.next_order();
                let mut handled = false;
                for queue in order.iter() {
                    let Some(guard) = worker_config.slots.try_reserve(queue) else {
                        continue;
                    };
                    let queue_keys = worker_config.queue_keys_for(std::slice::from_ref(queue));
                    // The claim deadline starts inside the claim script.
                    let claimed_at = tokio::time::Instant::now();
                    match claim_next_redis_job_except(
                        &mut connection,
                        &worker_config,
                        &queue_keys,
                        &deferred_job_names(&state, &jobs_by_name),
                    )
                    .await
                    {
                        Ok(Some(record)) => {
                            process_redis_job_record(
                                &mut connection,
                                record,
                                claimed_at,
                                &jobs_by_name,
                                &state,
                                &job_admin,
                                &worker_config,
                            )
                            .await;
                            drop(guard);
                            handled = true;
                            break;
                        }
                        Ok(None) => {
                            drop(guard);
                        }
                        Err(error) => {
                            tracing::warn!(error = %error, "redis job worker claim failed");
                            drop(guard);
                            break;
                        }
                    }
                }
                if !handled {
                    tokio::time::sleep(idle_sleep).await;
                }
                continue;
            }

            // No caps or reservations: one claim across the whole (possibly pinned) priority
            // order. Borrowed, not copied: this runs on every poll, idle ones included.
            let next = queue_cursor.next_order();
            let order = worker_config.slots.claimable_borrowed(&next);
            if order.is_empty() {
                tokio::time::sleep(idle_sleep).await;
                continue;
            }
            let queue_keys = worker_config.queue_keys_for(&order);
            // The claim deadline starts inside the claim script.
            let claimed_at = tokio::time::Instant::now();
            let claimed = match claim_next_redis_job_except(
                &mut connection,
                &worker_config,
                &queue_keys,
                &deferred_job_names(&state, &jobs_by_name),
            )
            .await
            {
                Ok(record) => record,
                Err(error) => {
                    tracing::warn!(error = %error, "redis job worker claim failed");
                    tokio::time::sleep(idle_sleep).await;
                    continue;
                }
            };
            let Some(record) = claimed else {
                tokio::time::sleep(idle_sleep).await;
                continue;
            };

            // Hold a per-queue slot for the lifetime of this job's execution so
            // caps/reserved accounting reflects the true in-flight count.
            let _slot = worker_config
                .slots
                .acquire(normalized_queue_name(&record.queue));
            process_redis_job_record(
                &mut connection,
                record,
                claimed_at,
                &jobs_by_name,
                &state,
                &job_admin,
                &worker_config,
            )
            .await;
        }
    });

    Ok(())
}

#[cfg(feature = "redis")]
#[allow(clippy::cognitive_complexity)]
#[allow(clippy::too_many_arguments)]
pub(super) async fn settle_failed_redis_job(
    connection: &mut redis::aio::ConnectionManager,
    worker_config: &RedisWorkerConfig,
    state: &AppState,
    record: &RedisJobRecord,
    error: String,
    outcome: &str,
    job_admin: &JobAdminMemoryBackend,
    pending: PendingSettle,
) {
    let action = prepare_redis_failure_action(
        record.clone(),
        error.clone(),
        now_unix_ms(worker_config.clock.as_ref()),
        job_retry_delay_ms(state, record.initial_backoff_ms, record.attempt),
    );
    match action {
        RedisFailureAction::Retry(schedule) => {
            match schedule_redis_retry(connection, worker_config, record, &schedule).await {
                Ok(RedisRetryOutcome::Applied) => {
                    settle_redis_record(state, job_admin, record, true);
                    state
                        .job_registry
                        .record_retry(&schedule.record.name, &error, record.attempt);
                    job_admin.record_retrying(&schedule.record.id, &error);
                }
                Ok(RedisRetryOutcome::DroppedByDuplicate) => {
                    settle_redis_record(state, job_admin, record, true);
                    // A duplicate took the pending-window unique lock while this job ran, so the
                    // retry was coalesced into it and deleted. This job never runs again: settle
                    // its tracked record now. The coalesced retry recorded no fresh enqueue mark, so
                    // it holds no per-queue waiting mark; removing one would steal the surviving
                    // duplicate's mark and hide its backlog.
                    state.job_registry.record_deduplicated(
                        &schedule.record.name,
                        crate::actuator::WaitingMark::None,
                    );
                    job_admin.record_deduplicated(&schedule.record.id);
                    crate::job_tracking::settle_tracked_payload_as_failed(
                        state,
                        &record.payload,
                        "An equivalent job is already in progress.",
                    )
                    .await;
                }
                Ok(RedisRetryOutcome::ClaimChanged) => {
                    settle_redis_record(state, job_admin, record, false);
                    tracing::warn!(
                        job = %record.name,
                        job_id = %record.id,
                        outcome = %outcome,
                        "redis job retry skipped because claim changed"
                    );
                }
                Err(error) => tracing::warn!(
                    job = %record.name,
                    job_id = %record.id,
                    outcome = %outcome,
                    error = %error,
                    "redis job retry scheduling failed"
                ),
            }
        }
        RedisFailureAction::DeadLetter(dead) => {
            match dead_letter_redis_job(
                connection,
                worker_config,
                &state.job_registry,
                record,
                &dead,
            )
            .await
            {
                Ok(true) => {
                    settle_redis_record(state, job_admin, record, true);
                    state
                        .job_registry
                        .record_failure(&dead.name, error.clone(), true);
                    crate::alerts::notify_dead_lettered_job(state, &dead.name, &dead.id, &error);
                    job_admin.record_failure(&dead.id, error);
                    pending.apply(&record.name).await;
                }
                Ok(false) => {
                    settle_redis_record(state, job_admin, record, false);
                    tracing::warn!(
                        job = %record.name,
                        job_id = %record.id,
                        outcome = %outcome,
                        "redis job dead-letter skipped because claim changed"
                    );
                }
                Err(error) => tracing::warn!(
                    job = %record.name,
                    job_id = %record.id,
                    outcome = %outcome,
                    error = %error,
                    "redis job dead-letter failed"
                ),
            }
        }
    }
}

#[cfg(feature = "redis")]
pub(super) async fn dead_letter_panicked_redis_job(
    connection: &mut redis::aio::ConnectionManager,
    worker_config: &RedisWorkerConfig,
    state: &AppState,
    record: &RedisJobRecord,
    error: String,
    job_admin: &JobAdminMemoryBackend,
    pending: PendingSettle,
) {
    let dead = prepare_redis_panic_dead_letter(
        record.clone(),
        error.clone(),
        now_unix_ms(worker_config.clock.as_ref()),
    );
    match dead_letter_redis_job(
        connection,
        worker_config,
        &state.job_registry,
        record,
        &dead,
    )
    .await
    {
        Ok(true) => {
            settle_redis_record(state, job_admin, record, true);
            state
                .job_registry
                .record_failure(&dead.name, error.clone(), true);
            crate::alerts::notify_dead_lettered_job(state, &dead.name, &dead.id, &error);
            job_admin.record_failure(&dead.id, error);
            pending.apply(&record.name).await;
        }
        Ok(false) => {
            settle_redis_record(state, job_admin, record, false);
            tracing::warn!(
                job = %record.name,
                job_id = %record.id,
                "redis job panic dead-letter skipped because claim changed"
            );
        }
        Err(error) => tracing::warn!(
            job = %record.name,
            job_id = %record.id,
            error = %error,
            "redis job panic dead-letter failed"
        ),
    }
}

#[cfg(feature = "redis")]
pub(super) async fn dead_letter_invalid_redis_job(
    connection: &mut redis::aio::ConnectionManager,
    worker_config: &RedisWorkerConfig,
    state: &AppState,
    record: &RedisJobRecord,
    error: &str,
    job_admin: &JobAdminMemoryBackend,
) {
    let mut dead = record.clone();
    clear_redis_claim(&mut dead);
    dead.last_error = Some(error.to_owned());
    // Record the failure and page only once the job is in the dead queue: on an error or
    // `Ok(false)` it was not dead-lettered, and an alert would be a false page.
    let moved = dead_letter_redis_job(
        connection,
        worker_config,
        &state.job_registry,
        record,
        &dead,
    )
    .await;
    if moved == Ok(true) {
        settle_redis_record(state, job_admin, record, true);
        state
            .job_registry
            .record_failure(&record.name, error.to_owned(), true);
        crate::alerts::notify_dead_lettered_job(state, &record.name, &record.id, error);
        job_admin.record_failure(&record.id, error.to_owned());
        crate::job_tracking::settle_tracked_payload_as_failed(
            state,
            &record.payload,
            crate::job_tracking::GENERIC_FAILURE_MESSAGE,
        )
        .await;
    } else if moved == Ok(false) {
        settle_redis_record(state, job_admin, record, false);
    }
}

#[cfg(feature = "redis")]
#[allow(clippy::cognitive_complexity, clippy::too_many_lines)]
pub(super) async fn process_redis_job_record(
    connection: &mut redis::aio::ConnectionManager,
    mut record: RedisJobRecord,
    claimed_at: tokio::time::Instant,
    jobs_by_name: &Arc<RwLock<HashMap<String, JobInfo>>>,
    state: &AppState,
    job_admin: &JobAdminMemoryBackend,
    worker_config: &RedisWorkerConfig,
) {
    if record_attempt_start(&record.name, &record.id, record.attempt, state, job_admin)
        == JobAdminStartDecision::Canceled
    {
        state.job_registry.record_cancel(&record.name);
        job_admin.record_cancelled(&record.id);
        let acked = ack_redis_success(connection, worker_config, &record).await;
        // A rejected ack means another attempt owns the job (issue #2583).
        if matches!(acked, Ok(true)) {
            crate::job_tracking::settle_tracked_payload_as_failed(
                state,
                &record.payload,
                "This job was canceled.",
            )
            .await;
        }
        return;
    }
    state.job_registry.record_start(&record.name);
    job_admin.note_local_claim(&record.id, record.attempt);

    let maybe_info = {
        let guard = jobs_by_name
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(&record.name).map(|info| {
            (
                info.handler,
                info.max_attempts,
                info.initial_backoff_ms,
                info.timeout,
            )
        })
    };
    let Some((handler, info_max_attempts, info_backoff_ms, timeout)) = maybe_info else {
        dead_letter_invalid_redis_job(
            connection,
            worker_config,
            state,
            &record,
            "unknown job type",
            job_admin,
        )
        .await;
        return;
    };

    let max_attempts = if record.max_attempts != 0 {
        record.max_attempts
    } else if info_max_attempts != 0 {
        info_max_attempts
    } else {
        worker_config.default_attempts
    };
    let backoff_ms = if record.initial_backoff_ms != 0 {
        record.initial_backoff_ms
    } else if info_backoff_ms != 0 {
        info_backoff_ms
    } else {
        worker_config.default_backoff
    };
    record.max_attempts = max_attempts;
    record.initial_backoff_ms = backoff_ms;

    if record.attempt == 0 {
        dead_letter_invalid_redis_job(
            connection,
            worker_config,
            state,
            &record,
            "invalid job payload: attempt must be >= 1",
            job_admin,
        )
        .await;
        return;
    }

    let job_span = build_job_consumer_span(&record.name, record.attempt);
    #[cfg(feature = "telemetry-otlp")]
    if let Some(cx) =
        restore_job_trace_context(record.traceparent.as_deref(), record.tracestate.as_deref())
    {
        use tracing_opentelemetry::OpenTelemetrySpanExt as _;
        let _ = job_span.set_parent(cx);
    }
    let final_attempt = is_final_attempt(&record.attempt, &record.max_attempts);
    let heartbeat = redis_lease_heartbeat(connection, worker_config, &record, claimed_at).await;
    let bounds = ExecutionBounds {
        timeout,
        lease_lost: Some(heartbeat.lost_token()),
    };
    let f = run_claimed_job_handler(
        &record.name,
        handler,
        state.clone(),
        record.payload.clone(),
        final_attempt,
        bounds,
        durable_work_run(
            state,
            record.enqueued_at_ms.and_then(|ms| i64::try_from(ms).ok()),
        ),
    );
    let (outcome, pending) = tracing::Instrument::instrument(f, job_span).await;
    heartbeat
        .stop_after(async {
        match outcome {
            JobExecutionOutcome::LeaseLost => {
                record_lease_lost(&record.name, &record.id, record.attempt, state, job_admin);
            }
            JobExecutionOutcome::Succeeded => {
                match ack_redis_success(connection, worker_config, &record).await {
                    Ok(true) => {
                        settle_redis_record(state, job_admin, &record, true);
                        state.job_registry.record_success(&record.name);
                        job_admin.record_success(&record.id);
                        pending.apply(&record.name).await;
                    }
                    Ok(false) => {
                        settle_redis_record(state, job_admin, &record, false);
                        tracing::warn!(
                            job = %record.name,
                            job_id = %record.id,
                            "redis job success ack skipped because claim changed"
                        );
                    }
                    Err(error) => tracing::warn!(
                        job = %record.name,
                        job_id = %record.id,
                        error = %error,
                        "redis job success ack failed"
                    ),
                }
            }
            JobExecutionOutcome::Failed(error) => {
                settle_failed_redis_job(
                    connection,
                    worker_config,
                    state,
                    &record,
                    error,
                    "failed",
                    job_admin,
                    pending,
                )
                .await;
            }
            JobExecutionOutcome::Panicked(error) => {
                tracing::error!(job = %record.name, error = %error, "redis job handler panicked");
                dead_letter_panicked_redis_job(
                    connection,
                    worker_config,
                    state,
                    &record,
                    error,
                    job_admin,
                    pending,
                )
                .await;
            }
        }
        })
        .await;
}

#[cfg(feature = "redis")]
#[allow(clippy::too_many_lines)]
pub(super) fn start_redis_runtime(
    jobs: Vec<JobInfo>,
    state: &AppState,
    shutdown: &tokio_util::sync::CancellationToken,
    config: &crate::config::JobConfig,
    run_workers: bool,
) -> Result<(), AutumnError> {
    let job_admin = JobAdminMemoryBackend::new().with_clock(state.clock_arc());
    let url = config
        .redis
        .url
        .clone()
        .filter(|u| !u.trim().is_empty())
        .ok_or_else(|| {
            AutumnError::internal_server_error(std::io::Error::other(
                "jobs.backend=redis requires jobs.redis.url",
            ))
        })?;

    let client = crate::redis_tls::open_client(&url).map_err(|e| {
        AutumnError::internal_server_error(std::io::Error::other(format!(
            "invalid jobs redis url: {e}"
        )))
    })?;
    let producer_connection =
        new_redis_connection_manager(&client, "jobs redis connection manager")?;
    let admin_connection =
        new_redis_connection_manager(&client, "jobs redis admin connection manager")?;

    let queue_key = format!("{}:queue", config.redis.key_prefix);
    let processing_key = format!("{}:processing", config.redis.key_prefix);
    let delayed_key = format!("{}:delayed", config.redis.key_prefix);
    let dead_key = format!("{}:dead", config.redis.key_prefix);
    let completed_key = format!("{}:completed", config.redis.key_prefix);
    let blocked_key = format!("{}:blocked", config.redis.key_prefix);
    let record_prefix = format!("{}:record:", config.redis.key_prefix);
    let dead_record_prefix = format!("{}:dead-record:", config.redis.key_prefix);
    let unique_prefix = format!("{}:unique:", config.redis.key_prefix);
    let concurrency_prefix = format!("{}:concurrency:", config.redis.key_prefix);

    // Build the priority drain schedule; declared-but-unconfigured queues are
    // appended at lowest priority (warned about) so jobs never silently stall.
    let declared_queues = {
        let mut seen = std::collections::HashSet::new();
        let mut queues = Vec::new();
        for job in &jobs {
            let name = normalize_queue_name(&job.queue);
            if seen.insert(name.clone()) {
                queues.push(name);
            }
        }
        queues
    };
    let (mut schedule, unconfigured) = QueueSchedule::effective(&config.queues, &declared_queues);
    for queue in &unconfigured {
        tracing::warn!(
            queue = %queue,
            "job declares queue '{queue}' which is not in [jobs] queues; draining it at \
             lowest priority. Add it to the configured queue list to control its priority.",
        );
    }
    // Admin dashboard surveys every queue (before pinning restricts this
    // process's *worker* claim set) so the job view stays complete.
    let admin_queue_keys: Vec<String> = schedule
        .names()
        .iter()
        .map(|queue| redis_queue_key(&config.redis.key_prefix, queue))
        .collect();
    // Full queue-name set (before pinning) for the actuator queue-depth survey:
    // web replicas serve /actuator/jobs for every queue, so the survey must
    // cover all of them, not just this process's pinned worker subset (#1752).
    let survey_queue_names: Vec<String> = schedule.names();
    // Queue pinning (#1623): this process drains only the pinned subset.
    let uncovered = schedule.retain_pinned(&config.pin);
    // Only worker roles claim queues; a web replica drains nothing and must not warn about
    // queues it never claims. This runs before the `run_workers` early return below.
    if should_warn_pin_coverage(run_workers, &config.pin) {
        warn_pinned_uncovered_queues(
            &uncovered,
            &config.pin,
            schedule.names().is_empty(),
            &background_task_queues(state),
        );
    }
    // Filter limits to the pinned subset so reservations/caps for queues served
    // by other replicas don't consume this process's shared slots (#1623).
    let mut limits = QueueLimits::from_config(&config.queues);
    limits.retain_queues(&schedule.names());
    let slots = QueueSlots::new(config.workers.max(1), limits);

    if job_admin_backend(state).is_none() {
        state.insert_extension(JobAdminBackendEntry(Arc::new(RedisJobAdminBackend::new(
            admin_connection,
            admin_queue_keys,
            config.redis.key_prefix.clone(),
            delayed_key.clone(),
            processing_key.clone(),
            dead_key.clone(),
            completed_key.clone(),
            blocked_key.clone(),
            record_prefix.clone(),
            dead_record_prefix.clone(),
            unique_prefix.clone(),
            DEFAULT_JOB_ADMIN_HISTORY_LIMIT,
            state.job_registry.clone(),
            state.clock_arc(),
            state.entropy_arc(),
        ))));
    }

    let per_job_settings = build_per_job_settings(&jobs);
    let retry_promotion_interval = std::time::Duration::from_millis(
        redis_retry_promotion_interval_ms(config.initial_backoff_ms, &jobs),
    );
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

    install_job_client(
        state,
        JobClient {
            local_sender: None,
            local_coordination: None,
            redis: Some(RedisClient {
                connection: producer_connection,
                key_prefix: config.redis.key_prefix.clone(),
                delayed_key: delayed_key.clone(),
                record_prefix: record_prefix.clone(),
                unique_prefix: unique_prefix.clone(),
                clock: state.clock_arc(),
            }),
            #[cfg(feature = "postgres")]
            pg_pool: None,
            #[cfg(feature = "sqlite")]
            sqlite: None,
            registry: state.job_registry.clone(),
            job_admin: job_admin.clone(),
            default_max_attempts: config.max_attempts,
            default_initial_backoff_ms: config.initial_backoff_ms,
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
        },
    );

    // Survey Redis for per-queue depth and age and per-job-type `queued` (#1752). Spawned for
    // every role, before the web-role early return below, so an enqueue-only web replica reports
    // the shared backlog instead of its own local enqueue marks.
    spawn_redis_queue_depth_survey(
        &client,
        state.clone(),
        shutdown.clone(),
        config.redis.key_prefix.clone(),
        survey_queue_names,
        delayed_key.clone(),
        record_prefix.clone(),
    )?;

    // The web role enqueues but runs no worker loops; another replica drains the queue. Return
    // before the `workers.max(1)` floor so zero loops run.
    if !run_workers {
        return Ok(());
    }

    let worker_count = config.workers.max(1);
    for _ in 0..worker_count {
        spawn_redis_worker(
            &client,
            Arc::clone(&jobs_by_name),
            state.clone(),
            job_admin.clone(),
            shutdown.clone(),
            RedisWorkerConfig {
                queue_key: queue_key.clone(),
                key_prefix: config.redis.key_prefix.clone(),
                schedule: schedule.clone(),
                slots: Arc::clone(&slots),
                processing_key: processing_key.clone(),
                delayed_key: delayed_key.clone(),
                dead_key: dead_key.clone(),
                completed_key: completed_key.clone(),
                blocked_key: blocked_key.clone(),
                record_prefix: record_prefix.clone(),
                dead_record_prefix: dead_record_prefix.clone(),
                unique_prefix: unique_prefix.clone(),
                concurrency_prefix: concurrency_prefix.clone(),
                worker_id: format!("{}:{}", std::process::id(), state.entropy().uuid_v4()),
                visibility_timeout_ms: runtime_visibility_timeout_ms(
                    "redis",
                    config.redis.visibility_timeout_ms,
                ),
                default_attempts: config.max_attempts,
                default_backoff: config.initial_backoff_ms,
                retry_promotion_interval,
                dead_letter_limit: redis_dead_letter_limit(&config.redis),
                clock: state.clock_arc(),
            },
        )?;
    }

    Ok(())
}
