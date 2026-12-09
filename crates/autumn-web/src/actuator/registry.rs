//! Scheduled task and background job status registries.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, RwLock};

use serde::Serialize;

/// Scheduled task status information.
#[derive(Debug, Clone, Serialize)]
pub struct TaskStatus {
    /// The schedule description (e.g., "every 5m" or "cron 0 0 * * *").
    pub schedule: String,
    /// Whether this task is coordinated across the fleet or per replica.
    pub coordination: crate::task::TaskCoordination,
    /// Scheduler backend currently coordinating this task.
    pub scheduler_backend: String,
    /// Replica id for this process.
    pub replica_id: String,
    /// Replica id that last acquired leadership for this task.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_leader: Option<String>,
    /// Last global tick key observed for this task.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_tick: Option<String>,
    /// Last time this task fired (ISO 8601), if ever.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_fired_at: Option<String>,
    /// Next scheduled run time (ISO 8601), if known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_run_at: Option<String>,
    /// Current task state.
    pub status: String,
    /// Last time the task ran (ISO 8601), if ever.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run: Option<String>,
    /// Duration of last run in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_duration_ms: Option<u64>,
    /// Result of last run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_result: Option<String>,
    /// Last error message, if the task failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Total number of times the task has run.
    pub total_runs: u64,
    /// Total number of failures.
    pub total_failures: u64,
}

/// Registry of scheduled tasks and their runtime status.
#[derive(Clone)]
pub struct TaskRegistry {
    inner: Arc<RwLock<HashMap<String, TaskStatus>>>,
    /// Role-aware background tasks (#3545), by name.
    background: Arc<RwLock<BTreeMap<String, crate::background::BackgroundTaskStatus>>>,
}

/// On-demand background job status information.
#[derive(Debug, Clone, Serialize)]
pub struct JobStatus {
    /// Approximate queued jobs waiting to run.
    pub queued: u64,
    /// Number of currently running jobs.
    pub in_flight: u64,
    /// Approximate jobs currently waiting on a free concurrency slot.
    pub blocked_on_concurrency: u64,
    /// Total successful executions.
    pub total_successes: u64,
    /// Total failed executions.
    pub total_failures: u64,
    /// Total dead-lettered executions.
    pub dead_letters: u64,
    /// Total enqueues coalesced because a matching unique job was already held.
    pub total_deduplicated: u64,
    /// Last observed error for this job, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl JobStatus {
    const fn empty() -> Self {
        Self {
            queued: 0,
            in_flight: 0,
            blocked_on_concurrency: 0,
            total_successes: 0,
            total_failures: 0,
            dead_letters: 0,
            total_deduplicated: 0,
            last_error: None,
        }
    }
}

/// Per-queue observability gauges for the actuator jobs endpoint (issue #1623,
/// AC7): queue depth and the age of the oldest still-waiting job.
///
/// On the **local** backend (single process, single registry) these reflect
/// enqueue/start events observed in this process via the `record_*` marks.
/// On the **durable** backends (Postgres/Redis) they are backend-derived and
/// authoritative (issue #1752): a periodic survey of the durable store
/// wholesale-replaces this snapshot each tick, so an enqueue-only web replica
/// reports the true shared backlog rather than its own local enqueue marks.
#[derive(Debug, Clone, Serialize)]
pub struct QueueStatus {
    /// Jobs waiting to run on this queue.
    pub depth: u64,
    /// Age in milliseconds of the oldest still-waiting job on this queue
    /// (`0` when the queue is empty).
    pub oldest_waiting_age_ms: u64,
}

/// Per-queue depth/age bookkeeping backing [`QueueStatus`].
#[derive(Default)]
pub(super) struct QueueGaugeState {
    /// Job name → the queue it drains from.
    name_to_queue: HashMap<String, String, foldhash::fast::RandomState>,
    /// Queue → ready-at timestamps (epoch ms) of jobs still waiting to start.
    /// A mark whose ready-at is in the future belongs to a scheduled (delayed)
    /// job that is not yet claimable, so it is excluded from ready depth/age
    /// until its ready-at time passes.
    ///
    /// Only authoritative on the local backend. On the durable backends this
    /// still records marks (harmless) but [`Self::surveyed`] overrides them.
    waiting: HashMap<String, std::collections::VecDeque<u64>, foldhash::fast::RandomState>,
    /// Backend-derived per-queue gauges from the durable survey (issue #1752).
    /// When `Some`, this authoritative snapshot — refreshed each survey tick
    /// from the durable store — backs [`JobRegistry::queue_snapshot`] instead
    /// of the per-process `waiting` marks. `None` on the local backend, which
    /// keeps the in-memory mark path. Each value is `(ready depth, oldest
    /// ready-at epoch ms)`; the reported age is derived from the timestamp at
    /// snapshot time so it stays fresh between surveys.
    ///
    /// **The timestamps here must be on the registry's clock.** The age is
    /// freshened as `registry_now - ready_at`, so a surveyor whose marks live on
    /// a different clock has to rebase them before calling
    /// [`JobRegistry::set_queue_depth_gauges`] — the Postgres survey asks the
    /// database for an *age* and subtracts it from its own reading of the
    /// injected clock for exactly this reason, while the redis survey already
    /// stamps from that clock and passes its marks through unchanged.
    surveyed: Option<HashMap<String, (u64, Option<u64>)>>,
    /// Postgres-backed jobs' own waiting mark, by job id, so an admin-cancel
    /// (`JobRegistry::record_cancel_at_backend_offset`) can remove precisely
    /// the mark it pushed instead of guessing which of several co-queued
    /// marks belongs to it — a guess that can land on the wrong job when two
    /// marks happen to sit at (or near) the same instant. `Self::record_pg_start`
    /// removes a job's entry the moment its mark is popped from the waiting
    /// queue (a non-terminal retry re-adds it with the retry's own mark), so
    /// growth tracks live queue residency, not lifetime enqueue count.
    /// Bounded by [`PG_MARKS_BY_JOB_ID_CAP`] regardless, as a backstop for
    /// jobs enqueued but never claimed (a crashed worker, a queue with no
    /// consumer) — without it those would still leak one entry each forever.
    ///
    /// Removed with [`indexmap::IndexMap::swap_remove_index`], not
    /// `shift_remove_index`: this map's *physical* order is never read (each
    /// [`PgMark`] carries its own [`PgMark::seq`] for that), so there is no
    /// reason to pay `shift_remove_index`'s O(n) shift-every-later-entry cost
    /// on every capacity eviction — under sustained enqueue-only load past
    /// the cap, that is *every* subsequent enqueue.
    pg_marks_by_job_id: indexmap::IndexMap<String, PgMark>,
    /// Monotonic counter handing out each new [`PgMark`]'s [`PgMark::seq`].
    pg_marks_next_seq: u64,
    /// `seq` → id, mirroring [`Self::pg_marks_by_job_id`]'s keys in
    /// insertion order. Eviction walks this ascending (oldest first) and
    /// stops at the first entry that is actually due, rather than scanning
    /// every entry in [`Self::pg_marks_by_job_id`] to find the *provably
    /// oldest* due one: any due entry is an equally valid eviction target
    /// (nothing here relies on evicting the single oldest of them), and an
    /// older entry has had more time to become due, so this walk is O(1) in
    /// the common case — a long-lived backlog past the cap keeps its oldest
    /// entries genuinely overdue, not its newest ones. Only a workload where
    /// no entry is ever due (every mark carries a far-future instant) still
    /// walks every entry, matching the fallback's own already-O(n) oldest
    /// lookup in that case.
    pg_marks_seq_order: std::collections::BTreeMap<u64, String>,
}

impl QueueGaugeState {
    /// The queue `name` drains from (`default` when unregistered), borrowed
    /// from the registration map rather than copied out per lookup.
    fn queue_of(&self, name: &str) -> &str {
        self.name_to_queue
            .get(name)
            .map_or("default", String::as_str)
    }

    /// The waiting marks of `name`'s queue, when that queue has an entry.
    fn waiting_for_mut(&mut self, name: &str) -> Option<&mut std::collections::VecDeque<u64>> {
        // Disjoint fields: `name_to_queue` is read while `waiting` is borrowed
        // mutably, so the queue name is never copied out.
        let queue = self
            .name_to_queue
            .get(name)
            .map_or("default", String::as_str);
        self.waiting.get_mut(queue)
    }
}

/// Cap on [`QueueGaugeState::pg_marks_by_job_id`]. Comfortably above any
/// realistic count of Postgres jobs sitting `enqueued` at once — enough that
/// a job an operator wants to cancel is essentially always still tracked —
/// while keeping the map's memory bounded no matter how large an unclaimed
/// backlog grows.
pub(super) const PG_MARKS_BY_JOB_ID_CAP: usize = 10_000;

/// Which clock a [`PgMark`]'s `ms` value is measured on.
///
/// `note_pg_job_mark`'s eviction used to compare every entry against both
/// the registry's own clock and real time, requiring both to agree an entry
/// was due before evicting it — safe against wrongly evicting a
/// still-delayed entry, but it can also make eviction blind: a `FixedClock`/
/// `TickingClock` registry clock that has drifted *behind* real time (not
/// just ahead, the case that motivated the both-clocks check) makes every
/// real-timeline mark compare as "not yet due" against the registry clock
/// forever, however far in the real past it actually is, so eviction can
/// never recognize any of them as safe to evict and falls back to
/// oldest-inserted — which can just as easily be the one genuinely-delayed
/// entry sitting first among thousands of already-claimed ones. Tagging each
/// mark with the one clock that actually measures it (known unambiguously at
/// insertion time: [`JobRegistry::record_pg_enqueue`] passes a real instant
/// for an absolute/relative-delay enqueue, `None` — resolved from the
/// registry's own [`JobRegistry::now_ms`] — for an immediate one) lets
/// eviction judge each entry correctly instead of guessing from its
/// magnitude against a clock that may not be its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PgMarkTimeline {
    /// A real epoch-ms instant: an `enqueue_at`/`enqueue_in` mark, forwarded
    /// unchanged or reconstructed via [`JobClient::due_origin`]'s real-time
    /// reading — the same timeline Postgres's own `clock_timestamp()`
    /// measures `run_at` against.
    Real,
    /// The registry's own (possibly injected/virtual) clock reading at
    /// enqueue time — an immediate enqueue's mark.
    Registry,
}

/// A [`QueueGaugeState::pg_marks_by_job_id`] entry: the raw waiting-queue
/// mark plus which clock ([`PgMarkTimeline`]) it is measured on, so eviction
/// can judge "due" against the one clock that actually applies to it.
#[derive(Clone, Copy, Debug)]
pub(super) struct PgMark {
    ms: u64,
    timeline: PgMarkTimeline,
    /// This entry's position in insertion order, from
    /// [`QueueGaugeState::pg_marks_next_seq`] — capacity eviction's
    /// "oldest" fallback reads this instead of the map's physical position,
    /// so removal can use O(1) `swap_remove_index` instead of an
    /// order-preserving (and so O(n)) shift.
    seq: u64,
}

/// Rebase a surveyed age onto the registry's timeline.
///
/// A surveyor whose marks live on another clock — the Postgres survey, whose
/// `run_at` values and readiness filter are both the database's — asks its own
/// source how long the oldest ready job has waited, then converts that age into
/// a ready-at instant on the registry's clock with this. Both subtractions then
/// stay within one timeline: the database's for the age, the registry's for the
/// freshening at read time.
#[must_use]
pub const fn ready_at_from_age(registry_now_ms: u64, age_ms: u64) -> u64 {
    registry_now_ms.saturating_sub(age_ms)
}

/// Real epoch milliseconds, for tests that build fixture timestamps against a
/// default (real-clock) registry.
///
/// **Test-only on purpose.** Production gauge code must read
/// [`JobRegistry::now_ms`] instead: the waiting marks are stamped from the job
/// runtime's injected clock, and comparing them against the real clock is the
/// mixed-timeline bug this is confined to prevent.
#[cfg(test)]
pub(super) fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// The per-queue waiting mark a coalesced job pushed when it was enqueued.
/// See [`JobRegistry::record_deduplicated`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitingMark {
    /// No mark was pushed, so none is popped.
    None,
    /// An immediate enqueue (`record_enqueue`) pushed a ready mark.
    Ready,
    /// A delayed enqueue (`record_enqueue_scheduled`) pushed a scheduled mark.
    Scheduled,
}

impl WaitingMark {
    /// The mark an enqueue pushed: scheduled for a delayed one, else ready.
    #[must_use]
    pub const fn pushed(scheduled: bool) -> Self {
        if scheduled {
            Self::Scheduled
        } else {
            Self::Ready
        }
    }
}

/// Where the run that ended was started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunStart {
    /// This process counted the start in `in_flight`.
    ThisProcess,
    /// Another process started it, so `in_flight` never counted it.
    Elsewhere,
}

/// Registry of ad-hoc jobs and their runtime status.
#[derive(Clone)]
pub struct JobRegistry {
    inner: Arc<RwLock<HashMap<String, JobStatus, foldhash::fast::RandomState>>>,
    queues: Arc<RwLock<QueueGaugeState>>,
    /// Clock the queue gauges stamp and compare their epoch-ms marks on.
    ///
    /// The waiting marks hold a *ready-at* instant supplied by the job runtime
    /// (`record_enqueue_scheduled`), which reads the runtime's injected clock.
    /// A gauge that compared those marks against `SystemTime::now()` would be
    /// mixing timelines: under a `#[sim_test]` a job delayed from the 2020 sim
    /// epoch reads as ready immediately on a 2026 host, and `/actuator/jobs`
    /// reports a nonzero ready depth with roughly six years of waiting age
    /// before `Sim::advance` ever reaches the deadline.
    ///
    /// Defaults to the real clock; [`AppState::with_clock`](crate::AppState)
    /// installs the app's.
    ///
    /// **Shared, exactly like `queues`.** A clone of this registry keeps the
    /// same marks, so it has to keep the same clock — a per-handle clock lets
    /// one handle stamp a ready-at on a virtual timeline that another reads back
    /// against `SystemClock`, and the two report different depths and ages for
    /// one set of marks. Installing a clock therefore travels to every clone.
    clock: Arc<RwLock<Arc<dyn crate::time::ClockSource>>>,
    /// Redis dead letters this process removed to obey
    /// `jobs.redis.dead_letter_limit` (issue #3055). Shared by all clones.
    dead_letter_trimmed: Arc<std::sync::atomic::AtomicU64>,
}

impl JobRegistry {
    /// Create a new empty job registry reading the real system clock.
    ///
    /// Use [`Self::with_clock`] to put its gauges on an injected timeline.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RwLock::new(HashMap::default())),
            queues: Arc::new(RwLock::new(QueueGaugeState::default())),
            clock: Arc::new(RwLock::new(
                Arc::new(crate::time::SystemClock) as Arc<dyn crate::time::ClockSource>
            )),
            dead_letter_trimmed: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        }
    }

    /// Return this registry with its queue gauges reading `clock`.
    ///
    /// Builder form, for wiring a registry at construction. It reaches **every
    /// clone** of this registry, since they all share one set of marks and must
    /// judge them on one clock — the clock lives in a shared cell beside the
    /// marks, not on the handle.
    #[must_use]
    pub fn with_clock(self, clock: Arc<dyn crate::time::ClockSource>) -> Self {
        self.install_clock(clock);
        self
    }

    /// Put this registry's queue gauges on `clock`.
    ///
    /// Writes through the shared clock cell, so a registry already cloned into
    /// a running job client or another `AppState` moves onto the new timeline
    /// too. That is the point: the clones share `queues`, and marks stamped by
    /// one must be judged the same way by all of them.
    pub(crate) fn install_clock(&self, clock: Arc<dyn crate::time::ClockSource>) {
        let mut slot = self
            .clock
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = clock;
    }

    /// The gauges' current instant in epoch milliseconds, on the injected
    /// clock — the timeline every mark this registry holds is stamped on.
    ///
    /// Both mark sources have to agree with this: the local `waiting` marks come
    /// from the job runtime's injected clock, and a surveyed mark is rebased
    /// onto that clock by its surveyor (see [`QueueGaugeState::surveyed`]).
    /// Mixing in a mark stamped elsewhere — a database `run_at`, a real
    /// `SystemTime` reading — is what makes an age come back as years or zero.
    pub(super) fn now_ms(&self) -> u64 {
        // Recover from poisoning: the cell holds an immutable `Arc`, so it stays readable, and
        // falling back to real time would mix the timelines this field keeps apart.
        let clock = self
            .clock
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        u64::try_from(clock.now().as_millisecond()).unwrap_or(0)
    }

    /// Whether any job name has been registered against this registry.
    ///
    /// Job names are registered when a job runtime starts, so this doubles as
    /// "has the state owning this registry moved past construction?" — see
    /// [`AppState::with_clock`](crate::AppState::with_clock), which is only
    /// meaningful before that point.
    #[must_use]
    pub fn is_initialized(&self) -> bool {
        !self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    }

    /// Register a job name with initial counters.
    pub fn register(&self, name: &str) {
        if let Ok(mut guard) = self.inner.write() {
            guard.entry(name.to_string()).or_insert(JobStatus::empty());
        }
    }

    /// Register a job name and the queue it drains from, so per-queue depth and
    /// oldest-waiting-age gauges (AC7) can be attributed to the right queue.
    pub fn register_on_queue(&self, name: &str, queue: &str) {
        self.register(name);
        if let Ok(mut guard) = self.queues.write() {
            guard
                .name_to_queue
                .insert(name.to_string(), queue.to_string());
            guard.waiting.entry(queue.to_string()).or_default();
        }
    }

    /// Snapshot per-queue depth and oldest-waiting-job age.
    ///
    /// On the durable backends a periodic survey has populated an authoritative
    /// snapshot (via [`Self::set_queue_depth_gauges`]); it takes precedence over
    /// the per-process `waiting` marks so an enqueue-only replica reports the
    /// true shared backlog. On the local backend the survey is absent and the
    /// in-memory marks drive the gauges.
    #[must_use]
    pub fn queue_snapshot(&self) -> HashMap<String, QueueStatus> {
        let now = self.now_ms();
        self.queues
            .read()
            .map(|g| {
                if let Some(surveyed) = &g.surveyed {
                    // Durable backend: the survey is authoritative. Report every
                    // known queue (registered locally or seen in the survey);
                    // queues absent from the latest survey reset to depth 0 so
                    // stale backlog never leaks between ticks.
                    return g
                        .waiting
                        .keys()
                        .chain(surveyed.keys())
                        .cloned()
                        .collect::<std::collections::HashSet<String>>()
                        .into_iter()
                        .map(|queue| {
                            let (depth, oldest_ready_at) =
                                surveyed.get(&queue).copied().unwrap_or((0, None));
                            let oldest_waiting_age_ms =
                                oldest_ready_at.map_or(0, |ts| now.saturating_sub(ts));
                            (
                                queue,
                                QueueStatus {
                                    depth,
                                    oldest_waiting_age_ms,
                                },
                            )
                        })
                        .collect();
                }
                g.waiting
                    .iter()
                    .map(|(queue, waiting)| {
                        // Count only marks whose ready-at time has arrived; a
                        // future ready-at is a scheduled job that is not yet
                        // claimable and must not read as ready backlog.
                        let mut depth = 0u64;
                        let mut oldest_ready_at: Option<u64> = None;
                        for ready_at in waiting {
                            if *ready_at <= now {
                                depth += 1;
                                oldest_ready_at =
                                    Some(oldest_ready_at.map_or(*ready_at, |o| o.min(*ready_at)));
                            }
                        }
                        let oldest_waiting_age_ms =
                            oldest_ready_at.map_or(0, |ts| now.saturating_sub(ts));
                        (
                            queue.clone(),
                            QueueStatus {
                                depth,
                                oldest_waiting_age_ms,
                            },
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Record that a new job instance was enqueued and is immediately runnable.
    pub fn record_enqueue(&self, name: &str) {
        self.record_enqueue_at(name, self.now_ms());
    }

    /// Record a delayed enqueue whose job only becomes claimable at
    /// `ready_at_ms` (epoch ms). Until that instant the job is tracked as
    /// scheduled rather than ready queue depth, so future-dated jobs enqueued
    /// via `enqueue_in`/`enqueue_at` do not inflate `queues.<name>.depth` or
    /// `oldest_waiting_age_ms` (which would fire false backlog alerts).
    pub fn record_enqueue_scheduled(&self, name: &str, ready_at_ms: u64) {
        self.record_enqueue_at(name, ready_at_ms);
    }

    /// [`Self::record_enqueue`]/[`Self::record_enqueue_scheduled`] for a
    /// Postgres-backed job, additionally remembering the exact mark pushed
    /// under `id` (`note_pg_job_mark`) for a later
    /// [`Self::record_cancel_at_backend_offset`]'s exact lookup.
    ///
    /// `ready_at_ms` is `Some` for a scheduled enqueue (its mark, stamped
    /// from whichever clock `timeline` names) or `None` for an immediate
    /// one (always this registry's own clock, read once here rather than
    /// inside [`Self::record_enqueue`] so the exact same value can be
    /// remembered — `timeline` is ignored in this case).
    ///
    /// `timeline` must name the clock `ready_at_ms` was actually measured
    /// on — the caller's job, not something this method can infer from
    /// `ready_at_ms` being present. A Postgres retry mirroring the nack
    /// UPDATE's `run_at = NOW() + backoff` locally, for instance, still
    /// reads `state.clock()` (the registry's own, [`PgMarkTimeline::Registry`])
    /// even though it always supplies `Some`, unlike an `enqueue_at`/
    /// `enqueue_in` mark, which is real time ([`PgMarkTimeline::Real`]) —
    /// `Some`-ness alone does not say which.
    pub(crate) fn record_pg_enqueue(
        &self,
        name: &str,
        id: &str,
        ready_at_ms: Option<u64>,
        timeline: PgMarkTimeline,
    ) {
        let (ready_at_ms, timeline) = ready_at_ms.map_or_else(
            || (self.now_ms(), PgMarkTimeline::Registry),
            |ms| (ms, timeline),
        );
        self.record_enqueue_at(name, ready_at_ms);
        self.note_pg_job_mark(id, ready_at_ms, timeline);
    }

    /// Shared enqueue bookkeeping: bump the per-name `queued` counter and push a
    /// per-queue waiting mark stamped with the job's ready-at time.
    fn record_enqueue_at(&self, name: &str, ready_at_ms: u64) {
        // Probe both maps by borrow: the name is registered at runtime start,
        // so owned keys are only built for a never-seen name or queue.
        if let Ok(mut guard) = self.inner.write() {
            #[allow(clippy::option_if_let_else)] // the else branch re-borrows the map mutably
            if let Some(status) = guard.get_mut(name) {
                status.queued = status.queued.saturating_add(1);
            } else {
                guard.insert(
                    name.to_owned(),
                    JobStatus {
                        queued: 1,
                        ..JobStatus::empty()
                    },
                );
            }
        }
        if let Ok(mut guard) = self.queues.write() {
            #[allow(clippy::option_if_let_else)] // the else branch re-borrows the map mutably
            if let Some(waiting) = guard.waiting_for_mut(name) {
                waiting.push_back(ready_at_ms);
            } else {
                let queue = guard.queue_of(name).to_owned();
                guard
                    .waiting
                    .entry(queue)
                    .or_default()
                    .push_back(ready_at_ms);
            }
        }
    }

    /// Record that an enqueue was coalesced into an existing unique job.
    ///
    /// Reverses the `record_enqueue` bookkeeping for the coalesced instance
    /// and bumps the deduplication counter.
    ///
    /// `mark` says which per-queue waiting mark this coalesced job previously
    /// pushed, if any. Only a pushed mark is popped: retry-dedup paths coalesce a
    /// job that already left the ready set at start time and never re-recorded an
    /// enqueue, so popping there would steal a *different* waiting job's mark and
    /// under-report that queue's depth. Every pop must correspond to a prior push.
    ///
    /// The removal targets the category the coalesced enqueue recorded: a
    /// delayed enqueue (`record_enqueue_scheduled`, future ready-at) pushed a
    /// [`WaitingMark::Scheduled`] mark, an immediate one (`record_enqueue`) a
    /// [`WaitingMark::Ready`] mark. Otherwise a delayed duplicate's dedup could
    /// pop a co-queued *ready* job's mark, reporting queue depth 0 while ready
    /// work is still waiting (and vice versa). Mirrors the category-aware cancel
    /// path (`record_cancel`/`record_cancel_scheduled`).
    pub fn record_deduplicated(&self, name: &str, mark: WaitingMark) {
        if let Ok(mut guard) = self.inner.write()
            && let Some(status) = guard.get_mut(name)
        {
            status.queued = status.queued.saturating_sub(1);
            status.total_deduplicated = status.total_deduplicated.saturating_add(1);
        }
        // The coalesced enqueue never runs; drop its waiting mark from the SAME
        // ready/scheduled category it recorded, so it cannot steal a co-queued
        // mark from the other category.
        match mark {
            WaitingMark::None => {}
            WaitingMark::Ready => self.pop_waiting(name, true),
            WaitingMark::Scheduled => self.pop_waiting(name, false),
        }
    }

    /// Record that a job is parked waiting on a free concurrency slot.
    pub fn record_concurrency_blocked(&self, name: &str) {
        if let Ok(mut guard) = self.inner.write()
            && let Some(status) = guard.get_mut(name)
        {
            status.blocked_on_concurrency = status.blocked_on_concurrency.saturating_add(1);
        }
    }

    /// Record that a parked job was released back to the queue.
    pub fn record_concurrency_unblocked(&self, name: &str) {
        if let Ok(mut guard) = self.inner.write()
            && let Some(status) = guard.get_mut(name)
        {
            status.blocked_on_concurrency = status.blocked_on_concurrency.saturating_sub(1);
        }
    }

    /// Replace the blocked-on-concurrency gauges from a backend-wide survey.
    ///
    /// Names absent from `counts` are reset to zero. Used by the durable
    /// backends whose blocked set is observed periodically rather than
    /// tracked per event.
    pub fn set_concurrency_blocked_counts(&self, counts: &HashMap<String, u64>) {
        if let Ok(mut guard) = self.inner.write() {
            for (name, status) in guard.iter_mut() {
                status.blocked_on_concurrency = counts.get(name).copied().unwrap_or(0);
            }
        }
    }

    /// Replace the per-queue depth/oldest-age gauges from a backend-wide survey
    /// (issue #1752).
    ///
    /// On the durable backends (Postgres/Redis) a queue is drained by other
    /// processes, so the authoritative ready depth and oldest-waiting age come
    /// from a periodic survey of the durable store rather than this process's
    /// local enqueue marks. This wholesale-replaces the snapshot each tick:
    /// queues absent from `per_queue` reset to depth 0 (no leaks). Each value
    /// is `(ready depth, oldest ready-at epoch ms)`; the reported age is
    /// derived from the timestamp at [`Self::queue_snapshot`] time so it stays
    /// fresh between surveys. Once called, the survey overrides the in-memory
    /// `record_*` marks for the `queues` gauge family.
    pub fn set_queue_depth_gauges(&self, per_queue: &HashMap<String, (u64, Option<u64>)>) {
        if let Ok(mut guard) = self.queues.write() {
            guard.surveyed = Some(per_queue.clone());
        }
    }

    /// Replace the per-job-type `queued` gauge from a backend-wide survey
    /// (issue #1752).
    ///
    /// Names absent from `counts` reset to zero, mirroring
    /// [`Self::set_concurrency_blocked_counts`]. Used by the durable backends
    /// whose ready depth is observed periodically rather than tracked per
    /// enqueue/start event, so the reported `jobs.<name>.queued` reflects the
    /// shared durable backlog instead of this process's local enqueue marks.
    pub fn set_queued_counts(&self, counts: &HashMap<String, u64>) {
        if let Ok(mut guard) = self.inner.write() {
            for (name, status) in guard.iter_mut() {
                status.queued = counts.get(name).copied().unwrap_or(0);
            }
        }
    }

    /// Record that a queued job started execution.
    pub fn record_start(&self, name: &str) {
        if let Ok(mut guard) = self.inner.write()
            && let Some(status) = guard.get_mut(name)
        {
            status.queued = status.queued.saturating_sub(1);
            status.in_flight = status.in_flight.saturating_add(1);
        }
        self.pop_waiting(name, true);
    }

    /// [`Self::record_start`] for a Postgres-backed job, additionally
    /// removing `id`'s own `pg_marks_by_job_id` entry — precisely, not via
    /// the generic [`Self::pop_waiting`] plain `record_start` delegates to.
    ///
    /// `pop_waiting` does not know about job identity: it removes whichever
    /// ready mark comes first in this queue's internal order, which is not
    /// necessarily `id`'s own mark — Postgres can start a later-enqueued job
    /// ahead of an older one this process still has concurrency-blocked.
    /// Popping generically and then unconditionally forgetting `id`'s entry
    /// would tear down `id`'s mapping even when its actual mark never left
    /// the queue, while some other still-waiting job's mark vanished in its
    /// place. Look up and remove `id`'s own mark first instead, falling back
    /// to the generic pop (matching plain `record_start`) only when no exact
    /// entry exists or it is already stale — the same stale-degrades-to-
    /// fallback pattern [`Self::record_cancel_at_backend_offset`] uses — so a
    /// cancel racing this start never finds a torn-down mapping for a mark
    /// that in fact never left the queue. A non-terminal retry re-adds the
    /// entry with the retry's own mark via [`Self::record_pg_enqueue`]; a
    /// job that succeeds or terminally fails never needs it again.
    #[cfg_attr(not(feature = "postgres"), allow(dead_code))]
    pub(crate) fn record_pg_start(&self, name: &str, id: &str) {
        if let Ok(mut guard) = self.inner.write()
            && let Some(status) = guard.get_mut(name)
        {
            status.queued = status.queued.saturating_sub(1);
            status.in_flight = status.in_flight.saturating_add(1);
        }
        let exact_ms = self
            .queues
            .write()
            .ok()
            .and_then(|mut guard| {
                let removed = guard.pg_marks_by_job_id.swap_remove(id)?;
                guard.pg_marks_seq_order.remove(&removed.seq);
                Some(removed)
            })
            .map(|mark| mark.ms);
        let removed_exact = exact_ms.is_some_and(|exact_ms| self.pop_waiting_exact(name, exact_ms));
        if !removed_exact {
            self.pop_waiting(name, true);
        }
    }

    /// Forget `id`'s `pg_marks_by_job_id` entry without touching any waiting
    /// mark — for an enqueue attempt that [`Self::record_pg_enqueue`]
    /// registered provisionally but that never became a real queued row: a
    /// dedup coalesce into an existing unique job, a backend error, or an
    /// interceptor that skipped the actual enqueue. That `id` will never be
    /// looked up by an admin-cancel — no row was ever inserted under it — so
    /// leaving the entry in place would only crowd out a genuinely
    /// still-queued job's mapping under [`PG_MARKS_BY_JOB_ID_CAP`] for no
    /// benefit. A no-op if `id` was never entered (a non-Postgres backend,
    /// or an entry already removed).
    pub(crate) fn forget_pg_job_mark(&self, id: &str) {
        if let Ok(mut guard) = self.queues.write()
            && let Some(removed) = guard.pg_marks_by_job_id.swap_remove(id)
        {
            guard.pg_marks_seq_order.remove(&removed.seq);
        }
    }

    /// Record that a queued job was canceled before execution.
    pub fn record_cancel(&self, name: &str) {
        if let Ok(mut guard) = self.inner.write()
            && let Some(status) = guard.get_mut(name)
        {
            status.queued = status.queued.saturating_sub(1);
        }
        self.pop_waiting(name, true);
    }

    /// Record that a scheduled (delayed) job was canceled before its ready time.
    ///
    /// Unlike [`Self::record_cancel`], this removes a *scheduled* waiting mark
    /// (ready-at still in the future) so canceling a not-yet-runnable job does
    /// not consume a ready job's mark and under-report queue depth.
    pub fn record_cancel_scheduled(&self, name: &str) {
        if let Ok(mut guard) = self.inner.write()
            && let Some(status) = guard.get_mut(name)
        {
            status.queued = status.queued.saturating_sub(1);
        }
        self.pop_waiting(name, false);
    }

    /// Remember the exact per-queue waiting mark a Postgres-backed enqueue
    /// pushed, keyed by job id, so a later [`Self::record_cancel_at_backend_offset`]
    /// can remove precisely that mark instead of guessing which of several
    /// co-queued marks belongs to it.
    ///
    /// Bounded by [`PG_MARKS_BY_JOB_ID_CAP`]: a job that falls out (or was
    /// never entered — see that method's fallback) is not lost, it just
    /// falls back to candidate-based matching there.
    ///
    /// This table is per-process, in-memory state — in a split web/worker
    /// deployment, a web replica that only enqueues (`run_workers == false`,
    /// see `start_postgres_runtime`) never calls [`Self::record_pg_start`],
    /// so every entry it inserts would otherwise sit here until capacity
    /// eviction, regardless of whether some other replica has long since
    /// claimed and finished the job. Eviction therefore prefers an entry
    /// that is already due: Postgres never hands a row to a claimer before
    /// its own `run_at`, so an entry still in the future is *guaranteed* to
    /// be a live, uncontested "enqueued but not yet claimable" mark, while
    /// an already-due one may well have been claimed by this process or
    /// another already.
    ///
    /// "Already due" has to be judged carefully: values in this table sit on
    /// two different timelines depending on how they were enqueued — an
    /// absolute (`enqueue_at`) or relative-delay (`enqueue_in`) mark is real
    /// time (`JobClient::due_origin`'s Postgres convention), while an
    /// immediate one is this registry's own (possibly injected/virtual)
    /// clock (see [`Self::record_pg_enqueue`]). Each entry carries a
    /// [`PgMarkTimeline`] tag saying which, fixed unambiguously at
    /// insertion time, so eviction judges every mark against the one clock
    /// that actually measures it instead of guessing from its magnitude —
    /// comparing a mark against the *other*, irrelevant clock (or requiring
    /// both to agree, an earlier version of this check) can misjudge it
    /// whenever the registry clock diverges from wall time in either
    /// direction: a `FixedClock`/`TickingClock` far ahead of real time can
    /// make a genuinely-still-delayed real-time mark look "due" against the
    /// registry clock alone, while one far *behind* real time can make an
    /// already-claimed real-time mark look "not yet due" against the
    /// registry clock forever, blinding eviction to every real-timeline
    /// entry and leaving it to fall back on oldest-inserted regardless of
    /// which entry that happens to be. Falling back to oldest-inserted
    /// (matching this method's pre-existing behavior) still happens when no
    /// entry's own clock calls it due.
    pub(crate) fn note_pg_job_mark(&self, id: &str, ready_at_ms: u64, timeline: PgMarkTimeline) {
        if let Ok(mut guard) = self.queues.write() {
            if guard.pg_marks_by_job_id.len() >= PG_MARKS_BY_JOB_ID_CAP
                && !guard.pg_marks_by_job_id.contains_key(id)
            {
                let registry_now = self.now_ms();
                // Real-timeline marks follow Postgres's own clock, so read the real clock.
                #[allow(
                    clippy::disallowed_methods,
                    reason = "Real marks are measured by Postgres clock_timestamp(), a real clock"
                )]
                let real_now = u64::try_from(crate::time::Timestamp::now().as_millisecond())
                    .unwrap_or(u64::MAX);
                // Evict the oldest due entry, else the oldest overall. `pg_marks_seq_order`
                // documents why this is rarely a full scan.
                let evict_id = guard
                    .pg_marks_seq_order
                    .iter()
                    .find_map(|(_, candidate_id)| {
                        let mark = guard.pg_marks_by_job_id.get(candidate_id)?;
                        let due = match mark.timeline {
                            PgMarkTimeline::Real => mark.ms <= real_now,
                            PgMarkTimeline::Registry => mark.ms <= registry_now,
                        };
                        due.then(|| candidate_id.clone())
                    })
                    .or_else(|| guard.pg_marks_seq_order.values().next().cloned());
                if let Some(evict_id) = evict_id
                    && let Some(evicted) = guard.pg_marks_by_job_id.swap_remove(&evict_id)
                {
                    guard.pg_marks_seq_order.remove(&evicted.seq);
                }
            }
            let seq = guard.pg_marks_next_seq;
            guard.pg_marks_next_seq = guard.pg_marks_next_seq.wrapping_add(1);
            guard.pg_marks_seq_order.insert(seq, id.to_string());
            guard.pg_marks_by_job_id.insert(
                id.to_string(),
                PgMark {
                    ms: ready_at_ms,
                    timeline,
                    seq,
                },
            );
        }
    }

    /// Record that an enqueued Postgres-backed job was canceled, given the
    /// database's own measurement of its due time, and remove precisely the
    /// waiting mark that job pushed.
    ///
    /// Looks up `id` in the exact-mark table `note_pg_job_mark` populated
    /// at enqueue time first — this is unambiguous by
    /// construction, immune to two co-queued marks coincidentally landing at
    /// (or near) the same instant. Falls back to nearest-match over three
    /// candidate timelines only when no exact entry exists (evicted for
    /// capacity, or never recorded — the transactional `enqueue_on_conn`
    /// path skips registry bookkeeping entirely, by design, until its
    /// surrounding transaction commits):
    ///
    /// * an **absolute** enqueue (`enqueue_at`) stamps the registry mark with
    ///   the caller's own instant verbatim, byte-identical to `absolute_ms`
    ///   (Postgres's stored `run_at`, forwarded unchanged) — no clock read
    ///   in between, so this candidate matches it exactly;
    /// * a **relative-delay** enqueue (`enqueue_in`) stamps the mark from
    ///   `JobClient::due_origin`'s real-time reading at enqueue time, so
    ///   `real_reference_ms + offset_ms` (translating the database's
    ///   `run_at - clock_timestamp()` onto that same real timeline)
    ///   reconstructs it;
    /// * an **immediate** enqueue stamps the mark from this registry's own
    ///   injected clock (`record_enqueue`), so `self.now_ms() + offset_ms`
    ///   reconstructs it instead.
    ///
    /// The fallback mirrors [`ready_at_from_age`]'s translate-onto-a-known-timeline
    /// approach, tried against all three candidates: the nearest existing
    /// mark to *any* candidate is removed, instead of deciding a
    /// ready/scheduled category from the offset and asking this registry's
    /// internal category search to find any mark sharing it, which is only
    /// correct when every mark in the queue shares one timeline with the
    /// offset. It can still, rarely, pick an unrelated co-queued job's mark
    /// (the reason the exact lookup exists at all) — that mismatch corrects
    /// itself at the next durable-backend survey tick.
    ///
    /// An exact entry can still, in principle, be stale — a caller that
    /// pushes a waiting mark without going through `record_pg_start`/
    /// `record_pg_enqueue`'s matched clear-then-reset pair (`Self::record_start`
    /// itself, used directly by the local/redis backends, never touches
    /// `pg_marks_by_job_id` at all) could leave an entry pointing at a value
    /// no longer in the queue. The exact removal reports whether it actually
    /// removed something, and this only trusts the exact lookup when it did
    /// — a stale entry falls through to the same candidate fallback as no
    /// entry at all, rather than silently leaving the job's real mark in
    /// place.
    pub fn record_cancel_at_backend_offset(
        &self,
        name: &str,
        id: &str,
        absolute_ms: Option<u64>,
        real_reference_ms: u64,
        offset_ms: i64,
    ) {
        if let Ok(mut guard) = self.inner.write()
            && let Some(status) = guard.get_mut(name)
        {
            status.queued = status.queued.saturating_sub(1);
        }
        let exact_ms = self
            .queues
            .write()
            .ok()
            .and_then(|mut guard| {
                let removed = guard.pg_marks_by_job_id.swap_remove(id)?;
                guard.pg_marks_seq_order.remove(&removed.seq);
                Some(removed)
            })
            .map(|mark| mark.ms);
        if let Some(exact_ms) = exact_ms
            && self.pop_waiting_exact(name, exact_ms)
        {
            return;
        }
        let mut candidates: Vec<u64> = Vec::with_capacity(3);
        candidates.extend(absolute_ms);
        candidates.push(real_reference_ms.saturating_add_signed(offset_ms));
        candidates.push(self.now_ms().saturating_add_signed(offset_ms));
        self.pop_waiting_nearest(name, &candidates);
    }

    /// Drop one waiting mark for this job's queue (its wait is over).
    ///
    /// `prefer_ready` picks which mark to remove when the queue holds a mix of
    /// ready and still-scheduled marks: a starting/canceled ready job removes an
    /// already-claimable mark, while a canceled scheduled job removes a future
    /// one. If no mark in the preferred category exists we fall back to the
    /// oldest mark so every enqueue still has a matching removal (no leak).
    fn pop_waiting(&self, name: &str, prefer_ready: bool) {
        let now = self.now_ms();
        if let Ok(mut guard) = self.queues.write()
            && let Some(waiting) = guard.waiting_for_mut(name)
        {
            let idx = waiting
                .iter()
                .position(|ready_at| (*ready_at <= now) == prefer_ready)
                .or(if waiting.is_empty() { None } else { Some(0) });
            if let Some(idx) = idx {
                waiting.remove(idx);
            }
        }
    }

    /// Drop the waiting mark closest to any of `candidates`, each expressed
    /// on whatever timeline the caller resolved it against. A queue with no
    /// marks removes nothing — there is nothing to leak.
    fn pop_waiting_nearest(&self, name: &str, candidates: &[u64]) {
        if let Ok(mut guard) = self.queues.write()
            && let Some(waiting) = guard.waiting_for_mut(name)
        {
            let idx = waiting
                .iter()
                .enumerate()
                .min_by_key(|(_, ready_at)| {
                    candidates
                        .iter()
                        .map(|target| ready_at.abs_diff(*target))
                        .min()
                })
                .map(|(idx, _)| idx);
            if let Some(idx) = idx {
                waiting.remove(idx);
            }
        }
    }

    /// Drop the waiting mark equal to `exact_ms`, returning whether one was
    /// found. A no-op (returning `false`) when `exact_ms` is not present —
    /// e.g. it is a stale entry pointing at a mark something else already
    /// removed — so the caller can fall back to a heuristic guess rather
    /// than silently leaving the job's real, current mark in place.
    fn pop_waiting_exact(&self, name: &str, exact_ms: u64) -> bool {
        if let Ok(mut guard) = self.queues.write()
            && let Some(waiting) = guard.waiting_for_mut(name)
            && let Some(idx) = waiting.iter().position(|mark| *mark == exact_ms)
        {
            waiting.remove(idx);
            return true;
        }
        false
    }

    /// The raw waiting marks (epoch ms) for `name`'s queue, in push order.
    ///
    /// Test-only: asserting on this instead of [`Self::queue_snapshot`]'s
    /// depth avoids that method's own `now_ms()`-relative bucketing, which a
    /// test deliberately pinning the registry's clock far from a mark's
    /// timeline would otherwise contaminate.
    #[cfg(test)]
    pub(crate) fn waiting_marks_for_test(&self, name: &str) -> Vec<u64> {
        self.queues
            .read()
            .ok()
            .and_then(|g| {
                g.waiting
                    .get(g.queue_of(name))
                    .map(|w| w.iter().copied().collect())
            })
            .unwrap_or_default()
    }

    /// The number of entries currently held in `pg_marks_by_job_id`.
    /// Test-only: proves the bound in [`PG_MARKS_BY_JOB_ID_CAP`] actually
    /// holds without exposing the table itself.
    #[cfg(test)]
    pub(crate) fn pg_marks_len_for_test(&self) -> usize {
        self.queues.read().map_or(0, |g| g.pg_marks_by_job_id.len())
    }

    /// Whether `pg_marks_seq_order` currently mirrors `pg_marks_by_job_id`'s
    /// keys exactly (same length, same ids) — the invariant every insert and
    /// removal on that table must maintain. Test-only.
    #[cfg(test)]
    pub(crate) fn pg_marks_seq_order_is_consistent_for_test(&self) -> bool {
        self.queues.read().is_ok_and(|g| {
            g.pg_marks_seq_order.len() == g.pg_marks_by_job_id.len()
                && g.pg_marks_seq_order
                    .values()
                    .all(|id| g.pg_marks_by_job_id.contains_key(id))
        })
    }

    /// Whether `pg_marks_by_job_id` currently holds an entry for `id`.
    /// Test-only.
    #[cfg(test)]
    pub(crate) fn pg_mark_contains_id_for_test(&self, id: &str) -> bool {
        self.queues
            .read()
            .is_ok_and(|g| g.pg_marks_by_job_id.contains_key(id))
    }

    /// [`PG_MARKS_BY_JOB_ID_CAP`], for a test in another module (e.g.
    /// `job.rs`) that needs to force capacity eviction without duplicating
    /// the constant. Test-only.
    #[cfg(test)]
    #[allow(dead_code, reason = "used only by feature-gated job tests")]
    pub(crate) const fn pg_marks_cap_for_test() -> usize {
        PG_MARKS_BY_JOB_ID_CAP
    }

    /// Record a successful execution.
    pub fn record_success(&self, name: &str) {
        if let Ok(mut guard) = self.inner.write()
            && let Some(status) = guard.get_mut(name)
        {
            status.in_flight = status.in_flight.saturating_sub(1);
            status.total_successes = status.total_successes.saturating_add(1);
            status.last_error = None;
        }
    }

    /// Record a retriable failure.
    pub fn record_retry(&self, name: &str, error: &str, _attempt: u32) {
        if let Ok(mut guard) = self.inner.write()
            && let Some(status) = guard.get_mut(name)
        {
            status.in_flight = status.in_flight.saturating_sub(1);
            status.last_error = Some(error.to_string());
        }
    }

    /// Record a terminal failure.
    pub fn record_failure(&self, name: &str, error: String, dead_lettered: bool) {
        self.record_failure_inner(name, error, dead_lettered, RunStart::ThisProcess);
    }

    /// Count a start again that a newer attempt already balanced. The caller
    /// then makes the `record_*` call that ends the run, which decrements once.
    #[cfg(any(feature = "db", feature = "redis"))]
    pub(crate) fn restore_in_flight(&self, name: &str) {
        if let Ok(mut guard) = self.inner.write()
            && let Some(status) = guard.get_mut(name)
        {
            status.in_flight = status.in_flight.saturating_add(1);
        }
    }

    /// Record a terminal failure of a run this process did not start.
    /// Count the failure. Leave `in_flight` alone.
    #[cfg(any(feature = "db", feature = "redis"))]
    pub(crate) fn record_failure_not_started(
        &self,
        name: &str,
        error: String,
        dead_lettered: bool,
    ) {
        self.record_failure_inner(name, error, dead_lettered, RunStart::Elsewhere);
    }

    fn record_failure_inner(
        &self,
        name: &str,
        error: String,
        dead_lettered: bool,
        start: RunStart,
    ) {
        if let Ok(mut guard) = self.inner.write()
            && let Some(status) = guard.get_mut(name)
        {
            if start == RunStart::ThisProcess {
                status.in_flight = status.in_flight.saturating_sub(1);
            }
            status.total_failures = status.total_failures.saturating_add(1);
            status.last_error = Some(error);
            if dead_lettered {
                status.dead_letters = status.dead_letters.saturating_add(1);
            }
        }
    }

    /// Snapshot all registered jobs.
    #[must_use]
    pub fn snapshot(&self) -> HashMap<String, JobStatus> {
        self.inner
            .read()
            .map(|g| g.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default()
    }

    /// Add `count` dead letters that a trim removed.
    pub fn record_dead_letter_trimmed(&self, count: u64) {
        self.dead_letter_trimmed
            .fetch_add(count, std::sync::atomic::Ordering::Relaxed);
    }

    /// Total dead letters that trims removed in this process.
    #[must_use]
    pub fn dead_letter_trimmed_total(&self) -> u64 {
        self.dead_letter_trimmed
            .load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl Default for JobRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskRegistry {
    /// Create a new empty task registry.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RwLock::new(HashMap::new())),
            background: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    /// Record the status of the background task `name` (#3545).
    pub(crate) fn register_background(
        &self,
        name: &str,
        status: crate::background::BackgroundTaskStatus,
    ) {
        if let Ok(mut guard) = self.background.write() {
            guard.insert(name.to_owned(), status);
        }
    }

    /// Record that the background task `name` ended with `state`.
    pub(crate) fn record_background_end(
        &self,
        name: &str,
        state: crate::background::BackgroundTaskState,
        error: Option<String>,
    ) {
        if let Ok(mut guard) = self.background.write()
            && let Some(task) = guard.get_mut(name)
        {
            task.status = state;
            task.last_error = error;
        }
    }

    /// A snapshot of every background task status, by name.
    #[must_use]
    pub fn background_snapshot(&self) -> BTreeMap<String, crate::background::BackgroundTaskStatus> {
        self.background
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Register a task with its schedule description.
    pub fn register(&self, name: &str, schedule: &str) {
        self.register_scheduled(
            name,
            schedule,
            crate::task::TaskCoordination::Fleet,
            "in_process",
            "unknown",
        );
    }

    /// Register a scheduled task with scheduler coordination metadata.
    pub fn register_scheduled(
        &self,
        name: &str,
        schedule: &str,
        coordination: crate::task::TaskCoordination,
        scheduler_backend: &str,
        replica_id: &str,
    ) {
        let Ok(mut guard) = self.inner.write() else {
            return;
        };
        guard.insert(
            name.to_string(),
            TaskStatus {
                schedule: schedule.to_string(),
                coordination,
                scheduler_backend: scheduler_backend.to_string(),
                replica_id: replica_id.to_string(),
                current_leader: None,
                last_tick: None,
                last_fired_at: None,
                next_run_at: None,
                status: "idle".to_string(),
                last_run: None,
                last_duration_ms: None,
                last_result: None,
                last_error: None,
                total_runs: 0,
                total_failures: 0,
            },
        );
    }

    /// Record the replica that acquired leadership for a global task tick.
    pub fn record_leader(&self, name: &str, leader_id: &str, tick_key: &str) {
        let Ok(mut guard) = self.inner.write() else {
            return;
        };
        let Some(task) = guard.get_mut(name) else {
            return;
        };
        task.current_leader = Some(leader_id.to_string());
        task.last_tick = Some(tick_key.to_string());
    }

    /// Record that a task started running.
    pub fn record_start(&self, name: &str) {
        let Ok(mut guard) = self.inner.write() else {
            return;
        };
        let Some(task) = guard.get_mut(name) else {
            return;
        };
        task.status = "running".to_string();
        task.next_run_at = None;
    }

    /// Record the next scheduled run time for an idle task.
    pub fn record_next_run_at(&self, name: &str, next_run_at: &str) {
        let Ok(mut guard) = self.inner.write() else {
            return;
        };
        let Some(task) = guard.get_mut(name) else {
            return;
        };
        task.next_run_at = Some(next_run_at.to_string());
    }

    /// Record that a task completed successfully.
    pub fn record_success(&self, name: &str, duration_ms: u64) {
        let Ok(mut guard) = self.inner.write() else {
            return;
        };
        let Some(task) = guard.get_mut(name) else {
            return;
        };
        task.status = "idle".to_string();
        let now = crate::time::compat::rfc3339(crate::time::ambient_now());
        task.last_run = Some(now.clone());
        task.last_fired_at = Some(now);
        task.last_duration_ms = Some(duration_ms);
        task.last_result = Some("ok".to_string());
        task.last_error = None;
        task.total_runs += 1;
    }

    /// Record that a task failed.
    pub fn record_failure(&self, name: &str, duration_ms: u64, error: &str) {
        let Ok(mut guard) = self.inner.write() else {
            return;
        };
        let Some(task) = guard.get_mut(name) else {
            return;
        };
        task.status = "idle".to_string();
        let now = crate::time::compat::rfc3339(crate::time::ambient_now());
        task.last_run = Some(now.clone());
        task.last_fired_at = Some(now);
        task.last_duration_ms = Some(duration_ms);
        task.last_result = Some("failed".to_string());
        task.last_error = Some(error.to_string());
        task.total_runs += 1;
        task.total_failures += 1;
    }

    /// Get a snapshot of all task statuses.
    #[must_use]
    pub fn snapshot(&self) -> HashMap<String, TaskStatus> {
        self.inner
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

impl Default for TaskRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for TaskRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskRegistry")
            .field("count", &self.snapshot().len())
            .field("background", &self.background_snapshot().len())
            .finish()
    }
}
