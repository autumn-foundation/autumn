//! The Redis job admin backend.

#[cfg(feature = "redis")]
use std::sync::Arc;

#[cfg(feature = "redis")]
use serde::Serialize;

#[cfg(feature = "redis")]
use crate::AutumnError;
#[cfg(feature = "redis")]
use crate::AutumnResult;
#[cfg(feature = "redis")]
use crate::time::Timestamp;

#[cfg(feature = "redis")]
use super::JobId;
#[cfg(feature = "redis")]
use super::admin::JobAdminBackend;
#[cfg(feature = "redis")]
use super::admin::JobAdminFuture;
#[cfg(feature = "redis")]
use super::admin::JobAdminPage;
#[cfg(feature = "redis")]
use super::admin::JobAdminQuery;
#[cfg(feature = "redis")]
use super::admin::JobAdminRecord;
#[cfg(feature = "redis")]
use super::admin::JobAdminSnapshot;
#[cfg(feature = "redis")]
use super::admin::JobAdminStatus;
#[cfg(feature = "redis")]
use super::admin::format_job_admin_time;
#[cfg(feature = "redis")]
use super::admin::job_payload_identity;
#[cfg(feature = "redis")]
use super::queues::DEFAULT_QUEUE;
#[cfg(feature = "redis")]
use super::queues::normalize_queue_name;
#[cfg(feature = "redis")]
use super::redis_records::{
    REDIS_DEFERRED_SCORE_BASE, REDIS_UNIQUE_LOCK_TTL_BACKSTOP_MS, RedisJobRecord, now_unix_ms,
    redis_queue_key, redis_record_key,
};

#[cfg(feature = "redis")]
#[derive(Clone)]
pub(super) struct RedisJobAdminBackend {
    connection: redis::aio::ConnectionManager,
    /// Per-queue list keys (priority order) the dashboard reads enqueued jobs
    /// from. A single-queue app has just `{prefix}:queue`.
    queue_keys: Vec<String>,
    /// Base key prefix, used to route admin retry/cancel to a job's own queue.
    key_prefix: String,
    delayed_key: String,
    processing_key: String,
    dead_key: String,
    completed_key: String,
    blocked_key: String,
    record_prefix: String,
    dead_record_prefix: String,
    unique_prefix: String,
    history_limit: usize,
    registry: crate::actuator::JobRegistry,
    /// The app's injected clock. Redis job records carry absolute
    /// millisecond timestamps (`enqueued_at_ms`, due-at scores, visibility
    /// deadlines), so they must be minted from the same clock the rest of the
    /// runtime reads — never `SystemTime::now()` off-seam.
    clock: Arc<dyn crate::time::ClockSource>,
    /// The app's injected entropy source, used to mint the fresh job id an
    /// admin "retry dead job" operation assigns.
    entropy: Arc<dyn crate::entropy::Entropy>,
}

#[cfg(feature = "redis")]
impl RedisJobAdminBackend {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        connection: redis::aio::ConnectionManager,
        queue_keys: Vec<String>,
        key_prefix: String,
        delayed_key: String,
        processing_key: String,
        dead_key: String,
        completed_key: String,
        blocked_key: String,
        record_prefix: String,
        dead_record_prefix: String,
        unique_prefix: String,
        history_limit: usize,
        registry: crate::actuator::JobRegistry,
        clock: Arc<dyn crate::time::ClockSource>,
        entropy: Arc<dyn crate::entropy::Entropy>,
    ) -> Self {
        Self {
            connection,
            queue_keys,
            key_prefix,
            delayed_key,
            processing_key,
            dead_key,
            completed_key,
            blocked_key,
            record_prefix,
            dead_record_prefix,
            unique_prefix,
            history_limit: history_limit.max(1),
            registry,
            clock,
            entropy,
        }
    }

    async fn snapshot_redis(&self, query: &JobAdminQuery) -> AutumnResult<JobAdminSnapshot> {
        let mut connection = self.connection.clone();
        let per_page = query.per_page.clamp(1, 100);
        let now_ms = now_unix_ms(self.clock.as_ref());
        let completed_since = now_ms.saturating_sub(86_400_000);
        let failed_since = now_ms.saturating_sub(604_800_000);

        let enqueued = redis_admin_active_list_page(
            &mut connection,
            &self.queue_keys,
            &self.blocked_key,
            &self.record_prefix,
            JobAdminStatus::Enqueued,
            query.enqueued_page,
            per_page,
        )
        .await?;
        let scheduled = redis_admin_delayed_page(
            &mut connection,
            &self.delayed_key,
            &self.record_prefix,
            query.scheduled_page,
            per_page,
        )
        .await?;
        let running = redis_admin_running_page(
            &mut connection,
            &self.processing_key,
            &self.record_prefix,
            query.running_page,
            per_page,
        )
        .await?;
        let completed = redis_admin_encoded_list_page(
            &mut connection,
            &self.completed_key,
            JobAdminStatus::Completed,
            Some(completed_since),
            query.completed_page,
            per_page,
            self.history_limit,
        )
        .await?;
        let failed = redis_admin_encoded_list_page(
            &mut connection,
            &self.dead_key,
            JobAdminStatus::Failed,
            Some(failed_since),
            query.failed_page,
            per_page,
            self.history_limit,
        )
        .await?;

        Ok(JobAdminSnapshot {
            enqueued,
            scheduled,
            running,
            completed,
            failed,
            schedules: Vec::new(),
            bounded_history_limit: self.history_limit,
        })
    }

    async fn retry_failed_redis(&self, id: &str) -> AutumnResult<()> {
        let mut connection = self.connection.clone();
        let new_id = self.entropy.uuid_v4().to_string();
        let dead_record_key = format!("{}{id}", self.dead_record_prefix);
        // Read the payload (for the tracked-status reset) before the script moves the record.
        let raw_record: Option<String> = redis::cmd("GET")
            .arg(&dead_record_key)
            .query_async(&mut connection)
            .await
            .ok()
            .flatten();
        let tracked_payload = raw_record
            .as_deref()
            .and_then(|s| serde_json::from_str::<RedisJobRecord>(s).ok())
            .map(|r| r.payload);
        // Snapshot before the retry is visible to workers, so the reset can detect (and skip)
        // a retry that completes before this function returns.
        let retry_snapshot = match &tracked_payload {
            Some(payload) => crate::job_tracking::capture_retry_snapshot(payload).await,
            None => None,
        };
        // The unique lock was released at dead-letter, so the retry retakes it under its new
        // id, and is refused when an equivalent job already holds it.
        let result: i64 = redis::cmd("EVAL")
            .arg(
                r"
local failed = redis.call('GET', KEYS[1])
if not failed then
  return 0
end
local ok, record = pcall(cjson.decode, failed)
if not ok then
  return -2
end
local lock = nil
if record['unique_key'] and record['unique_key'] ~= cjson.null
   and record['unique_window'] ~= 'ttl' then
  lock = KEYS[5] .. record['name'] .. ':' .. record['unique_key']
  if not redis.call('SET', lock, ARGV[1], 'NX', 'PX', tonumber(ARGV[3])) then
    return -3
  end
end
if redis.call('LREM', KEYS[2], 0, failed) == 0 then
  if lock and redis.call('GET', lock) == ARGV[1] then
    redis.call('DEL', lock)
  end
  return -1
end
redis.call('DEL', KEYS[1])
record['id'] = ARGV[1]
record['attempt'] = 1
record['enqueued_at_ms'] = tonumber(ARGV[2])
record['started_at_ms'] = nil
record['finished_at_ms'] = nil
record['claimed_by'] = nil
record['claimed_at_ms'] = nil
record['last_error'] = nil
local active = cjson.encode(record)
redis.call('SET', KEYS[3] .. ARGV[1], active)
local queue = 'default'
if record['queue'] and record['queue'] ~= cjson.null then
  queue = record['queue']
end
local qkey
if queue == 'default' then
  qkey = KEYS[4] .. ':queue'
else
  qkey = KEYS[4] .. ':queue:' .. queue
end
redis.call('LPUSH', qkey, ARGV[1])
return 1
",
            )
            .arg(5)
            .arg(dead_record_key)
            .arg(&self.dead_key)
            .arg(&self.record_prefix)
            .arg(&self.key_prefix)
            .arg(&self.unique_prefix)
            .arg(new_id)
            .arg(now_unix_ms(self.clock.as_ref()))
            .arg(REDIS_UNIQUE_LOCK_TTL_BACKSTOP_MS)
            .query_async(&mut connection)
            .await
            .map_err(|error| redis_admin_error("retry failed job", &error))?;
        if result == 1
            && let Some(payload) = tracked_payload
        {
            crate::job_tracking::apply_retry_reset(&payload, retry_snapshot).await;
        }
        redis_admin_operation_result(result, id, "retry failed job")
    }

    async fn discard_failed_redis(&self, id: &str) -> AutumnResult<()> {
        let mut connection = self.connection.clone();
        let dead_record_key = format!("{}{id}", self.dead_record_prefix);
        let result: i64 = redis::cmd("EVAL")
            .arg(
                r"
local failed = redis.call('GET', KEYS[1])
if not failed then
  return 0
end
if redis.call('LREM', KEYS[2], 0, failed) == 0 then
  return -1
end
redis.call('DEL', KEYS[1])
return 1
",
            )
            .arg(2)
            .arg(dead_record_key)
            .arg(&self.dead_key)
            .query_async(&mut connection)
            .await
            .map_err(|error| redis_admin_error("discard failed job", &error))?;
        redis_admin_operation_result(result, id, "discard failed job")
    }

    pub(super) async fn cancel_enqueued_redis(&self, id: &str) -> AutumnResult<()> {
        let mut connection = self.connection.clone();
        let active_record_key = redis_record_key(&self.record_prefix, id);
        let raw_record: Option<String> = redis::cmd("GET")
            .arg(&active_record_key)
            .query_async(&mut connection)
            .await
            .ok()
            .flatten();
        let parsed_record = raw_record
            .as_deref()
            .and_then(|s| serde_json::from_str::<RedisJobRecord>(s).ok());
        let job_name: Option<String> = parsed_record.as_ref().map(|r| r.name.clone());
        // Remove the job from its own queue list, not just the default one.
        let queue_key = parsed_record.as_ref().map_or_else(
            || redis_queue_key(&self.key_prefix, DEFAULT_QUEUE),
            |r| redis_queue_key(&self.key_prefix, &r.queue),
        );
        // A parked job lives in the blocked zset, not the queue list. A canceled unique job
        // hands its lock back so later enqueues do not coalesce into work that never runs.
        let result: i64 = redis::cmd("EVAL")
            .arg(
                r"
local body = redis.call('GET', KEYS[1])
if not body then
  return 0
end
local scheduled = 0
local removed = redis.call('LREM', KEYS[2], 0, ARGV[1])
if removed == 0 then
  removed = redis.call('ZREM', KEYS[3], ARGV[1])
end
if removed == 0 then
  removed = redis.call('ZREM', KEYS[5], ARGV[1])
  if removed ~= 0 then
    scheduled = 1
  end
end
if removed == 0 then
  return -1
end
local ok, record = pcall(cjson.decode, body)
if ok and record['unique_key'] and record['unique_key'] ~= cjson.null
   and record['unique_window'] ~= 'ttl' then
  local lock = KEYS[4] .. record['name'] .. ':' .. record['unique_key']
  if redis.call('GET', lock) == ARGV[1] then
    redis.call('DEL', lock)
  end
end
redis.call('DEL', KEYS[1])
if scheduled == 1 then
  return 2
end
return 1
",
            )
            .arg(5)
            .arg(&active_record_key)
            .arg(&queue_key)
            .arg(&self.blocked_key)
            .arg(&self.unique_prefix)
            .arg(&self.delayed_key)
            .arg(id)
            .query_async(&mut connection)
            .await
            .map_err(|error| redis_admin_error("cancel enqueued job", &error))?;
        if result == 1 || result == 2 {
            if let Some(name) = job_name {
                // 2: removed from the delayed zset, so remove a scheduled mark; the ready
                // path would pop a co-queued ready job's mark and under-report depth.
                if result == 2 {
                    self.registry.record_cancel_scheduled(&name);
                } else {
                    self.registry.record_cancel(&name);
                }
            }
            // A job canceled before any claim never reaches `run_job_handler`; settle its
            // tracked record here or it stays pending until TTL.
            if let Some(record) = &parsed_record {
                crate::job_tracking::settle_tracked_payload_as_failed_globally(
                    &record.payload,
                    "This job was canceled.",
                )
                .await;
            }
        }
        redis_admin_operation_result(result, id, "cancel enqueued job")
    }
}

#[cfg(feature = "redis")]
impl JobAdminBackend for RedisJobAdminBackend {
    fn snapshot(&self, query: JobAdminQuery) -> JobAdminFuture<'_, JobAdminSnapshot> {
        Box::pin(async move { self.snapshot_redis(&query).await })
    }

    fn retry(&self, id: &JobId) -> JobAdminFuture<'_, ()> {
        let id = id.as_str().to_owned();
        Box::pin(async move { self.retry_failed_redis(&id).await })
    }

    fn discard(&self, id: &JobId) -> JobAdminFuture<'_, ()> {
        let id = id.as_str().to_owned();
        Box::pin(async move { self.discard_failed_redis(&id).await })
    }

    fn cancel(&self, id: &JobId) -> JobAdminFuture<'_, ()> {
        let id = id.as_str().to_owned();
        Box::pin(async move { self.cancel_enqueued_redis(&id).await })
    }
}

#[cfg(feature = "redis")]
pub(super) fn redis_admin_error(operation: &str, error: &redis::RedisError) -> AutumnError {
    AutumnError::internal_server_error(std::io::Error::other(format!(
        "redis job admin {operation} failed: {error}"
    )))
}

#[cfg(feature = "redis")]
pub(super) fn redis_admin_operation_result(
    result: i64,
    id: &str,
    operation: &str,
) -> AutumnResult<()> {
    match result {
        // 1: removed a ready or blocked job; 2: removed a still-delayed job.
        1 | 2 => Ok(()),
        0 => Err(AutumnError::not_found_msg(format!("job '{id}' not found"))),
        -1 => Err(AutumnError::bad_request_msg(format!(
            "job '{id}' is not in the expected state for {operation}"
        ))),
        -2 => Err(AutumnError::internal_server_error_msg(format!(
            "job '{id}' has an invalid stored payload"
        ))),
        -3 => Err(AutumnError::bad_request_msg(format!(
            "an equivalent unique job is already pending or running; \
             retry job '{id}' after it settles"
        ))),
        _ => Err(AutumnError::internal_server_error_msg(format!(
            "redis job admin {operation} returned unexpected code {result}"
        ))),
    }
}

#[cfg(feature = "redis")]
pub(super) fn redis_admin_time(ms: Option<u64>) -> Option<String> {
    let ms = i64::try_from(ms?).ok()?;
    Timestamp::from_millisecond(ms)
        .ok()
        .map(format_job_admin_time)
}

#[cfg(feature = "redis")]
pub(super) fn redis_record_sort_time(record: &RedisJobRecord) -> u64 {
    record
        .finished_at_ms
        .or(record.started_at_ms)
        .or(record.enqueued_at_ms)
        .unwrap_or_default()
}

#[cfg(feature = "redis")]
pub(super) fn redis_record_to_admin_record(
    record: &RedisJobRecord,
    status: JobAdminStatus,
    blocked: bool,
) -> JobAdminRecord {
    let (principal_id, correlation_id) = job_payload_identity(&record.payload);
    JobAdminRecord {
        id: JobId::new(record.id.clone()),
        name: record.name.clone(),
        queue: normalize_queue_name(&record.queue),
        status,
        enqueued_at: redis_admin_time(record.enqueued_at_ms),
        scheduled_for: None,
        started_at: redis_admin_time(record.started_at_ms),
        finished_at: redis_admin_time(record.finished_at_ms),
        attempt: record.attempt,
        max_attempts: record.max_attempts,
        last_error: record.last_error.clone(),
        principal_id,
        correlation_id,
        blocked_on_concurrency: blocked,
    }
}

#[cfg(feature = "redis")]
pub(super) async fn redis_records_for_ids(
    connection: &mut redis::aio::ConnectionManager,
    record_prefix: &str,
    ids: &[String],
) -> Result<Vec<RedisJobRecord>, redis::RedisError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let keys: Vec<String> = ids
        .iter()
        .map(|id| redis_record_key(record_prefix, id))
        .collect();
    let bodies: Vec<Option<String>> = redis::cmd("MGET").arg(keys).query_async(connection).await?;
    Ok(bodies
        .into_iter()
        .flatten()
        .filter_map(|body| serde_json::from_str::<RedisJobRecord>(&body).ok())
        .collect())
}

/// One ordered source of enqueued job ids.
///
/// The priority-ordered queue lists and the concurrency-parked zset page as a
/// single logical list, so a parked job stays on the enqueued tab instead of
/// blinking out of it each time it cycles back to a queue (#1186).
#[cfg(feature = "redis")]
pub(super) enum RedisIdSource<'a> {
    /// Queue list: `LLEN` for the length, `LRANGE` for a slice.
    Queue(&'a str),
    /// Concurrency-parked zset: `ZCARD` for the length, `ZRANGE` for a slice.
    Blocked(&'a str),
}

#[cfg(feature = "redis")]
impl RedisIdSource<'_> {
    const fn key(&self) -> &str {
        match self {
            Self::Queue(key) | Self::Blocked(key) => key,
        }
    }

    const fn len_command(&self) -> &'static str {
        match self {
            Self::Queue(_) => "LLEN",
            Self::Blocked(_) => "ZCARD",
        }
    }

    const fn range_command(&self) -> &'static str {
        match self {
            Self::Queue(_) => "LRANGE",
            Self::Blocked(_) => "ZRANGE",
        }
    }

    const fn is_blocked(&self) -> bool {
        matches!(self, Self::Blocked(_))
    }
}

/// Slice each id source contributes to one page of the concatenated list.
///
/// `lens` holds the sources' lengths in concatenation order. Returns
/// `(source index, offset within that source, id count)` for every source the
/// page touches, skipping the ones it does not.
#[cfg(feature = "redis")]
pub(super) fn redis_page_spans(lens: &[u64], start: u64, per_page: u64) -> Vec<(usize, u64, u64)> {
    let mut spans = Vec::new();
    let mut taken = 0_u64;
    let mut offset = 0_u64;
    for (index, &len) in lens.iter().enumerate() {
        if taken >= per_page {
            break;
        }
        // Global indices this source covers: [offset, offset + len).
        let end = offset.saturating_add(len);
        if start >= end {
            offset = end;
            continue;
        }
        let local_start = start.saturating_sub(offset);
        let count = len
            .saturating_sub(local_start)
            .min(per_page.saturating_sub(taken));
        if count > 0 {
            spans.push((index, local_start, count));
            taken = taken.saturating_add(count);
        }
        offset = end;
    }
    spans
}

#[cfg(feature = "redis")]
pub(super) async fn redis_admin_active_list_page(
    connection: &mut redis::aio::ConnectionManager,
    queue_keys: &[String],
    blocked_key: &str,
    record_prefix: &str,
    status: JobAdminStatus,
    page: u64,
    per_page: u64,
) -> AutumnResult<JobAdminPage> {
    let page = page.max(1);
    let start = page.saturating_sub(1).saturating_mul(per_page);

    // Queues first (highest priority first), then the parked jobs.
    let mut sources: Vec<RedisIdSource<'_>> = queue_keys
        .iter()
        .map(|key| RedisIdSource::Queue(key))
        .collect();
    sources.push(RedisIdSource::Blocked(blocked_key));

    let mut lens = Vec::with_capacity(sources.len());
    let mut total = 0_u64;
    for source in &sources {
        let len: u64 = redis::cmd(source.len_command())
            .arg(source.key())
            .query_async(connection)
            .await
            .map_err(|error| redis_admin_error("read enqueued length", &error))?;
        lens.push(len);
        total = total.saturating_add(len);
    }

    // Cost-parked jobs (#1720) score above the concurrency-parked ones, so a blocked rank below
    // this count is a concurrency park.
    let concurrency_parked: u64 = redis::cmd("ZCOUNT")
        .arg(blocked_key)
        .arg("-inf")
        .arg(format!("({REDIS_DEFERRED_SCORE_BASE}"))
        .query_async(connection)
        .await
        .map_err(|error| redis_admin_error("read blocked count", &error))?;
    let mut ids: Vec<String> = Vec::new();
    let mut blocked_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (index, local_start, count) in redis_page_spans(&lens, start, per_page) {
        // `lens` is built from `sources`, so the index always resolves.
        let Some(source) = sources.get(index) else {
            continue;
        };
        let stop = local_start.saturating_add(count).saturating_sub(1);
        let chunk: Vec<String> = redis::cmd(source.range_command())
            .arg(source.key())
            .arg(local_start)
            .arg(stop)
            .query_async(connection)
            .await
            .map_err(|error| redis_admin_error("read enqueued page", &error))?;
        let blocked = source.is_blocked();
        for (rank, id) in (local_start..).zip(chunk) {
            // The queue and zset reads are not one atomic snapshot, and the
            // queues are read first: a job parked out of a queue in between
            // lands in both slices. (The reverse — promoted out of the zset —
            // cannot: promotion ZREMs before it LPUSHes.) List it once, as
            // queued; reordering the sources would flip which occurrence wins.
            if ids.contains(&id) {
                continue;
            }
            if blocked && rank < concurrency_parked {
                blocked_ids.insert(id.clone());
            }
            ids.push(id);
        }
    }

    let records = redis_records_for_ids(connection, record_prefix, &ids)
        .await
        .map_err(|error| redis_admin_error("read enqueued records", &error))?
        .into_iter()
        .map(|record| {
            let blocked = blocked_ids.contains(&record.id);
            redis_record_to_admin_record(&record, status, blocked)
        })
        .collect();
    Ok(JobAdminPage::new(records, total, page, per_page))
}

/// Page over the delayed ZSET, surfacing future-due jobs as
/// [`JobAdminStatus::Scheduled`] with their due time (the ZSET score, in ms),
/// soonest-due first.
#[cfg(feature = "redis")]
pub(super) async fn redis_admin_delayed_page(
    connection: &mut redis::aio::ConnectionManager,
    delayed_key: &str,
    record_prefix: &str,
    page: u64,
    per_page: u64,
) -> AutumnResult<JobAdminPage> {
    let page = page.max(1);
    let start = page.saturating_sub(1).saturating_mul(per_page);
    let stop = start.saturating_add(per_page).saturating_sub(1);
    let (id_scores, total): (Vec<(String, f64)>, u64) = redis::pipe()
        .cmd("ZRANGE")
        .arg(delayed_key)
        .arg(start)
        .arg(stop)
        .arg("WITHSCORES")
        .cmd("ZCARD")
        .arg(delayed_key)
        .query_async(connection)
        .await
        .map_err(|error| redis_admin_error("read scheduled page", &error))?;
    let ids: Vec<String> = id_scores.iter().map(|(id, _)| id.clone()).collect();
    let due_by_id: std::collections::HashMap<String, f64> = id_scores.into_iter().collect();
    let records = redis_records_for_ids(connection, record_prefix, &ids)
        .await
        .map_err(|error| redis_admin_error("read scheduled records", &error))?
        .into_iter()
        .map(|record| {
            let mut admin = redis_record_to_admin_record(&record, JobAdminStatus::Scheduled, false);
            if let Some(score) = due_by_id.get(&record.id) {
                // ZSET scores are due-time-in-ms; clamp the f64 back to u64.
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let due_ms = score.max(0.0) as u64;
                admin.scheduled_for = redis_admin_time(Some(due_ms));
            }
            admin
        })
        .collect();
    Ok(JobAdminPage::new(records, total, page, per_page))
}

#[cfg(feature = "redis")]
pub(super) async fn redis_admin_running_page(
    connection: &mut redis::aio::ConnectionManager,
    processing_key: &str,
    record_prefix: &str,
    page: u64,
    per_page: u64,
) -> AutumnResult<JobAdminPage> {
    let page = page.max(1);
    let start = page.saturating_sub(1).saturating_mul(per_page);
    let stop = start.saturating_add(per_page).saturating_sub(1);
    let (ids, total): (Vec<String>, u64) = redis::pipe()
        .cmd("ZREVRANGE")
        .arg(processing_key)
        .arg(start)
        .arg(stop)
        .cmd("ZCARD")
        .arg(processing_key)
        .query_async(connection)
        .await
        .map_err(|error| redis_admin_error("read running page", &error))?;
    let mut records: Vec<_> = redis_records_for_ids(connection, record_prefix, &ids)
        .await
        .map_err(|error| redis_admin_error("read running records", &error))?
        .into_iter()
        .map(|record| redis_record_to_admin_record(&record, JobAdminStatus::Running, false))
        .collect();
    records.sort_by(|a, b| b.started_at.cmp(&a.started_at));
    Ok(JobAdminPage::new(records, total, page, per_page))
}

#[cfg(feature = "redis")]
pub(super) async fn redis_admin_encoded_list_page(
    connection: &mut redis::aio::ConnectionManager,
    list_key: &str,
    status: JobAdminStatus,
    since_ms: Option<u64>,
    page: u64,
    per_page: u64,
    history_limit: usize,
) -> AutumnResult<JobAdminPage> {
    let page = page.max(1);
    let stop = isize::try_from(history_limit.saturating_sub(1)).unwrap_or(isize::MAX);
    let bodies: Vec<String> = redis::cmd("LRANGE")
        .arg(list_key)
        .arg(0)
        .arg(stop)
        .query_async(connection)
        .await
        .map_err(|error| redis_admin_error("read completed/failed list", &error))?;
    let mut records: Vec<_> = bodies
        .into_iter()
        .filter_map(|body| serde_json::from_str::<RedisJobRecord>(&body).ok())
        .filter(|record| since_ms.is_none_or(|since| redis_record_sort_time(record) >= since))
        .collect();
    records.sort_by_key(redis_record_sort_time);
    records.reverse();

    let total = records.len() as u64;
    let start =
        usize::try_from(page.saturating_sub(1).saturating_mul(per_page)).unwrap_or(usize::MAX);
    let take = usize::try_from(per_page).unwrap_or(usize::MAX);
    let page_records = records
        .into_iter()
        .skip(start)
        .take(take)
        .map(|record| redis_record_to_admin_record(&record, status, false))
        .collect();
    Ok(JobAdminPage::new(page_records, total, page, per_page))
}

#[cfg(feature = "redis")]
pub(super) fn new_redis_connection_manager(
    client: &redis::Client,
    label: &str,
) -> Result<redis::aio::ConnectionManager, AutumnError> {
    use redis::aio::ConnectionManagerConfig;

    redis::aio::ConnectionManager::new_lazy_with_config(
        client.clone(),
        ConnectionManagerConfig::new(),
    )
    .map_err(|e| {
        AutumnError::internal_server_error(std::io::Error::other(format!(
            "failed to create {label}: {e}"
        )))
    })
}

#[cfg(feature = "redis")]
pub(super) async fn push_json_list_item<T: ?Sized + Serialize + Sync>(
    connection: &mut redis::aio::ConnectionManager,
    key: &str,
    value: &T,
) {
    use redis::AsyncCommands as _;

    if let Ok(encoded) = serde_json::to_string(value) {
        let _ = connection.lpush::<_, _, ()>(key, encoded).await;
    }
}
