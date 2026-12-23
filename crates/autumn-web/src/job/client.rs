//! `JobClient`: enqueue, cancel and dispatch to the configured backend.

use serde_json::Value;

use crate::time::Timestamp;
use crate::{AutumnError, AutumnResult};

#[cfg(feature = "postgres")]
use super::capsule::note_transactional_enqueue;
use super::capsule::{
    EnqueueSchedule, after_commit_seam, enqueue_tee_suppressed, fill_enqueue, replayed_enqueue,
    reserve_enqueue, reserve_enqueue_due,
};
use super::enqueue::{RelativeDelay, due_at_from, due_origin_for};
#[cfg(feature = "postgres")]
use super::execution::BatchEnqueueRow;
use super::execution::{
    AfterCommitDue, EnqueueOutcome, JobClient, QueuedJob, ResolvedJobConstraints,
};
#[cfg(feature = "telemetry-otlp")]
use super::handler::capture_job_trace_context;
use super::handler::run_enqueue_interceptor;
#[cfg(feature = "postgres")]
use super::info::JobUniquenessWindow;
#[cfg(feature = "postgres")]
use super::postgres::{pg_enqueue_job_at, pg_enqueue_on_conn_at, pg_insert_jobs_many};
use super::queues::normalize_queue_name;
#[cfg(feature = "sqlite")]
use super::sqlite;

impl JobClient {
    /// The instant a relative delay is measured from.
    ///
    /// A due instant is only meaningful against the clock that decides whether
    /// it has arrived, and the backends do not share one:
    ///
    /// * **local** filters `due_at` against `self.clock.now()`, and
    /// * **redis** scores its delayed set against `now_unix_ms(self.clock)`,
    ///
    /// so both must be stamped from the injected clock — that is what makes
    /// `Sim::advance` bring a delayed job due, and it is the bug the RED test
    /// `sim_delayed_enqueue` was written for.
    ///
    /// **Postgres does not.** Its claim query is `WHERE … run_at <= NOW()`,
    /// evaluated by the database on the database's wall clock, and `run_at` is
    /// a shared column every process claims against. Stamping it from a virtual
    /// clock puts it years off the timeline it is compared to: a clock behind
    /// the database makes the job claimable immediately, one ahead defers it
    /// indefinitely. So the durable path keeps measuring from real time —
    /// exactly as it did before the clock migration.
    ///
    /// Mirrors the backend precedence in `enqueue_with_outcome_due` /
    /// `enqueue_durable_inner`: local, then redis, then Postgres.
    ///
    /// **Every** decision about a due instant must come from this one
    /// function — both the stamping at each `enqueue_in`/`enqueue_at` entry
    /// point and the "is it actually in the future" filters in
    /// `enqueue_with_outcome_due` / `enqueue_on_conn_due`. A deadline is only
    /// in the future relative to the clock that produced it; stamping from
    /// one origin and filtering against another silently converts a delayed
    /// job into an immediate one.
    ///
    /// This function still governs *whether* a job is in the future and how
    /// the durable backends other than Postgres compare against it. On
    /// Postgres itself, a **relative** delay (`enqueue_in`) no longer binds
    /// the real-time instant this reads: `pg_due_from` carries the raw delay
    /// to the INSERT instead, and `run_at = clock_timestamp() + $delay *
    /// INTERVAL '1 millisecond'` computes the deadline on the database's own
    /// clock — removing the app-vs-database NTP skew this real-time read used
    /// to carry into `run_at`. An **absolute** instant (`enqueue_at`) still
    /// passes through unchanged: it is a real-world deadline the caller
    /// chose, not one measured from this read.
    pub(super) fn due_origin(&self) -> Timestamp {
        due_origin_for(self.durable_is_pg(), self.clock.as_ref())
    }

    /// The monotonic instant a relative delay's elapsed pre-INSERT wait
    /// should be measured from — real time for Postgres, [`Self::clock`]'s
    /// own (possibly virtual) monotonic reading otherwise.
    ///
    /// Mirrors [`Self::due_origin`] for the same reason: the elapsed time
    /// this instant measures is later subtracted against a real
    /// `crate::time::monotonic_now()` read taken inside `pg_insert_job`
    /// (`clock_timestamp()`'s monotonic twin — Postgres's own clock, not this
    /// app's). Capturing it from a virtual clock instead would compare two
    /// unrelated timelines: a `FixedClock`'s pinned monotonic reading never
    /// advances, so it would report zero elapsed time no matter how long a
    /// real wait actually took; a `TickingClock` stepped by a test would
    /// subtract time that never passed in Postgres at all.
    fn monotonic_origin(&self) -> crate::time::MonotonicInstant {
        if self.durable_is_pg() {
            crate::time::monotonic_now()
        } else {
            self.clock.monotonic()
        }
    }

    /// [`Self::monotonic_origin`] and [`Self::due_origin`], captured together
    /// for a relative-delay enqueue — in this order, which must not change.
    ///
    /// A relative delay's elapsed pre-INSERT wait is measured as
    /// `monotonic_now() - monotonic_origin` (see [`RelativeDelay`]), so any
    /// pause between capturing these two origins — the task descheduled, the
    /// VM itself paused (live migration, CPU steal) — only still counts
    /// against the delay if the monotonic origin is captured *before* the
    /// pause. Capturing [`Self::due_origin`] first instead would let that
    /// pause slip between the two reads uncounted by either: not shortening
    /// the remaining delay (the monotonic origin starts after the pause) and
    /// not stretching `due_at`/`now` either (`due_origin` runs after the
    /// pause too) — silently adding the pause's length on top of the
    /// requested delay instead of counting it as part of the wait.
    pub(super) fn relative_delay_origins(&self) -> (crate::time::MonotonicInstant, Timestamp) {
        let monotonic = self.monotonic_origin();
        let now = self.due_origin();
        (monotonic, now)
    }

    /// Whether a Postgres INSERT — rather than the local channel or the redis
    /// queue — is what will serve an enqueue on this client.
    ///
    /// Mirrors the branch order in `enqueue_with_outcome_due` (local first) and
    /// `enqueue_durable_inner` (redis, then `SQLite`, then Postgres). The durable
    /// `SQLite` backend deliberately answers `false`: it compares `run_at`
    /// against the app's own injected clock, never a database `NOW()`, so its
    /// due instants must come from that same clock. Split out so the
    /// decision and the clock read can each be tested on their own; reaching
    /// the Postgres arm through this method needs a live pool.
    const fn durable_is_pg(&self) -> bool {
        if self.local_sender.is_some() {
            return false;
        }
        #[cfg(feature = "redis")]
        if self.redis.is_some() {
            return false;
        }
        #[cfg(feature = "postgres")]
        {
            self.pg_pool.is_some()
        }
        #[cfg(not(feature = "postgres"))]
        {
            false
        }
    }

    /// Enqueue a job by name with a JSON payload.
    ///
    /// # Errors
    ///
    /// Returns an internal error when `name` does not match a registered job
    /// or enqueueing fails in the active backend.
    #[allow(clippy::too_many_lines)]
    pub async fn enqueue(&self, name: &str, payload: Value) -> AutumnResult<()> {
        crate::job_tracking::reject_reserved_envelope_marker(&payload)?;
        self.enqueue_with_outcome(name, payload).await.map(|_| ())
    }

    /// Enqueue a job that becomes runnable at `due_at` (or immediately when
    /// `due_at` is `None` or in the past). Backs [`enqueue_in`](crate::job::enqueue_in) / [`enqueue_at`](crate::job::enqueue_at).
    ///
    /// # Errors
    ///
    /// Returns an internal error when `name` does not match a registered job or
    /// enqueueing fails in the active backend.
    pub async fn enqueue_due(
        &self,
        name: &str,
        payload: Value,
        due_at: Option<Timestamp>,
    ) -> AutumnResult<()> {
        crate::job_tracking::reject_reserved_envelope_marker(&payload)?;
        self.enqueue_with_outcome_due(name, payload, due_at)
            .await
            .map(|_| ())
    }

    /// Enqueue like [`Self::enqueue`], reporting whether the job was stored
    /// or coalesced into an existing unique job. Used by operator paths that
    /// must distinguish "queued a retry" from "an equivalent job already
    /// exists".
    pub(crate) async fn enqueue_with_outcome(
        &self,
        name: &str,
        payload: Value,
    ) -> AutumnResult<EnqueueOutcome> {
        self.enqueue_with_outcome_due(name, payload, None).await
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) async fn enqueue_with_outcome_due(
        &self,
        name: &str,
        payload: Value,
        due_at: Option<Timestamp>,
    ) -> AutumnResult<EnqueueOutcome> {
        // One clock reading serves every downstream decision (filter, admin status, local
        // sleep), so near-due jobs are not misclassified, and the capsule's clock tape gets
        // one entry per enqueue. It is `due_origin`, not `self.clock.now()`: a deadline is
        // only "in the future" relative to the clock that stamped it, and the Postgres path
        // stamps from real time.
        let now = self.due_origin();
        let requested = due_at;
        // A past or absent due time runs immediately.
        let due_at = due_at.filter(|due| *due > now);

        // A past deadline is still compared as the deadline the caller gave, so a plain
        // `enqueue` cannot consume it. The free enqueue functions answer replays before the
        // client lookup, so a replay reaching here came through a held `JobClient` (durable
        // event dispatch, `enqueue_tracked`); the tape is never consumed twice.
        if let Some(answer) = replayed_enqueue(
            name,
            &payload,
            due_at
                .or(requested)
                .map_or(EnqueueSchedule::Immediate, EnqueueSchedule::At),
        ) {
            return answer.map(|()| EnqueueOutcome::Queued);
        }
        // Reserve before the backend call and fill after, so concurrent enqueues keep
        // initiation order and a backend rejection is recorded as the handler saw it.
        let slot = reserve_enqueue_due(&payload, requested);
        let result = self
            .enqueue_with_outcome_due_inner(name, payload, due_at, now, None)
            .await;
        fill_enqueue(slot, name, due_at, now, result.as_ref().err());
        result
    }

    /// [`Self::enqueue_with_outcome_due`] for a **relative** delay.
    ///
    /// Keeps the delay distinct from an absolute instant, all the way down to
    /// the Postgres INSERT, so that backend can compute `run_at` on its own
    /// clock (`NOW() + delay`) instead of binding a value this host's real
    /// clock produced — see [`Self::due_origin`] and [`PgDueAt`]. Backs
    /// `enqueue_in` and the after-commit `AfterCommitDue::After` arm.
    pub(crate) async fn enqueue_relative(
        &self,
        name: &str,
        payload: Value,
        delay: std::time::Duration,
    ) -> AutumnResult<EnqueueOutcome> {
        crate::job_tracking::reject_reserved_envelope_marker(&payload)?;
        // Both origins together, monotonic first (see `relative_delay_origins`), and before
        // the replay check and slot reservation: those can block, and that time must count
        // against `delay` when `pg_insert_job` subtracts elapsed time (see `RelativeDelay`).
        let (monotonic_origin, now) = self.relative_delay_origins();
        let due_at = Some(due_at_from(now, delay)).filter(|due| *due > now);
        let relative_delay = RelativeDelay::new(delay, monotonic_origin);
        if let Some(answer) = replayed_enqueue(
            name,
            &payload,
            due_at.map_or(EnqueueSchedule::Immediate, EnqueueSchedule::At),
        ) {
            return answer.map(|()| EnqueueOutcome::Queued);
        }
        let slot = reserve_enqueue(&payload);
        let result = self
            .enqueue_with_outcome_due_inner(name, payload, due_at, now, Some(relative_delay))
            .await;
        fill_enqueue(slot, name, due_at, now, result.as_ref().err());
        result
    }

    /// [`enqueue_with_outcome_due`](Self::enqueue_with_outcome_due), minus the
    /// failure-capsule seam.
    ///
    /// Takes the reference instant rather than reading the clock itself: the
    /// wrapper already read it, and a second read would land an extra entry on
    /// the capsule's clock tape that replay — which never reaches this method —
    /// could not consume. `relative_delay` is the original delay a relative
    /// caller (`enqueue_relative`) was given, kept distinct from `due_at` so
    /// only the Postgres arm — the one backend that cannot share the caller's
    /// clock — can measure it from the database's own `NOW()` instead.
    #[allow(clippy::too_many_lines)]
    async fn enqueue_with_outcome_due_inner(
        &self,
        name: &str,
        mut payload: Value,
        due_at: Option<Timestamp>,
        now: Timestamp,
        relative_delay: Option<RelativeDelay>,
    ) -> AutumnResult<EnqueueOutcome> {
        let Some(settings) = self.per_job_settings.get(name) else {
            return Err(AutumnError::internal_server_error(std::io::Error::other(
                format!("job '{name}' is not registered; add it to AppBuilder::jobs()"),
            )));
        };
        let job_max_attempts = if settings.max_attempts != 0 {
            settings.max_attempts
        } else {
            self.default_max_attempts
        };
        let job_backoff_ms = if settings.initial_backoff_ms != 0 {
            settings.initial_backoff_ms
        } else {
            self.default_initial_backoff_ms
        };
        let job_queue = normalize_queue_name(&settings.queue);
        let constraints = ResolvedJobConstraints::for_payload(settings, &payload);
        let id = self.entropy.uuid_v4().to_string();
        if self.durable_is_pg() {
            // Remembered by id so admin-cancel (`pg_cancel_enqueued`) removes exactly this
            // mark rather than guessing among co-queued marks on different timelines.
            let ready_at_ms = due_at.map(|due| u64::try_from(due.as_millisecond()).unwrap_or(0));
            self.registry.record_pg_enqueue(
                name,
                &id,
                ready_at_ms,
                crate::actuator::PgMarkTimeline::Real,
            );
        } else if let Some(due) = due_at {
            // Not claimable until its timer fires, so it must not count toward ready depth.
            let ready_at_ms = u64::try_from(due.as_millisecond()).unwrap_or(0);
            self.registry.record_enqueue_scheduled(name, ready_at_ms);
        } else {
            self.registry.record_enqueue(name);
        }
        self.job_admin.record_enqueue_due(
            id.clone(),
            name,
            &job_queue,
            payload.clone(),
            1,
            job_max_attempts,
            due_at,
            now,
        );

        let started = ::std::sync::Arc::new(::std::sync::atomic::AtomicBool::new(false));
        let started_clone = started.clone();
        let deduplicated = ::std::sync::Arc::new(::std::sync::atomic::AtomicBool::new(false));
        let deduplicated_clone = deduplicated.clone();

        let id_for_enqueue = id.clone();
        // Only an interceptor reads `payload` after this point, so without one
        // the backend takes it rather than a deep copy.
        let payload_clone = if self.interceptor.is_some() {
            payload.clone()
        } else {
            std::mem::take(&mut payload)
        };
        let actual_enqueue = async move {
            started_clone.store(true, ::std::sync::atomic::Ordering::SeqCst);
            let outcome = if let Some(sender) = &self.local_sender {
                if let (Some(unique_key), Some(window), Some(coordination)) = (
                    constraints.unique_key.as_deref(),
                    constraints.unique_window,
                    self.local_coordination.as_deref(),
                ) && !coordination.try_acquire_unique(name, unique_key, &id_for_enqueue, window)
                {
                    // Remove the mark from the category recorded above: scheduled iff delayed.
                    self.record_deduplicated_enqueue(name, &id_for_enqueue, due_at.is_some());
                    deduplicated_clone.store(true, ::std::sync::atomic::Ordering::SeqCst);
                    return Ok(());
                }
                #[cfg(feature = "telemetry-otlp")]
                let (traceparent, tracestate) = capture_job_trace_context();
                let queued = QueuedJob {
                    id: id_for_enqueue.clone(),
                    name: name.to_string(),
                    queue: job_queue.clone(),
                    payload: payload_clone,
                    attempt: 1,
                    max_attempts: job_max_attempts,
                    initial_backoff_ms: job_backoff_ms,
                    tenant: crate::cost::enqueuing_tenant(),
                    cost_waited: false,
                    #[cfg(feature = "telemetry-otlp")]
                    traceparent,
                    #[cfg(feature = "telemetry-otlp")]
                    tracestate,
                };
                let send_result = if let Some(due) = due_at {
                    // A detached timer delivers the job at its due time; the delay is lost
                    // if the process restarts first. Computed here, after any interceptor,
                    // so interceptor time is not added. `duration_since` is total for two
                    // `Timestamp` values; a past due time is negative and runs at once.
                    let delay = std::time::Duration::try_from(due.duration_since(self.clock.now()))
                        .unwrap_or(std::time::Duration::ZERO);
                    let sender = sender.clone();
                    let cancel_token = tokio_util::sync::CancellationToken::new();
                    let already_canceled = self
                        .job_admin
                        .register_delay_canceler(id_for_enqueue.clone(), cancel_token.clone());
                    if already_canceled {
                        // Canceled during an interceptor, before the token was registered;
                        // the admin record is already Canceled.
                        if let (Some(unique_key), Some(coord)) =
                            (&constraints.unique_key, self.local_coordination.as_deref())
                        {
                            coord.release_unique(name, unique_key, &id_for_enqueue);
                        }
                        self.registry.record_cancel_scheduled(name);
                        return Ok(());
                    }
                    let cancel_unique_key = constraints.unique_key.clone();
                    let cancel_coordination = self.local_coordination.clone();
                    let cancel_admin = self.job_admin.clone();
                    let cancel_registry = self.registry.clone();
                    let cancel_name = name.to_string();
                    let cancel_id = id_for_enqueue.clone();
                    tokio::spawn(async move {
                        tokio::select! {
                            biased;
                            () = cancel_token.cancelled() => {
                                // Release the unique lock now so a re-enqueue need not
                                // wait for the timer, and settle the gauge and admin
                                // record so /actuator shows no phantom queued work.
                                if let (Some(unique_key), Some(coord)) =
                                    (cancel_unique_key, cancel_coordination)
                                {
                                    coord.release_unique(&cancel_name, &unique_key, &cancel_id);
                                }
                                cancel_registry.record_cancel_scheduled(&cancel_name);
                                cancel_admin.record_cancelled(&cancel_id);
                            }
                            () = tokio::time::sleep(delay) => {
                                let _ = sender.send(queued).await;
                            }
                        }
                    });
                    Ok(())
                } else {
                    sender.send(queued).await.map_err(|e| {
                        AutumnError::internal_server_error(std::io::Error::other(format!(
                            "failed to enqueue job: {e}"
                        )))
                    })
                };
                if send_result.is_err()
                    && let (Some(unique_key), Some(coordination)) = (
                        constraints.unique_key.as_deref(),
                        self.local_coordination.as_deref(),
                    )
                {
                    coordination.release_unique(name, unique_key, &id_for_enqueue);
                }
                send_result.map(|()| EnqueueOutcome::Queued)
            } else {
                self.enqueue_durable(
                    id_for_enqueue.clone(),
                    name,
                    &job_queue,
                    payload_clone,
                    job_max_attempts,
                    job_backoff_ms,
                    due_at,
                    relative_delay,
                    &constraints,
                )
                .await
            };
            let result = match outcome {
                // `Skipped` is derived by the outer wrapper and never produced here.
                Ok(EnqueueOutcome::Queued | EnqueueOutcome::Skipped) => Ok(()),
                Ok(EnqueueOutcome::Deduplicated) => {
                    // Same category the enqueue recorded above: scheduled iff delayed.
                    self.record_deduplicated_enqueue(name, &id_for_enqueue, due_at.is_some());
                    deduplicated_clone.store(true, ::std::sync::atomic::Ordering::SeqCst);
                    return Ok(());
                }
                Err(error) => Err(error),
            };
            if result.is_err() {
                // Undo the enqueue mark recorded above, in the same category.
                if due_at.is_some() {
                    self.registry.record_cancel_scheduled(name);
                } else {
                    self.registry.record_cancel(name);
                }
                // The backend never inserted a row under this id; forget its
                // provisional exact-mark entry (see `record_deduplicated_enqueue`).
                self.registry.forget_pg_job_mark(&id_for_enqueue);
                self.job_admin.record_cancelled(&id_for_enqueue);
            }
            result
        };

        let res = if let Some(interceptor) = &self.interceptor {
            let interceptor = (*interceptor).clone();
            // Interceptors see the payload without the tracked envelope, as
            // `intercept_execute` does. The schema-version envelope (#1205) stays: the
            // test recorder unwraps it with `payload_version::split_version`.
            let (_, interceptor_payload) = crate::job_tracking::split_tracked_payload(&payload);
            run_enqueue_interceptor(
                interceptor,
                name,
                interceptor_payload,
                Box::pin(actual_enqueue),
            )
            .await
        } else {
            actual_enqueue.await
        };

        let started = started.load(::std::sync::atomic::Ordering::SeqCst);
        if !started {
            if due_at.is_some() {
                self.registry.record_cancel_scheduled(name);
            } else {
                self.registry.record_cancel(name);
            }
            // The interceptor skipped `next`, so no row was inserted under this id.
            self.registry.forget_pg_job_mark(&id);
            self.job_admin.record_cancelled(&id);
        }
        res.map(|()| {
            if deduplicated.load(::std::sync::atomic::Ordering::SeqCst) {
                EnqueueOutcome::Deduplicated
            } else if !started {
                EnqueueOutcome::Skipped
            } else {
                EnqueueOutcome::Queued
            }
        })
    }

    /// Enqueue many jobs with one name. Use as few round trips as the
    /// backend and job settings allow.
    ///
    /// Some cases fall back to one [`Self::enqueue_due`] call per item —
    /// the same as today's behavior. This happens when a registered
    /// [`crate::interceptor::JobInterceptor`] exists, the backend is not
    /// Postgres (local, redis, or `SQLite`), or the job uses a TTL
    /// uniqueness window (its key eviction needs its own round trip per
    /// key). Only the Postgres case, with no interceptor and no TTL
    /// window, batches every `INSERT` into one round trip. This is the
    /// case `dunning::rearm_pending_now` hits on each restart.
    ///
    /// Returns one result per item in `items`, in the same order. A
    /// coalesced duplicate counts as success, same as [`Self::enqueue_due`].
    /// On the sequential fallback path, one item's dedup or backend
    /// failure never affects the others — the same as calling
    /// [`Self::enqueue_due`] once per item.
    ///
    /// The batched path shares that guarantee only while its one `INSERT`
    /// statement succeeds: each row still dedupes on its own. If that one
    /// statement itself fails — a dropped connection, a row-specific data
    /// problem — every item in the batch fails together, since they are
    /// one SQL statement, not many. This method does not retry that
    /// failure on its own: whether the statement actually committed before
    /// the failure was seen cannot be told apart from the error alone, and
    /// a blind retry could insert every row a second time under a fresh
    /// id. A caller that needs every item attempted despite one bad row
    /// should call [`Self::enqueue_due`] once per item instead.
    ///
    /// If two items in the same batch share a unique key, only one of them
    /// gets stored on the batched path; the other is treated as a
    /// coalesced duplicate. Which one wins is not guaranteed to follow
    /// `items`' order the way calling [`Self::enqueue_due`] once per item,
    /// in order, would. Give this batch method distinct unique keys, one
    /// per item, when the caller's own uniqueness relies on order.
    pub async fn enqueue_many_due(
        &self,
        name: &str,
        items: Vec<(Value, Option<Timestamp>)>,
    ) -> Vec<AutumnResult<()>> {
        self.enqueue_many_with_outcome_due(name, items)
            .await
            .into_iter()
            .map(|result| result.map(|_| ()))
            .collect()
    }

    /// Same as [`Self::enqueue_many_due`], but reports each item's
    /// [`EnqueueOutcome`] instead of turning a coalesced duplicate into a
    /// plain success.
    pub(crate) async fn enqueue_many_with_outcome_due(
        &self,
        name: &str,
        items: Vec<(Value, Option<Timestamp>)>,
    ) -> Vec<AutumnResult<EnqueueOutcome>> {
        #[cfg(feature = "postgres")]
        if self.can_batch_enqueue(name) {
            return self.enqueue_many_pg(name, items).await;
        }
        let mut results = Vec::with_capacity(items.len());
        for (payload, due_at) in items {
            // Unlike the public `enqueue_due`, `enqueue_with_outcome_due` does not check this.
            if let Err(error) = crate::job_tracking::reject_reserved_envelope_marker(&payload) {
                results.push(Err(error));
                continue;
            }
            results.push(self.enqueue_with_outcome_due(name, payload, due_at).await);
        }
        results
    }

    /// Check if `name`'s settings and this client's backend allow the
    /// single-round-trip path in [`Self::enqueue_many_with_outcome_due`].
    ///
    /// `false` means the sequential fallback runs instead. That path stays
    /// exactly as it works today; nothing changes for it.
    #[cfg(feature = "postgres")]
    pub(super) fn can_batch_enqueue(&self, name: &str) -> bool {
        if self.interceptor.is_some() || !self.durable_is_pg() {
            return false;
        }
        let Some(settings) = self.per_job_settings.get(name) else {
            return false;
        };
        !matches!(
            settings.uniqueness.as_ref().map(|u| u.window),
            Some(JobUniquenessWindow::TtlMs(_))
        )
    }

    /// The batched Postgres path behind [`Self::can_batch_enqueue`].
    ///
    /// Does the same per-item bookkeeping as
    /// [`Self::enqueue_with_outcome_due_inner`] — capsule replay, registry
    /// and admin marks, capsule tape reservation — but does not write each
    /// row on its own. Instead, it collects every item that needs a row
    /// and writes them all in one [`pg_insert_jobs_many`] call.
    ///
    /// Each result carries its item's original index and the results are
    /// sorted by that index before return. This avoids writing into a
    /// pre-sized slot by index, which this module's panic-free gate does
    /// not allow.
    #[cfg(feature = "postgres")]
    #[allow(clippy::too_many_lines)]
    async fn enqueue_many_pg(
        &self,
        name: &str,
        items: Vec<(Value, Option<Timestamp>)>,
    ) -> Vec<AutumnResult<EnqueueOutcome>> {
        let Some(settings) = self.per_job_settings.get(name) else {
            // `can_batch_enqueue` already checked this; answer as the single-row path does
            // for an unregistered job rather than panic.
            return items
                .iter()
                .map(|_| {
                    Err(AutumnError::internal_server_error(std::io::Error::other(
                        format!("job '{name}' is not registered; add it to AppBuilder::jobs()"),
                    )))
                })
                .collect();
        };
        let job_max_attempts = if settings.max_attempts != 0 {
            settings.max_attempts
        } else {
            self.default_max_attempts
        };
        let job_backoff_ms = if settings.initial_backoff_ms != 0 {
            settings.initial_backoff_ms
        } else {
            self.default_initial_backoff_ms
        };
        let job_queue = normalize_queue_name(&settings.queue);
        let unique_window_tag = settings.uniqueness.as_ref().map(|u| u.window.tag());
        let concurrency_limit = settings
            .concurrency
            .as_ref()
            .map(|c| i32::try_from(c.limit).unwrap_or(i32::MAX));

        let mut resolved: Vec<(usize, AutumnResult<EnqueueOutcome>)> =
            Vec::with_capacity(items.len());
        let mut batch: Vec<BatchEnqueueRow> = Vec::with_capacity(items.len());

        for (result_index, (payload, due_at)) in items.into_iter().enumerate() {
            if let Err(error) = crate::job_tracking::reject_reserved_envelope_marker(&payload) {
                resolved.push((result_index, Err(error)));
                continue;
            }
            let now = self.due_origin();
            let requested = due_at;
            let due_at = due_at.filter(|due| *due > now);
            let schedule = due_at
                .or(requested)
                .map_or(EnqueueSchedule::Immediate, EnqueueSchedule::At);
            if let Some(answer) = replayed_enqueue(name, &payload, schedule) {
                resolved.push((result_index, answer.map(|()| EnqueueOutcome::Queued)));
                continue;
            }
            let slot = reserve_enqueue_due(&payload, requested);
            let id = self.entropy.uuid_v4().to_string();
            let constraints = ResolvedJobConstraints::for_payload(settings, &payload);

            // Every item here is Postgres-backed, so record the mark by id as the single-row
            // path does; admin-cancel then finds it exactly instead of by nearest match.
            let ready_at_ms = due_at.map(|due| u64::try_from(due.as_millisecond()).unwrap_or(0));
            self.registry.record_pg_enqueue(
                name,
                &id,
                ready_at_ms,
                crate::actuator::PgMarkTimeline::Real,
            );
            self.job_admin.record_enqueue_due(
                id.clone(),
                name,
                &job_queue,
                payload.clone(),
                1,
                job_max_attempts,
                due_at,
                now,
            );

            let payload_json = match serde_json::to_string(&payload) {
                Ok(json) => json,
                Err(error) => {
                    if due_at.is_some() {
                        self.registry.record_cancel_scheduled(name);
                    } else {
                        self.registry.record_cancel(name);
                    }
                    self.registry.forget_pg_job_mark(&id);
                    self.job_admin.record_cancelled(&id);
                    let autumn_error = AutumnError::internal_server_error_msg(format!(
                        "serialize job payload: {error}"
                    ));
                    fill_enqueue(slot, name, due_at, now, Some(&autumn_error));
                    resolved.push((result_index, Err(autumn_error)));
                    continue;
                }
            };

            #[cfg(feature = "telemetry-otlp")]
            let (traceparent, tracestate) = capture_job_trace_context();

            batch.push(BatchEnqueueRow {
                result_index,
                id,
                payload_json,
                due_at,
                unique_key: constraints.unique_key,
                concurrency_key: if constraints.concurrency_limit.is_some() {
                    constraints.concurrency_scope
                } else {
                    None
                },
                slot,
                now,
                #[cfg(feature = "telemetry-otlp")]
                traceparent,
                #[cfg(feature = "telemetry-otlp")]
                tracestate,
            });
        }

        if !batch.is_empty() {
            match self.pg_pool.as_ref() {
                None => {
                    // `can_batch_enqueue` already checked this. Fail every staged row as a
                    // backend failure rather than panic.
                    for row in batch {
                        if row.due_at.is_some() {
                            self.registry.record_cancel_scheduled(name);
                        } else {
                            self.registry.record_cancel(name);
                        }
                        self.registry.forget_pg_job_mark(&row.id);
                        self.job_admin.record_cancelled(&row.id);
                        let row_error = AutumnError::service_unavailable_msg(
                            "job queue's Postgres pool is not active",
                        );
                        fill_enqueue(row.slot, name, row.due_at, row.now, Some(&row_error));
                        resolved.push((row.result_index, Err(row_error)));
                    }
                }
                Some(pool) => {
                    // The same "job_queue" breaker as `enqueue_durable`: an outage fails the
                    // batch fast, and this call's result feeds the shared health signal.
                    let breaker = self.job_queue_breaker();
                    match breaker.admit() {
                        Err(_) => {
                            for row in batch {
                                if row.due_at.is_some() {
                                    self.registry.record_cancel_scheduled(name);
                                } else {
                                    self.registry.record_cancel(name);
                                }
                                self.registry.forget_pg_job_mark(&row.id);
                                self.job_admin.record_cancelled(&row.id);
                                let row_error = AutumnError::service_unavailable(
                                    std::io::Error::other("job queue circuit breaker is open"),
                                );
                                fill_enqueue(row.slot, name, row.due_at, row.now, Some(&row_error));
                                resolved.push((row.result_index, Err(row_error)));
                            }
                        }
                        Ok(guard) => {
                            let insert_result = pg_insert_jobs_many(
                                pool,
                                name,
                                &job_queue,
                                job_max_attempts,
                                job_backoff_ms,
                                unique_window_tag,
                                concurrency_limit,
                                &batch,
                            )
                            .await;
                            settle_queue_breaker(guard, &insert_result);
                            match insert_result {
                                Ok(inserted_ids) => {
                                    let inserted: std::collections::HashSet<&str> =
                                        inserted_ids.iter().map(String::as_str).collect();
                                    for row in batch {
                                        let outcome = if inserted.contains(row.id.as_str()) {
                                            EnqueueOutcome::Queued
                                        } else {
                                            self.record_deduplicated_enqueue(
                                                name,
                                                &row.id,
                                                row.due_at.is_some(),
                                            );
                                            EnqueueOutcome::Deduplicated
                                        };
                                        fill_enqueue(row.slot, name, row.due_at, row.now, None);
                                        resolved.push((row.result_index, Ok(outcome)));
                                    }
                                }
                                Err(error) => {
                                    let message = error.to_string();
                                    for row in batch {
                                        if row.due_at.is_some() {
                                            self.registry.record_cancel_scheduled(name);
                                        } else {
                                            self.registry.record_cancel(name);
                                        }
                                        self.registry.forget_pg_job_mark(&row.id);
                                        self.job_admin.record_cancelled(&row.id);
                                        let row_error =
                                            AutumnError::internal_server_error_msg(message.clone());
                                        fill_enqueue(
                                            row.slot,
                                            name,
                                            row.due_at,
                                            row.now,
                                            Some(&row_error),
                                        );
                                        resolved.push((row.result_index, Err(row_error)));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        resolved.sort_by_key(|(index, _)| *index);
        resolved.into_iter().map(|(_, result)| result).collect()
    }

    /// Enqueue a job that fires **only after the surrounding transaction commits**.
    ///
    /// When called inside a [`Db::tx`](crate::db::Db::tx) block, the enqueue is
    /// deferred until the transaction commits successfully. If the transaction
    /// rolls back, the job is never enqueued.
    ///
    /// The deferred enqueue callback runs in-process after commit. Use
    /// [`enqueue_in_tx`](crate::job::enqueue_in_tx) / `enqueue_on_conn` with the
    /// Postgres backend when the job row itself must be committed atomically
    /// with the domain write.
    ///
    /// When called **outside** any active transaction, the job is enqueued
    /// immediately (equivalent to [`enqueue`](Self::enqueue)) and a `debug`-level
    /// log entry is emitted to make the no-op deferral visible.
    ///
    /// # Errors
    ///
    /// Returns an error if `payload` cannot be serialized to JSON, or if the
    /// underlying enqueue fails (backend error, unregistered job name, etc.).
    ///
    /// # Panics
    ///
    /// Panics if the internal after-commit registry mutex is poisoned (only
    /// possible if a previous thread holding the lock panicked, which should
    /// not occur in normal operation).
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// db.tx(move |conn| scoped_boxed(async move {
    ///     let user = repo.create(new_user, conn).await?;
    ///     job_client
    ///         .enqueue_after_commit("welcome_email", WelcomeArgs { user_id: user.id })
    ///         .await?;
    ///     Ok(user)
    /// })).await?;
    /// ```
    pub async fn enqueue_after_commit(
        &self,
        name: &str,
        payload: impl serde::Serialize,
    ) -> AutumnResult<()> {
        self.enqueue_after_commit_due(name, payload, None).await
    }

    /// Delayed variant of [`Self::enqueue_after_commit`]: after the transaction
    /// commits, the job is enqueued to become runnable at `due_at`. When
    /// `due_at` is `None` or in the past this is exactly `enqueue_after_commit`.
    ///
    /// # Errors
    ///
    /// Returns an error if `payload` cannot be serialized to JSON, or if the
    /// underlying enqueue fails (backend error, unregistered job name, etc.).
    ///
    /// # Panics
    ///
    /// Panics if the internal after-commit registry mutex is poisoned.
    pub async fn enqueue_after_commit_due(
        &self,
        name: &str,
        payload: impl serde::Serialize,
        due_at: Option<Timestamp>,
    ) -> AutumnResult<()> {
        self.enqueue_after_commit_inner(name, payload, AfterCommitDue::At(due_at))
            .await
    }

    /// Like [`Self::enqueue_after_commit_due`] but accepts a relative delay that
    /// is resolved to an absolute instant **at commit time**, not at call time.
    ///
    /// This preserves "delay from commit" semantics: even if the surrounding
    /// transaction takes longer than `delay`, the due time is always measured
    /// from when the transaction actually commits.
    pub(crate) async fn enqueue_after_commit_delay(
        &self,
        name: &str,
        payload: impl serde::Serialize,
        delay: std::time::Duration,
    ) -> AutumnResult<()> {
        self.enqueue_after_commit_inner(name, payload, AfterCommitDue::After(delay))
            .await
    }

    async fn enqueue_after_commit_inner(
        &self,
        name: &str,
        payload: impl serde::Serialize,
        due: AfterCommitDue,
    ) -> AutumnResult<()> {
        let payload = serde_json::to_value(payload).map_err(|e| {
            AutumnError::internal_server_error(std::io::Error::other(format!(
                "enqueue_after_commit: failed to serialize payload for job '{name}': {e}"
            )))
        })?;
        // A free `*_after_commit` function owns the seam already; a held
        // client (the event bus's durable dispatch) is on the seam here.
        let recorded = payload.clone();
        let register = Box::pin(self.register_after_commit(name, payload, due));
        if enqueue_tee_suppressed() {
            return register.await;
        }
        let schedule = match due {
            AfterCommitDue::At(None) => EnqueueSchedule::Immediate,
            AfterCommitDue::At(Some(at)) => EnqueueSchedule::At(at),
            AfterCommitDue::After(delay) => EnqueueSchedule::After(delay),
        };
        after_commit_seam(name, &recorded, schedule, register).await
    }

    /// Validate an after-commit enqueue and register it, or enqueue at once
    /// with no open transaction.
    async fn register_after_commit(
        &self,
        name: &str,
        payload: Value,
        due: AfterCommitDue,
    ) -> AutumnResult<()> {
        // Validate before commit: a failure in the deferred callback would be dropped
        // silently, and by then the caller cannot roll back.
        if !self.per_job_settings.contains_key(name) {
            return Err(AutumnError::internal_server_error(std::io::Error::other(
                format!("job '{name}' is not registered; add it to AppBuilder::jobs()"),
            )));
        }

        let name = name.to_string();
        crate::job_tracking::reject_reserved_envelope_marker(&payload)?;
        // The one after-commit chokepoint, so every `*_after_commit` entry point gets the
        // schema-version envelope (#1205). `enqueue_due` never wraps and `#[job]` methods
        // never reach here, so nothing is wrapped twice.
        let payload = self.wrap_payload_version(&name, payload);
        let client = self.clone();
        let name_for_log = name.clone();

        // The after-commit task has no request span; carry the caller's so the job's
        // trace context links to the originating request.
        let enqueue_span = tracing::Span::current();
        // The callback runs in a new task: carry the tenant for cost.
        let tenant = crate::cost::enqueuing_tenant();

        let mut f_opt = Some(move || {
            let client = client.clone();
            let name = name.clone();
            let payload = payload.clone();
            let tenant = tenant.clone();
            // Resolved inside the callback so a delay counts from commit time, on this
            // client's clock: the global client may belong to another app in a
            // multi-app test process.
            crate::cost::with_enqueue_tenant(tenant, async move {
                match due {
                    AfterCommitDue::At(at) => client.enqueue_due(&name, payload, at).await,
                    // Kept relative so Postgres measures it on the database's clock.
                    AfterCommitDue::After(d) => {
                        client.enqueue_relative(&name, payload, d).await.map(|_| ())
                    }
                }
            })
        });

        #[cfg(feature = "db")]
        crate::db::AFTER_COMMIT_REGISTRY
            .try_with(|registry| {
                #[allow(
                    clippy::expect_used,
                    reason = "unreachable: try_with closure body runs at most once"
                )]
                let f = f_opt.take().expect("closure only entered once");
                let span = enqueue_span.clone();
                let boxed: crate::db::CommitCallback =
                    Box::new(move || Box::pin(tracing::Instrument::instrument(f(), span)));
                registry
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(boxed);
            })
            .ok();

        if let Some(f) = f_opt {
            tracing::debug!(
                "enqueue_after_commit: no active transaction; enqueueing '{name_for_log}' immediately"
            );
            f().await?;
        }

        Ok(())
    }

    /// Wrap `payload` in the schema-version envelope (issue #1205) when the
    /// named job declares `version > 1`, resolving the version from the
    /// name-keyed runtime settings. A no-op (raw args passed through) for
    /// unversioned jobs or an unregistered name — registration is validated
    /// separately by each caller. Used by the transactional after-commit
    /// chokepoint, whose typed-args entry points would otherwise store raw args.
    pub(crate) fn wrap_payload_version(&self, name: &str, payload: Value) -> Value {
        match self.per_job_settings.get(name) {
            Some(settings) if settings.version > 1 => {
                crate::payload_version::wrap(settings.version, payload)
            }
            _ => payload,
        }
    }

    /// Mark a coalesced enqueue in the registry counters and admin record.
    ///
    /// `was_scheduled` says whether the coalesced enqueue recorded a *scheduled*
    /// waiting mark (`record_enqueue_scheduled`, future due) rather than a
    /// *ready* one (`record_enqueue`), so the dedup removal targets that same
    /// category and cannot steal a co-queued mark from the other category.
    pub(super) fn record_deduplicated_enqueue(&self, name: &str, id: &str, was_scheduled: bool) {
        tracing::debug!(job = %name, job_id = %id, "job enqueue coalesced into existing unique job");
        // Always follows a real `record_enqueue(_scheduled)`, so there is a mark to pop.
        self.registry
            .record_deduplicated(name, crate::actuator::WaitingMark::pushed(was_scheduled));
        // Postgres registered `id` before knowing it would coalesce; forget the dead entry
        // so it cannot crowd out a queued job's mapping under the exact-mark cap.
        self.registry.forget_pg_job_mark(id);
        self.job_admin.record_deduplicated(id);
    }

    /// The shared `"job_queue"` circuit breaker. Uses this client's
    /// resilience-config override when one is set.
    ///
    /// Every durable Postgres write goes through this breaker, whether it
    /// comes from [`Self::enqueue_durable`]'s single-row path or
    /// [`Self::enqueue_many_pg`]'s batched path. An outage trips the same
    /// breaker for both, so every caller fails fast together.
    fn job_queue_breaker(&self) -> crate::circuit_breaker::CircuitBreaker {
        self.resilience_config.as_ref().map_or_else(
            || {
                crate::circuit_breaker::global_registry().get_or_create(
                    "job_queue",
                    crate::circuit_breaker::CircuitBreakerPolicy::default(),
                )
            },
            |rc| {
                let policy =
                    crate::circuit_breaker::CircuitBreakerPolicy::from_config(rc, "job_queue");
                crate::circuit_breaker::global_registry()
                    .get_or_create_with_config("job_queue", policy)
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn enqueue_durable(
        &self,
        id: String,
        name: &str,
        queue: &str,
        payload: Value,
        max_attempts: u32,
        backoff_ms: u64,
        due_at: Option<Timestamp>,
        relative_delay: Option<RelativeDelay>,
        constraints: &ResolvedJobConstraints,
    ) -> AutumnResult<EnqueueOutcome> {
        let breaker = self.job_queue_breaker();

        let Ok(guard) = breaker.admit() else {
            return Err(AutumnError::service_unavailable(std::io::Error::other(
                "job queue circuit breaker is open",
            )));
        };

        let res = self
            .enqueue_durable_inner(
                id,
                name,
                queue,
                payload,
                max_attempts,
                backoff_ms,
                due_at,
                relative_delay,
                constraints,
            )
            .await;
        settle_queue_breaker(guard, &res);
        res
    }

    #[allow(clippy::too_many_arguments)]
    async fn enqueue_durable_inner(
        &self,
        id: String,
        name: &str,
        queue: &str,
        payload: Value,
        max_attempts: u32,
        backoff_ms: u64,
        due_at: Option<Timestamp>,
        relative_delay: Option<RelativeDelay>,
        constraints: &ResolvedJobConstraints,
    ) -> AutumnResult<EnqueueOutcome> {
        // Only the Postgres arm consumes this.
        #[cfg(not(feature = "postgres"))]
        let _ = &relative_delay;
        #[cfg(feature = "redis")]
        if let Some(redis) = &self.redis {
            let due_at_ms = due_at.map(|due| u64::try_from(due.as_millisecond()).unwrap_or(0));
            return redis
                .enqueue(
                    id,
                    name,
                    queue,
                    payload,
                    max_attempts,
                    backoff_ms,
                    due_at_ms,
                    constraints,
                )
                .await;
        }
        #[cfg(feature = "sqlite")]
        if let Some(sqlite_queue) = &self.sqlite {
            return sqlite::enqueue_job_at(
                sqlite_queue,
                self.clock.as_ref(),
                id,
                name,
                queue,
                payload,
                max_attempts,
                backoff_ms,
                due_at,
                constraints,
            )
            .await;
        }
        #[cfg(feature = "postgres")]
        if let Some(pool) = &self.pg_pool {
            // `pg_insert_job` resolves these after the pool checkout; see its comment.
            return pg_enqueue_job_at(
                pool,
                id,
                name,
                queue,
                payload,
                max_attempts,
                backoff_ms,
                due_at,
                relative_delay,
                constraints,
            )
            .await;
        }
        let _ = (
            id,
            name,
            queue,
            payload,
            max_attempts,
            backoff_ms,
            due_at,
            constraints,
        );
        Err(AutumnError::internal_server_error(std::io::Error::other(
            "job runtime backend is unavailable",
        )))
    }

    /// Enqueue a job using an **already-open connection**, so the INSERT
    /// participates in the caller's transaction.
    ///
    /// For the `postgres` backend this provides exactly-once-per-commit
    /// enqueue semantics: if the surrounding `db.tx` rolls back, the job row
    /// disappears atomically. For `redis` and `local` backends the `conn`
    /// argument is ignored and the call falls back to the normal enqueue path.
    ///
    /// # Errors
    ///
    /// Returns an error if `name` is not a registered job, or if the
    /// database INSERT fails.
    #[cfg(feature = "postgres")]
    pub async fn enqueue_on_conn(
        &self,
        name: &str,
        payload: Value,
        conn: &mut diesel_async::AsyncPgConnection,
    ) -> AutumnResult<()> {
        self.enqueue_on_conn_due(name, payload, conn, None).await
    }

    /// Transactional enqueue (see [`Self::enqueue_on_conn`]) with an explicit
    /// `due_at`. On the Postgres backend the job row is written inside the
    /// caller's transaction with a future `run_at`, so it is delivered to a
    /// worker only after **both** the transaction commits **and** the due time
    /// passes — crash-safe delayed enqueue.
    ///
    /// # Errors
    ///
    /// Returns an error if `name` is not a registered job, or if the database
    /// INSERT fails.
    #[cfg(feature = "postgres")]
    pub async fn enqueue_on_conn_due(
        &self,
        name: &str,
        payload: Value,
        conn: &mut diesel_async::AsyncPgConnection,
        due_at: Option<Timestamp>,
    ) -> AutumnResult<()> {
        // Same origin that stamped the deadline — see `enqueue_with_outcome_due`.
        let now = self.due_origin();
        let requested = due_at;
        let due_at = due_at.filter(|due| *due > now);
        self.enqueue_on_conn_due_dispatch(name, payload, conn, due_at, now, None, requested)
            .await
    }

    /// [`Self::enqueue_on_conn_due`] for a **relative** delay — the
    /// transactional counterpart of [`Self::enqueue_relative`]. Keeps the
    /// delay distinct from an absolute instant so the Postgres arm can
    /// compute `run_at` on the database's own clock. Backs `enqueue_in_on_conn`.
    #[cfg(feature = "postgres")]
    pub(crate) async fn enqueue_on_conn_relative_due(
        &self,
        name: &str,
        payload: Value,
        conn: &mut diesel_async::AsyncPgConnection,
        delay: std::time::Duration,
    ) -> AutumnResult<()> {
        let (monotonic_origin, now) = self.relative_delay_origins();
        let due_at = Some(due_at_from(now, delay)).filter(|due| *due > now);
        let relative_delay = RelativeDelay::new(delay, monotonic_origin);
        self.enqueue_on_conn_due_dispatch(
            name,
            payload,
            conn,
            due_at,
            now,
            Some(relative_delay),
            None,
        )
        .await
    }

    /// Shared body of [`Self::enqueue_on_conn_due`] and
    /// [`Self::enqueue_on_conn_relative_due`] — only `due_at`/`relative_delay`
    /// resolution differs between the two.
    #[cfg(feature = "postgres")]
    #[allow(
        clippy::too_many_arguments,
        reason = "the deadline the caller gave travels beside the resolved one"
    )]
    async fn enqueue_on_conn_due_dispatch(
        &self,
        name: &str,
        payload: Value,
        conn: &mut diesel_async::AsyncPgConnection,
        due_at: Option<Timestamp>,
        now: Timestamp,
        relative_delay: Option<RelativeDelay>,
        requested: Option<Timestamp>,
    ) -> AutumnResult<()> {
        // Failure-capsule seam (#1634): this path never reaches `enqueue_with_outcome_due`,
        // so without its own seam replay would report an unrecorded effect.
        if let Some(answer) = replayed_enqueue(
            name,
            &payload,
            due_at
                .or(requested)
                .map_or(EnqueueSchedule::Immediate, EnqueueSchedule::At),
        ) {
            return answer;
        }
        // On Postgres this is also an INSERT on the caller's connection, recorded on the
        // database tape. Replay short-circuits above and never re-issues it, so the
        // unclaimed exchange would grade an unchanged request `diverged`; note it instead.
        if self.pg_pool.is_some() {
            note_transactional_enqueue();
        }
        let slot = reserve_enqueue_due(&payload, requested);
        let result = self
            .enqueue_on_conn_due_inner(name, payload, conn, due_at, relative_delay)
            .await;
        fill_enqueue(slot, name, due_at, now, result.as_ref().err());
        result
    }

    /// [`enqueue_on_conn_due`](Self::enqueue_on_conn_due), minus the
    /// failure-capsule seam. Takes the reference instant for the same reason
    /// [`enqueue_with_outcome_due_inner`](Self::enqueue_with_outcome_due_inner)
    /// does.
    ///
    /// Carries its wrapper's `db` gate: the body names `AsyncPgConnection`,
    /// `pg_pool` and the postgres enqueue helpers, none of which exist without
    /// it.
    #[cfg(feature = "postgres")]
    #[allow(clippy::too_many_lines)]
    async fn enqueue_on_conn_due_inner(
        &self,
        name: &str,
        payload: Value,
        conn: &mut diesel_async::AsyncPgConnection,
        due_at: Option<Timestamp>,
        relative_delay: Option<RelativeDelay>,
    ) -> AutumnResult<()> {
        crate::job_tracking::reject_reserved_envelope_marker(&payload)?;
        let Some(settings) = self.per_job_settings.get(name) else {
            return Err(AutumnError::internal_server_error(std::io::Error::other(
                format!("job '{name}' is not registered; add it to AppBuilder::jobs()"),
            )));
        };
        let job_max_attempts = if settings.max_attempts != 0 {
            settings.max_attempts
        } else {
            self.default_max_attempts
        };
        let job_backoff_ms = if settings.initial_backoff_ms != 0 {
            settings.initial_backoff_ms
        } else {
            self.default_initial_backoff_ms
        };
        let job_queue = normalize_queue_name(&settings.queue);
        // The transactional chokepoint applies the schema-version envelope (#1205); `#[job]`
        // methods never reach here, so nothing is wrapped twice. Wrapping before constraint
        // resolution is fine: the unique/concurrency keys strip the envelope.
        let payload = if settings.version > 1 {
            crate::payload_version::wrap(settings.version, payload)
        } else {
            payload
        };
        let constraints = ResolvedJobConstraints::for_payload(settings, &payload);
        let id = self.entropy.uuid_v4().to_string();

        // The caller owns the transaction, so process-local counters are not updated here:
        // the row may vanish on rollback while the counter persists.
        if self.pg_pool.is_some() {
            // Shard-local jobs (#3072) skip the fleet-wide breaker: the row goes to the
            // caller's database, so a control-database outage must not stop them.
            let guard = if self.shard_local {
                None
            } else {
                let breaker = self.resilience_config.as_ref().map_or_else(
                    || {
                        crate::circuit_breaker::global_registry().get_or_create(
                            "job_queue",
                            crate::circuit_breaker::CircuitBreakerPolicy::default(),
                        )
                    },
                    |rc| {
                        let policy = crate::circuit_breaker::CircuitBreakerPolicy::from_config(
                            rc,
                            "job_queue",
                        );
                        crate::circuit_breaker::global_registry()
                            .get_or_create_with_config("job_queue", policy)
                    },
                );
                let Ok(guard) = breaker.admit() else {
                    return Err(AutumnError::service_unavailable(std::io::Error::other(
                        "job queue circuit breaker is open",
                    )));
                };
                Some(guard)
            };

            let id_for_enqueue = id.clone();
            let payload_for_enqueue = payload.clone();
            let constraints_ref = &constraints;
            let actual_enqueue = async move {
                // `pg_insert_job` resolves these after any interceptor wait; see its comment.
                let outcome = pg_enqueue_on_conn_at(
                    conn,
                    id_for_enqueue.clone(),
                    name,
                    &job_queue,
                    payload_for_enqueue,
                    job_max_attempts,
                    job_backoff_ms,
                    due_at,
                    relative_delay,
                    constraints_ref,
                )
                .await;

                if let Some(guard) = guard {
                    settle_queue_breaker(guard, &outcome);
                }
                if matches!(outcome, Ok(EnqueueOutcome::Deduplicated)) {
                    // No row was written, so a rollback cannot undo this. The ready mark
                    // pushed here balances the one `record_deduplicated` pops, so
                    // `was_scheduled` is false whatever the due time.
                    self.registry.record_enqueue(name);
                    self.record_deduplicated_enqueue(name, &id_for_enqueue, false);
                }

                outcome.map(|_| ())
            };
            return if let Some(interceptor) = &self.interceptor {
                let interceptor = (*interceptor).clone();
                run_enqueue_interceptor(interceptor, name, &payload, Box::pin(actual_enqueue)).await
            } else {
                actual_enqueue.await
            };
        }

        // Redis and local ignore `conn`; the normal path does the rest, capsule tee included.
        self.enqueue_due(name, payload, due_at).await
    }
}

/// Give one durable enqueue's result to the `job_queue` breaker.
///
/// A row that Postgres refused counts as a success: the queue store answered.
/// This is the rule of the HTTP client, where a 4xx is a success.
fn settle_queue_breaker<T>(
    guard: crate::circuit_breaker::CircuitBreakerGuard,
    result: &AutumnResult<T>,
) {
    let store_answered = match result {
        Ok(_) => true,
        #[cfg(feature = "postgres")]
        Err(error) => super::postgres::pg_refused_the_row(error),
        #[cfg(not(feature = "postgres"))]
        Err(_) => false,
    };
    if store_answered {
        guard.success();
    } else {
        guard.failure();
    }
}
