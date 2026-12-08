use super::execution::QueuedJob;
use super::info::JobInfo;
use super::local::{
    LocalQueueBuffer, background_task_queues, collect_declared_queues,
    effective_drained_queues_from_jobs, pin_matches_no_work, render_jobs_manifest,
    should_warn_pin_coverage,
};
use super::queues::{
    DEFAULT_QUEUE, QueueLimits, QueueSchedule, QueueSlots, normalize_queue_name,
    normalized_queue_name, queue_may_claim,
};

use super::*;
use crate::config::JobQueuesConfig;

#[test]
fn strict_schedule_drains_high_priority_first_every_iteration() {
    let cfg = JobQueuesConfig::strict_list(["critical", "default", "low"]);
    let schedule = QueueSchedule::from_config(&cfg);
    assert!(schedule.is_strict());
    let mut cursor = schedule.cursor();
    for _ in 0..10 {
        assert_eq!(
            cursor.next_order().as_slice(),
            [
                "critical".to_string(),
                "default".to_string(),
                "low".to_string()
            ]
        );
    }
}

#[test]
fn weighted_schedule_picks_each_queue_proportional_to_weight() {
    // Smooth weighted round-robin: over one full cycle (sum of weights = 7),
    // each queue is the *first* choice exactly `weight` times.
    let cfg = JobQueuesConfig::weighted([("critical", 4), ("default", 2), ("low", 1)]);
    let schedule = QueueSchedule::from_config(&cfg);
    assert!(!schedule.is_strict());
    let mut cursor = schedule.cursor();
    let mut firsts: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    for _ in 0..7 {
        let order = cursor.next_order();
        // Every iteration still lists *all* queues so a worker never idles
        // while another queue has work.
        assert_eq!(order.len(), 3, "order must include all queues: {order:?}");
        *firsts.entry(order[0].clone()).or_default() += 1;
    }
    assert_eq!(firsts.get("critical").copied(), Some(4));
    assert_eq!(firsts.get("default").copied(), Some(2));
    assert_eq!(firsts.get("low").copied(), Some(1));
}

#[test]
fn weighted_schedule_does_not_starve_low_queue() {
    // No queue may wait indefinitely: each is chosen-first within one cycle.
    let cfg = JobQueuesConfig::weighted([("critical", 100), ("low", 1)]);
    let schedule = QueueSchedule::from_config(&cfg);
    let mut cursor = schedule.cursor();
    let mut saw_low_first = false;
    for _ in 0..101 {
        if cursor.next_order()[0] == "low" {
            saw_low_first = true;
            break;
        }
    }
    assert!(
        saw_low_first,
        "low queue must be served within one weight cycle"
    );
}

#[test]
fn weighted_schedule_credits_saturate_instead_of_overflowing() {
    // The round-robin credits are `i64` arithmetic on operator-supplied `u32` weights. At
    // `u32::MAX` the credit bump and the `-= total` rebate near `i64` limits; saturating
    // math must still produce a full order instead of panicking in a debug build.
    let cfg = JobQueuesConfig::weighted([("critical", u32::MAX), ("low", u32::MAX)]);
    let schedule = QueueSchedule::from_config(&cfg);
    let mut cursor = schedule.cursor();
    for _ in 0..1_000 {
        let order = cursor.next_order();
        assert_eq!(order.len(), 2, "order must include all queues: {order:?}");
    }
}

/// The pre-reuse weighted `next_order`, copied with the cursor fields as
/// locals: a fresh `rest` and order `Vec` per call. The oracle for the
/// in-place refill.
fn reference_weighted_orders(weights: &[(&str, u32)], steps: usize) -> Vec<Vec<String>> {
    let names: Vec<String> = weights.iter().map(|(n, _)| (*n).to_string()).collect();
    let weights: Vec<u32> = weights.iter().map(|(_, w)| (*w).max(1)).collect();
    let mut current = vec![0_i64; names.len()];
    let total: i64 = weights.iter().map(|w| i64::from(*w)).sum();
    let mut out = Vec::with_capacity(steps);
    for _ in 0..steps {
        let mut best = 0_usize;
        for i in 0..names.len() {
            current[i] = current[i].saturating_add(i64::from(weights[i]));
            if current[i] > current[best] {
                best = i;
            }
        }
        current[best] = current[best].saturating_sub(total);
        let mut rest: Vec<usize> = (0..names.len()).filter(|&i| i != best).collect();
        rest.sort_by(|&a, &b| current[b].cmp(&current[a]));
        let mut order = Vec::with_capacity(names.len());
        order.push(names[best].clone());
        order.extend(rest.into_iter().map(|i| names[i].clone()));
        out.push(order);
    }
    out
}

#[test]
fn weighted_cursor_keeps_its_sequence_and_reuses_its_buffer() {
    // Hand-derived from the smooth weighted round-robin credits; one cycle
    // is sum(weights) = 7 steps.
    let expected: [[&str; 3]; 7] = [
        ["critical", "default", "low"],
        ["default", "low", "critical"],
        ["critical", "low", "default"],
        ["low", "critical", "default"],
        ["critical", "default", "low"],
        ["default", "critical", "low"],
        ["critical", "default", "low"],
    ];
    let cfg = JobQueuesConfig::weighted([("critical", 4), ("default", 2), ("low", 1)]);
    let schedule = QueueSchedule::from_config(&cfg);
    // Dropped each step: the cursor keeps the only other handle.
    let mut cursor = schedule.cursor();
    for (step, want) in expected.iter().cycle().take(14).enumerate() {
        let order = cursor.next_order();
        assert_eq!(order.as_slice(), want.as_slice(), "step {step}");
        assert_eq!(
            Arc::strong_count(&order),
            2,
            "step {step}: cursor keeps a handle"
        );
    }
    // Reused: after the first copy of `names`, each call following a dropped order refills
    // the same allocation. A fresh `Vec` would have a new address.
    let mut cursor = schedule.cursor();
    drop(cursor.next_order());
    let first = cursor.next_order();
    let buffer = first.as_ptr();
    drop(first);
    for step in 0..12 {
        let order = cursor.next_order();
        assert_eq!(order.as_ptr(), buffer, "step {step}: buffer reused");
    }
    // Held: copy-on-write leaves every earlier order intact.
    let mut cursor = schedule.cursor();
    let held: Vec<_> = (0..7).map(|_| cursor.next_order()).collect();
    for (step, (order, want)) in held.iter().zip(&expected).enumerate() {
        assert_eq!(order.as_slice(), want.as_slice(), "held step {step}");
    }
}

#[test]
fn weighted_cursor_matches_the_fresh_vec_reference() {
    // Ties, unequal name lengths (so `clone_from` grows and shrinks a
    // slot), a unicode name and weights that clamp to 1.
    let tables: [&[(&str, u32)]; 4] = [
        &[("critical", 4), ("default", 2), ("low", 1)],
        &[
            ("a", 1),
            ("a-much-longer-queue-name", 1),
            ("日本語", 3),
            ("b", 0),
        ],
        &[("x", 5), ("y", 5)],
        &[("q1", 7), ("q2", 3), ("q3", 3), ("q4", 1), ("q5", 2)],
    ];
    for weights in tables {
        let cfg = JobQueuesConfig::weighted(weights.iter().copied());
        let schedule = QueueSchedule::from_config(&cfg);
        let reference = reference_weighted_orders(weights, 64);
        let mut dropped = schedule.cursor();
        let mut held_cursor = schedule.cursor();
        let held: Vec<_> = (0..64).map(|_| held_cursor.next_order()).collect();
        for (step, want) in reference.iter().enumerate() {
            assert_eq!(*dropped.next_order(), *want, "{weights:?} step {step}");
            assert_eq!(*held[step], *want, "{weights:?} held step {step}");
        }
    }
}

#[test]
fn effective_appends_unconfigured_declared_queue_at_lowest_priority() {
    let cfg = JobQueuesConfig::strict_list(["critical", "default"]);
    let declared = vec![
        "critical".to_string(),
        "default".to_string(),
        "ghost".to_string(),
    ];
    let (schedule, warnings) = QueueSchedule::effective(&cfg, &declared);
    assert_eq!(schedule.names(), vec!["critical", "default", "ghost"]);
    assert!(schedule.contains("ghost"));
    assert_eq!(warnings, vec!["ghost".to_string()]);
}

#[test]
fn effective_has_no_warnings_when_all_declared_queues_configured() {
    let cfg = JobQueuesConfig::strict_list(["critical", "default"]);
    let declared = vec!["default".to_string(), "critical".to_string()];
    let (_schedule, warnings) = QueueSchedule::effective(&cfg, &declared);
    assert!(warnings.is_empty());
}

#[test]
fn effective_drained_queues_appends_job_declared_queues() {
    // The manifest set (#1756) is the configured queues plus every `#[job(queue = "…")]`
    // queue the runtime drains, so `doctor --strict` sees `email` when a tier pins it.
    fn handler(
        _state: AppState,
        _payload: Value,
    ) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
        Box::pin(async move { Ok(()) })
    }
    let mut jobs = HashMap::new();
    jobs.insert(
        "emailer".to_string(),
        JobInfo {
            version: 1,
            name: "emailer".to_string(),
            max_attempts: 1,
            initial_backoff_ms: 1,
            queue: "email".to_string(),
            uniqueness: None,
            concurrency: None,
            handler,
            timeout: None,
        },
    );
    let registry = Arc::new(RwLock::new(jobs));
    let cfg = JobQueuesConfig::strict_list(["critical"]);
    // As `start_local_runtime_inner` does at boot.
    let declared = collect_declared_queues(&registry);
    let drained = QueueSchedule::effective(&cfg, &declared).0.names();
    assert_eq!(drained, vec!["critical".to_string(), "email".to_string()]);
}

#[test]
fn jobs_manifest_renders_effective_drained_queues() {
    // `autumn jobs manifest` has the builder's `Vec<JobInfo>`, not the runtime registry. It
    // must compute the same set and write the TOML doctor's `resolve_declared_queues` reads.
    fn handler(
        _state: AppState,
        _payload: Value,
    ) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>> {
        Box::pin(async move { Ok(()) })
    }
    let jobs = vec![JobInfo {
        version: 1,
        name: "emailer".to_string(),
        max_attempts: 1,
        initial_backoff_ms: 1,
        queue: "email".to_string(),
        uniqueness: None,
        concurrency: None,
        handler,
        timeout: None,
    }];
    let cfg = JobQueuesConfig::strict_list(["critical"]);

    // Same as the runtime drain plan in the test above.
    assert_eq!(
        effective_drained_queues_from_jobs(&cfg, &jobs, &[]),
        vec!["critical".to_string(), "email".to_string()]
    );

    // Highest priority first, with a trailing newline.
    let manifest = render_jobs_manifest(&cfg, &jobs, &[]);
    assert_eq!(manifest, "queues = [\"critical\", \"email\"]\n");
}

// ── Queue pinning (#1623) ───────────────────────────────────────────────

#[test]
fn pin_restricts_schedule_to_the_pinned_subset() {
    let cfg = JobQueuesConfig::strict_list(["critical", "default", "low"]);
    let mut schedule = QueueSchedule::from_config(&cfg);
    let uncovered = schedule.retain_pinned(&["critical".to_string()]);
    assert_eq!(schedule.names(), vec!["critical"]);
    assert!(!schedule.contains("default"));
    assert!(!schedule.contains("low"));
    // The queues this process no longer covers are reported for the guard.
    assert_eq!(
        uncovered,
        vec!["default".to_string(), "low".to_string()],
        "uncovered queues must be surfaced for the zero-coverage guard"
    );
}

#[test]
fn empty_pin_is_a_noop_preserving_all_queues() {
    let cfg = JobQueuesConfig::strict_list(["critical", "default", "low"]);
    let mut schedule = QueueSchedule::from_config(&cfg);
    let uncovered = schedule.retain_pinned(&[]);
    assert_eq!(schedule.names(), vec!["critical", "default", "low"]);
    assert!(uncovered.is_empty(), "empty pin leaves nothing uncovered");
}

#[test]
fn pin_preserves_strict_priority_order_within_subset() {
    let cfg = JobQueuesConfig::strict_list(["critical", "default", "low"]);
    let mut schedule = QueueSchedule::from_config(&cfg);
    schedule.retain_pinned(&["low".to_string(), "critical".to_string()]);
    // Order follows the configured priority, not the order given in `pin`.
    let mut cursor = schedule.cursor();
    assert_eq!(
        cursor.next_order().as_slice(),
        ["critical".to_string(), "low".to_string()]
    );
}

#[test]
fn pin_preserves_weighted_proportions_within_subset() {
    let cfg = JobQueuesConfig::weighted([("critical", 3), ("default", 2), ("low", 1)]);
    let mut schedule = QueueSchedule::from_config(&cfg);
    schedule.retain_pinned(&["critical".to_string(), "low".to_string()]);
    let mut cursor = schedule.cursor();
    let mut firsts: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    // One cycle is the sum of the pinned weights (3 + 1 = 4).
    for _ in 0..4 {
        let order = cursor.next_order();
        assert_eq!(order.len(), 2, "only pinned queues remain: {order:?}");
        *firsts.entry(order[0].clone()).or_default() += 1;
    }
    assert_eq!(firsts.get("critical").copied(), Some(3));
    assert_eq!(firsts.get("low").copied(), Some(1));
}

#[test]
fn pin_to_unknown_queue_yields_empty_schedule_and_reports_uncovered() {
    let cfg = JobQueuesConfig::strict_list(["critical", "default"]);
    let mut schedule = QueueSchedule::from_config(&cfg);
    let uncovered = schedule.retain_pinned(&["nonexistent".to_string()]);
    assert!(schedule.names().is_empty());
    assert_eq!(
        uncovered,
        vec!["critical".to_string(), "default".to_string()]
    );
}

#[test]
fn pin_coverage_warning_gated_on_worker_role() {
    // A web replica (run_workers == false) claims no queues, so it never warns about pin
    // coverage (#1623). Doctor's coverage check is informational; this guard is the real one.
    let pin = vec!["critical".to_string()];
    assert!(
        !should_warn_pin_coverage(false, &pin),
        "web role (run_workers=false) must not warn about pin coverage"
    );
    assert!(
        should_warn_pin_coverage(true, &pin),
        "worker/combined role with a pin still evaluates coverage (AC6)"
    );
    // An empty pin leaves nothing uncovered, so no role warns.
    assert!(!should_warn_pin_coverage(true, &[]));
    assert!(!should_warn_pin_coverage(false, &[]));
}

/// A pin that names only a background task queue matches work (#3545).
#[test]
fn pin_on_a_task_queue_matches_work() {
    let pin = vec!["sync".to_owned()];
    assert!(pin_matches_no_work(&pin, true, &[]));
    assert!(!pin_matches_no_work(&pin, true, &["sync".to_owned()]));
    assert!(!pin_matches_no_work(
        &[" sync ".to_owned()],
        true,
        &["sync".to_owned()]
    ));
    assert!(pin_matches_no_work(&pin, true, &["other".to_owned()]));
    // A pin that matches a job queue is fine either way.
    assert!(!pin_matches_no_work(&pin, false, &[]));
    let state = AppState::for_test();
    assert!(background_task_queues(&state).is_empty());
    state.insert_extension(crate::background::BackgroundQueues(vec!["sync".to_owned()]));
    assert_eq!(background_task_queues(&state), ["sync"]);
}

#[test]
fn pinned_limits_drop_reservations_for_unpinned_queues() {
    // #1623: a worker pinned to `["bulk"]` must not subtract `critical`'s reservation from
    // its shared pool. With `critical.reserved = workers` that leaves bulk no slot at all.
    let cfg = JobQueuesConfig::strict_list(["critical", "bulk"]);
    let mut schedule = QueueSchedule::from_config(&cfg);
    schedule.retain_pinned(&["bulk".to_string()]);

    // Unfiltered limits deadlock bulk.
    let unfiltered = limits(&[], &[("critical", 4)]);
    let (r, total) = running(&[]);
    assert!(
        !queue_may_claim("bulk", &r, total, &unfiltered, 4),
        "unfiltered limits wrongly reserve all 4 slots for a queue this \
             process never serves, deadlocking bulk"
    );

    // Filtered to the pinned schedule, critical's reservation is gone.
    let mut filtered = limits(&[], &[("critical", 4)]);
    filtered.retain_queues(&schedule.names());
    let slots = QueueSlots::new(4, filtered);
    assert!(
        slots.try_reserve("bulk").is_some(),
        "a bulk-pinned worker must be able to claim bulk jobs"
    );
}

#[test]
fn unpinned_process_still_honors_reservations() {
    // Without a pin, `critical`'s reservation still protects it from a bulk flood.
    let cfg = JobQueuesConfig::strict_list(["critical", "bulk"]);
    let mut schedule = QueueSchedule::from_config(&cfg);
    schedule.retain_pinned(&[]);
    let mut lim = limits(&[], &[("critical", 2)]);
    lim.retain_queues(&schedule.names());
    assert_eq!(lim.reserved.get("critical").copied(), Some(2));

    // bulk cannot eat critical's 2 reserved slots out of 4.
    let (r, total) = running(&[("bulk", 2)]);
    assert!(!queue_may_claim("bulk", &r, total, &lim, 4));
    assert!(queue_may_claim("critical", &r, total, &lim, 4));
}

// ── Per-queue slot accounting core (#1623) ──────────────────────────────

fn running(pairs: &[(&str, usize)]) -> (HashMap<String, usize>, usize) {
    let map: HashMap<String, usize> = pairs.iter().map(|(n, c)| ((*n).to_string(), *c)).collect();
    let total = map.values().sum();
    (map, total)
}

fn limits(concurrency: &[(&str, usize)], reserved: &[(&str, usize)]) -> QueueLimits {
    QueueLimits {
        concurrency: concurrency
            .iter()
            .map(|(n, c)| ((*n).to_string(), *c))
            .collect(),
        reserved: reserved
            .iter()
            .map(|(n, r)| ((*n).to_string(), *r))
            .collect(),
    }
}

#[test]
fn zero_config_claims_whenever_a_worker_is_free() {
    // No caps or reservations: one shared pool.
    let lim = QueueLimits::default();
    let (r, total) = running(&[("bulk", 3)]);
    assert!(queue_may_claim("critical", &r, total, &lim, 4));
    let (r, total) = running(&[("bulk", 4)]);
    assert!(
        !queue_may_claim("critical", &r, total, &lim, 4),
        "no free worker slots => cannot claim"
    );
}

#[test]
fn concurrency_cap_blocks_a_queue_at_its_limit() {
    let lim = limits(&[("bulk", 2)], &[]);
    let (r, total) = running(&[("bulk", 1)]);
    assert!(queue_may_claim("bulk", &r, total, &lim, 8));
    let (r, total) = running(&[("bulk", 2)]);
    assert!(
        !queue_may_claim("bulk", &r, total, &lim, 8),
        "bulk at its cap of 2 must not claim a third slot"
    );
    // Other queues are unaffected by bulk's cap.
    assert!(queue_may_claim("critical", &r, total, &lim, 8));
}

#[test]
fn reserved_slots_protect_a_queue_from_a_flood() {
    // `critical` reserves 2 of 4 slots; a `bulk` flood fills only the 2 shared ones.
    let lim = limits(&[], &[("critical", 2)]);

    let (r, total) = running(&[("bulk", 2)]);
    assert!(
        !queue_may_claim("bulk", &r, total, &lim, 4),
        "bulk cannot consume critical's reserved slots"
    );
    assert!(
        queue_may_claim("critical", &r, total, &lim, 4),
        "critical is promptly served from its reserved capacity despite the flood"
    );

    // Once critical fills its reservation it competes for shared slots only.
    let (r, total) = running(&[("bulk", 2), ("critical", 2)]);
    assert!(!queue_may_claim("critical", &r, total, &lim, 4));
}

#[test]
fn shared_pool_fallback_after_reservations_are_accounted() {
    // 5 slots, critical reserves 2: bulk has 3 shared slots.
    let lim = limits(&[], &[("critical", 2)]);
    let (r, total) = running(&[]);
    assert!(queue_may_claim("bulk", &r, total, &lim, 5));
    let (r, total) = running(&[("bulk", 3)]);
    assert!(!queue_may_claim("bulk", &r, total, &lim, 5));
    assert!(queue_may_claim("critical", &r, total, &lim, 5));
}

#[test]
fn cap_and_reserved_combined_on_one_queue() {
    let lim = limits(&[("critical", 2)], &[("critical", 1)]);
    let (r, total) = running(&[("critical", 1)]);
    assert!(queue_may_claim("critical", &r, total, &lim, 4));
    let (r, total) = running(&[("critical", 2)]);
    // At its cap, blocked even though slots are free.
    assert!(!queue_may_claim("critical", &r, total, &lim, 4));
}

#[test]
fn reserved_is_clamped_to_own_concurrency_cap() {
    // #1623: `critical` reserves 4 but is capped at 2, so it can never use the other 2.
    // Those must not be withheld from the shared pool: bulk runs up to 8 - min(4, 2) = 6.
    let lim = limits(&[("critical", 2)], &[("critical", 4)]);

    let (r, total) = running(&[("critical", 1)]);
    assert!(
        queue_may_claim("critical", &r, total, &lim, 8),
        "critical draws on its reserved capacity below its cap"
    );
    let (r, total) = running(&[("critical", 2)]);
    assert!(
        !queue_may_claim("critical", &r, total, &lim, 8),
        "critical is capped at 2 even though it reserved 4"
    );

    for b in 0..6 {
        let (r, total) = running(&[("critical", 2), ("bulk", b)]);
        assert!(
            queue_may_claim("bulk", &r, total, &lim, 8),
            "bulk must claim slot #{} (excess reservation must not be withheld)",
            b + 1
        );
    }
    let (r, total) = running(&[("critical", 2), ("bulk", 6)]);
    assert!(
        !queue_may_claim("bulk", &r, total, &lim, 8),
        "all 8 worker slots are full"
    );
}

#[test]
fn effective_reserved_clamps_reservation_to_the_cap() {
    // A queue withholds min(reserved, concurrency) from the others. reserved > concurrency
    // is the config that also triggers the oversubscription warning.
    let over = limits(&[("critical", 2)], &[("critical", 4)]);
    assert_eq!(over.effective_reserved("critical"), 2);
    let uncapped = limits(&[], &[("critical", 4)]);
    assert_eq!(uncapped.effective_reserved("critical"), 4);
    let under = limits(&[("critical", 4)], &[("critical", 2)]);
    assert_eq!(under.effective_reserved("critical"), 2);
    let none = limits(&[("critical", 2)], &[]);
    assert_eq!(none.effective_reserved("critical"), 0);
}

#[test]
fn queue_slots_filters_claimable_order_and_releases_on_drop() {
    let slots = QueueSlots::new(2, limits(&[("bulk", 1)], &[]));
    let order = vec!["bulk".to_string(), "critical".to_string()];
    assert_eq!(slots.claimable(&order), order);
    let guard = slots.acquire("bulk");
    assert_eq!(slots.claimable(&order), vec!["critical".to_string()]);
    drop(guard);
    assert_eq!(slots.claimable(&order), order);
}

#[test]
fn queue_slots_passthrough_when_no_limits() {
    let slots = QueueSlots::new(4, QueueLimits::default());
    assert!(!slots.is_active());
    let order = vec!["a".to_string(), "b".to_string()];
    let _g = slots.acquire("a");
    assert_eq!(slots.claimable(&order), order);
}

#[test]
fn queue_slots_passthrough_borrows_the_order() {
    let slots = QueueSlots::new(4, QueueLimits::default());
    let order = vec!["a".to_string(), "b".to_string()];
    let passthrough = slots.claimable_borrowed(&order);
    assert!(matches!(passthrough, std::borrow::Cow::Borrowed(_)));
    assert_eq!(&*passthrough, order.as_slice());
    let capped = QueueSlots::new(2, limits(&[("a", 1)], &[]));
    let _a = capped.acquire("a");
    let filtered = capped.claimable_borrowed(&order);
    assert!(matches!(filtered, std::borrow::Cow::Owned(_)));
    assert_eq!(&*filtered, ["b".to_string()].as_slice());
    assert_eq!(capped.claimable(&order), vec!["b".to_string()]);
}

#[test]
#[allow(
    clippy::significant_drop_tightening,
    reason = "the assertions inspect the state under the one lock they read"
)]
fn queue_slots_passthrough_skips_bookkeeping() {
    let slots = QueueSlots::new(4, QueueLimits::default());
    let acquired = slots.acquire("a");
    let reserved = slots.try_reserve("b").expect("no limits: always reserves");
    {
        let guard = slots.running.lock().unwrap();
        assert!(guard.0.is_empty(), "no per-queue key without limits");
        assert_eq!(guard.1, 0);
    }
    drop((acquired, reserved));
    // Nothing was counted, so the drops give nothing back.
    let guard = slots.running.lock().unwrap();
    assert!(guard.0.is_empty());
    assert_eq!(guard.1, 0);
}

#[test]
#[allow(
    clippy::significant_drop_tightening,
    reason = "the assertions inspect the state under the one lock they read"
)]
fn queue_slots_reacquire_of_a_tracked_queue_counts_and_releases() {
    let slots = QueueSlots::new(4, limits(&[("bulk", 3)], &[]));
    let first = slots.acquire("bulk");
    // The second take hits the already-tracked key (borrowed probe).
    let second = slots.try_reserve("bulk").expect("under the cap");
    {
        let guard = slots.running.lock().unwrap();
        assert_eq!(guard.0.get("bulk").copied(), Some(2));
        assert_eq!(guard.1, 2);
    }
    drop(first);
    assert_eq!(
        slots.running.lock().unwrap().0.get("bulk").copied(),
        Some(1)
    );
    // A guard dropped during a panic releases its slot too.
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _held = second;
        panic!("job panicked while holding its slot");
    }));
    assert!(unwound.is_err());
    let guard = slots.running.lock().unwrap();
    assert_eq!(guard.0.get("bulk").copied(), Some(0));
    assert_eq!(guard.1, 0);
}

#[test]
fn normalized_queue_name_matches_normalize_queue_name() {
    // Expected values, not one function checked against the other:
    // `normalize_queue_name` is `normalized_queue_name(..).to_owned()`.
    for (raw, want) in [
        ("", "default"),
        (" ", "default"),
        ("  \t\n", "default"),
        ("mail", "mail"),
        (" mail ", "mail"),
        ("\tmail\n", "mail"),
        ("default", "default"),
        (" default ", "default"),
        ("a b", "a b"),
        ("日本語", "日本語"),
        (" ünï ", "ünï"),
    ] {
        assert_eq!(normalized_queue_name(raw), want, "{raw:?}");
        assert_eq!(normalize_queue_name(raw), want, "{raw:?}");
    }
    assert_eq!(normalized_queue_name("   "), DEFAULT_QUEUE);
}

fn buffered(id: &str, queue: &str) -> QueuedJob {
    QueuedJob {
        id: id.to_owned(),
        name: "probe".to_owned(),
        queue: queue.to_owned(),
        payload: serde_json::Value::Null,
        attempt: 1,
        max_attempts: 1,
        initial_backoff_ms: 0,
        tenant: None,
        cost_waited: false,
        #[cfg(feature = "telemetry-otlp")]
        traceparent: None,
        #[cfg(feature = "telemetry-otlp")]
        tracestate: None,
    }
}

#[test]
fn local_buffer_push_normalizes_onto_one_bucket_per_queue() {
    let buffer = LocalQueueBuffer::new();
    buffer.push(buffered("1", "mail"));
    // Trimmed onto the existing bucket, through the borrowed-key probe.
    buffer.push(buffered("2", " mail "));
    // Blank names land on the default queue.
    buffer.push(buffered("3", "  "));
    assert_eq!(buffer.inner.lock().unwrap().len(), 2);
    assert_eq!(
        buffer.try_pop_from("mail").map(|j| j.id),
        Some("1".to_owned())
    );
    assert_eq!(
        buffer.try_pop_from("mail").map(|j| j.id),
        Some("2".to_owned())
    );
    assert!(buffer.try_pop_from("mail").is_none());
    assert_eq!(
        buffer.try_pop_from(DEFAULT_QUEUE).map(|j| j.id),
        Some("3".to_owned())
    );
}

#[test]
#[allow(
    clippy::significant_drop_tightening,
    reason = "the assertions inspect the state under the one lock they read"
)]
fn local_fair_buffer_push_normalizes_onto_one_bucket_per_queue() {
    let buffer = LocalQueueBuffer::with_tenant_fairness();
    buffer.push(buffered("1", "mail"));
    buffer.push(buffered("2", " mail "));
    buffer.push(buffered("3", ""));
    let mut names = buffer.fair_queue_names();
    names.sort();
    assert_eq!(names, vec![DEFAULT_QUEUE.to_string(), "mail".to_string()]);
    let fair = buffer.fair.as_ref().expect("fair buffer").lock().unwrap();
    assert_eq!(fair.get("mail").map(tenant_lanes::FairBucket::len), Some(2));
}

#[test]
fn local_buffer_fallback_sweep_respects_the_allowed_order() {
    let buffer = LocalQueueBuffer::new();
    buffer.push(buffered("1", "other"));
    let order = vec!["mail".to_string()];
    assert!(
        buffer.try_pop(&order, Some(order.as_slice())).is_none(),
        "pinned: no sweep outside the order"
    );
    let widened = vec!["mail".to_string(), "other".to_string()];
    assert!(
        buffer.try_pop(&order, Some(widened.as_slice())).is_some(),
        "a queue in the allowed set is swept"
    );
    buffer.push(buffered("2", "other"));
    assert!(
        buffer.try_pop(&order, None).is_some(),
        "unpinned: the sweep drains it"
    );
}

#[test]
fn queue_limits_from_config_reads_caps_and_reservations() {
    #[derive(serde::Deserialize)]
    struct Wrap {
        jobs: crate::config::JobConfig,
    }
    let toml = r"
[jobs.queues]
critical = { weight = 3, reserved = 2 }
bulk = { weight = 1, concurrency = 4 }
default = 1
";
    let wrap: Wrap = toml::from_str(toml).unwrap();
    let lim = QueueLimits::from_config(&wrap.jobs.queues);
    assert_eq!(lim.reserved.get("critical").copied(), Some(2));
    assert_eq!(lim.concurrency.get("bulk").copied(), Some(4));
    // `default = 1` is a bare weight: no cap, no reservation.
    assert!(!lim.concurrency.contains_key("default"));
    assert!(!lim.reserved.contains_key("default"));
}

/// Concurrency stress for the atomic reserve-then-claim primitive (#1623).
/// Many tasks flood `bulk`/`default` through
/// [`QueueSlots::try_reserve`] while a guardian repeatedly reserves
/// `critical`. Because the claimability check and the running-count
/// increment happen under one lock, the invariants below must hold under
/// real multi-threaded contention:
/// - the number of concurrently-held `bulk` guards never exceeds its cap (2);
/// - the total number of concurrently-held guards never exceeds `workers` (3);
/// - `critical`'s reserved slot is always claimable while others flood.
///
/// A non-atomic design (check `queue_may_claim`, then `acquire` in a separate
/// lock section) would let two flood tasks both pass the check on the same
/// snapshot and both increment — overshooting the cap / total and stealing
/// `critical`'s reserved slot. The peak trackers and the failure counter
/// below catch exactly that.
#[allow(clippy::too_many_lines)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn try_reserve_upholds_caps_and_reservations_under_concurrency() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    fn bump_peak(peak: &AtomicUsize, value: usize) {
        let mut current = peak.load(Ordering::Relaxed);
        while value > current {
            match peak.compare_exchange_weak(current, value, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => break,
                Err(observed) => current = observed,
            }
        }
    }

    // 3 workers; `bulk` capped at 2; `critical` reserves 1 dedicated slot.
    let slots = QueueSlots::new(3, limits(&[("bulk", 2)], &[("critical", 1)]));

    let total_held = Arc::new(AtomicUsize::new(0));
    let bulk_held = Arc::new(AtomicUsize::new(0));
    let total_peak = Arc::new(AtomicUsize::new(0));
    let bulk_peak = Arc::new(AtomicUsize::new(0));
    let critical_failures = Arc::new(AtomicUsize::new(0));
    let critical_attempts = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));

    let mut handles = Vec::new();

    // Flood tasks: hammer `bulk` and `default` (never `critical`).
    for i in 0..8 {
        let slots = Arc::clone(&slots);
        let total_held = Arc::clone(&total_held);
        let bulk_held = Arc::clone(&bulk_held);
        let total_peak = Arc::clone(&total_peak);
        let bulk_peak = Arc::clone(&bulk_peak);
        let stop = Arc::clone(&stop);
        let queue = if i % 2 == 0 { "bulk" } else { "default" };
        handles.push(tokio::spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                if let Some(guard) = slots.try_reserve(queue) {
                    let now_total = total_held.fetch_add(1, Ordering::SeqCst) + 1;
                    bump_peak(&total_peak, now_total);
                    if queue == "bulk" {
                        let now_bulk = bulk_held.fetch_add(1, Ordering::SeqCst) + 1;
                        bump_peak(&bulk_peak, now_bulk);
                    }
                    assert!(
                        total_held.load(Ordering::SeqCst) <= 3,
                        "total concurrent guards exceeded the worker count"
                    );
                    assert!(
                        bulk_held.load(Ordering::SeqCst) <= 2,
                        "bulk concurrent guards exceeded its cap"
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                    if queue == "bulk" {
                        bulk_held.fetch_sub(1, Ordering::SeqCst);
                    }
                    total_held.fetch_sub(1, Ordering::SeqCst);
                    drop(guard);
                }
                tokio::task::yield_now().await;
            }
        }));
    }

    // A single `critical` task never exceeds its reservation of 1, so its `try_reserve` must
    // always succeed despite the flood.
    {
        let slots = Arc::clone(&slots);
        let stop = Arc::clone(&stop);
        let critical_failures = Arc::clone(&critical_failures);
        let critical_attempts = Arc::clone(&critical_attempts);
        handles.push(tokio::spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                critical_attempts.fetch_add(1, Ordering::SeqCst);
                match slots.try_reserve("critical") {
                    Some(guard) => {
                        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                        drop(guard);
                    }
                    None => {
                        critical_failures.fetch_add(1, Ordering::SeqCst);
                    }
                }
                tokio::task::yield_now().await;
            }
        }));
    }

    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    stop.store(true, Ordering::Relaxed);
    for handle in handles {
        handle
            .await
            .expect("stress task panicked (invariant violated)");
    }

    // Proves the run was actually concurrent.
    assert!(
        total_peak.load(Ordering::SeqCst) >= 2,
        "test did not observe concurrent reservations; peak = {}",
        total_peak.load(Ordering::SeqCst)
    );
    assert!(
        bulk_peak.load(Ordering::SeqCst) >= 1,
        "bulk was never reserved"
    );
    assert!(
        bulk_peak.load(Ordering::SeqCst) <= 2,
        "bulk peak concurrency {} exceeded its cap of 2",
        bulk_peak.load(Ordering::SeqCst)
    );
    assert!(
        total_peak.load(Ordering::SeqCst) <= 3,
        "total peak concurrency {} exceeded the worker count of 3",
        total_peak.load(Ordering::SeqCst)
    );
    assert!(
        critical_attempts.load(Ordering::SeqCst) > 0,
        "guardian never attempted a reservation"
    );
    assert_eq!(
        critical_failures.load(Ordering::SeqCst),
        0,
        "critical's reserved slot was stolen by the flood {} time(s)",
        critical_failures.load(Ordering::SeqCst)
    );
}
