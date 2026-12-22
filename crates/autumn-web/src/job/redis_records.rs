//! Redis job records, keys and limits, and the Redis enqueue client.

#[cfg(feature = "redis")]
use std::sync::Arc;

#[cfg(feature = "redis")]
use serde::Deserialize;
#[cfg(feature = "redis")]
use serde::Serialize;
#[cfg(feature = "redis")]
use serde_json::Value;

#[cfg(feature = "redis")]
use crate::AutumnError;
#[cfg(feature = "redis")]
use crate::AutumnResult;

#[cfg(feature = "redis")]
use super::admin::is_final_attempt;
#[cfg(feature = "redis")]
use super::execution::EnqueueOutcome;
#[cfg(feature = "redis")]
use super::execution::ResolvedJobConstraints;
#[cfg(all(feature = "redis", feature = "telemetry-otlp"))]
use super::handler::capture_job_trace_context;
#[cfg(feature = "redis")]
use super::info::JobInfo;
#[cfg(feature = "redis")]
use super::info::JobUniquenessWindow;
#[cfg(feature = "redis")]
use super::queues::DEFAULT_QUEUE;
#[cfg(feature = "redis")]
use super::queues::QueueSchedule;
#[cfg(feature = "redis")]
use super::queues::QueueSlots;
#[cfg(feature = "redis")]
use super::queues::normalize_queue_name;
#[cfg(feature = "redis")]
use super::queues::normalized_queue_name;

#[cfg(feature = "redis")]
pub(super) fn default_redis_queue() -> String {
    DEFAULT_QUEUE.to_string()
}

#[cfg(feature = "redis")]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct RedisJobRecord {
    pub(super) id: String,
    pub(super) name: String,
    /// Named queue (defaults to `"default"`; `serde(default)` keeps records
    /// written before queues existed readable after an upgrade).
    #[serde(default = "default_redis_queue")]
    pub(super) queue: String,
    pub(super) payload: Value,
    pub(super) attempt: u32,
    pub(super) max_attempts: u32,
    pub(super) initial_backoff_ms: u64,
    #[serde(default)]
    pub(super) enqueued_at_ms: Option<u64>,
    #[serde(default)]
    pub(super) started_at_ms: Option<u64>,
    #[serde(default)]
    pub(super) finished_at_ms: Option<u64>,
    #[serde(default)]
    pub(super) claimed_by: Option<String>,
    #[serde(default)]
    pub(super) claimed_at_ms: Option<u64>,
    #[serde(default)]
    pub(super) last_error: Option<String>,
    /// Resolved uniqueness key; absent for non-unique jobs.
    ///
    /// `skip_serializing_if` keeps the field truly absent (not `null`) so the
    /// claim script's `record['unique_key']` checks read `nil` in Lua.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) unique_key: Option<String>,
    /// Uniqueness window tag: "pending", "running", or "ttl".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) unique_window: Option<String>,
    /// Resolved concurrency scope value; absent for unscoped limits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) concurrency_key: Option<String>,
    /// In-flight cap for this job's concurrency group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) concurrency_limit: Option<u32>,
    /// W3C `traceparent` captured when the job was enqueued.
    #[cfg(feature = "telemetry-otlp")]
    #[serde(default)]
    pub(super) traceparent: Option<String>,
    /// W3C `tracestate` captured when the job was enqueued.
    #[cfg(feature = "telemetry-otlp")]
    #[serde(default)]
    pub(super) tracestate: Option<String>,
}

#[cfg(all(feature = "redis", test))]
#[derive(Debug, Clone)]
pub(super) struct RedisClaimedRecord {
    pub(super) record: RedisJobRecord,
    pub(super) deadline_ms: u64,
}

#[cfg(feature = "redis")]
#[derive(Debug, Clone)]
pub(super) struct RedisRetrySchedule {
    pub(super) record: RedisJobRecord,
    pub(super) due_at_ms: u64,
}

#[cfg(feature = "redis")]
#[derive(Debug, Clone)]
pub(super) enum RedisFailureAction {
    Retry(RedisRetrySchedule),
    DeadLetter(RedisJobRecord),
}

#[cfg(feature = "redis")]
#[derive(Debug, Clone)]
pub(super) enum RedisStaleRecovery {
    Requeue(RedisJobRecord),
    DeadLetter(RedisJobRecord),
}

/// Rate-limits a periodic maintenance sweep inside the redis worker loop.
///
/// Deadlines are [`tokio::time::Instant`]s, not `std::time::Instant`s, because
/// the thing that wakes this loop is `tokio::time::sleep` — a throttle is only
/// meaningful against its own counterparty, and putting both on tokio's
/// timeline keeps them from disagreeing. It also makes the throttle virtual for
/// free: `Sim::advance` steps tokio's paused timer wheel, so a `#[sim_test]`
/// drives these sweeps deterministically with no real waiting.
#[cfg(feature = "redis")]
pub(super) struct RedisMaintenanceThrottle {
    next_run_at: tokio::time::Instant,
    interval: std::time::Duration,
}

#[cfg(feature = "redis")]
impl RedisMaintenanceThrottle {
    pub(super) const fn new(now: tokio::time::Instant, interval: std::time::Duration) -> Self {
        Self {
            next_run_at: now,
            interval,
        }
    }

    pub(super) fn take_due(&mut self, now: tokio::time::Instant) -> bool {
        if now < self.next_run_at {
            return false;
        }
        // The interval is config-derived, and `Instant + Duration` panics on overflow.
        self.next_run_at = crate::time_math::saturating_tokio_deadline(now, self.interval);
        true
    }
}

#[cfg(feature = "redis")]
pub(super) const REDIS_STALE_MAINTENANCE_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(1);

/// How long a parked (concurrency-blocked) job waits before re-entering the
/// queue for another claim attempt.
#[cfg(feature = "redis")]
pub(super) const REDIS_CONCURRENCY_REQUEUE_DELAY_MS: u64 = 100;

/// Cadence for promoting parked jobs back into the queue.
#[cfg(feature = "redis")]
pub(super) const REDIS_BLOCKED_PROMOTION_INTERVAL: std::time::Duration =
    std::time::Duration::from_millis(REDIS_CONCURRENCY_REQUEUE_DELAY_MS);

/// Maximum queue entries one claim call will scan past blocked jobs.
#[cfg(feature = "redis")]
pub(super) const REDIS_CLAIM_SCAN_LIMIT: usize = 8;

/// Score base of a job parked in the blocked zset for the cost signal (issue
/// #1720). It is above any unix ms, so the timed promotion never moves these
/// jobs. They go back to their queue when the signal is low.
#[cfg(feature = "redis")]
pub(super) const REDIS_DEFERRED_SCORE_BASE: u64 = 1_000_000_000_000_000;

/// Most deferred jobs that one claim call parks. They do not count toward
/// `REDIS_CLAIM_SCAN_LIMIT`, so a deferred backlog leaves the queue fast.
#[cfg(feature = "redis")]
pub(super) const REDIS_DEFER_SCAN_LIMIT: usize = 256;

/// Safety TTL on unique locks for the pending/running windows.
///
/// Those locks are normally released by the claim/transition scripts; the TTL
/// only bounds the damage if the job record itself is lost (e.g. a flushed
/// keyspace), so a dead key can never deadlock uniqueness forever.
#[cfg(feature = "redis")]
pub(super) const REDIS_UNIQUE_LOCK_TTL_BACKSTOP_MS: u64 = 86_400_000;

/// TTL for a `running`-window unique lock while its job holds a claim: the
/// crash backstop, or twice the visibility timeout when that is longer. The
/// claim and each renewal set it, so the lock outlives the claim it guards
/// even when the first renewal comes after the backstop (issue #3051).
///
/// Capped at ten years, so the Lua number stays an integer `PEXPIRE` accepts.
#[cfg(feature = "redis")]
pub(super) const fn redis_running_lock_ttl_ms(visibility_timeout_ms: u64) -> u64 {
    const MAX_TTL_MS: u64 = 10 * 365 * 86_400_000;
    let claim_ttl = visibility_timeout_ms.saturating_mul(2);
    if claim_ttl > MAX_TTL_MS {
        MAX_TTL_MS
    } else if claim_ttl > REDIS_UNIQUE_LOCK_TTL_BACKSTOP_MS {
        claim_ttl
    } else {
        REDIS_UNIQUE_LOCK_TTL_BACKSTOP_MS
    }
}

#[cfg(feature = "redis")]
pub(super) fn redis_unique_lock_key(unique_prefix: &str, name: &str, unique_key: &str) -> String {
    format!("{unique_prefix}{name}:{unique_key}")
}

#[cfg(feature = "redis")]
pub(super) fn redis_concurrency_counter_key(
    concurrency_prefix: &str,
    name: &str,
    scope: Option<&str>,
) -> String {
    format!("{concurrency_prefix}{name}:{}", scope.unwrap_or(""))
}

/// Largest `unique_for_ms` lock TTL: 292 years, which is forever in practice.
/// Redis adds the TTL to its clock and rejects a sum above `i64::MAX`.
#[cfg(feature = "redis")]
pub(super) const REDIS_MAX_UNIQUE_WINDOW_MS: u64 = 292 * 365 * 86_400_000;

/// Lock TTL for a unique job record: the window TTL itself, up to
/// [`REDIS_MAX_UNIQUE_WINDOW_MS`], or the crash backstop for the
/// pending/running windows.
#[cfg(feature = "redis")]
pub(super) const fn redis_unique_lock_ttl_ms(window: Option<JobUniquenessWindow>) -> u64 {
    match window {
        Some(JobUniquenessWindow::TtlMs(ms)) if ms > REDIS_MAX_UNIQUE_WINDOW_MS => {
            REDIS_MAX_UNIQUE_WINDOW_MS
        }
        Some(JobUniquenessWindow::TtlMs(ms)) => ms,
        _ => REDIS_UNIQUE_LOCK_TTL_BACKSTOP_MS,
    }
}

/// Whether a settling transition should release the unique lock.
///
/// TTL-window locks expire by time so a burst keeps coalescing after
/// completion; retry transitions keep the lock because the job is still in
/// flight.
#[cfg(feature = "redis")]
pub(super) fn redis_release_unique_on_settle(record: &RedisJobRecord, mode: &str) -> bool {
    record.unique_key.is_some()
        && record.unique_window.as_deref() != Some("ttl")
        && matches!(mode, "success" | "dead")
}

/// Lock maintenance a requeueing transition (retry backoff, stale requeue)
/// must perform: pending-window keys were released at claim and need to be
/// re-acquired for the again-pending job; running-window locks get their
/// crash backstop refreshed so long-lived jobs never outlive their lock.
#[cfg(feature = "redis")]
pub(super) fn redis_requeue_unique_action(record: &RedisJobRecord) -> &'static str {
    if record.unique_key.is_none() {
        return "";
    }
    match record.unique_window.as_deref() {
        Some("pending") => "pending",
        Some("running") => "running",
        _ => "",
    }
}

#[cfg(feature = "redis")]
pub(super) const REDIS_WORKER_IDLE_SLEEP_MAX: std::time::Duration =
    std::time::Duration::from_millis(200);

/// Maximum delay between delayed-ZSET promotion scans.
///
/// One-shot delayed jobs (`enqueue_in` / `enqueue_at`) share the same ZSET as
/// retries.  Without a cap, a deployment whose jobs all have large retry
/// backoffs (e.g. 60 s) would inherit that long promotion interval, causing
/// short-delay jobs to run far later than requested.  Capping at 1 s keeps
/// timing accurate while adding only negligible Redis load (ZRANGEBYSCORE is
/// O(log N)).
#[cfg(feature = "redis")]
pub(super) const REDIS_DELAYED_PROMOTION_MAX_INTERVAL_MS: u64 = 1_000;

#[cfg(feature = "redis")]
pub(super) fn redis_retry_promotion_interval_ms(default_backoff_ms: u64, jobs: &[JobInfo]) -> u64 {
    let mut interval_ms = default_backoff_ms.max(1);
    for job in jobs {
        if job.initial_backoff_ms > 0 {
            interval_ms = interval_ms.min(job.initial_backoff_ms);
        }
    }
    interval_ms.min(REDIS_DELAYED_PROMOTION_MAX_INTERVAL_MS)
}

#[cfg(feature = "redis")]
pub(super) fn redis_worker_idle_sleep(
    retry_promotion_interval: std::time::Duration,
) -> std::time::Duration {
    retry_promotion_interval.min(REDIS_WORKER_IDLE_SLEEP_MAX)
}

#[cfg(feature = "redis")]
#[derive(Clone)]
pub(super) struct RedisWorkerConfig {
    /// Default-queue list key (`{prefix}:queue`); retained for the test suite
    /// and as the promotion fallback target.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) queue_key: String,
    /// Base key prefix used to derive per-queue list keys.
    pub(super) key_prefix: String,
    /// Priority drain schedule across named queues (already restricted to the
    /// pinned subset, if any).
    pub(super) schedule: QueueSchedule,
    /// Per-queue worker-pool slot accounting (caps/reserved). Shared across all
    /// workers in this process.
    pub(super) slots: Arc<QueueSlots>,
    pub(super) processing_key: String,
    pub(super) delayed_key: String,
    pub(super) dead_key: String,
    pub(super) completed_key: String,
    pub(super) blocked_key: String,
    pub(super) record_prefix: String,
    pub(super) dead_record_prefix: String,
    pub(super) unique_prefix: String,
    pub(super) concurrency_prefix: String,
    pub(super) worker_id: String,
    pub(super) visibility_timeout_ms: u64,
    pub(super) default_attempts: u32,
    pub(super) default_backoff: u64,
    pub(super) retry_promotion_interval: std::time::Duration,
    /// `jobs.redis.dead_letter_limit`: maximum dead-letter list length.
    /// `0` is unbounded.
    pub(super) dead_letter_limit: usize,
    /// The app's injected clock. Redis job records carry absolute
    /// millisecond timestamps (`enqueued_at_ms`, due-at scores, visibility
    /// deadlines), so they must be minted from the same clock the rest of the
    /// runtime reads — never `SystemTime::now()` off-seam.
    pub(super) clock: Arc<dyn crate::time::ClockSource>,
}

#[cfg(feature = "redis")]
impl RedisWorkerConfig {
    /// Ordered queue list keys to attempt for one claim iteration.
    pub(super) fn queue_keys_for(&self, order: &[String]) -> Vec<String> {
        order
            .iter()
            .map(|queue| redis_queue_key(&self.key_prefix, queue))
            .collect()
    }
}

#[cfg(feature = "redis")]
impl RedisWorkerConfig {
    pub(super) fn unique_lock_key_for(&self, record: &RedisJobRecord) -> String {
        record.unique_key.as_deref().map_or_else(
            || format!("{}-", self.unique_prefix),
            |key| redis_unique_lock_key(&self.unique_prefix, &record.name, key),
        )
    }

    pub(super) fn concurrency_counter_key_for(&self, record: &RedisJobRecord) -> String {
        redis_concurrency_counter_key(
            &self.concurrency_prefix,
            &record.name,
            record.concurrency_key.as_deref(),
        )
    }
}

#[cfg(feature = "redis")]
#[derive(Clone)]
pub(super) struct RedisClient {
    pub(super) connection: redis::aio::ConnectionManager,
    /// The app's injected clock. Redis job records carry absolute
    /// millisecond timestamps (`enqueued_at_ms`, due-at scores, visibility
    /// deadlines), so they must be minted from the same clock the rest of the
    /// runtime reads — never `SystemTime::now()` off-seam.
    pub(super) clock: Arc<dyn crate::time::ClockSource>,

    /// Base key prefix (e.g. `autumn:jobs`) used to derive per-queue list keys.
    pub(super) key_prefix: String,
    /// ZSET keyed by due-time-ms used for delayed enqueues and retries. A
    /// future-dated job is `ZADD`-ed here instead of pushed to its queue key, and
    /// the worker's promotion loop moves it onto the queue once due.
    pub(super) delayed_key: String,
    pub(super) record_prefix: String,
    pub(super) unique_prefix: String,
}

/// Current Unix time in milliseconds, read from the injected `clock`.
///
/// Redis job records are keyed and scored on absolute millisecond timestamps,
/// so every producer of one goes through here rather than `SystemTime::now()`.
#[cfg(feature = "redis")]
pub(super) fn now_unix_ms(clock: &dyn crate::time::ClockSource) -> u64 {
    u64::try_from(crate::time::clock_unix_duration(clock).as_millis()).unwrap_or(u64::MAX)
}

#[cfg(feature = "redis")]
pub(super) fn redis_record_key(record_prefix: &str, id: &str) -> String {
    format!("{record_prefix}{id}")
}

/// List key for a named queue. The `default` queue keeps the legacy
/// `{prefix}:queue` key so an upgrade that doesn't opt into priority queues
/// keeps draining its existing backlog unchanged.
#[cfg(feature = "redis")]
pub(super) fn redis_queue_key(key_prefix: &str, queue: &str) -> String {
    let queue = normalized_queue_name(queue);
    if queue == DEFAULT_QUEUE {
        format!("{key_prefix}:queue")
    } else {
        format!("{key_prefix}:queue:{queue}")
    }
}

#[cfg(feature = "redis")]
pub(super) fn clear_redis_claim(record: &mut RedisJobRecord) {
    record.claimed_by = None;
    record.claimed_at_ms = None;
}

/// Test model of a claim. Production sets the deadline from Redis `TIME`.
#[cfg(all(feature = "redis", test))]
pub(super) fn claim_redis_record(
    mut record: RedisJobRecord,
    worker_id: &str,
    now_ms: u64,
    visibility_timeout_ms: u64,
) -> RedisClaimedRecord {
    record.claimed_by = Some(worker_id.to_string());
    record.claimed_at_ms = Some(now_ms);
    RedisClaimedRecord {
        record,
        deadline_ms: now_ms.saturating_add(visibility_timeout_ms),
    }
}

#[cfg(feature = "redis")]
pub(super) fn prepare_redis_failure_action(
    mut record: RedisJobRecord,
    error: String,
    now_ms: u64,
    retry_delay_ms: u64,
) -> RedisFailureAction {
    clear_redis_claim(&mut record);
    record.last_error = Some(error);
    record.finished_at_ms = Some(now_ms);

    if is_final_attempt(&record.attempt, &record.max_attempts) {
        RedisFailureAction::DeadLetter(record)
    } else {
        let due_at_ms = now_ms.saturating_add(retry_delay_ms);
        record.attempt = record.attempt.saturating_add(1);
        RedisFailureAction::Retry(RedisRetrySchedule { record, due_at_ms })
    }
}

#[cfg(feature = "redis")]
pub(super) fn prepare_redis_panic_dead_letter(
    mut record: RedisJobRecord,
    error: String,
    now_ms: u64,
) -> RedisJobRecord {
    clear_redis_claim(&mut record);
    record.last_error = Some(error);
    record.finished_at_ms = Some(now_ms);
    record
}

/// Build the recovery for a claimed record. The caller found the record past
/// its deadline; the recovery script checks that again on the Redis server
/// clock before it applies anything (issue #3051).
#[cfg(feature = "redis")]
pub(super) fn recover_stale_redis_record(
    mut record: RedisJobRecord,
    now_ms: u64,
) -> Option<RedisStaleRecovery> {
    let claimed_at_ms = record.claimed_at_ms?;

    let claimed_by = record
        .claimed_by
        .clone()
        .unwrap_or_else(|| "unknown worker".to_string());
    record.last_error = Some(format!(
        "visibility timeout expired for claim by {claimed_by} at {claimed_at_ms}"
    ));
    record.finished_at_ms = Some(now_ms);
    clear_redis_claim(&mut record);

    if is_final_attempt(&record.attempt, &record.max_attempts) {
        Some(RedisStaleRecovery::DeadLetter(record))
    } else {
        record.attempt = record.attempt.saturating_add(1);
        Some(RedisStaleRecovery::Requeue(record))
    }
}

#[cfg(feature = "redis")]
pub(super) fn encode_redis_record(record: &RedisJobRecord) -> AutumnResult<String> {
    serde_json::to_string(record).map_err(|e| {
        AutumnError::internal_server_error(std::io::Error::other(format!(
            "serialize durable job failed: {e}"
        )))
    })
}

/// Atomic enqueue: optionally takes the unique lock (`SET NX PX`), and only
/// when the lock is acquired stores the record and pushes the queue entry.
/// Returns 0 when the lock is already held, i.e. the enqueue coalesced.
#[cfg(feature = "redis")]
pub(super) const REDIS_ENQUEUE_SCRIPT: &str = r"
if ARGV[3] == '1' then
  if not redis.call('SET', KEYS[3], ARGV[2], 'NX', 'PX', tonumber(ARGV[4])) then
    return 0
  end
end
redis.call('SET', KEYS[1], ARGV[1])
if ARGV[5] ~= '' and tonumber(ARGV[5]) ~= nil then
  redis.call('ZADD', KEYS[4], tonumber(ARGV[5]), ARGV[2])
else
  redis.call('LPUSH', KEYS[2], ARGV[2])
end
return 1
";

#[cfg(feature = "redis")]
impl RedisClient {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn enqueue(
        &self,
        id: String,
        name: &str,
        queue: &str,
        payload: Value,
        default_max_attempts: u32,
        default_initial_backoff_ms: u64,
        due_at_ms: Option<u64>,
        constraints: &ResolvedJobConstraints,
    ) -> AutumnResult<EnqueueOutcome> {
        #[cfg(feature = "telemetry-otlp")]
        let (traceparent, tracestate) = capture_job_trace_context();
        let mut connection = self.connection.clone();
        let queue = normalize_queue_name(queue);
        let queue_key = redis_queue_key(&self.key_prefix, &queue);
        let msg = RedisJobRecord {
            id: id.clone(),
            name: name.to_string(),
            queue,
            payload,
            attempt: 1,
            max_attempts: default_max_attempts,
            initial_backoff_ms: default_initial_backoff_ms,
            enqueued_at_ms: Some(now_unix_ms(self.clock.as_ref())),
            started_at_ms: None,
            finished_at_ms: None,
            claimed_by: None,
            claimed_at_ms: None,
            last_error: None,
            unique_key: constraints.unique_key.clone(),
            unique_window: constraints.unique_window_tag().map(str::to_owned),
            concurrency_key: if constraints.concurrency_limit.is_some() {
                constraints.concurrency_scope.clone()
            } else {
                None
            },
            concurrency_limit: constraints.concurrency_limit,
            #[cfg(feature = "telemetry-otlp")]
            traceparent,
            #[cfg(feature = "telemetry-otlp")]
            tracestate,
        };
        let encoded = encode_redis_record(&msg)?;
        let record_key = redis_record_key(&self.record_prefix, &id);
        let unique_lock_key = constraints.unique_key.as_deref().map_or_else(
            || format!("{}-", self.unique_prefix),
            |key| redis_unique_lock_key(&self.unique_prefix, name, key),
        );
        let has_unique = if constraints.unique_key.is_some() {
            "1"
        } else {
            "0"
        };
        let lock_ttl_ms = {
            let base = redis_unique_lock_ttl_ms(constraints.unique_window);
            // The non-TTL backstop (~24 h) is extended past a delayed job's due time, so the
            // lock holds until the job is claimed. An explicit TTL window is kept as given.
            match due_at_ms {
                Some(due_ms)
                    if !matches!(
                        constraints.unique_window,
                        Some(JobUniquenessWindow::TtlMs(_))
                    ) =>
                {
                    let delay_ms = due_ms.saturating_sub(now_unix_ms(self.clock.as_ref()));
                    delay_ms
                        .saturating_add(REDIS_UNIQUE_LOCK_TTL_BACKSTOP_MS)
                        .max(base)
                }
                _ => base,
            }
        };
        // Empty string => immediate (LPUSH); a millisecond score => delayed (ZADD).
        let due_at_arg = due_at_ms.map_or_else(String::new, |ms| ms.to_string());

        let stored: i64 = redis::cmd("EVAL")
            .arg(REDIS_ENQUEUE_SCRIPT)
            .arg(4)
            .arg(record_key)
            .arg(&queue_key)
            .arg(unique_lock_key)
            .arg(&self.delayed_key)
            .arg(encoded)
            .arg(id)
            .arg(has_unique)
            .arg(lock_ttl_ms)
            .arg(due_at_arg)
            .query_async(&mut connection)
            .await
            .map_err(|e| {
                AutumnError::internal_server_error(std::io::Error::other(format!(
                    "enqueue durable job failed: {e}"
                )))
            })?;
        if stored == 1 {
            Ok(EnqueueOutcome::Queued)
        } else {
            Ok(EnqueueOutcome::Deduplicated)
        }
    }
}
