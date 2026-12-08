//! Redis claims, promotions and queue gauges.

#[cfg(feature = "redis")]
use std::collections::HashMap;

#[cfg(feature = "redis")]
use serde_json::Value;

#[cfg(feature = "redis")]
use crate::AppState;
#[cfg(feature = "redis")]
use crate::AutumnError;

#[cfg(feature = "redis")]
use super::admin::DEFAULT_JOB_ADMIN_HISTORY_LIMIT;
#[cfg(feature = "redis")]
use super::admin::JobAdminMemoryBackend;
#[cfg(feature = "redis")]
use super::local::deferred_names_json;
#[cfg(feature = "redis")]
use super::redis_admin::{new_redis_connection_manager, push_json_list_item};
#[cfg(feature = "redis")]
use super::redis_records::{
    REDIS_CLAIM_SCAN_LIMIT, REDIS_CONCURRENCY_REQUEUE_DELAY_MS, REDIS_DEFER_SCAN_LIMIT,
    REDIS_DEFERRED_SCORE_BASE, REDIS_UNIQUE_LOCK_TTL_BACKSTOP_MS, RedisJobRecord,
    RedisWorkerConfig, clear_redis_claim, encode_redis_record, now_unix_ms,
    redis_concurrency_counter_key, redis_queue_key, redis_record_key,
    redis_release_unique_on_settle, redis_requeue_unique_action, redis_running_lock_ttl_ms,
    redis_unique_lock_key,
};
#[cfg(feature = "redis")]
use super::redis_worker::REDIS_DEAD_LETTER_TRIM_BATCH;

#[cfg(all(feature = "redis", test))]
pub(super) async fn claim_next_redis_job(
    connection: &mut redis::aio::ConnectionManager,
    worker_config: &RedisWorkerConfig,
    queue_keys: &[String],
) -> Result<Option<RedisJobRecord>, redis::RedisError> {
    claim_next_redis_job_except(connection, worker_config, queue_keys, &[]).await
}

/// Claim the next job, but park a job named in `deferred` in the blocked zset
/// (issue #1720). A parked job stays enqueued and keeps its attempt. It goes
/// back to its queue when the signal is low.
#[cfg(feature = "redis")]
#[allow(clippy::too_many_lines)]
pub(super) async fn claim_next_redis_job_except(
    connection: &mut redis::aio::ConnectionManager,
    worker_config: &RedisWorkerConfig,
    queue_keys: &[String],
    deferred: &[String],
) -> Result<Option<RedisJobRecord>, redis::RedisError> {
    // Walks the priority-ordered queue list keys (ARGV[9..]) highest first,
    // popping entries until one is claimable. Jobs whose concurrency group is
    // saturated are parked into the blocked zset (KEYS[3]) with a short due time
    // and retried via promotion; the scan bound keeps one call from walking an
    // arbitrarily long queue. The concurrency counter INCR is atomic with the
    // claim itself, so two workers can never both observe a free slot for the
    // last opening in a group. A deferred job (the names in the JSON array
    // after the queue keys) is parked the same way, until the next signal
    // check.
    // The claim deadline (the processing-set score) is Redis server time plus
    // ARGV[3], the visibility timeout. Worker clocks never set or read it
    // (issue #3051). `replicate_commands` lets the script write after `TIME`
    // on Redis before 7; on Redis 7 it does nothing.
    const CLAIM_SCRIPT: &str = r"
redis.replicate_commands()
local server_time = redis.call('TIME')
local deadline = tonumber(server_time[1]) * 1000
  + math.floor(tonumber(server_time[2]) / 1000) + tonumber(ARGV[3])
local function scope_string(value)
  if value == nil or value == cjson.null then
    return ''
  end
  return tostring(value)
end
local queue_count = tonumber(ARGV[9])
local deferred_score = ARGV[10 + queue_count]
local deferred = {}
for _, name in ipairs(cjson.decode(ARGV[11 + queue_count])) do
  deferred[name] = true
end
local defer_limit = tonumber(ARGV[12 + queue_count])
for qi = 1, queue_count do
  local queue_key = ARGV[9 + qi]
  local scanned = 0
  local parked = 0
  while scanned < tonumber(ARGV[6]) and parked < defer_limit do
    local id = redis.call('RPOP', queue_key)
    if not id then
      break
    end
    local key = KEYS[2] .. id
    local body = redis.call('GET', key)
    local record = nil
    if body then
      local ok, decoded = pcall(cjson.decode, body)
      if not ok then
        redis.call('ZADD', KEYS[1], deadline, id)
        return { id, body }
      end
      record = decoded
    end
    if record and deferred[record['name']] then
      redis.call('ZADD', KEYS[3], deferred_score, id)
      parked = parked + 1
    else
      scanned = scanned + 1
    end
    if record and not deferred[record['name']] then
      local blocked = false
      if record['concurrency_limit'] and record['concurrency_limit'] ~= cjson.null then
        local counter = ARGV[4] .. record['name'] .. ':' .. scope_string(record['concurrency_key'])
        local current = tonumber(redis.call('GET', counter) or '0')
        if current >= tonumber(record['concurrency_limit']) then
          redis.call('ZADD', KEYS[3], ARGV[5], id)
          blocked = true
        else
          redis.call('INCR', counter)
        end
      end
      if not blocked then
        if record['unique_key'] and record['unique_key'] ~= cjson.null then
          local lock = ARGV[7] .. record['name'] .. ':' .. record['unique_key']
          if record['unique_window'] == 'pending' then
            if redis.call('GET', lock) == record['id'] then
              redis.call('DEL', lock)
            end
          elseif record['unique_window'] == 'running' then
            redis.call('PEXPIRE', lock, tonumber(ARGV[8]))
          end
        end
        record['claimed_by'] = ARGV[1]
        record['claimed_at_ms'] = tonumber(ARGV[2])
        record['started_at_ms'] = tonumber(ARGV[2])
        record['finished_at_ms'] = nil
        local updated = cjson.encode(record)
        redis.call('SET', key, updated)
        redis.call('ZADD', KEYS[1], deadline, id)
        return { id, updated }
      end
    end
  end
end
return nil
";

    let now_ms = now_unix_ms(worker_config.clock.as_ref());
    let blocked_due_ms = now_ms.saturating_add(REDIS_CONCURRENCY_REQUEUE_DELAY_MS);
    let mut cmd = redis::cmd("EVAL");
    cmd.arg(CLAIM_SCRIPT)
        .arg(3)
        .arg(&worker_config.processing_key)
        .arg(&worker_config.record_prefix)
        .arg(&worker_config.blocked_key)
        .arg(&worker_config.worker_id)
        .arg(now_ms)
        .arg(worker_config.visibility_timeout_ms)
        .arg(&worker_config.concurrency_prefix)
        .arg(blocked_due_ms)
        .arg(REDIS_CLAIM_SCAN_LIMIT)
        .arg(&worker_config.unique_prefix)
        .arg(redis_running_lock_ttl_ms(
            worker_config.visibility_timeout_ms,
        ))
        .arg(queue_keys.len());
    for queue_key in queue_keys {
        cmd.arg(queue_key);
    }
    cmd.arg(REDIS_DEFERRED_SCORE_BASE.saturating_add(now_ms))
        .arg(deferred_names_json(deferred))
        .arg(REDIS_DEFER_SCAN_LIMIT);
    let response: Option<(String, String)> = cmd.query_async(connection).await?;

    let Some((id, body)) = response else {
        return Ok(None);
    };

    match serde_json::from_str::<RedisJobRecord>(&body) {
        Ok(record) => Ok(Some(record)),
        Err(error) => {
            tracing::warn!(job_id = %id, error = %error, "invalid durable job record");
            let malformed_id = id.clone();
            // The Lua side may have already taken a concurrency slot for this
            // record (cjson decoded it even though serde did not); read the
            // raw fields back to settle the counter and unique lock.
            settle_malformed_redis_claim(connection, worker_config, &body).await;
            let malformed = serde_json::json!({
                "id": id,
                "error": error.to_string(),
                "raw_payload": body,
            });
            push_json_list_item(connection, &worker_config.dead_key, &malformed).await;
            let _ = redis::cmd("ZREM")
                .arg(&worker_config.processing_key)
                .arg(malformed_id)
                .query_async::<usize>(connection)
                .await;
            Ok(None)
        }
    }
}

/// Settle the concurrency counter and unique lock for a record that the claim
/// script decoded (and therefore claimed a slot for) but serde rejected.
#[cfg(feature = "redis")]
pub(super) async fn settle_malformed_redis_claim(
    connection: &mut redis::aio::ConnectionManager,
    worker_config: &RedisWorkerConfig,
    body: &str,
) {
    let Ok(raw) = serde_json::from_str::<Value>(body) else {
        return;
    };
    let Some(name) = raw.get("name").and_then(Value::as_str) else {
        return;
    };
    if raw.get("concurrency_limit").is_some_and(Value::is_u64) {
        let scope = raw
            .get("concurrency_key")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let counter = redis_concurrency_counter_key(
            &worker_config.concurrency_prefix,
            name,
            scope.as_deref(),
        );
        let _ = redis::cmd("EVAL")
            .arg(REDIS_COUNTER_DECREMENT_SCRIPT)
            .arg(1)
            .arg(counter)
            .query_async::<i64>(connection)
            .await;
    }
    if let (Some(unique_key), Some(id)) = (
        raw.get("unique_key").and_then(Value::as_str),
        raw.get("id").and_then(Value::as_str),
    ) && raw.get("unique_window").and_then(Value::as_str) != Some("ttl")
    {
        let lock = redis_unique_lock_key(&worker_config.unique_prefix, name, unique_key);
        let _ = redis::cmd("EVAL")
            .arg("if redis.call('GET', KEYS[1]) == ARGV[1] then return redis.call('DEL', KEYS[1]) end return 0")
            .arg(1)
            .arg(lock)
            .arg(id)
            .query_async::<i64>(connection)
            .await;
    }
}

/// Decrement a concurrency counter, deleting it at zero.
#[cfg(feature = "redis")]
pub(super) const REDIS_COUNTER_DECREMENT_SCRIPT: &str = r"
local current = tonumber(redis.call('GET', KEYS[1]) or '0')
if current <= 1 then
  redis.call('DEL', KEYS[1])
  return 0
end
redis.call('SET', KEYS[1], current - 1)
return current - 1
";

#[cfg(feature = "redis")]
pub(super) async fn record_enqueues_for_redis_ids(
    connection: &mut redis::aio::ConnectionManager,
    worker_config: &RedisWorkerConfig,
    state: &AppState,
    job_admin: &JobAdminMemoryBackend,
    ids: &[String],
) -> Result<(), redis::RedisError> {
    if ids.is_empty() {
        return Ok(());
    }

    let keys: Vec<String> = ids
        .iter()
        .map(|id| redis_record_key(&worker_config.record_prefix, id))
        .collect();
    let bodies: Vec<Option<String>> = redis::cmd("MGET")
        .arg(&keys)
        .query_async(connection)
        .await?;

    for body in bodies.into_iter().flatten() {
        if let Ok(mut record) = serde_json::from_str::<RedisJobRecord>(&body) {
            record.enqueued_at_ms = Some(now_unix_ms(worker_config.clock.as_ref()));
            record.started_at_ms = None;
            record.finished_at_ms = None;
            clear_redis_claim(&mut record);
            if let Ok(encoded) = encode_redis_record(&record) {
                let key = redis_record_key(&worker_config.record_prefix, &record.id);
                let _ = redis::cmd("SET")
                    .arg(key)
                    .arg(encoded)
                    .query_async::<()>(&mut *connection)
                    .await;
            }
            // Skip record_enqueue for initially-delayed jobs: they were already
            // counted at enqueue time (queued += 1). Only retries and stale
            // claim recoveries (prior status != Scheduled) need a fresh count.
            let was_scheduled = job_admin.record_requeued(&record.id, record.attempt);
            if !was_scheduled {
                state.job_registry.record_enqueue(&record.name);
            }
        }
    }

    Ok(())
}

#[cfg(feature = "redis")]
pub(super) async fn promote_due_redis_retries(
    connection: &mut redis::aio::ConnectionManager,
    worker_config: &RedisWorkerConfig,
    state: &AppState,
    job_admin: &JobAdminMemoryBackend,
) -> Result<(), redis::RedisError> {
    // Route each promoted job back onto its own named queue list. `ARGV[3]` is
    // the base key prefix and `KEYS[2]` the record-key prefix; the queue is read
    // from the stored record (defaulting to `default`).
    const PROMOTE_SCRIPT: &str = r"
local ids = redis.call('ZRANGEBYSCORE', KEYS[1], '-inf', ARGV[1], 'LIMIT', 0, ARGV[2])
local promoted = {}
local key_prefix = ARGV[3]
for _, id in ipairs(ids) do
  if redis.call('ZREM', KEYS[1], id) == 1 then
    local queue = 'default'
    local body = redis.call('GET', KEYS[2] .. id)
    if body then
      local ok, record = pcall(cjson.decode, body)
      if ok and record['queue'] and record['queue'] ~= cjson.null then
        queue = record['queue']
      end
    end
    local qkey
    if queue == 'default' then
      qkey = key_prefix .. ':queue'
    else
      qkey = key_prefix .. ':queue:' .. queue
    end
    redis.call('LPUSH', qkey, id)
    table.insert(promoted, id)
  end
end
return promoted
";

    let promoted: Vec<String> = redis::cmd("EVAL")
        .arg(PROMOTE_SCRIPT)
        .arg(2)
        .arg(&worker_config.delayed_key)
        .arg(&worker_config.record_prefix)
        .arg(now_unix_ms(worker_config.clock.as_ref()))
        .arg(64_usize)
        .arg(&worker_config.key_prefix)
        .query_async(connection)
        .await?;

    record_enqueues_for_redis_ids(connection, worker_config, state, job_admin, &promoted).await?;
    Ok(())
}

/// Move parked (concurrency-blocked) jobs whose retry time arrived back into
/// the queue. Unlike retry promotion this records no bookkeeping: a parked
/// job never stopped being enqueued from the dashboard's point of view.
#[cfg(feature = "redis")]
pub(super) async fn promote_due_blocked_redis_jobs(
    connection: &mut redis::aio::ConnectionManager,
    worker_config: &RedisWorkerConfig,
) -> Result<(), redis::RedisError> {
    let now = now_unix_ms(worker_config.clock.as_ref()).to_string();
    promote_blocked_redis_range(connection, worker_config, "-inf", &now).await
}

/// Move the jobs that wait for the cost signal back into their queues (issue
/// #1720). Call it while the signal is low.
#[cfg(feature = "redis")]
pub(super) async fn promote_deferred_redis_jobs(
    connection: &mut redis::aio::ConnectionManager,
    worker_config: &RedisWorkerConfig,
) -> Result<(), redis::RedisError> {
    let base = REDIS_DEFERRED_SCORE_BASE.to_string();
    promote_blocked_redis_range(connection, worker_config, &base, "+inf").await
}

/// Move up to 64 blocked jobs with a score in `[min, max]` back into their
/// queues.
#[cfg(feature = "redis")]
pub(super) async fn promote_blocked_redis_range(
    connection: &mut redis::aio::ConnectionManager,
    worker_config: &RedisWorkerConfig,
    min: &str,
    max: &str,
) -> Result<(), redis::RedisError> {
    const PROMOTE_BLOCKED_SCRIPT: &str = r"
local ids = redis.call('ZRANGEBYSCORE', KEYS[1], ARGV[4], ARGV[1], 'LIMIT', 0, ARGV[2])
local key_prefix = ARGV[3]
for _, id in ipairs(ids) do
  if redis.call('ZREM', KEYS[1], id) == 1 then
    local queue = 'default'
    local body = redis.call('GET', KEYS[2] .. id)
    if body then
      local ok, record = pcall(cjson.decode, body)
      if ok and record['queue'] and record['queue'] ~= cjson.null then
        queue = record['queue']
      end
    end
    local qkey
    if queue == 'default' then
      qkey = key_prefix .. ':queue'
    else
      qkey = key_prefix .. ':queue:' .. queue
    end
    redis.call('LPUSH', qkey, id)
  end
end
return #ids
";
    let _promoted: i64 = redis::cmd("EVAL")
        .arg(PROMOTE_BLOCKED_SCRIPT)
        .arg(2)
        .arg(&worker_config.blocked_key)
        .arg(&worker_config.record_prefix)
        .arg(max)
        .arg(64_usize)
        .arg(&worker_config.key_prefix)
        .arg(min)
        .query_async(connection)
        .await?;
    Ok(())
}

/// Publish per-name blocked-on-concurrency gauges from the blocked zset.
/// Jobs parked for the cost signal are not counted.
#[cfg(feature = "redis")]
pub(super) async fn update_redis_blocked_gauges(
    connection: &mut redis::aio::ConnectionManager,
    worker_config: &RedisWorkerConfig,
    state: &AppState,
) -> Result<(), redis::RedisError> {
    // Jobs parked for the cost signal sit above the concurrency band.
    let ids: Vec<String> = redis::cmd("ZRANGEBYSCORE")
        .arg(&worker_config.blocked_key)
        .arg("-inf")
        .arg(format!("({REDIS_DEFERRED_SCORE_BASE}"))
        .arg("LIMIT")
        .arg(0)
        .arg(1024)
        .query_async(connection)
        .await?;
    let mut counts: HashMap<String, u64> = HashMap::new();
    if !ids.is_empty() {
        let keys: Vec<String> = ids
            .iter()
            .map(|id| redis_record_key(&worker_config.record_prefix, id))
            .collect();
        let bodies: Vec<Option<String>> =
            redis::cmd("MGET").arg(keys).query_async(connection).await?;
        for body in bodies.into_iter().flatten() {
            if let Ok(record) = serde_json::from_str::<RedisJobRecord>(&body) {
                let slot = counts.entry(record.name).or_insert(0);
                *slot = slot.saturating_add(1);
            }
        }
    }
    state.job_registry.set_concurrency_blocked_counts(&counts);
    Ok(())
}

/// Cadence for the durable Redis queue-depth/`queued` gauge survey (issue
/// #1752). Slower than the 1s blocked survey because it scans every queue list
/// (LLEN + a bounded LRANGE/MGET tally) plus the due-delayed ZSET; the interval
/// doubles as the actuator gauge cache TTL.
#[cfg(feature = "redis")]
pub(super) const REDIS_QUEUE_DEPTH_SURVEY_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(2);

/// Maximum records sampled per queue when tallying the per-job-type `queued`
/// gauge, matching the blocked survey's bounded `MGET` approach so the survey
/// stays cheap on deep queues. Per-queue `depth` still comes from the exact
/// `LLEN`, so only the per-name tally is bounded for queue lists.
///
/// This same value doubles as the **page size** (not a hard cap) for the
/// due-delayed ZSET scan: that scan pages through the entire ready backlog one
/// `REDIS_QUEUE_DEPTH_SAMPLE`-sized window at a time so per-queue depth,
/// per-name, and oldest-age stay exact across a large delayed/retry burst,
/// while per-page memory stays bounded to a single page.
#[cfg(feature = "redis")]
pub(super) const REDIS_QUEUE_DEPTH_SAMPLE: isize = 1024;

/// Safety bound on the total number of due-delayed entries scanned in a single
/// queue-depth survey. The due scan pages through the ready backlog exactly
/// (see [`REDIS_QUEUE_DEPTH_SAMPLE`]); this cap (64 pages) keeps a pathological
/// burst from turning that scan into an unbounded hammer on Redis. If the scan
/// reaches this cap with a full final page (more may remain), it stops and logs
/// a single `warn!` so the reported depth is never silently truncated.
#[cfg(feature = "redis")]
pub(super) const REDIS_QUEUE_DEPTH_DUE_SCAN_CAP: usize = 65_536;

/// Fold a page of due-delayed records into the running per-queue depth/oldest
/// and per-name tallies. Pure and I/O-free (the async survey does the Redis
/// `ZRANGEBYSCORE`/`MGET`/JSON parse and feeds parsed rows here), so the
/// multi-page counting can be unit-tested directly.
///
/// Each record is `(queue, name, ready_at_ms)`; `ready_at_ms` is the ZSET score
/// (ready-at time) already clamped to `u64`, or `None` when unavailable.
#[cfg(feature = "redis")]
pub(super) fn fold_due_delayed_records(
    records: impl IntoIterator<Item = (String, String, Option<u64>)>,
    per_queue: &mut HashMap<String, (u64, Option<u64>)>,
    per_name: &mut HashMap<String, u64>,
) {
    for (queue, name, ready_at) in records {
        let name_slot = per_name.entry(name).or_insert(0);
        *name_slot = name_slot.saturating_add(1);
        let entry = per_queue.entry(queue).or_insert((0, None));
        entry.0 = entry.0.saturating_add(1);
        if let Some(ts) = ready_at {
            entry.1 = Some(entry.1.map_or(ts, |cur| cur.min(ts)));
        }
    }
}

/// Survey the durable Redis store for both actuator gauge families (issue
/// #1752): per-queue ready `depth` + oldest-waiting age, and per-job-type
/// `queued` depth. Mirrors [`update_redis_blocked_gauges`]'s MGET-and-tally
/// approach so the `jobs`/`queues` gauges are backend-derived and authoritative
/// on every replica — including enqueue-only web replicas that never pop.
///
/// Per-queue `depth` is the exact `LLEN` of each queue list plus any due
/// (ready-at `<= now`) entries still parked in the delayed ZSET, plus the jobs
/// parked for the cost signal (issue #1720); oldest-waiting
/// age comes from the tail record's enqueue time (enqueue `LPUSH`es to the head
/// and claim `RPOP`s from the tail, so the tail is the next job to run) and/or
/// the min due-delayed score. The per-name `queued` tally reads a bounded sample
/// of records per queue.
#[cfg(feature = "redis")]
pub(super) async fn update_redis_queue_depth_gauges(
    connection: &mut redis::aio::ConnectionManager,
    key_prefix: &str,
    queue_names: &[String],
    delayed_key: &str,
    record_prefix: &str,
    state: &AppState,
) -> Result<(), redis::RedisError> {
    let now = now_unix_ms(state.clock());
    let mut per_queue: HashMap<String, (u64, Option<u64>)> = HashMap::new();
    let mut per_name: HashMap<String, u64> = HashMap::new();

    for queue in queue_names {
        let list_key = redis_queue_key(key_prefix, queue);
        let len: u64 = redis::cmd("LLEN")
            .arg(&list_key)
            .query_async(connection)
            .await?;
        let mut oldest_ready_at: Option<u64> = None;
        if len > 0 {
            // The oldest still-waiting job is at the tail (LPUSH head / RPOP
            // tail), so its enqueue time is the queue's oldest-waiting age.
            let oldest_id: Option<String> = redis::cmd("LINDEX")
                .arg(&list_key)
                .arg(-1)
                .query_async(connection)
                .await?;
            if let Some(id) = oldest_id {
                let body: Option<String> = redis::cmd("GET")
                    .arg(redis_record_key(record_prefix, &id))
                    .query_async(connection)
                    .await?;
                if let Some(record) = body
                    .as_deref()
                    .and_then(|b| serde_json::from_str::<RedisJobRecord>(b).ok())
                {
                    oldest_ready_at = record.enqueued_at_ms;
                }
            }
            // Bounded per-name tally from the head of the list (consistent with
            // the blocked survey's sampling).
            let ids: Vec<String> = redis::cmd("LRANGE")
                .arg(&list_key)
                .arg(0)
                .arg(REDIS_QUEUE_DEPTH_SAMPLE - 1)
                .query_async(connection)
                .await?;
            if !ids.is_empty() {
                let keys: Vec<String> = ids
                    .iter()
                    .map(|id| redis_record_key(record_prefix, id))
                    .collect();
                let bodies: Vec<Option<String>> =
                    redis::cmd("MGET").arg(keys).query_async(connection).await?;
                for body in bodies.into_iter().flatten() {
                    if let Ok(record) = serde_json::from_str::<RedisJobRecord>(&body) {
                        let slot = per_name.entry(record.name).or_insert(0);
                        *slot = slot.saturating_add(1);
                    }
                }
            }
        }
        let entry = per_queue.entry(queue.clone()).or_insert((0, None));
        entry.0 = entry.0.saturating_add(len);
        if let Some(ts) = oldest_ready_at {
            entry.1 = Some(entry.1.map_or(ts, |cur| cur.min(ts)));
        }
    }

    // Due-delayed entries (scheduled/retry jobs whose ready-at has arrived but
    // that a worker has not yet promoted to a queue list) are ready backlog too.
    survey_due_delayed_gauges(
        connection,
        delayed_key,
        record_prefix,
        now,
        &mut per_queue,
        &mut per_name,
    )
    .await?;

    // Jobs parked for the cost signal (issue #1720) are still enqueued.
    let blocked_key = format!("{key_prefix}:blocked");
    survey_cost_parked_gauges(
        connection,
        &blocked_key,
        record_prefix,
        &mut per_queue,
        &mut per_name,
    )
    .await?;

    state.job_registry.set_queue_depth_gauges(&per_queue);
    state.job_registry.set_queued_counts(&per_name);
    Ok(())
}

/// Fold the jobs parked for the cost signal (the blocked zset band above
/// `REDIS_DEFERRED_SCORE_BASE`) into the per-queue and per-name tallies. Their
/// oldest age is their enqueue time. The scan stops at
/// `REDIS_QUEUE_DEPTH_DUE_SCAN_CAP` and logs a warning.
#[cfg(feature = "redis")]
pub(super) async fn survey_cost_parked_gauges(
    connection: &mut redis::aio::ConnectionManager,
    blocked_key: &str,
    record_prefix: &str,
    per_queue: &mut HashMap<String, (u64, Option<u64>)>,
    per_name: &mut HashMap<String, u64>,
) -> Result<(), redis::RedisError> {
    let page_size = REDIS_QUEUE_DEPTH_SAMPLE.max(1).cast_unsigned();
    let mut offset: isize = 0;
    let mut scanned: usize = 0;
    loop {
        let ids: Vec<String> = redis::cmd("ZRANGEBYSCORE")
            .arg(blocked_key)
            .arg(REDIS_DEFERRED_SCORE_BASE)
            .arg("+inf")
            .arg("LIMIT")
            .arg(offset)
            .arg(REDIS_QUEUE_DEPTH_SAMPLE)
            .query_async(connection)
            .await?;
        let page_len = ids.len();
        if !ids.is_empty() {
            let keys: Vec<String> = ids
                .iter()
                .map(|id| redis_record_key(record_prefix, id))
                .collect();
            let bodies: Vec<Option<String>> =
                redis::cmd("MGET").arg(keys).query_async(connection).await?;
            let records = bodies.into_iter().flatten().filter_map(|body| {
                serde_json::from_str::<RedisJobRecord>(&body)
                    .ok()
                    .map(|record| (record.queue, record.name, record.enqueued_at_ms))
            });
            fold_due_delayed_records(records, per_queue, per_name);
        }
        scanned = scanned.saturating_add(page_len);
        if page_len < page_size {
            break;
        }
        // Full final page at the safety bound: stop, and say the depth can be
        // low, as the due-delayed scan does.
        if scanned >= REDIS_QUEUE_DEPTH_DUE_SCAN_CAP {
            tracing::warn!(
                scanned,
                cap = REDIS_QUEUE_DEPTH_DUE_SCAN_CAP,
                "cost-parked queue-depth scan truncated at cap; reported depth may under-count"
            );
            break;
        }
        offset = offset.saturating_add(REDIS_QUEUE_DEPTH_SAMPLE);
    }
    Ok(())
}

/// Fold the whole due-delayed (`score <= now`) ZSET backlog into the running
/// per-queue depth/oldest and per-name tallies.
///
/// Pages through the due range one `REDIS_QUEUE_DEPTH_SAMPLE`-sized window at a
/// time (rather than sampling only the first page) so per-queue depth, per-name,
/// and oldest-age are exact across a large delayed/retry backlog while per-page
/// memory stays bounded to a single page. `ZRANGEBYSCORE` returns ascending by
/// score, so the very first entry is the global minimum ready-at and the running
/// `.min()` in [`fold_due_delayed_records`] keeps oldest-age exact regardless of
/// paging. Total scanned entries are capped at `REDIS_QUEUE_DEPTH_DUE_SCAN_CAP`;
/// hitting the cap with a full final page emits a single `warn!` rather than
/// silently under-counting.
#[cfg(feature = "redis")]
pub(super) async fn survey_due_delayed_gauges(
    connection: &mut redis::aio::ConnectionManager,
    delayed_key: &str,
    record_prefix: &str,
    now: u64,
    per_queue: &mut HashMap<String, (u64, Option<u64>)>,
    per_name: &mut HashMap<String, u64>,
) -> Result<(), redis::RedisError> {
    let page_size = REDIS_QUEUE_DEPTH_SAMPLE.max(1).cast_unsigned();
    let mut offset: isize = 0;
    let mut scanned: usize = 0;
    loop {
        // Only entries scored `<= now` count; the score is the ready-at time.
        let due: Vec<(String, f64)> = redis::cmd("ZRANGEBYSCORE")
            .arg(delayed_key)
            .arg("-inf")
            .arg(now)
            .arg("WITHSCORES")
            .arg("LIMIT")
            .arg(offset)
            .arg(REDIS_QUEUE_DEPTH_SAMPLE)
            .query_async(connection)
            .await?;
        let page_len = due.len();
        if !due.is_empty() {
            let keys: Vec<String> = due
                .iter()
                .map(|(id, _)| redis_record_key(record_prefix, id))
                .collect();
            let bodies: Vec<Option<String>> =
                redis::cmd("MGET").arg(keys).query_async(connection).await?;
            let scores: HashMap<String, f64> = due.into_iter().collect();
            let records = bodies.into_iter().flatten().filter_map(|body| {
                serde_json::from_str::<RedisJobRecord>(&body)
                    .ok()
                    .map(|record| {
                        // ZSET scores are ready-at in ms; clamp the f64 to u64.
                        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        let ready_at = scores.get(&record.id).map(|s| s.max(0.0) as u64);
                        (record.queue, record.name, ready_at)
                    })
            });
            fold_due_delayed_records(records, per_queue, per_name);
        }
        scanned = scanned.saturating_add(page_len);
        if page_len < page_size {
            break;
        }
        // Full final page at the safety bound: stop, but disclose the possible
        // under-count rather than silently truncating.
        if scanned >= REDIS_QUEUE_DEPTH_DUE_SCAN_CAP {
            tracing::warn!(
                scanned,
                cap = REDIS_QUEUE_DEPTH_DUE_SCAN_CAP,
                "due-delayed queue-depth scan truncated at cap; reported ready depth may under-count"
            );
            break;
        }
        offset = offset.saturating_add(REDIS_QUEUE_DEPTH_SAMPLE);
    }
    Ok(())
}

/// Read-only survey loop that refreshes the actuator queue-depth/`queued`
/// gauges from Redis on a fixed interval (issue #1752).
///
/// Spawned on **every** role — including enqueue-only web replicas that run no
/// worker loop — so the `/actuator/jobs` gauges reflect the shared durable
/// backlog rather than a web replica's ever-growing local enqueue marks. The
/// survey interval doubles as the gauge cache TTL.
#[cfg(feature = "redis")]
pub(super) fn spawn_redis_queue_depth_survey(
    client: &redis::Client,
    state: AppState,
    shutdown: tokio_util::sync::CancellationToken,
    key_prefix: String,
    queue_names: Vec<String>,
    delayed_key: String,
    record_prefix: String,
) -> Result<(), AutumnError> {
    let mut connection =
        new_redis_connection_manager(client, "jobs redis queue-depth survey connection manager")?;
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(REDIS_QUEUE_DEPTH_SURVEY_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = interval.tick() => {
                    if let Err(error) = update_redis_queue_depth_gauges(
                        &mut connection,
                        &key_prefix,
                        &queue_names,
                        &delayed_key,
                        &record_prefix,
                        &state,
                    )
                    .await
                    {
                        tracing::warn!(error = %error, "redis queue-depth survey failed");
                    }
                }
                () = shutdown.cancelled() => break,
            }
        }
    });
    Ok(())
}

#[cfg(feature = "redis")]
pub(super) fn expected_claim_args(record: &RedisJobRecord) -> Option<(&str, u64)> {
    Some((record.claimed_by.as_deref()?, record.claimed_at_ms?))
}

#[cfg(feature = "redis")]
pub(super) const CLAIMED_REDIS_TRANSITION_SCRIPT: &str = r"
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
  return {0, 0}
end
local ok, record = pcall(cjson.decode, body)
if not ok then
  return {0, 0}
end
if record['claimed_by'] ~= ARGV[2] then
  return {0, 0}
end
if record['claimed_at_ms'] ~= tonumber(ARGV[3]) then
  return {0, 0}
end
redis.call('ZREM', KEYS[1], ARGV[1])
if ARGV[9] == '1' then
  local slots = tonumber(redis.call('GET', KEYS[8]) or '0')
  if slots <= 1 then
    redis.call('DEL', KEYS[8])
  else
    redis.call('SET', KEYS[8], slots - 1)
  end
end
if ARGV[8] == '1' and redis.call('GET', KEYS[7]) == ARGV[1] then
  redis.call('DEL', KEYS[7])
end
if ARGV[4] == 'success' then
  redis.call('LPUSH', KEYS[5], ARGV[5])
  redis.call('LTRIM', KEYS[5], 0, tonumber(ARGV[7]) - 1)
  redis.call('DEL', key)
elseif ARGV[4] == 'retry' then
  if ARGV[10] == 'pending' then
    if not redis.call('SET', KEYS[7], ARGV[1], 'NX', 'PX', tonumber(ARGV[11])) then
      redis.call('DEL', key)
      return {2, 0}
    end
  end
  redis.call('SET', key, ARGV[5])
  redis.call('ZADD', KEYS[3], ARGV[6], ARGV[1])
  if ARGV[10] == 'running' then
    redis.call('PEXPIRE', KEYS[7], tonumber(ARGV[11]))
  end
elseif ARGV[4] == 'dead' then
  redis.call('LPUSH', KEYS[4], ARGV[5])
  redis.call('SET', KEYS[6] .. ARGV[1], ARGV[5])
  trimmed = trim_dead_history(KEYS[4], KEYS[6], tonumber(ARGV[12]), tonumber(ARGV[13]))
  redis.call('DEL', key)
else
  return {0, 0}
end
return {1, trimmed}
";

/// Result of a claim-checked Redis transition script.
#[cfg(feature = "redis")]
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct RedisTransitionOutcome {
    /// Script status: `0` no-op, `1` applied, `2` retry dropped for a duplicate.
    pub(super) status: i64,
    /// Dead letters the script removed to obey the dead-letter limit.
    pub(super) dead_letters_trimmed: u64,
}

#[cfg(feature = "redis")]
pub(super) async fn apply_claimed_redis_transition(
    connection: &mut redis::aio::ConnectionManager,
    worker_config: &RedisWorkerConfig,
    expected: &RedisJobRecord,
    mode: &str,
    encoded_record: Option<String>,
    due_at_ms: Option<u64>,
) -> Result<RedisTransitionOutcome, redis::RedisError> {
    let Some((claimed_by, claimed_at_ms)) = expected_claim_args(expected) else {
        return Ok(RedisTransitionOutcome::default());
    };

    // The concurrency slot frees on every settle (success, retry backoff,
    // dead-letter): the handler is no longer executing in any of them. The
    // unique lock is only released on terminal settles for non-TTL windows.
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
    let (status, dead_letters_trimmed): (i64, u64) = redis::cmd("EVAL")
        .arg(CLAIMED_REDIS_TRANSITION_SCRIPT)
        .arg(8)
        .arg(&worker_config.processing_key)
        .arg(&worker_config.record_prefix)
        .arg(&worker_config.delayed_key)
        .arg(&worker_config.dead_key)
        .arg(&worker_config.completed_key)
        .arg(&worker_config.dead_record_prefix)
        .arg(worker_config.unique_lock_key_for(expected))
        .arg(worker_config.concurrency_counter_key_for(expected))
        .arg(&expected.id)
        .arg(claimed_by)
        .arg(claimed_at_ms)
        .arg(mode)
        .arg(encoded_record.unwrap_or_default())
        .arg(due_at_ms.unwrap_or_default())
        .arg(DEFAULT_JOB_ADMIN_HISTORY_LIMIT)
        .arg(release_unique)
        .arg(decrement_slot)
        .arg(if mode == "retry" {
            redis_requeue_unique_action(expected)
        } else {
            ""
        })
        .arg(REDIS_UNIQUE_LOCK_TTL_BACKSTOP_MS)
        .arg(worker_config.dead_letter_limit)
        .arg(REDIS_DEAD_LETTER_TRIM_BATCH)
        .query_async(connection)
        .await?;

    Ok(RedisTransitionOutcome {
        status,
        dead_letters_trimmed,
    })
}
