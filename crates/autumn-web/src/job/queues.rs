//! Queue names, weighted schedules, cursors, limits and slots.

use std::collections::HashMap;
use std::sync::Arc;

/// The queue every job lands on when none is declared.
pub const DEFAULT_QUEUE: &str = "default";

/// Normalize a declared queue name, mapping empty/whitespace to `"default"`.
pub fn normalize_queue_name(name: &str) -> String {
    normalized_queue_name(name).to_owned()
}

/// [`normalize_queue_name`] without the copy, for callers that only look the
/// queue up (slot accounting, bucket probes, list keys).
pub fn normalized_queue_name(name: &str) -> &str {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        DEFAULT_QUEUE
    } else {
        trimmed
    }
}

/// The worker's queue drain plan: an ordered/weighted set of queues plus the
/// strict-vs-weighted strategy. Backend-agnostic and shared by all three
/// backends so priority logic lives in one place.
#[derive(Debug, Clone)]
pub struct QueueSchedule {
    /// `(name, weight)` pairs, highest priority first.
    queues: Vec<(String, u32)>,
    strict: bool,
}

impl QueueSchedule {
    /// Build a schedule from parsed `[jobs] queues` config.
    pub(crate) fn from_config(cfg: &crate::config::JobQueuesConfig) -> Self {
        let queues: Vec<(String, u32)> = cfg
            .queues
            .iter()
            .map(|q| (normalize_queue_name(&q.name), q.weight.max(1)))
            .collect();
        let queues = if queues.is_empty() {
            vec![(DEFAULT_QUEUE.to_string(), 1)]
        } else {
            queues
        };
        Self {
            queues,
            strict: cfg.strict,
        }
    }

    /// Build the effective schedule, appending any queue that a registered job
    /// declares but the operator did not configure — at lowest priority, so the
    /// job still drains instead of silently stalling. Returns the names of those
    /// unconfigured queues so the caller can log a loud warning.
    pub(crate) fn effective(
        cfg: &crate::config::JobQueuesConfig,
        declared: &[String],
    ) -> (Self, Vec<String>) {
        let mut schedule = Self::from_config(cfg);
        let mut warnings = Vec::new();
        for declared_queue in declared {
            let name = normalize_queue_name(declared_queue);
            if !schedule.queues.iter().any(|(n, _)| *n == name) {
                schedule.queues.push((name.clone(), 1));
                warnings.push(name);
            }
        }
        (schedule, warnings)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) const fn is_strict(&self) -> bool {
        self.strict
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn contains(&self, name: &str) -> bool {
        self.queues.iter().any(|(n, _)| n == name)
    }

    /// Restrict this schedule to the pinned subset (issue #1623, AC3),
    /// preserving strict/weighted ordering *within* the subset. Pin names
    /// outside the schedule are ignored. Returns the names of queues the pin
    /// leaves **without** coverage in this process, for the zero-coverage guard
    /// (AC6). An empty `pin` is a no-op returning no uncovered queues — today's
    /// single-shared-pool behavior (AC4).
    pub(crate) fn retain_pinned(&mut self, pin: &[String]) -> Vec<String> {
        let pinned: std::collections::HashSet<String> =
            pin.iter().map(|p| normalize_queue_name(p)).collect();
        if pinned.is_empty() {
            return Vec::new();
        }
        let uncovered: Vec<String> = self
            .queues
            .iter()
            .filter(|(n, _)| !pinned.contains(n))
            .map(|(n, _)| n.clone())
            .collect();
        self.queues.retain(|(n, _)| pinned.contains(n));
        uncovered
    }

    /// Queue names highest priority first.
    #[cfg_attr(not(any(test, feature = "redis")), allow(dead_code))]
    pub(crate) fn names(&self) -> Vec<String> {
        self.queues.iter().map(|(n, _)| n.clone()).collect()
    }

    /// A per-worker cursor producing each claim iteration's attempt order.
    pub(crate) fn cursor(&self) -> QueueCursor {
        let names: Arc<Vec<String>> =
            Arc::new(self.queues.iter().map(|(n, _)| n.clone()).collect());
        let order = Arc::clone(&names);
        QueueCursor {
            names,
            weights: self.queues.iter().map(|(_, w)| *w).collect(),
            current: vec![0_i64; self.queues.len()],
            strict: self.strict,
            order,
            rest_scratch: Vec::new(),
        }
    }
}

/// Per-worker draining cursor. For strict schedules it always yields the
/// configured order; for weighted schedules it uses smooth weighted round-robin
/// so each queue is served in proportion to its weight and none is ever starved.
#[derive(Debug, Clone)]
pub struct QueueCursor {
    names: Arc<Vec<String>>,
    weights: Vec<u32>,
    current: Vec<i64>,
    strict: bool,
    /// The weighted order handed out last. The next call refills it in
    /// place once the caller has dropped it. It starts out sharing `names`.
    order: Arc<Vec<String>>,
    /// Scratch for the non-chosen queue indices, reused across calls.
    rest_scratch: Vec<usize>,
}

impl QueueCursor {
    /// Ordered queue names to attempt for this claim iteration. The first entry
    /// is the queue to serve now; the rest follow (so a worker never idles while
    /// any queue has work).
    #[allow(
        clippy::indexing_slicing,
        reason = "names, weights, and current are maintained at equal length; all indices come from 0..names.len() or best < names.len()"
    )]
    pub(crate) fn next_order(&mut self) -> Arc<Vec<String>> {
        if self.strict || self.names.len() <= 1 {
            return Arc::clone(&self.names);
        }
        // Smooth weighted round-robin (nginx-style): every queue is the first
        // choice exactly `weight` times per cycle of length `sum(weights)`.
        let total: i64 = self.weights.iter().map(|w| i64::from(*w)).sum();
        let mut best = 0_usize;
        for i in 0..self.names.len() {
            // Credits stay within `sum(weights)` of zero, so these are exact; saturating
            // keeps a pathological weight config from aborting a worker mid-claim.
            self.current[i] = self.current[i].saturating_add(i64::from(self.weights[i]));
            if self.current[i] > self.current[best] {
                best = i;
            }
        }
        self.current[best] = self.current[best].saturating_sub(total);
        // Chosen queue first, then the rest by descending remaining credit.
        let mut rest = std::mem::take(&mut self.rest_scratch);
        rest.clear();
        rest.extend((0..self.names.len()).filter(|&i| i != best));
        rest.sort_by(|&a, &b| self.current[b].cmp(&self.current[a]));
        // Once the caller has dropped the previous order this `Arc` is unique, so
        // `make_mut` does not copy and `clone_from` reuses each slot's capacity. A
        // caller still holding an earlier order keeps it (copy-on-write).
        let order = Arc::make_mut(&mut self.order);
        for (slot, i) in order
            .iter_mut()
            .zip(std::iter::once(best).chain(rest.iter().copied()))
        {
            slot.clone_from(&self.names[i]);
        }
        self.rest_scratch = rest;
        Arc::clone(&self.order)
    }
}

/// Per-queue worker-pool limits derived from `[jobs] queues`: an optional
/// concurrency cap and an optional reserved-slot count per queue (issue #1623).
/// Backend-agnostic; consumed by [`QueueSlots`] on every backend.
#[derive(Debug, Clone, Default)]
pub struct QueueLimits {
    /// Max worker slots a queue may occupy at once (AC2). Absent = uncapped.
    pub(super) concurrency: HashMap<String, usize>,
    /// Worker slots dedicated to a queue that no other queue may consume (AC1).
    pub(super) reserved: HashMap<String, usize>,
}

impl QueueLimits {
    /// Extract per-queue caps/reservations from parsed `[jobs] queues`. Only
    /// positive values are recorded; `None`/`0` means "no limit".
    pub(crate) fn from_config(cfg: &crate::config::JobQueuesConfig) -> Self {
        let mut concurrency = HashMap::new();
        let mut reserved = HashMap::new();
        for q in &cfg.queues {
            let name = normalize_queue_name(&q.name);
            if let Some(c) = q.concurrency.filter(|c| *c > 0) {
                concurrency.insert(name.clone(), c);
            }
            if let Some(r) = q.reserved.filter(|r| *r > 0) {
                reserved.insert(name, r);
            }
        }
        Self {
            concurrency,
            reserved,
        }
    }

    /// Restrict the recorded caps/reservations to `queues`, dropping every
    /// entry for a queue this process does not serve (issue #1623). After queue
    /// pinning (`retain_pinned`) a process only drains the pinned subset; the
    /// reservations and caps of queues served by *other* replicas must not
    /// consume this process's shared slots. Passing the full queue set (the
    /// empty-pin case) is a no-op, so the zero-config path is untouched.
    pub(crate) fn retain_queues(&mut self, queues: &[String]) {
        let keep: std::collections::HashSet<&str> = queues.iter().map(String::as_str).collect();
        self.concurrency.retain(|q, _| keep.contains(q.as_str()));
        self.reserved.retain(|q, _| keep.contains(q.as_str()));
    }

    /// The reservation a queue actually withholds from the *other* queues'
    /// shared pool. A queue can never run more jobs than its own `concurrency`
    /// cap, so reserving beyond that cap withholds slots it can never use;
    /// clamp the effective reservation to the cap (issue #1623, P2). Uncapped
    /// queues withhold their full reservation.
    pub(super) fn effective_reserved(&self, queue: &str) -> usize {
        let reserved = self.reserved.get(queue).copied().unwrap_or(0);
        self.concurrency
            .get(queue)
            .copied()
            .map_or(reserved, |cap| reserved.min(cap))
    }

    /// Whether any cap or reservation is configured. When empty, the whole
    /// slot-accounting layer is a no-op passthrough (today's behavior, AC4).
    pub(crate) fn is_empty(&self) -> bool {
        self.concurrency.is_empty() && self.reserved.is_empty()
    }

    /// Emit a loud startup warning when the reservations can't all be honored:
    /// the sum of reserved slots exceeds `workers`, or any single queue reserves
    /// more than `workers` (issue #1623). Does not panic, exit, or clamp — the
    /// running-count ceiling still keeps total concurrency at `workers` — this
    /// only tells the operator the config is self-contradictory so they can fix
    /// it. Queues declared solely via `#[job(queue="…")]` are covered here (this
    /// runs on the real per-process worker count), not by `autumn doctor`.
    fn warn_if_oversubscribed(&self, workers: usize) {
        if self.reserved.is_empty() {
            return;
        }
        let total_reserved: usize = self.reserved.values().copied().sum();
        if total_reserved > workers {
            tracing::warn!(
                workers,
                total_reserved,
                reserved = ?self.reserved,
                "sum of per-queue reserved job slots ({total_reserved}) exceeds the worker \
                 count ({workers}); not all reservations can be honored. Reduce the `reserved` \
                 values in [jobs.queues] or raise the worker count.",
            );
        }
        for (queue, reserved) in &self.reserved {
            if *reserved > workers {
                tracing::warn!(
                    queue = %queue,
                    reserved = *reserved,
                    workers,
                    "queue '{queue}' reserves {reserved} job slot(s) but only {workers} \
                     worker(s) exist in this process; its reservation can never be fully \
                     satisfied.",
                );
            }
            // The queue can never use reserved slots beyond its cap, so the excess is
            // clamped ([`Self::effective_reserved`]) rather than withheld forever (#1623).
            if let Some(cap) = self.concurrency.get(queue).copied()
                && *reserved > cap
            {
                tracing::warn!(
                    queue = %queue,
                    reserved = *reserved,
                    concurrency = cap,
                    "queue '{queue}' reserves {reserved} job slot(s) but is capped at {cap} \
                     concurrent job(s); its reservation is clamped to {cap} so the excess is \
                     not withheld from other queues. Lower `reserved` to at most `concurrency`.",
                );
            }
        }
    }
}

/// Decide whether `queue` may claim a job **right now**, given the per-queue
/// running counts in this process, the total running count, the configured
/// [`QueueLimits`], and the process's total worker slots.
///
/// Pure and side-effect free — the unit-tested core of the per-queue worker
/// pools (issue #1623). Rules:
/// - A queue at or above its `concurrency` cap may not claim (AC2).
/// - A queue may always draw on one of its own still-unfilled `reserved` slots
///   (AC1) — a flood on another queue can never take those.
/// - Otherwise it needs a free **shared** slot: total slots, minus everything
///   already running, minus the reserved slots still pledged (unfilled) to
///   *other* queues.
/// - With no caps/reservations this reduces to "claim while any worker is
///   free", i.e. the single-shared-pool default (AC4).
pub fn queue_may_claim(
    queue: &str,
    running: &HashMap<String, usize>,
    total_running: usize,
    limits: &QueueLimits,
    total_slots: usize,
) -> bool {
    let running_here = running.get(queue).copied().unwrap_or(0);

    if let Some(cap) = limits.concurrency.get(queue)
        && running_here >= *cap
    {
        return false;
    }

    let own_reserved = limits.reserved.get(queue).copied().unwrap_or(0);
    if running_here < own_reserved {
        return true;
    }

    // Shared pool: free = total - running - reserved slots other queues have not filled.
    // Reservations are clamped to each queue's cap ([`QueueLimits::effective_reserved`]),
    // so over-reserving does not withhold the excess from everyone else (#1623).
    let reserved_for_others: usize = limits
        .reserved
        .keys()
        .filter(|name| name.as_str() != queue)
        .map(|name| {
            limits
                .effective_reserved(name)
                .saturating_sub(running.get(name).copied().unwrap_or(0))
        })
        .sum();
    total_slots
        .saturating_sub(total_running)
        .saturating_sub(reserved_for_others)
        > 0
}

/// Process-wide per-queue running-job accounting shared by every worker on a
/// backend. Filters each claim iteration's queue order down to the queues that
/// currently have a slot ([`queue_may_claim`]), and hands out RAII guards that
/// release the slot on drop (panic-safe).
#[derive(Debug)]
pub struct QueueSlots {
    total_slots: usize,
    limits: QueueLimits,
    // (per-queue running counts, total running).
    pub(super) running: std::sync::Mutex<(HashMap<String, usize>, usize)>,
}

impl QueueSlots {
    /// Build a shared tracker for `total_slots` workers and the given limits.
    pub(crate) fn new(total_slots: usize, limits: QueueLimits) -> Arc<Self> {
        // With no workers in this process (the web role) there is nothing to honor a
        // reservation with, so skip the warning.
        if total_slots > 0 {
            limits.warn_if_oversubscribed(total_slots);
        }
        Arc::new(Self {
            total_slots: total_slots.max(1),
            limits,
            running: std::sync::Mutex::new((HashMap::new(), 0)),
        })
    }

    /// Whether any cap/reservation is configured. When `false`, [`Self::claimable`]
    /// returns its input unchanged and callers can skip filtering.
    pub(crate) fn is_active(&self) -> bool {
        !self.limits.is_empty()
    }

    /// Filter `order` down to the queues that may claim right now, preserving
    /// the input order. A no-op passthrough when no limits are configured.
    ///
    /// The owned form of [`Self::claimable_borrowed`], kept for the `SQLite`
    /// poll loop, which iterates the result by value.
    #[cfg_attr(not(any(test, feature = "sqlite")), allow(dead_code))]
    pub(crate) fn claimable(&self, order: &[String]) -> Vec<String> {
        self.claimable_borrowed(order).into_owned()
    }

    /// [`Self::claimable`] without the passthrough copy: with no limits the
    /// order comes back borrowed, so the default claim loops copy nothing.
    #[allow(clippy::significant_drop_tightening)]
    pub(crate) fn claimable_borrowed<'a>(
        &self,
        order: &'a [String],
    ) -> std::borrow::Cow<'a, [String]> {
        if self.limits.is_empty() {
            return std::borrow::Cow::Borrowed(order);
        }
        let guard = self
            .running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (running, total) = &*guard;
        std::borrow::Cow::Owned(
            order
                .iter()
                .filter(|q| queue_may_claim(q, running, *total, &self.limits, self.total_slots))
                .cloned()
                .collect(),
        )
    }

    /// Record that a job on `queue` has started; the returned guard releases the
    /// slot when dropped.
    #[allow(clippy::significant_drop_tightening)]
    pub(crate) fn acquire(self: &Arc<Self>, queue: &str) -> QueueSlotGuard {
        // Without limits the running counts are never read (`claimable` and
        // `try_reserve` return early, and limits are fixed at construction), so skip
        // the bookkeeping, its lock and its key copies.
        if self.limits.is_empty() {
            return QueueSlotGuard {
                slots: Arc::clone(self),
                queue: None,
            };
        }
        {
            let mut guard = self
                .running
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (running, total) = &mut *guard;
            // Probe by borrow: the queue is tracked after its first job.
            #[allow(clippy::option_if_let_else)] // the else branch re-borrows the map mutably
            if let Some(slot) = running.get_mut(queue) {
                *slot = slot.saturating_add(1);
            } else {
                running.insert(queue.to_owned(), 1);
            }
            *total = total.saturating_add(1);
        }
        QueueSlotGuard {
            slots: Arc::clone(self),
            queue: Some(queue.to_owned()),
        }
    }

    /// Atomically reserve a slot for `queue` **before** the claim query runs,
    /// returning a guard that releases the slot on drop — or `None` when the
    /// queue may not claim right now.
    ///
    /// This closes the check-then-claim race (issue #1623): the claimability
    /// check ([`queue_may_claim`]) and the running-count increment happen under
    /// the *same* lock, so two workers can never both pass the check on one
    /// snapshot and both go on to claim, overshooting a cap or eating a slot
    /// reserved for another queue. A hard `total_running < total_slots` ceiling
    /// is also enforced so the own-reserved fast path in [`queue_may_claim`] can
    /// never push total concurrency past the worker count.
    ///
    /// When no limits are configured this is a passthrough that always succeeds
    /// (the active-path callers never take this branch — they use the fast path
    /// — and the passthrough guard counts nothing, so it is safe to hold either
    /// way).
    #[allow(clippy::significant_drop_tightening)]
    pub(crate) fn try_reserve(self: &Arc<Self>, queue: &str) -> Option<QueueSlotGuard> {
        if self.limits.is_empty() {
            return Some(self.acquire(queue));
        }
        let mut guard = self
            .running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (running, total) = &mut *guard;
        // Checked first: total in-flight never reaches the worker count, even for a queue
        // drawing on its own reserved slots.
        if *total >= self.total_slots {
            return None;
        }
        if !queue_may_claim(queue, running, *total, &self.limits, self.total_slots) {
            return None;
        }
        // Probe by borrow: the queue is tracked after its first job.
        #[allow(clippy::option_if_let_else)] // the else branch re-borrows the map mutably
        if let Some(slot) = running.get_mut(queue) {
            *slot = slot.saturating_add(1);
        } else {
            running.insert(queue.to_owned(), 1);
        }
        *total = total.saturating_add(1);
        Some(QueueSlotGuard {
            slots: Arc::clone(self),
            queue: Some(queue.to_owned()),
        })
    }
}

/// RAII release for a slot acquired via [`QueueSlots::acquire`].
pub struct QueueSlotGuard {
    slots: Arc<QueueSlots>,
    /// `None` for a slot taken with no limits configured: nothing was
    /// counted, so nothing is given back.
    queue: Option<String>,
}

impl Drop for QueueSlotGuard {
    #[allow(clippy::significant_drop_tightening)]
    fn drop(&mut self) {
        let Some(queue) = self.queue.as_deref() else {
            return;
        };
        let mut guard = self
            .slots
            .running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (running, total) = &mut *guard;
        if let Some(count) = running.get_mut(queue) {
            *count = count.saturating_sub(1);
        }
        *total = total.saturating_sub(1);
    }
}
