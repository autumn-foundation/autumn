use std::collections::HashMap;
use std::sync::Arc;

use axum::Json;
use axum::http::StatusCode;

use super::config_props::ConfigProperties;
use super::endpoints::should_redact;
use super::health_indicator::HealthIndicatorRegistry;
use super::log_levels::{LogLevelChange, LogLevels};
use super::metrics_source::{
    MetricFamily, MetricKind, MetricSample, MetricsSource, MetricsSourceRegistry,
};
use super::ops::{
    LogfileQuery, ReplayRequest, derivation_report, graph_response, logfile_endpoint,
    webhooks_replay_endpoint,
};
use super::prometheus::{
    BUILTIN_METRIC_FAMILY_NAMES, escape_help_text, format_sample_value, is_valid_label_name,
    is_valid_metric_name, write_builtin_circuit_breaker_metrics,
};
use super::registry::{
    JobRegistry, PG_MARKS_BY_JOB_ID_CAP, PgMarkTimeline, TaskRegistry, WaitingMark, now_epoch_ms,
    ready_at_from_age,
};
use super::router::{
    ActuatorExposure, actuator_endpoint_paths, actuator_mutating_routes, actuator_route_glob,
    actuator_route_path, actuator_router, actuator_router_with_prefix,
};

use super::*;

/// The UTC instant at the given wall clock time.
fn utc_instant(y: i16, mo: i8, d: i8, h: i8, mi: i8, sec: i8) -> crate::time::Timestamp {
    crate::time::civil::date(y, mo, d)
        .at(h, mi, sec, 0)
        .to_zoned_datetime(crate::time::tz::TimeZone::UTC)
        .expect("a valid UTC date-time")
        .timestamp()
}
use crate::config::AutumnConfig;

#[test]
fn task_registry_flow() {
    let registry = TaskRegistry::new();

    registry.register_scheduled(
        "my_task",
        "0 * * * * *",
        crate::task::TaskCoordination::Fleet,
        "mock",
        "node-1",
    );
    let snap1 = registry.snapshot();
    assert_eq!(snap1.get("my_task").unwrap().total_runs, 0);

    registry.record_leader("my_task", "node-1", "mock_tick");
    let snap3 = registry.snapshot();
    assert_eq!(
        snap3.get("my_task").unwrap().current_leader.as_deref(),
        Some("node-1")
    );

    registry.record_start("my_task");
    let snap4 = registry.snapshot();
    assert_eq!(snap4.get("my_task").unwrap().status, "running");

    registry.record_next_run_at("my_task", "tomorrow");
    let snap5 = registry.snapshot();
    assert_eq!(
        snap5.get("my_task").unwrap().next_run_at.as_deref(),
        Some("tomorrow")
    );

    registry.record_success("my_task", 100);
    let snap6 = registry.snapshot();
    assert_eq!(snap6.get("my_task").unwrap().total_runs, 1);
    assert_eq!(snap6.get("my_task").unwrap().last_error, None);

    registry.record_failure("my_task", 150, "error message");
    let snap7 = registry.snapshot();
    assert_eq!(snap7.get("my_task").unwrap().total_runs, 2);
    assert_eq!(snap7.get("my_task").unwrap().total_failures, 1);
    assert_eq!(
        snap7.get("my_task").unwrap().last_error.as_deref(),
        Some("error message")
    );

    let registry2 = TaskRegistry::default();
    assert!(registry2.snapshot().is_empty());
}
#[test]
fn job_registry_flow() {
    let registry = JobRegistry::new();

    registry.register("my_job");
    let snap1 = registry.snapshot();
    assert_eq!(snap1.get("my_job").unwrap().queued, 0);

    registry.record_enqueue("my_job");
    let snap2 = registry.snapshot();
    assert_eq!(snap2.get("my_job").unwrap().queued, 1);

    registry.record_start("my_job");
    let snap3 = registry.snapshot();
    assert_eq!(snap3.get("my_job").unwrap().queued, 0);
    assert_eq!(snap3.get("my_job").unwrap().in_flight, 1);

    registry.record_retry("my_job", "timeout", 1);
    let snap4 = registry.snapshot();
    assert_eq!(snap4.get("my_job").unwrap().in_flight, 0);
    assert_eq!(
        snap4.get("my_job").unwrap().last_error.as_deref(),
        Some("timeout")
    );

    registry.record_enqueue("my_job");
    registry.record_start("my_job");
    registry.record_success("my_job");
    let snap5 = registry.snapshot();
    assert_eq!(snap5.get("my_job").unwrap().in_flight, 0);
    assert_eq!(snap5.get("my_job").unwrap().total_successes, 1);
    assert_eq!(snap5.get("my_job").unwrap().last_error, None);

    registry.record_enqueue("my_job");
    registry.record_cancel("my_job");
    let snap6 = registry.snapshot();
    assert_eq!(snap6.get("my_job").unwrap().queued, 0);
    assert_eq!(snap6.get("my_job").unwrap().in_flight, 0);

    registry.record_enqueue("my_job");
    registry.record_start("my_job");
    registry.record_failure("my_job", "failure".to_string(), true);
    let snap7 = registry.snapshot();
    assert_eq!(snap7.get("my_job").unwrap().in_flight, 0);
    assert_eq!(snap7.get("my_job").unwrap().total_failures, 1);
    assert_eq!(snap7.get("my_job").unwrap().dead_letters, 1);
    assert_eq!(
        snap7.get("my_job").unwrap().last_error.as_deref(),
        Some("failure")
    );

    let registry2 = JobRegistry::default();
    let snap8 = registry2.snapshot();
    assert!(snap8.is_empty());
}

#[test]
fn job_registry_tracks_per_queue_depth_and_oldest_age() {
    let registry = JobRegistry::new();
    registry.register_on_queue("reset_email", "critical");
    registry.register_on_queue("reindex", "bulk");

    registry.record_enqueue("reset_email");
    registry.record_enqueue("reset_email");
    registry.record_enqueue("reindex");

    let queues = registry.queue_snapshot();
    assert_eq!(queues.get("critical").unwrap().depth, 2);
    assert_eq!(queues.get("bulk").unwrap().depth, 1);
    // After a real (small) interval, the oldest waiting job's age is
    // strictly positive — the snapshot measures elapsed wait time.
    std::thread::sleep(std::time::Duration::from_millis(5));
    assert!(
        registry
            .queue_snapshot()
            .get("critical")
            .unwrap()
            .oldest_waiting_age_ms
            > 0,
        "a job waiting for ~5ms must report a positive age"
    );

    registry.record_start("reset_email");
    assert_eq!(registry.queue_snapshot().get("critical").unwrap().depth, 1);

    registry.record_start("reset_email");
    registry.record_start("reindex");
    let drained = registry.queue_snapshot();
    assert_eq!(drained.get("critical").unwrap().depth, 0);
    assert_eq!(drained.get("critical").unwrap().oldest_waiting_age_ms, 0);
    assert_eq!(drained.get("bulk").unwrap().depth, 0);
}

#[test]
fn job_registry_unregistered_name_counts_on_the_default_queue() {
    // Never registered: the first enqueue inserts the name's status and
    // the `default` queue's marks; later ones hit both by borrow.
    let registry = JobRegistry::new();
    registry.record_enqueue("ghost");
    registry.record_enqueue("ghost");
    assert_eq!(registry.snapshot().get("ghost").unwrap().queued, 2);
    assert_eq!(registry.queue_snapshot().get("default").unwrap().depth, 2);
    assert_eq!(registry.waiting_marks_for_test("ghost").len(), 2);
    registry.record_start("ghost");
    assert_eq!(registry.queue_snapshot().get("default").unwrap().depth, 1);
    let status = registry.snapshot().get("ghost").cloned().unwrap();
    assert_eq!((status.queued, status.in_flight), (1, 1));
    registry.record_enqueue("fresh");
    let fresh = registry.snapshot().get("fresh").cloned().unwrap();
    assert_eq!(fresh.queued, 1);
    assert_eq!(fresh.in_flight, 0);
    assert_eq!(fresh.total_successes, 0);
    assert!(fresh.last_error.is_none());
}

#[test]
fn job_registry_registered_queue_marks_stay_on_that_queue() {
    let registry = JobRegistry::new();
    registry.register_on_queue("send_email", "mail");
    // The queue's mark list exists from registration, so every enqueue is
    // a borrowed hit, and nothing leaks onto `default`.
    for _ in 0..3 {
        registry.record_enqueue("send_email");
    }
    let queues = registry.queue_snapshot();
    assert_eq!(queues.get("mail").unwrap().depth, 3);
    assert!(!queues.contains_key("default"));
    assert_eq!(registry.waiting_marks_for_test("send_email").len(), 3);
    registry.record_start("send_email");
    registry.record_start("send_email");
    assert_eq!(registry.queue_snapshot().get("mail").unwrap().depth, 1);
    assert_eq!(registry.snapshot().get("send_email").unwrap().in_flight, 2);
}

/// Clones share marks, so they must share the clock that judges them.
///
/// `queues` is behind an `Arc`, so every clone of a registry sees one set of
/// waiting marks. When the clock was a per-handle field, installing one on a
/// handle cloned *after* the fact left the older clone reading those same
/// marks against `SystemClock` — the two then reported different ready
/// depths, and years of waiting age, for identical state.
#[test]
fn installing_a_clock_reaches_registry_clones() {
    // Clone before the clock is installed.
    let registry = JobRegistry::new();
    let earlier_clone = registry.clone();
    registry.register_on_queue("probe", "default");

    // An epoch behind real time, like a sim epoch: a deadline a minute past it is years behind
    // a real-clock reading, so a clone reading real time would call it ready while the injected
    // clock calls it scheduled. An epoch ahead of real time would prove nothing.
    let epoch = utc_instant(2020, 1, 1, 0, 0, 0);
    let registry = registry.with_clock(std::sync::Arc::new(crate::time::FixedClock::at(epoch)));

    // A job due a minute after the injected epoch: scheduled, not ready.
    let ready_at = u64::try_from(epoch.as_millisecond()).unwrap() + 60_000;
    registry.record_enqueue_scheduled("probe", ready_at);

    let through_new = registry.queue_snapshot();
    let through_old = earlier_clone.queue_snapshot();
    assert_eq!(
        through_new["default"].depth, 0,
        "the handle that installed the clock sees a scheduled job"
    );
    assert_eq!(
        through_old["default"].depth, through_new["default"].depth,
        "a clone taken before the clock was installed must judge the shared \
             marks identically; it read them against the real clock and saw a \
             ready job that cannot run"
    );
    assert_eq!(
        through_old["default"].oldest_waiting_age_ms, through_new["default"].oldest_waiting_age_ms,
        "and must report the same waiting age, not a decade of it"
    );
}

/// A surveyed age must survive the round trip onto the registry's clock,
/// however far that clock sits from real time.
///
/// The Postgres survey computes the age in SQL (`NOW() - MIN(run_at)`, both
/// operands on the database clock) and rebases it with `ready_at_from_age`.
/// The registry then freshens it as `registry_now - ready_at`. Subtracting a
/// raw database `MIN(run_at)` from the injected clock instead — what this
/// branch briefly did — reports years of waiting age when the clock is
/// pinned ahead of the database, or zero when it is behind.
#[test]
fn a_surveyed_age_survives_the_rebase_onto_the_registry_clock() {
    // The database reports its oldest ready job has waited 5s.
    const DB_AGE_MS: u64 = 5_000;

    // A clock pinned far from real time in each direction, so a leaked
    // real-vs-injected subtraction cannot coincidentally pass.
    for year in [1999, 2036] {
        let epoch = utc_instant(year, 6, 1, 12, 0, 0);
        let registry =
            JobRegistry::new().with_clock(std::sync::Arc::new(crate::time::FixedClock::at(epoch)));
        registry.register_on_queue("probe", "default");

        let registry_now = u64::try_from(epoch.as_millisecond()).unwrap();
        let survey = HashMap::from([(
            "default".to_string(),
            (3u64, Some(ready_at_from_age(registry_now, DB_AGE_MS))),
        )]);
        registry.set_queue_depth_gauges(&survey);

        let snapshot = registry.queue_snapshot();
        let status = &snapshot["default"];
        assert_eq!(status.depth, 3, "the survey's depth is authoritative");
        assert_eq!(
            status.oldest_waiting_age_ms, DB_AGE_MS,
            "the database-computed age must come back unchanged with the \
                 registry clock at {year}; got {}ms",
            status.oldest_waiting_age_ms
        );
    }
}

/// When no exact mark was recorded for a job's id (the fallback path —
/// e.g. it was never noted, or was evicted from
/// [`JobRegistry::note_pg_job_mark`]'s bounded table), an admin-cancel
/// must still find the correct waiting mark whichever of three
/// timelines it lives on: an absolute `enqueue_at` mark (matched exactly
/// by `run_at`'s own value), a relative-delay `enqueue_in` mark (stamped
/// from real time via `due_origin()`, reconstructed from
/// `real_reference_ms + offset_ms`), or an immediate-enqueue mark
/// (stamped from this registry's own clock, reconstructed from
/// `self.now_ms() + offset_ms`) — regardless of what this registry's own
/// injected clock reads, since only the immediate case actually lives on
/// it.
///
/// Mirrors `ready_at_from_age`'s translate-onto-a-known-timeline
/// approach, tried against all three candidates. A category decided on
/// the backend's clock and matched against marks judged on the
/// registry's own *separate* clock (`pop_waiting`) can disagree about a
/// boundary; trying each mark's own plausible timeline directly cannot.
#[test]
fn cancel_at_backend_offset_falls_back_to_the_nearest_of_its_three_timelines() {
    // An arbitrary backend `clock_timestamp()` reading, unrelated to either registry clock.
    const BACKEND_NOW_MS: u64 = 1_800_000_000_000;
    // An arbitrary absolute due-at for an `enqueue_at` mark, far from every other value.
    const ABSOLUTE_MARK_MS: u64 = 9_999_999_999_999;

    for year in [1999, 2036] {
        let epoch = utc_instant(year, 6, 1, 12, 0, 0);
        let epoch_ms = u64::try_from(epoch.as_millisecond()).unwrap();
        let registry =
            JobRegistry::new().with_clock(std::sync::Arc::new(crate::time::FixedClock::at(epoch)));
        registry.register_on_queue("immediate_job", "mail");
        registry.register_on_queue("relative_job", "mail");
        registry.register_on_queue("absolute_job", "mail");

        // One mark per timeline, as each enqueue shape stamps a Postgres job's mark. The plain
        // enqueue methods note no exact mark, so every cancel below goes through the candidate
        // fallback. Checked via `waiting_marks_for_test`: `queue_snapshot` buckets marks
        // against the pinned clock and would misjudge marks from another timeline as not ready.
        registry.record_enqueue("immediate_job");
        registry.record_enqueue_scheduled("relative_job", BACKEND_NOW_MS + 3_600_000);
        registry.record_enqueue_scheduled("absolute_job", ABSOLUTE_MARK_MS);
        assert_eq!(
            registry.waiting_marks_for_test("immediate_job"),
            vec![epoch_ms, BACKEND_NOW_MS + 3_600_000, ABSOLUTE_MARK_MS],
            "all three marks pushed onto the shared queue"
        );

        // Relative-delay job: offset ~+1h from BACKEND_NOW_MS. "no-exact-mark" is an unknown id,
        // forcing the fallback.
        registry.record_cancel_at_backend_offset(
            "relative_job",
            "no-exact-mark",
            None,
            BACKEND_NOW_MS,
            3_600_000,
        );
        assert_eq!(
            registry.waiting_marks_for_test("immediate_job"),
            vec![epoch_ms, ABSOLUTE_MARK_MS],
            "canceling the relative-delay job (registry clock pinned to {year}) must \
                 remove its own real-time mark and leave the other two intact"
        );

        // Cancel the immediate job: offset ~0, no `run_at`. The only
        // candidate that can match is `self.now_ms() + 0` — this
        // registry's own (pinned) clock.
        registry.record_cancel_at_backend_offset(
            "immediate_job",
            "no-exact-mark",
            None,
            BACKEND_NOW_MS,
            0,
        );
        assert_eq!(
            registry.waiting_marks_for_test("immediate_job"),
            vec![ABSOLUTE_MARK_MS],
            "canceling the immediate job (registry clock pinned to {year}) must remove \
                 its own registry-clock mark and leave the absolute mark intact"
        );

        // Absolute job: `run_at` is matched verbatim, whatever the (deliberately wrong)
        // offset/reference pair.
        registry.record_cancel_at_backend_offset(
            "absolute_job",
            "no-exact-mark",
            Some(ABSOLUTE_MARK_MS),
            BACKEND_NOW_MS,
            0,
        );
        assert_eq!(
            registry.waiting_marks_for_test("immediate_job"),
            Vec::<u64>::new(),
            "canceling the absolute job (registry clock pinned to {year}) must remove \
                 its own mark via the exact run_at match and drain the queue to zero"
        );
    }
}

/// A coincidental collision between two co-queued jobs' candidate
/// targets — one job's true mark landing exactly on a *different* job's
/// fallback candidate — must not make the wrong mark the "nearest" one.
///
/// `record_pg_enqueue` remembers each job's own exact mark by id
/// (`note_pg_job_mark`), and `record_cancel_at_backend_offset` looks that
/// up before ever computing a candidate, so this can't happen for a job
/// enqueued that way: the exact lookup is unambiguous by construction,
/// unlike nearest-match over candidates that only approximate a mark's
/// true timeline.
#[test]
fn cancel_at_backend_offset_prefers_the_exact_mark_over_a_coincidental_candidate_collision() {
    let registry = JobRegistry::new();
    registry.register_on_queue("relative_job", "mail");
    registry.register_on_queue("absolute_job", "mail");

    // job-a's own real-time mark; job-b's own absolute mark, chosen so
    // that job-a's *fallback* candidate (computed below) would land
    // exactly on job-b's mark instead of job-a's own.
    registry.record_pg_enqueue(
        "relative_job",
        "job-a-id",
        Some(5_000),
        PgMarkTimeline::Real,
    );
    registry.record_pg_enqueue(
        "absolute_job",
        "job-b-id",
        Some(9_999),
        PgMarkTimeline::Real,
    );
    assert_eq!(
        registry.waiting_marks_for_test("relative_job"),
        vec![5_000, 9_999],
        "both marks pushed onto the shared queue"
    );

    // The fallback candidate (9_999 + 0) lands on job-b's mark, not job-a's own (5_000).
    // Without the exact-by-id lookup, nearest-match would remove job-b's mark.
    registry.record_cancel_at_backend_offset("relative_job", "job-a-id", None, 9_999, 0);
    assert_eq!(
        registry.waiting_marks_for_test("relative_job"),
        vec![9_999],
        "canceling job-a must remove its own exact mark (5_000), not job-b's mark that \
             its fallback candidate coincidentally collides with"
    );
}

/// `record_pg_start` removes a job's entry once it actually starts (see
/// below), but a job enqueued and never claimed at all — a crashed
/// worker, a queue with no consumer — never reaches that call, so
/// without a cap `note_pg_job_mark` would grow by one entry per such
/// enqueue for the lifetime of the process.
#[test]
fn note_pg_job_mark_is_bounded_so_uncancelled_jobs_cannot_leak_memory_forever() {
    let registry = JobRegistry::new();
    registry.register_on_queue("never_canceled", "mail");
    for i in 0..(PG_MARKS_BY_JOB_ID_CAP + 5) {
        registry.record_pg_enqueue(
            "never_canceled",
            &format!("job-{i}"),
            Some(u64::try_from(i).unwrap()),
            PgMarkTimeline::Real,
        );
    }
    assert_eq!(
        registry.pg_marks_len_for_test(),
        PG_MARKS_BY_JOB_ID_CAP,
        "the exact-mark table must never grow past its cap, even when every job it \
             tracks is enqueued and never claimed at all"
    );
}

/// Regression for the Codex P2 raised on commit 763da93: in a split
/// web/worker deployment, a web replica that only enqueues never calls
/// `record_pg_start` (it runs no worker loop at all), so every entry it
/// inserts sits here until capacity eviction regardless of whether some
/// other replica has long since claimed and finished the job. Plain
/// oldest-inserted-first eviction could just as easily pick an older job
/// that is still genuinely delayed — and therefore, by construction
/// (Postgres never hands out a row before its own `run_at`), definitely
/// NOT yet claimed by anyone, anywhere — over one that is already due
/// and plausibly claimed elsewhere already.
#[test]
fn note_pg_job_mark_eviction_protects_entries_still_in_the_future() {
    let registry = JobRegistry::new();
    registry.register_on_queue("mixed_cap", "mail");

    let now = now_epoch_ms();
    let far_future = now + 3_600_000; // an hour out: cannot possibly be claimed yet.

    // Inserted first, so plain FIFO eviction would pick it first — but
    // it is still genuinely delayed.
    registry.record_pg_enqueue(
        "mixed_cap",
        "still-delayed",
        Some(far_future),
        PgMarkTimeline::Real,
    );
    for i in 0..(PG_MARKS_BY_JOB_ID_CAP - 1) {
        registry.record_pg_enqueue(
            "mixed_cap",
            &format!("already-due-{i}"),
            Some(0),
            PgMarkTimeline::Real,
        );
    }
    assert_eq!(registry.pg_marks_len_for_test(), PG_MARKS_BY_JOB_ID_CAP);

    // One more enqueue forces an eviction.
    registry.record_pg_enqueue("mixed_cap", "one-more", Some(0), PgMarkTimeline::Real);

    assert_eq!(
        registry.pg_marks_len_for_test(),
        PG_MARKS_BY_JOB_ID_CAP,
        "the cap must still hold"
    );
    assert!(
        registry.pg_mark_contains_id_for_test("still-delayed"),
        "an entry still in the future must never be evicted while an already-due \
             entry is available to evict instead"
    );
    assert!(registry.pg_marks_seq_order_is_consistent_for_test());
}

/// Regression for the Codex P2 raised on commit a460209: comparing every
/// mark against a single clock misjudges the other kind whenever the
/// registry's own (possibly injected/virtual) clock and real time
/// disagree. Pins the registry's clock far in the future — as an app
/// injecting a `FixedClock`/`TickingClock` ahead of wall time would —
/// and confirms a genuinely-still-delayed real-time mark is never
/// mistaken for "due" just because it looks small next to the
/// registry's far-future reading. (Marks are now tagged with the one
/// clock that actually measures them — see [`PgMarkTimeline`] — rather
/// than judged against both; this still exercises the same scenario.)
#[test]
fn note_pg_job_mark_eviction_judges_a_real_timeline_mark_against_real_time_only() {
    let registry = JobRegistry::new().with_clock(std::sync::Arc::new(crate::time::FixedClock::at(
        utc_instant(2100, 1, 1, 0, 0, 0),
    )));
    registry.register_on_queue("skewed", "mail");

    let real_now = u64::try_from(crate::time::Timestamp::now().as_millisecond()).unwrap();
    // 5 real minutes out, so not due, but small next to the registry's year-2100 reading: a
    // check against the registry clock alone would call it due.
    let genuinely_delayed = real_now + 300_000;

    // Inserted first, so FIFO (or a registry-clock-only check) would evict it first.
    registry.record_pg_enqueue(
        "skewed",
        "still-delayed",
        Some(genuinely_delayed),
        PgMarkTimeline::Real,
    );
    for i in 0..(PG_MARKS_BY_JOB_ID_CAP - 1) {
        // Genuinely due under both clocks (epoch 0 is in the past on any
        // clock), so these are always legitimate eviction candidates.
        registry.record_pg_enqueue(
            "skewed",
            &format!("filler-{i}"),
            Some(0),
            PgMarkTimeline::Real,
        );
    }
    assert_eq!(registry.pg_marks_len_for_test(), PG_MARKS_BY_JOB_ID_CAP);

    // One more enqueue forces an eviction.
    registry.record_pg_enqueue("skewed", "one-more", Some(0), PgMarkTimeline::Real);

    assert_eq!(
        registry.pg_marks_len_for_test(),
        PG_MARKS_BY_JOB_ID_CAP,
        "the cap must still hold"
    );
    assert!(
        registry.pg_mark_contains_id_for_test("still-delayed"),
        "a mark that is not yet due in real time must never be evicted just because \
             the registry's own (far-future) clock alone would call it due"
    );
    assert!(registry.pg_marks_seq_order_is_consistent_for_test());
}

/// Regression for the Codex P2 raised on commit d3e86d6: requiring both
/// clocks to agree an entry is due protects a still-delayed entry from
/// being evicted, but it can equally blind eviction to every genuinely
/// stale entry when the registry clock has drifted *behind* real time
/// (the mirror image of the far-future case above) — a real-timeline
/// mark (large real epoch ms) then never compares as `<=` a small,
/// stuck-in-the-past registry clock reading, however far in the real
/// past it actually is. Pins the registry's clock far in the past and
/// confirms a pile of already-claimed real-time marks are still
/// eviction candidates, protecting a genuinely-future one inserted
/// first — each entry is now judged only against the one clock
/// ([`PgMarkTimeline`]) that actually measures it.
#[test]
fn note_pg_job_mark_eviction_judges_a_real_timeline_mark_even_when_the_registry_clock_lags() {
    let registry = JobRegistry::new().with_clock(std::sync::Arc::new(crate::time::FixedClock::at(
        utc_instant(2000, 1, 1, 0, 0, 0),
    )));
    registry.register_on_queue("lagging", "mail");

    let real_now = u64::try_from(crate::time::Timestamp::now().as_millisecond()).unwrap();
    // An hour out in real time — genuinely not due yet — inserted
    // first, so plain FIFO would evict it first.
    let far_future = real_now + 3_600_000;

    registry.record_pg_enqueue(
        "lagging",
        "still-delayed",
        Some(far_future),
        PgMarkTimeline::Real,
    );
    for i in 0..(PG_MARKS_BY_JOB_ID_CAP - 1) {
        // Real-timeline marks already due in real time (epoch 0), but a
        // registry clock stuck at year 2000 would never call these
        // "due" if compared against it too.
        registry.record_pg_enqueue(
            "lagging",
            &format!("filler-{i}"),
            Some(0),
            PgMarkTimeline::Real,
        );
    }
    assert_eq!(registry.pg_marks_len_for_test(), PG_MARKS_BY_JOB_ID_CAP);

    // One more enqueue forces an eviction.
    registry.record_pg_enqueue("lagging", "one-more", Some(0), PgMarkTimeline::Real);

    assert_eq!(
        registry.pg_marks_len_for_test(),
        PG_MARKS_BY_JOB_ID_CAP,
        "the cap must still hold"
    );
    assert!(
        registry.pg_mark_contains_id_for_test("still-delayed"),
        "a genuinely-future real-timeline entry must never be evicted while an \
             already-due real-timeline entry is available, even when the registry's own \
             clock lags behind real time and would call every real-timeline mark 'not \
             due' if it were consulted for them too"
    );
    assert!(registry.pg_marks_seq_order_is_consistent_for_test());
}

/// Regression for the Codex P2 raised on commit c0cbfd3: before
/// `record_pg_start` existed, an entry stuck around until evicted by
/// [`PG_MARKS_BY_JOB_ID_CAP`] regardless of whether its job had long
/// since started and completed, so a busy queue's finished jobs could
/// push out a still-genuinely-queued long-delay job's entry well before
/// the cap's raw count would suggest — degrading that cancel to the
/// (weaker) candidate-nearest-match fallback. `record_pg_start` removing
/// the entry the instant its mark is consumed means the table tracks
/// live queue residency instead of lifetime enqueue count: churning far
/// more jobs through start than the cap must never make the table grow
/// at all, since none of them are still waiting.
#[test]
fn record_pg_start_keeps_the_exact_mark_table_bounded_by_live_residency_not_lifetime_enqueues() {
    let registry = JobRegistry::new();
    registry.register_on_queue("churn", "mail");
    for i in 0..(PG_MARKS_BY_JOB_ID_CAP * 3) {
        let id = format!("job-{i}");
        registry.record_pg_enqueue(
            "churn",
            &id,
            Some(u64::try_from(i).unwrap()),
            PgMarkTimeline::Real,
        );
        registry.record_pg_start("churn", &id);
    }
    assert_eq!(
        registry.pg_marks_len_for_test(),
        0,
        "a job whose mark was consumed by record_pg_start must not linger in the \
             exact-mark table just because the cap has not been reached"
    );
    assert!(
        registry.pg_marks_seq_order_is_consistent_for_test(),
        "pg_marks_seq_order (the O(1)-eviction seq index) must mirror \
             pg_marks_by_job_id exactly after a long run of inserts and removals, \
             not just at a single snapshot"
    );
}

/// Regression for the Codex P2 raised on commit 034e47a:
/// `record_start`'s generic `pop_waiting` removes whichever ready mark
/// comes first in the queue's internal order, not necessarily the mark
/// belonging to the job actually starting — Postgres can start a
/// later-enqueued job ahead of an older one this process still has
/// concurrency-blocked. The first cut of `record_pg_start` popped
/// generically and then unconditionally forgot the starting job's exact
/// entry regardless, which could tear down its mapping while its real
/// mark stayed in the queue and a different, still-waiting job's mark
/// vanished in its place.
#[test]
fn record_pg_start_removes_its_own_mark_even_when_an_older_job_is_still_first_in_queue() {
    const OLDER_MARK: u64 = 1_000;
    const NEWER_MARK: u64 = 2_000;

    let registry = JobRegistry::new();
    registry.register_on_queue("mixed", "work");

    // job-a enqueued first (older, still queued/concurrency-blocked);
    // job-b enqueued second but starts first.
    registry.record_pg_enqueue("mixed", "job-a", Some(OLDER_MARK), PgMarkTimeline::Real);
    registry.record_pg_enqueue("mixed", "job-b", Some(NEWER_MARK), PgMarkTimeline::Real);

    registry.record_pg_start("mixed", "job-b");

    assert_eq!(
        registry.waiting_marks_for_test("mixed"),
        vec![OLDER_MARK],
        "starting job-b must remove its own mark, leaving job-a's still-queued \
             mark untouched even though job-a's mark sits first in the queue"
    );
    assert_eq!(
        registry.pg_marks_len_for_test(),
        1,
        "job-a's exact entry must survive; only job-b's own entry is removed"
    );
}

/// A stale `pg_marks_by_job_id` entry must not swallow the cancel: if the
/// exact-looked-up value is no longer in the queue, the cancel has to
/// fall back to the candidate heuristic, not silently remove nothing.
///
/// Simulates staleness via the plain `record_start` (which knows nothing
/// about `pg_marks_by_job_id`) rather than `record_pg_start` (which keeps
/// the entry in sync): a non-terminal retry then pushes a *new* mark
/// under the same job name without updating that entry either — so a
/// cancel racing a retry finds a value (`pop_waiting_exact`) that is no
/// longer in the queue at all.
#[test]
fn cancel_at_backend_offset_falls_back_when_the_exact_mark_is_stale() {
    const MARK_A: u64 = 1_000;
    const MARK_B: u64 = 2_000;

    let registry = JobRegistry::new();
    registry.register_on_queue("flaky_job", "mail");

    // Original enqueue: pushes mark_a and notes it under "job-id".
    registry.record_pg_enqueue("flaky_job", "job-id", Some(MARK_A), PgMarkTimeline::Real);

    // Plain `record_start` pops mark_a but leaves "job-id"'s exact entry, as a caller pushing
    // marks outside the `record_pg_start`/`record_pg_enqueue` pair would. That is how an entry
    // goes stale, and it isolates the fallback from the pair's own bookkeeping.
    registry.record_start("flaky_job");
    assert_eq!(
        registry.waiting_marks_for_test("flaky_job"),
        Vec::<u64>::new(),
        "record_start must have popped mark_a"
    );

    // A retry pushed through the plain primitive leaves "job-id"'s exact entry stale. The
    // production retry path uses `record_pg_enqueue` (see job.rs
    // `pg_retry_refreshes_the_exact_mark_so_a_racing_cancel_does_not_hit_a_coincidental_collision`).
    registry.record_enqueue_scheduled("flaky_job", MARK_B);

    // Cancel "job-id": the exact lookup finds the stale mark_a, which
    // `pop_waiting_exact` cannot find in the queue (only mark_b is
    // there) — the fallback candidate (real_reference_ms + offset_ms)
    // is set up to land exactly on mark_b.
    registry.record_cancel_at_backend_offset("flaky_job", "job-id", None, MARK_B, 0);
    assert_eq!(
        registry.waiting_marks_for_test("flaky_job"),
        Vec::<u64>::new(),
        "the stale exact entry must not stop the cancel from removing the job's real, \
             current mark (mark_b) via the candidate fallback"
    );
}

#[test]
fn survey_setter_overwrites_queue_gauges_and_resets_absent_queues() {
    let registry = JobRegistry::new();
    registry.register_on_queue("reset_email", "critical");
    registry.register_on_queue("reindex", "bulk");

    // Local marks exist, but once a survey is published it is authoritative:
    // the durable backend, not this process's enqueue marks, drives the
    // reported depth/age (issue #1752).
    registry.record_enqueue("reset_email");

    let now = now_epoch_ms();
    let mut survey = HashMap::new();
    // `critical` has 4 ready jobs; oldest became ready 5s ago.
    survey.insert(
        "critical".to_string(),
        (4_u64, Some(now.saturating_sub(5_000))),
    );
    // `bulk` is empty in the survey (absent oldest → age 0).
    survey.insert("bulk".to_string(), (0_u64, None));
    registry.set_queue_depth_gauges(&survey);

    let snap = registry.queue_snapshot();
    assert_eq!(
        snap.get("critical").unwrap().depth,
        4,
        "survey depth overrides the local enqueue mark"
    );
    let age = snap.get("critical").unwrap().oldest_waiting_age_ms;
    assert!(
        (5_000..=6_000).contains(&age),
        "age is derived from the surveyed oldest ready-at timestamp, got {age}"
    );
    assert_eq!(snap.get("bulk").unwrap().depth, 0);
    assert_eq!(snap.get("bulk").unwrap().oldest_waiting_age_ms, 0);

    // A later survey that omits `critical` resets it to 0 (no leak), even
    // though a known/registered queue keeps appearing in the snapshot.
    let mut survey2 = HashMap::new();
    survey2.insert("bulk".to_string(), (2_u64, Some(now)));
    registry.set_queue_depth_gauges(&survey2);
    let snap2 = registry.queue_snapshot();
    assert_eq!(
        snap2.get("critical").unwrap().depth,
        0,
        "a queue absent from the newest survey resets to 0"
    );
    assert_eq!(snap2.get("bulk").unwrap().depth, 2);
}

#[test]
fn survey_setter_overwrites_per_job_queued_and_resets_absent_names() {
    let registry = JobRegistry::new();
    registry.register("reset_email");
    registry.register("reindex");

    registry.record_enqueue("reset_email");
    registry.record_enqueue("reset_email");

    let mut counts = HashMap::new();
    counts.insert("reset_email".to_string(), 7_u64);
    registry.set_queued_counts(&counts);
    assert_eq!(
        registry.snapshot()["reset_email"].queued,
        7,
        "survey overwrites the local enqueue-driven queued count"
    );
    assert_eq!(
        registry.snapshot()["reindex"].queued,
        0,
        "a name absent from the survey resets to 0"
    );

    registry.set_queued_counts(&HashMap::new());
    assert_eq!(registry.snapshot()["reset_email"].queued, 0);
}

#[test]
fn future_scheduled_jobs_do_not_inflate_ready_queue_depth() {
    let registry = JobRegistry::new();
    registry.register_on_queue("nightly_report", "reports");
    registry.register_on_queue("send_email", "reports");

    // A future-scheduled job is not claimable, so it must not count toward ready depth or age:
    // phantom backlog would trip autoscaling and alerts on /actuator/jobs.
    let far_future = now_epoch_ms() + 60_000;
    registry.record_enqueue_scheduled("nightly_report", far_future);

    let scheduled_only = registry.queue_snapshot();
    let reports = scheduled_only
        .get("reports")
        .expect("reports queue tracked");
    assert_eq!(
        reports.depth, 0,
        "a future-scheduled job is not ready backlog"
    );
    assert_eq!(
        reports.oldest_waiting_age_ms, 0,
        "a future-scheduled job must not age the ready queue"
    );

    // A due-now enqueue on the same queue still counts immediately.
    registry.record_enqueue("send_email");
    assert_eq!(
        registry.queue_snapshot().get("reports").unwrap().depth,
        1,
        "an immediately-runnable job still counts toward ready depth"
    );

    // Once a scheduled job's ready time has passed it joins ready depth and
    // contributes to oldest-waiting age.
    let already_ready = now_epoch_ms().saturating_sub(5);
    registry.record_enqueue_scheduled("nightly_report", already_ready);
    let promoted = registry.queue_snapshot();
    assert_eq!(
        promoted.get("reports").unwrap().depth,
        2,
        "a scheduled job counts once its ready time has passed"
    );
    assert!(
        promoted.get("reports").unwrap().oldest_waiting_age_ms > 0,
        "a job whose ready time has passed contributes to oldest-waiting age"
    );

    // Starting the two ready jobs leaves only the still-future scheduled
    // mark, which reports as no ready backlog.
    registry.record_start("send_email");
    registry.record_start("nightly_report");
    let drained = registry.queue_snapshot();
    assert_eq!(
        drained.get("reports").unwrap().depth,
        0,
        "with both ready jobs started only the future mark remains, counting as 0"
    );
    assert_eq!(
        drained.get("reports").unwrap().oldest_waiting_age_ms,
        0,
        "a lone future-scheduled mark ages nothing"
    );
}

#[test]
fn canceling_a_scheduled_job_preserves_a_coqueued_ready_mark() {
    // Canceling a scheduled job that shares a queue with a ready job must remove the scheduled
    // mark. Popping the ready one would report depth one too low while it still waits.
    let registry = JobRegistry::new();
    registry.register_on_queue("nightly_report", "reports");
    registry.register_on_queue("send_email", "reports");

    // One ready job and one future-scheduled job share the queue; only the
    // ready job counts toward ready depth.
    registry.record_enqueue("send_email");
    let far_future = now_epoch_ms() + 60_000;
    registry.record_enqueue_scheduled("nightly_report", far_future);
    assert_eq!(
        registry.queue_snapshot().get("reports").unwrap().depth,
        1,
        "only the ready job counts toward ready depth"
    );

    // The durable backend signals this after removing the job from its delayed set. The
    // scheduled path must consume the future mark and leave the ready one.
    registry.record_cancel_scheduled("nightly_report");
    assert_eq!(
        registry.queue_snapshot().get("reports").unwrap().depth,
        1,
        "canceling the scheduled job must not steal the co-queued ready job's mark"
    );

    // The surviving ready job still drains to zero — exactly one mark left,
    // so no scheduled mark leaked.
    registry.record_start("send_email");
    assert_eq!(
        registry.queue_snapshot().get("reports").unwrap().depth,
        0,
        "starting the ready job drains the queue; the scheduled mark was the one removed"
    );
}

#[test]
fn canceling_a_ready_job_removes_a_ready_mark() {
    let registry = JobRegistry::new();
    registry.register_on_queue("send_email", "mail");

    registry.record_enqueue("send_email");
    registry.record_enqueue("send_email");
    assert_eq!(registry.queue_snapshot().get("mail").unwrap().depth, 2);

    registry.record_cancel("send_email");
    assert_eq!(
        registry.queue_snapshot().get("mail").unwrap().depth,
        1,
        "canceling a ready job removes exactly one ready mark"
    );

    registry.record_start("send_email");
    assert_eq!(registry.queue_snapshot().get("mail").unwrap().depth, 0);
}

#[test]
fn retry_dedup_without_enqueue_mark_keeps_real_duplicate_waiting() {
    let registry = JobRegistry::new();
    registry.register_on_queue("send_email", "mail");

    // A real duplicate is enqueued and waiting: its per-queue mark is present.
    registry.record_enqueue("send_email");
    assert_eq!(registry.queue_snapshot().get("mail").unwrap().depth, 1);

    // A retry that failed and coalesced into that duplicate never re-recorded
    // an enqueue mark, so its dedup must NOT pop the real duplicate's waiting
    // mark (doing so would report depth 0 while work is still waiting).
    registry.record_deduplicated("send_email", WaitingMark::None);
    assert_eq!(
        registry.queue_snapshot().get("mail").unwrap().depth,
        1,
        "retry-dedup with no prior enqueue mark must not steal a waiting duplicate's mark"
    );

    // A normal enqueue→dedup pair (the coalesced job DID record an enqueue
    // mark) still nets to zero: its own mark is removed, no leak.
    registry.record_enqueue("send_email");
    assert_eq!(registry.queue_snapshot().get("mail").unwrap().depth, 2);
    registry.record_deduplicated("send_email", WaitingMark::Ready);
    assert_eq!(
        registry.queue_snapshot().get("mail").unwrap().depth,
        1,
        "a normal coalesced enqueue removes exactly its own mark (no leak)"
    );

    // The surviving real duplicate still drains normally.
    registry.record_start("send_email");
    assert_eq!(registry.queue_snapshot().get("mail").unwrap().depth, 0);
}

#[test]
fn deduplicating_a_scheduled_duplicate_preserves_a_coqueued_ready_mark() {
    // Like the #965 cancel fix: a delayed duplicate coalescing on a queue that also holds a
    // ready job must remove the scheduled mark, not the ready one. Delayed first, ready second
    // is the order an unconditional `pop_back` gets wrong.
    let registry = JobRegistry::new();
    registry.register_on_queue("nightly_report", "reports");
    registry.register_on_queue("send_email", "reports");

    // The delayed duplicate records a future (scheduled) mark FIRST...
    let far_future = now_epoch_ms() + 60_000;
    registry.record_enqueue_scheduled("nightly_report", far_future);
    // ...then a ready job enqueues on the same queue (its mark is the most
    // recent). Recorded a few ms in the past so it deterministically ages.
    let already_ready = now_epoch_ms().saturating_sub(5);
    registry.record_enqueue_scheduled("send_email", already_ready);

    let before = registry.queue_snapshot();
    assert_eq!(
        before.get("reports").unwrap().depth,
        1,
        "only the ready job counts toward ready depth"
    );
    assert!(
        before.get("reports").unwrap().oldest_waiting_age_ms > 0,
        "the ready job ages the queue before the dedup"
    );

    // The delayed duplicate recorded a scheduled mark (had_enqueue_mark, was_scheduled), so the
    // removal must consume the future mark and leave the ready one.
    registry.record_deduplicated("nightly_report", WaitingMark::Scheduled);
    let after = registry.queue_snapshot();
    assert_eq!(
        after.get("reports").unwrap().depth,
        1,
        "deduplicating the scheduled duplicate must not steal the ready job's mark"
    );
    assert!(
        after.get("reports").unwrap().oldest_waiting_age_ms > 0,
        "the ready job's mark is preserved, so it still ages the queue"
    );

    // The surviving ready job drains to zero — exactly one mark remained, so
    // the scheduled mark was the one removed (no leak).
    registry.record_start("send_email");
    assert_eq!(
        registry.queue_snapshot().get("reports").unwrap().depth,
        0,
        "starting the ready job drains the queue; the scheduled mark was removed"
    );
}

use axum::body::Body;
use axum::http::Request;
use tower::ServiceExt;

#[derive(Clone)]
struct TestActuatorState {
    profile: String,
    deploy_version: String,
    metrics: crate::middleware::MetricsCollector,
    log_levels: LogLevels,
    task_registry: TaskRegistry,
    job_registry: JobRegistry,
    config_props: ConfigProperties,
    metrics_source_registry: MetricsSourceRegistry,
    health_indicator_registry: HealthIndicatorRegistry,
    health_detailed: bool,
    log_buffer: Option<crate::log::capture::LogBuffer>,
    #[cfg(feature = "http-client")]
    webhook_outbound: Option<crate::webhook_outbound::WebhookOutboundManager>,
    #[cfg(feature = "db")]
    pool: Option<diesel_async::pooled_connection::deadpool::Pool<crate::db::RuntimeConnection>>,
    #[cfg(feature = "db")]
    shards: Option<crate::sharding::ShardSet>,
    #[cfg(feature = "db")]
    replica_pool:
        Option<diesel_async::pooled_connection::deadpool::Pool<crate::db::RuntimeConnection>>,
    #[cfg(feature = "ws")]
    channels: crate::channels::Channels,
    #[cfg(feature = "ws")]
    shutdown: tokio_util::sync::CancellationToken,
    data_capsules: Option<crate::gdpr::portability::CapsuleService>,
}

impl ProvideActuatorState for TestActuatorState {
    fn metrics(&self) -> &crate::middleware::MetricsCollector {
        &self.metrics
    }
    fn log_levels(&self) -> &LogLevels {
        &self.log_levels
    }
    fn task_registry(&self) -> &TaskRegistry {
        &self.task_registry
    }
    fn job_registry(&self) -> &JobRegistry {
        &self.job_registry
    }
    fn config_props(&self) -> &ConfigProperties {
        &self.config_props
    }
    fn profile(&self) -> &str {
        &self.profile
    }
    fn uptime_display(&self) -> String {
        "test_uptime".to_string()
    }
    fn deploy_version(&self) -> String {
        self.deploy_version.clone()
    }
    fn metrics_source_registry(&self) -> Option<&MetricsSourceRegistry> {
        Some(&self.metrics_source_registry)
    }
    #[cfg(feature = "http-client")]
    fn webhook_outbound(&self) -> Option<crate::webhook_outbound::WebhookOutboundManager> {
        self.webhook_outbound.clone()
    }
    #[cfg(feature = "db")]
    fn pool(
        &self,
    ) -> Option<&diesel_async::pooled_connection::deadpool::Pool<crate::db::RuntimeConnection>>
    {
        self.pool.as_ref()
    }
    #[cfg(feature = "db")]
    fn shards(&self) -> Option<&crate::sharding::ShardSet> {
        self.shards.as_ref()
    }
    #[cfg(feature = "db")]
    fn replica_pool(
        &self,
    ) -> Option<&diesel_async::pooled_connection::deadpool::Pool<crate::db::RuntimeConnection>>
    {
        self.replica_pool.as_ref()
    }
    #[cfg(feature = "ws")]
    fn channels(&self) -> &crate::channels::Channels {
        &self.channels
    }
    #[cfg(feature = "ws")]
    fn shutdown_token(&self) -> tokio_util::sync::CancellationToken {
        self.shutdown.clone()
    }
    fn health_indicator_registry(&self) -> Option<&HealthIndicatorRegistry> {
        Some(&self.health_indicator_registry)
    }
    fn health_detailed(&self) -> bool {
        self.health_detailed
    }
    fn log_buffer(&self) -> Option<crate::log::capture::LogBuffer> {
        self.log_buffer.clone()
    }
    fn data_capsules(
        &self,
    ) -> Result<crate::gdpr::portability::CapsuleService, crate::gdpr::portability::DataCapsuleError>
    {
        self.data_capsules.clone().ok_or_else(|| {
            crate::gdpr::portability::DataCapsuleError::NotConfigured("test".to_owned())
        })
    }
}

fn test_state() -> TestActuatorState {
    test_state_with_config(&AutumnConfig::default())
}

fn test_state_with_config(config: &AutumnConfig) -> TestActuatorState {
    TestActuatorState {
        profile: config.profile.clone().unwrap_or_else(|| "dev".into()),
        deploy_version: crate::canary::STABLE.to_owned(),
        metrics: crate::middleware::MetricsCollector::new(),
        log_levels: LogLevels::new("info"),
        task_registry: TaskRegistry::new(),
        job_registry: JobRegistry::new(),
        config_props: ConfigProperties::from_config(config),
        metrics_source_registry: MetricsSourceRegistry::new(),
        health_indicator_registry: HealthIndicatorRegistry::new(),
        health_detailed: config.health.detailed,
        log_buffer: None,
        #[cfg(feature = "http-client")]
        webhook_outbound: None,
        #[cfg(feature = "db")]
        pool: None,
        #[cfg(feature = "db")]
        shards: None,
        #[cfg(feature = "db")]
        replica_pool: None,
        #[cfg(feature = "ws")]
        channels: crate::channels::Channels::new(32),
        #[cfg(feature = "ws")]
        shutdown: tokio_util::sync::CancellationToken::new(),
        data_capsules: None,
    }
}

#[cfg(feature = "http-client")]
fn test_state_with_webhook_outbound(
    manager: crate::webhook_outbound::WebhookOutboundManager,
) -> TestActuatorState {
    let mut state = test_state();
    state.webhook_outbound = Some(manager);
    state
}

#[cfg(feature = "http-client")]
fn replay_test_subscription() -> crate::webhook_outbound::WebhookSubscription {
    crate::webhook_outbound::WebhookSubscription {
        id: "sub-replay".into(),
        target_url: "https://example.test/webhook".to_string(),
        event_topics: vec!["order.created".to_string()],
        secret: "secret".to_string(),
        status: crate::webhook_outbound::WebhookSubscriptionStatus::Failed,
        consecutive_failures: 50,
    }
}

#[cfg(feature = "http-client")]
fn replay_test_dlq_log() -> crate::webhook_outbound::WebhookDeliveryLog {
    crate::webhook_outbound::WebhookDeliveryLog {
        id: "log-replay".into(),
        subscription_id: "sub-replay".into(),
        topic: "order.created".to_string(),
        payload: "{\"id\":123}".to_string(),
        request_headers: std::collections::HashMap::new(),
        response_status: Some(503),
        response_body: Some("unavailable".to_string()),
        elapsed_ms: 42,
        attempt: 5,
        max_attempts: 5,
        is_dlq: true,
        last_error: Some("server returned status: 503".to_string()),
        timestamp: crate::time::ambient_now(),
    }
}

#[cfg(feature = "http-client")]
#[tokio::test]
async fn webhooks_replay_preserves_dlq_log_and_failures_when_enqueue_is_unavailable() {
    use crate::webhook_outbound::{
        InMemoryOutboundWebhookHandler, OutboundWebhookHandler, WebhookOutboundManager,
    };

    let _guard = crate::job::global_job_runtime_test_lock().lock().await;
    crate::job::clear_global_job_client();

    let handler = Arc::new(InMemoryOutboundWebhookHandler::new());
    handler
        .create_subscription(replay_test_subscription())
        .await
        .expect("subscription setup");
    let original_log = replay_test_dlq_log();
    handler
        .log_delivery(original_log.clone())
        .await
        .expect("dlq log setup");
    let failures_before_replay = handler
        .get_subscription(&"sub-replay".into())
        .await
        .expect("subscription lookup")
        .expect("subscription should exist")
        .consecutive_failures;

    let state = test_state_with_webhook_outbound(WebhookOutboundManager::new(handler.clone()));
    let response = webhooks_replay_endpoint(
        State(state),
        Json(ReplayRequest {
            log_id: original_log.id.clone(),
        }),
    )
    .await
    .into_response();

    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let stored_log = handler
        .get_delivery_log(&original_log.id)
        .await
        .expect("delivery log lookup")
        .expect("delivery log should still exist");
    assert!(stored_log.is_dlq, "failed enqueue must keep log in DLQ");
    assert_eq!(stored_log.attempt, original_log.attempt);
    assert_eq!(stored_log.last_error, original_log.last_error);
    assert_eq!(stored_log.response_status, original_log.response_status);
    assert_eq!(stored_log.response_body, original_log.response_body);

    let subscription = handler
        .get_subscription(&"sub-replay".into())
        .await
        .expect("subscription lookup")
        .expect("subscription should exist");
    assert_eq!(
        subscription.consecutive_failures, failures_before_replay,
        "failed enqueue must not reset subscription failure history"
    );
    assert_eq!(
        subscription.status,
        crate::webhook_outbound::WebhookSubscriptionStatus::Failed,
        "failed enqueue must not reactivate an auto-failed subscription"
    );

    crate::job::clear_global_job_client();
}

#[cfg(feature = "http-client")]
#[tokio::test]
async fn webhooks_replay_rejects_disabled_subscription_without_removing_dlq() {
    use crate::webhook_outbound::{
        InMemoryOutboundWebhookHandler, OutboundWebhookHandler, WebhookOutboundManager,
        WebhookSubscriptionStatus,
    };

    let _guard = crate::job::global_job_runtime_test_lock().lock().await;
    crate::job::clear_global_job_client();

    let handler = Arc::new(InMemoryOutboundWebhookHandler::new());
    let mut subscription = replay_test_subscription();
    subscription.status = WebhookSubscriptionStatus::Disabled;
    subscription.consecutive_failures = 0;
    handler
        .create_subscription(subscription)
        .await
        .expect("subscription setup");
    let original_log = replay_test_dlq_log();
    handler
        .log_delivery(original_log.clone())
        .await
        .expect("dlq log setup");

    let state = test_state_with_webhook_outbound(WebhookOutboundManager::new(handler.clone()));
    let response = webhooks_replay_endpoint(
        State(state),
        Json(ReplayRequest {
            log_id: original_log.id.clone(),
        }),
    )
    .await
    .into_response();

    assert_eq!(response.status(), StatusCode::CONFLICT);

    let stored_log = handler
        .get_delivery_log(&original_log.id)
        .await
        .expect("delivery log lookup")
        .expect("delivery log should still exist");
    assert!(stored_log.is_dlq);
    assert_eq!(stored_log.attempt, original_log.attempt);
    assert_eq!(stored_log.response_status, original_log.response_status);
    assert_eq!(stored_log.last_error, original_log.last_error);

    let subscription = handler
        .get_subscription(&"sub-replay".into())
        .await
        .expect("subscription lookup")
        .expect("subscription should exist");
    assert_eq!(subscription.status, WebhookSubscriptionStatus::Disabled);

    crate::job::clear_global_job_client();
}

#[cfg(feature = "http-client")]
#[tokio::test]
async fn webhooks_replay_rejects_missing_subscription_without_removing_dlq() {
    use crate::webhook_outbound::{
        InMemoryOutboundWebhookHandler, OutboundWebhookHandler, WebhookOutboundManager,
    };

    let _guard = crate::job::global_job_runtime_test_lock().lock().await;
    crate::job::clear_global_job_client();

    let handler = Arc::new(InMemoryOutboundWebhookHandler::new());
    let original_log = replay_test_dlq_log();
    handler
        .log_delivery(original_log.clone())
        .await
        .expect("dlq log setup");

    let runtime_state = crate::AppState::for_test().with_profile("test");
    let shutdown = tokio_util::sync::CancellationToken::new();
    crate::job::start_runtime(
        vec![crate::job::JobInfo {
            version: 1,
            name: "autumn_webhook_delivery".to_string(),
            max_attempts: 1,
            initial_backoff_ms: 1,
            queue: "default".to_string(),
            uniqueness: None,
            concurrency: None,
            handler: |_state, _payload| Box::pin(async move { Ok(()) }),
            timeout: None,
        }],
        &runtime_state,
        &shutdown,
        &crate::config::JobConfig::default(),
        true,
    )
    .expect("job runtime should start");

    let state = test_state_with_webhook_outbound(WebhookOutboundManager::new(handler.clone()));
    let response = webhooks_replay_endpoint(
        State(state),
        Json(ReplayRequest {
            log_id: original_log.id.clone(),
        }),
    )
    .await
    .into_response();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let stored_log = handler
        .get_delivery_log(&original_log.id)
        .await
        .expect("delivery log lookup")
        .expect("delivery log should still exist");
    assert!(stored_log.is_dlq);
    assert_eq!(stored_log.attempt, original_log.attempt);
    assert_eq!(stored_log.response_status, original_log.response_status);
    assert_eq!(stored_log.response_body, original_log.response_body);
    assert_eq!(stored_log.last_error, original_log.last_error);

    assert!(
        handler
            .get_subscription(&"sub-replay".into())
            .await
            .expect("subscription lookup")
            .is_none(),
        "test setup should leave the subscription missing"
    );

    shutdown.cancel();
    crate::job::clear_global_job_client();
}

#[cfg(feature = "http-client")]
#[tokio::test]
async fn webhooks_replay_resets_log_and_failures_after_enqueue_succeeds() {
    use crate::webhook_outbound::{
        InMemoryOutboundWebhookHandler, OutboundWebhookHandler, WebhookOutboundManager,
    };

    let _guard = crate::job::global_job_runtime_test_lock().lock().await;
    crate::job::clear_global_job_client();

    let handler = Arc::new(InMemoryOutboundWebhookHandler::new());
    handler
        .create_subscription(replay_test_subscription())
        .await
        .expect("subscription setup");
    let original_log = replay_test_dlq_log();
    handler
        .log_delivery(original_log.clone())
        .await
        .expect("dlq log setup");

    let runtime_state = crate::AppState::for_test().with_profile("test");
    let shutdown = tokio_util::sync::CancellationToken::new();
    crate::job::start_runtime(
        vec![crate::job::JobInfo {
            version: 1,
            name: "autumn_webhook_delivery".to_string(),
            max_attempts: 1,
            initial_backoff_ms: 1,
            queue: "default".to_string(),
            uniqueness: None,
            concurrency: None,
            handler: |_state, _payload| Box::pin(async move { Ok(()) }),
            timeout: None,
        }],
        &runtime_state,
        &shutdown,
        &crate::config::JobConfig::default(),
        true,
    )
    .expect("job runtime should start");

    let state = test_state_with_webhook_outbound(WebhookOutboundManager::new(handler.clone()));
    let response = webhooks_replay_endpoint(
        State(state),
        Json(ReplayRequest {
            log_id: original_log.id.clone(),
        }),
    )
    .await
    .into_response();

    assert_eq!(response.status(), StatusCode::OK);

    let stored_log = handler
        .get_delivery_log(&original_log.id)
        .await
        .expect("delivery log lookup")
        .expect("delivery log should still exist");
    assert!(!stored_log.is_dlq);
    assert_eq!(stored_log.attempt, 1);
    assert_eq!(stored_log.last_error, None);
    assert_eq!(stored_log.response_status, None);
    assert_eq!(stored_log.response_body, None);

    let subscription = handler
        .get_subscription(&"sub-replay".into())
        .await
        .expect("subscription lookup")
        .expect("subscription should exist");
    assert_eq!(subscription.consecutive_failures, 0);
    assert_eq!(
        subscription.status,
        crate::webhook_outbound::WebhookSubscriptionStatus::Active
    );

    shutdown.cancel();
    crate::job::clear_global_job_client();
}

/// A pool whose server accepts each connection and closes it at once.
///
/// Not a closed port: on Windows a connect to a closed loopback port is
/// retried for about 2 s, so the ping times out instead of failing.
#[cfg(all(feature = "db", not(feature = "sqlite")))]
async fn refused_pool()
-> diesel_async::pooled_connection::deadpool::Pool<crate::db::RuntimeConnection> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            drop(socket);
        }
    });
    let config = crate::config::DatabaseConfig {
        url: Some(format!("postgres://secret_user@{addr}/autumn")),
        pool_size: 1,
        connect_timeout_secs: 1,
        ..Default::default()
    };
    crate::db::create_pool(&config)
        .expect("valid pool config")
        .expect("pool url is set")
}

#[cfg(all(feature = "db", not(feature = "sqlite")))]
async fn health_json(state: TestActuatorState) -> (StatusCode, serde_json::Value) {
    let resp = actuator_router(true)
        .with_state(state)
        .oneshot(
            Request::builder()
                .uri("/actuator/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

#[cfg(all(feature = "db", not(feature = "sqlite")))]
#[tokio::test]
async fn health_db_is_down_without_error_text_when_not_detailed() {
    let mut state = test_state();
    state.health_detailed = false;
    state.pool = Some(refused_pool().await);

    let (status, json) = health_json(state).await;

    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(json["components"]["db"]["status"], "DOWN");
    assert_eq!(json["checks"]["database"]["status"], "down");
    // The error text can name the host or the user: not for a public body.
    assert!(json["checks"]["database"].get("error").is_none(), "{json}");
    assert!(!json.to_string().contains("secret_user"), "{json}");
}

#[cfg(all(feature = "db", not(feature = "sqlite")))]
#[tokio::test]
async fn health_db_error_is_shown_when_detailed() {
    let mut state = test_state();
    state.health_detailed = true;
    state.pool = Some(refused_pool().await);

    let (status, json) = health_json(state).await;

    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let error = json["checks"]["database"]["error"]
        .as_str()
        .unwrap_or_default();
    assert!(error.starts_with("primary connection failed"), "{json}");
    assert_eq!(json["components"]["db"]["details"]["error"], error);
}

#[tokio::test]
async fn actuator_health_returns_ok() {
    let app = actuator_router(true).with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["status"], "UP");
    assert_eq!(json["profile"], "dev");
    assert!(json["uptime"].is_string());
}

#[cfg(feature = "db")]
#[tokio::test]
async fn actuator_health_exposes_after_commit_failure_counter() {
    let app = actuator_router(true).with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        json["autumn_after_commit_failures_total"],
        crate::db::AFTER_COMMIT_FAILURES_TOTAL.load(std::sync::atomic::Ordering::Relaxed),
        "/actuator/health should expose the documented after_commit counter"
    );
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn actuator_circuitbreakers_returns_breakers() {
    let _lock = crate::circuit_breaker::TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::circuit_breaker::global_registry().clear();
    let breaker = crate::circuit_breaker::global_registry().get_or_create(
        "actuator_endpoint_test_breaker",
        crate::circuit_breaker::CircuitBreakerPolicy {
            failure_ratio_threshold: 0.5,
            sample_window: std::time::Duration::from_secs(10),
            minimum_sample_count: 2,
            open_duration: std::time::Duration::from_secs(60),
            half_open_trial_count: 2,
            ..crate::circuit_breaker::CircuitBreakerPolicy::default()
        },
    );
    assert_eq!(
        breaker.state(),
        crate::circuit_breaker::CircuitState::Closed
    );

    let mut detailed_config = AutumnConfig::default();
    detailed_config.health.detailed = true;
    let state = test_state_with_config(&detailed_config);
    let app = actuator_router(true).with_state(state);
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/actuator/circuitbreakers")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let list = json.as_array().expect("Should be a JSON array");
    let item = list
        .iter()
        .find(|i| i["name"] == "actuator_endpoint_test_breaker")
        .expect("Should find our breaker");
    assert_eq!(item["state"], "CLOSED");
    assert_eq!(item["failure_ratio_threshold"], 0.5);
    assert_eq!(item["minimum_sample_count"], 2);
    assert_eq!(item["slow_call_ratio"], 0.0);
    assert_eq!(item["slow_call_duration_threshold_ms"], 60_000);
    assert_eq!(item["slow_call_rate_threshold"], 1.0);
    assert_eq!(item["cancelled_call_outcome"], "slow");

    let mut undetailed_config = AutumnConfig::default();
    undetailed_config.health.detailed = false;
    let undetailed_state = test_state_with_config(&undetailed_config);
    let app_undetailed = actuator_router(true).with_state(undetailed_state);
    let resp_undetailed = app_undetailed
        .oneshot(
            Request::builder()
                .uri("/actuator/circuitbreakers")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp_undetailed.status(), StatusCode::OK);
    let body_undetailed = axum::body::to_bytes(resp_undetailed.into_body(), usize::MAX)
        .await
        .unwrap();
    let json_undetailed: serde_json::Value = serde_json::from_slice(&body_undetailed).unwrap();
    let list_undetailed = json_undetailed.as_array().expect("Should be a JSON array");
    let item_undetailed = list_undetailed
        .iter()
        .find(|i| i["name"] == "actuator_endpoint_test_breaker")
        .expect("Should find our breaker");
    assert_eq!(item_undetailed["state"], "CLOSED");
    assert!(item_undetailed.get("failure_ratio_threshold").is_none());
    assert!(item_undetailed.get("minimum_sample_count").is_none());
    assert_eq!(item_undetailed["slow_call_ratio"], 0.0);
    assert!(item_undetailed.get("slow_call_rate_threshold").is_none());
    assert!(
        item_undetailed
            .get("slow_call_duration_threshold_ms")
            .is_none()
    );
    assert!(item_undetailed.get("cancelled_call_outcome").is_none());
    crate::circuit_breaker::global_registry().clear();
}

#[test]
fn prometheus_renders_breaker_slow_call_families() {
    let mut out = String::new();
    write_builtin_circuit_breaker_metrics(&mut out, "version=\"stable\"", &[]);
    assert!(out.is_empty(), "no breaker: no family");

    let policy = crate::circuit_breaker::CircuitBreakerPolicy {
        slow_call_duration_threshold: Some(std::time::Duration::ZERO),
        minimum_sample_count: 100,
        ..crate::circuit_breaker::CircuitBreakerPolicy::default()
    };
    let slow = crate::circuit_breaker::CircuitBreaker::new("b\"slow", policy);
    crate::circuit_breaker::CircuitBreakerGuard::new(slow.clone()).success();
    crate::circuit_breaker::CircuitBreakerGuard::new(slow.clone()).success();
    let idle = crate::circuit_breaker::CircuitBreaker::new(
        "a.idle",
        crate::circuit_breaker::CircuitBreakerPolicy::default(),
    );

    write_builtin_circuit_breaker_metrics(&mut out, "version=\"stable\"", &[slow, idle]);
    let want = "\
# HELP autumn_circuit_breaker_slow_calls_total Calls each circuit breaker counted as slow, cancelled slow calls included
# TYPE autumn_circuit_breaker_slow_calls_total counter
autumn_circuit_breaker_slow_calls_total{version=\"stable\",name=\"a.idle\"} 0
autumn_circuit_breaker_slow_calls_total{version=\"stable\",name=\"b\\\"slow\"} 2
# HELP autumn_circuit_breaker_slow_call_ratio Share of slow calls in each circuit breaker sample window
# TYPE autumn_circuit_breaker_slow_call_ratio gauge
autumn_circuit_breaker_slow_call_ratio{version=\"stable\",name=\"a.idle\"} 0
autumn_circuit_breaker_slow_call_ratio{version=\"stable\",name=\"b\\\"slow\"} 1
";
    assert_eq!(out, want);
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn actuator_prometheus_shows_breaker_slow_call_families() {
    let _lock = crate::circuit_breaker::TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::circuit_breaker::global_registry().clear();
    let _breaker = crate::circuit_breaker::global_registry().get_or_create(
        "prometheus_slow_breaker",
        crate::circuit_breaker::CircuitBreakerPolicy::default(),
    );

    let app = actuator_router(true).with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/prometheus")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();
    assert!(text.contains(
            "autumn_circuit_breaker_slow_calls_total{version=\"stable\",name=\"prometheus_slow_breaker\"} 0"
        ));
    assert!(text.contains(
            "autumn_circuit_breaker_slow_call_ratio{version=\"stable\",name=\"prometheus_slow_breaker\"} 0"
        ));
    crate::circuit_breaker::global_registry().clear();
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn test_health_hides_circuit_breakers_when_undetailed() {
    let _lock = crate::circuit_breaker::TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::circuit_breaker::global_registry().clear();

    let _breaker = crate::circuit_breaker::global_registry().get_or_create(
        "test_health_hide_breaker",
        crate::circuit_breaker::CircuitBreakerPolicy {
            failure_ratio_threshold: 0.5,
            sample_window: std::time::Duration::from_secs(10),
            minimum_sample_count: 2,
            open_duration: std::time::Duration::from_secs(60),
            half_open_trial_count: 2,
            ..crate::circuit_breaker::CircuitBreakerPolicy::default()
        },
    );

    let mut detailed_config = AutumnConfig::default();
    detailed_config.health.detailed = true;
    let state = test_state_with_config(&detailed_config);
    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(json["components"]["circuit_breaker.test_health_hide_breaker"].is_object());

    let mut undetailed_config = AutumnConfig::default();
    undetailed_config.health.detailed = false;
    let undetailed_state = test_state_with_config(&undetailed_config);
    let app_undetailed = actuator_router(true).with_state(undetailed_state);
    let resp_undetailed = app_undetailed
        .oneshot(
            Request::builder()
                .uri("/actuator/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp_undetailed.status(), StatusCode::OK);
    let body_undetailed = axum::body::to_bytes(resp_undetailed.into_body(), usize::MAX)
        .await
        .unwrap();
    let json_undetailed: serde_json::Value = serde_json::from_slice(&body_undetailed).unwrap();

    if let Some(components) = json_undetailed.get("components") {
        assert!(
            components
                .get("circuit_breaker.test_health_hide_breaker")
                .is_none()
        );
    }

    crate::circuit_breaker::global_registry().clear();
}

#[tokio::test]
async fn actuator_routes_respect_custom_prefix() {
    let app = actuator_router_with_prefix(
        "/ops",
        ActuatorExposure {
            sensitive: true,
            prometheus: true,
        },
    )
    .with_state(test_state());

    let prefixed = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/ops/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(prefixed.status(), StatusCode::OK);

    let legacy = app
        .oneshot(
            Request::builder()
                .uri("/actuator/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(legacy.status(), StatusCode::NOT_FOUND);
}

#[test]
fn actuator_route_helpers_normalize_prefixes() {
    assert_eq!(actuator_route_glob("ops/"), "/ops/*");
    assert_eq!(actuator_route_path("ops/", "/health"), "/ops/health");
    assert_eq!(actuator_route_glob("/"), "/*");
}

#[tokio::test]
async fn actuator_info_returns_metadata() {
    let app = actuator_router(true).with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/info")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(json["autumn"]["version"].is_string());
    assert_eq!(json["autumn"]["profile"], "dev");
    // A state that does not report its role omits the key.
    assert!(json.get("role").is_none(), "{json}");
}

async fn info_json_for(state: crate::AppState) -> serde_json::Value {
    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/info")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&body).unwrap()
}

// Issue #3542: operators see what this process runs.
#[tokio::test]
async fn actuator_info_reports_the_role_and_its_capabilities() {
    use crate::config::{Capability, ProcessRole};
    for role in [ProcessRole::Combined, ProcessRole::Web, ProcessRole::Worker] {
        let mut state = crate::AppState::for_test();
        state.fields_mut().role = role.into();
        let json = info_json_for(state).await;
        assert_eq!(json["role"]["name"], role.as_str(), "{json}");
        assert_eq!(json["role"]["base"], role.as_str(), "{json}");
        assert_eq!(json["role"]["preset"], false, "{json}");
        let caps = json["role"]["capabilities"]
            .as_object()
            .expect("capabilities object");
        assert_eq!(caps.len(), Capability::ALL.len());
        for &capability in Capability::ALL {
            assert_eq!(
                caps[capability.as_str()],
                serde_json::Value::Bool(role.runs(capability)),
                "role {} capability {}",
                role.as_str(),
                capability.as_str()
            );
        }
        // The existing keys stay.
        for key in ["app", "autumn", "runtime", "build"] {
            assert!(json.get(key).is_some(), "missing {key}: {json}");
        }
    }
}

/// A resolved `[roles.critical]` preset over `worker` (#3543).
fn critical_role_3543() -> crate::config::Role {
    let config: AutumnConfig = toml::from_str(
        "role = \"critical\"\n[roles.critical]\nbase = \"worker\"\n\
             pin = [\"critical\"]\nscheduler = false\n",
    )
    .expect("roles config");
    config.resolve_role().expect("critical resolves")
}

async fn get_body(state: crate::AppState, uri: &str) -> String {
    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "{uri}");
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8(body.to_vec()).unwrap()
}

#[tokio::test]
async fn actuator_info_reports_a_named_role() {
    let mut state = crate::AppState::for_test();
    state.fields_mut().role = critical_role_3543();
    let json = info_json_for(state).await;
    assert_eq!(json["role"]["name"], "critical", "{json}");
    assert_eq!(json["role"]["base"], "worker", "{json}");
    assert_eq!(json["role"]["preset"], true, "{json}");
    assert_eq!(json["role"]["capabilities"]["scheduler"], false, "{json}");
    assert_eq!(json["role"]["capabilities"]["job_workers"], true, "{json}");
}

#[tokio::test]
async fn actuator_info_reports_the_role_mount() {
    let config: AutumnConfig = toml::from_str(
        "role = \"marketing\"\n[roles.marketing]\nbase = \"web\"\n\
             mount = [\"marketing\"]\n",
    )
    .expect("roles config");
    let mut state = crate::AppState::for_test();
    state.fields_mut().role = config.resolve_role().expect("marketing resolves");
    let json = info_json_for(state).await;
    assert_eq!(
        json["role"]["mount"],
        serde_json::json!(["marketing"]),
        "{json}"
    );

    // No `mount`: the key is omitted.
    let json = info_json_for(crate::AppState::for_test()).await;
    assert!(json["role"].get("mount").is_none(), "{json}");
}

#[tokio::test]
async fn actuator_jobs_reports_the_role() {
    let mut state = crate::AppState::for_test();
    state.fields_mut().role = critical_role_3543();
    let body = get_body(state, "/actuator/jobs").await;
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["role"]["name"], "critical", "{json}");
    assert_eq!(json["role"]["base"], "worker", "{json}");
    assert_eq!(
        json["role"]["pin"],
        serde_json::json!(["critical"]),
        "{json}"
    );
    assert!(
        json.get("jobs").is_some() && json.get("queues").is_some(),
        "{json}"
    );

    let body = get_body(crate::AppState::for_test(), "/actuator/jobs").await;
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["role"]["name"], "combined", "{json}");
    assert!(json["role"].get("pin").is_none(), "{json}");
}

/// A preset adds a `role` label to the framework metric families. A
/// built-in role keeps the label set it had.
#[tokio::test]
async fn actuator_prometheus_labels_framework_metrics_with_a_named_role() {
    let mut state = crate::AppState::for_test();
    state.fields_mut().role = critical_role_3543();
    state.metrics().record("GET", "/x", 200, 10);
    let text = get_body(state, "/actuator/prometheus").await;
    assert!(
        text.contains("autumn_http_requests_total{version=\"stable\",role=\"critical\"} 1"),
        "{text}"
    );
    assert!(
        text.contains(
            "autumn_http_responses_total{version=\"stable\",role=\"critical\",status=\"2xx\"} 1"
        ),
        "{text}"
    );
    // Every framework sample that carries `version` carries `role` too.
    for line in text.lines().filter(|l| l.contains("version=\"stable\"")) {
        assert!(line.contains("role=\"critical\""), "{line}");
    }

    let state = crate::AppState::for_test();
    state.metrics().record("GET", "/x", 200, 10);
    let text = get_body(state, "/actuator/prometheus").await;
    assert!(
        text.contains("autumn_http_requests_total{version=\"stable\"} 1"),
        "{text}"
    );
    assert!(!text.contains("role="), "{text}");
}

#[tokio::test]
async fn actuator_info_reports_build_and_git_provenance() {
    // This is the only test in the lib test binary that touches the
    // process-global build context (`__set_build_context` is first-wins),
    // so the injected values below are guaranteed to be the ones rendered.
    fn leak(value: String) -> &'static str {
        Box::leak(value.into_boxed_str())
    }

    // Use the repo's real HEAD: the reported commit must equal `git rev-parse HEAD`. cargo
    // mutants strips .git, so fall back to a default when git fails.
    let head = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map_or_else(
            || "179f1aa78077816d50af3bbed337a9328bc0609b".to_string(),
            |out| out.trim().to_owned(),
        );
    let short: String = head.chars().take(7).collect();

    crate::build_info::__set_build_context(
        "provenance_probe_app",
        "9.9.9",
        Some(leak(head.clone())),
        Some(leak(short.clone())),
        Some("provenance-branch"),
        Some("false"),
        Some("2026-07-09T00:00:00Z"),
    );

    let app = actuator_router(true).with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/info")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();

    // app.name/version are the app's compile-time values, not "unknown".
    assert_eq!(json["app"]["name"], "provenance_probe_app");
    assert_eq!(json["app"]["version"], "9.9.9");
    assert_ne!(json["app"]["version"], "unknown");

    // The build object carries full and short SHA, branch, dirty flag and an ISO-8601 UTC build
    // timestamp; the commit is the real HEAD.
    assert_eq!(json["build"]["git"]["commit"], head);
    assert_eq!(json["build"]["git"]["commit_short"], short);
    assert_eq!(json["build"]["git"]["branch"], "provenance-branch");
    assert_eq!(json["build"]["git"]["dirty"], false);
    assert_eq!(json["build"]["timestamp"], "2026-07-09T00:00:00Z");
    assert_eq!(json["build"]["version"], "9.9.9");
}

#[tokio::test]
async fn actuator_env_available_in_sensitive_mode() {
    let config = AutumnConfig {
        profile: Some("prod".into()),
        server: crate::config::ServerConfig {
            port: 4100,
            ..crate::config::ServerConfig::default()
        },
        telemetry: crate::config::TelemetryConfig {
            enabled: true,
            service_name: "cloud-app".into(),
            ..crate::config::TelemetryConfig::default()
        },
        health: crate::config::HealthConfig {
            path: "/healthz".into(),
            ..crate::config::HealthConfig::default()
        },
        ..AutumnConfig::default()
    };

    let app = actuator_router(true).with_state(test_state_with_config(&config));
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/env")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["active_profile"], "prod");
    assert_eq!(json["properties"]["server.port"], "4100");
    assert_eq!(json["properties"]["telemetry.enabled"], "true");
    assert_eq!(json["properties"]["telemetry.service_name"], "cloud-app");
    assert_eq!(json["properties"]["health.path"], "/healthz");
}

#[tokio::test]
async fn actuator_env_hidden_in_nonsensitive_mode() {
    let app = actuator_router(false).with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/env")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn actuator_graph_hidden_in_nonsensitive_mode() {
    // The graph names every route, its auth requirement and the table it
    // touches — a map of where to look first. It is sensitive-gated like
    // `/env`, not public like `/health`.
    let app = actuator_router(false).with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/graph")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[test]
fn actuator_graph_path_is_listed_only_in_sensitive_mode() {
    assert!(
        actuator_endpoint_paths(
            "/actuator",
            ActuatorExposure {
                sensitive: true,
                prometheus: true
            }
        )
        .contains(&"/actuator/graph".to_owned())
    );
    assert!(
        !actuator_endpoint_paths(
            "/actuator",
            ActuatorExposure {
                sensitive: false,
                prometheus: true
            }
        )
        .contains(&"/actuator/graph".to_owned()),
        "the listing must match the mounts, or the startup barrier seeds a path \
             that is not served"
    );
}

#[cfg(feature = "db")]
#[test]
fn actuator_derivations_path_is_listed_only_in_sensitive_mode() {
    // The listing seeds the startup barrier's allow-list, so a mount without
    // a listed path is a route the barrier holds shut. The document names
    // parent and child tables, so it is sensitive-gated like `/graph`.
    assert!(
        actuator_endpoint_paths(
            "/actuator",
            ActuatorExposure {
                sensitive: true,
                prometheus: true
            }
        )
        .contains(&"/actuator/derivations".to_owned())
    );
    assert!(
        !actuator_endpoint_paths(
            "/actuator",
            ActuatorExposure {
                sensitive: false,
                prometheus: true
            }
        )
        .contains(&"/actuator/derivations".to_owned()),
        "the listing must match the mounts, or the startup barrier seeds a path \
             that is not served"
    );
}

#[cfg(feature = "db")]
#[tokio::test]
async fn actuator_derivations_hidden_in_nonsensitive_mode() {
    let app = actuator_router(false).with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/derivations")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[cfg(feature = "db")]
#[test]
fn actuator_derivations_200_body_is_an_array_of_status_objects() {
    // The endpoint answers `Json(Vec<DerivationStatus>)`, so this pins the
    // body an operator and a dashboard parse. The no-pool and hidden cases
    // are covered below; this is the success shape, which needs no database.
    let statuses = vec![
        crate::derivation::DerivationStatus {
            name: "posts.published_comment_count".to_owned(),
            definition_hash: Some("a".repeat(64)),
            stored_hash: Some("a".repeat(64)),
            backfill_state: Some(crate::derivation::BackfillState::Complete),
            checkpoint: Some(42),
            backfilled_rows: 7,
            updated_at: Some("2026-09-07 00:00:00+00".to_owned()),
            drift: Some(0),
            drift_error: None,
        },
        crate::derivation::DerivationStatus {
            name: "posts.removed".to_owned(),
            definition_hash: None,
            stored_hash: Some("b".repeat(64)),
            backfill_state: Some(crate::derivation::BackfillState::Unregistered),
            checkpoint: None,
            backfilled_rows: 0,
            updated_at: None,
            drift: None,
            drift_error: Some("column does not exist".to_owned()),
        },
    ];
    let body = serde_json::Value::Array(derivation_report("control", statuses));
    let rows = body.as_array().expect("the body is a JSON array");
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row["target"], "control", "every row names its database");
    }
    for row in rows {
        let mut keys: Vec<&str> = row
            .as_object()
            .expect("each row is an object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "backfill_state",
                "backfilled_rows",
                "checkpoint",
                "definition_hash",
                "drift",
                "drift_error",
                "name",
                "stored_hash",
                "target",
                "updated_at",
            ],
            "{row}"
        );
    }
    assert_eq!(rows[0]["backfill_state"], serde_json::json!("complete"));
    assert_eq!(rows[0]["drift"], serde_json::json!(0));
    // A state row this binary declares no derivation for: reported, with no
    // definition hash and no drift figure.
    assert_eq!(rows[1]["backfill_state"], serde_json::json!("unregistered"));
    assert!(rows[1]["definition_hash"].is_null());
    assert!(rows[1]["drift"].is_null());
}

#[cfg(feature = "db")]
#[tokio::test]
async fn actuator_derivations_reports_no_pool_as_unavailable() {
    // 503, not 404: an operator has to be able to tell "this build has no
    // such endpoint" from "this process has no database to report against".
    let app = actuator_router(true).with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/derivations")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
}

/// GET `/actuator/graph` on a real sensitive router over `state`.
async fn get_graph(state: crate::AppState) -> axum::response::Response {
    actuator_router(true)
        .with_state(state)
        .oneshot(
            Request::builder()
                .uri("/actuator/graph")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn actuator_graph_serves_the_installed_graph_over_http() {
    // End to end: install a graph, mount the sensitive router, GET it.
    // `app::tests::graph_installed_before_every_router_build` guards the install site.
    let state = crate::AppState::test_default();
    crate::graph::install(
        &state,
        crate::graph::manifest::build(&[], 0, &[], &[], &[], &[]),
    );

    let resp = get_graph(state).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/json")
    );
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("body");
    let decoded: crate::graph::manifest::ArchitectureGraph =
        serde_json::from_slice(&body).expect("the endpoint must serve the graph document");
    assert_eq!(
        decoded.schema_version,
        crate::graph::manifest::MANIFEST_SCHEMA_VERSION
    );
}

/// Item 17 of #2520: the second app in a process serves its own graph,
/// not the first app's.
#[tokio::test]
async fn two_apps_in_one_process_serve_their_own_graphs() {
    let graph_with = |jobs: usize| {
        let mut graph = crate::graph::manifest::build(&[], 0, &[], &[], &[], &[]);
        graph.completeness.jobs = jobs;
        graph
    };
    let first = crate::AppState::test_default();
    let second = crate::AppState::test_default();
    crate::graph::install(&first, graph_with(1));
    crate::graph::install(&second, graph_with(2));

    for (state, jobs) in [(first, 1), (second, 2)] {
        let resp = get_graph(state).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body");
        let decoded: crate::graph::manifest::ArchitectureGraph =
            serde_json::from_slice(&body).expect("graph document");
        assert_eq!(decoded.completeness.jobs, jobs);
    }
}

/// A state with no installed graph answers 503. This includes a custom
/// `ProvideActuatorState` that keeps the default method.
#[tokio::test]
async fn actuator_graph_is_unavailable_for_a_state_with_no_graph() {
    let resp = get_graph(crate::AppState::test_default()).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);

    let resp = actuator_router(true)
        .with_state(test_state())
        .oneshot(
            Request::builder()
                .uri("/actuator/graph")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn actuator_graph_serves_the_installed_graph() {
    let graph = crate::graph::manifest::build(&[], 0, &[], &[], &[], &[]);
    let json = serde_json::to_vec(&graph).expect("serialize");
    let resp = graph_response(Some(bytes::Bytes::from(json)));
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("body");
    let decoded: crate::graph::manifest::ArchitectureGraph =
        serde_json::from_slice(&body).expect("the endpoint must serve the graph document");
    assert_eq!(decoded, graph);
}

#[tokio::test]
async fn actuator_graph_explains_itself_when_none_is_installed() {
    let resp = graph_response(None);
    assert_eq!(
        resp.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "an app with no graph must say so rather than 404, which would read as \
             'this build has no such endpoint'"
    );
}

#[tokio::test]
async fn actuator_circuitbreakers_hidden_in_nonsensitive_mode() {
    let app = actuator_router(false).with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/circuitbreakers")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[test]
fn redaction_patterns() {
    assert!(should_redact("database.url"));
    assert!(should_redact("api_token"));
    assert!(should_redact("secret_key"));
    assert!(!should_redact("server.port"));
    assert!(!should_redact("log.level"));
}

// ── Metrics endpoint tests ─────────────────────────────────

#[tokio::test]
async fn actuator_metrics_returns_http_stats() {
    let state = test_state();
    state.metrics().record("GET", "/test", 200, 10);
    state.metrics().record("POST", "/test", 500, 50);

    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["http"]["requests_total"], 2);
    assert_eq!(json["http"]["by_status"]["2xx"], 1);
    assert_eq!(json["http"]["by_status"]["5xx"], 1);
}

#[tokio::test]
async fn actuator_metrics_available_in_nonsensitive_mode() {
    let app = actuator_router(false).with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

// Postgres-only: the fixture gives a shard a distinct replica_url, which SQLite refuses at
// config time (`database_backend_consistency`) and at topology build
// (`reject_unusable_sqlite_replica`).
#[cfg(not(feature = "sqlite"))]
#[tokio::test]
#[cfg(feature = "db")]
async fn actuator_metrics_returns_per_shard_stats_when_sharded() {
    let mut state = test_state();
    let config = crate::config::DatabaseConfig {
        shards: vec![
            crate::config::ShardConfig {
                name: "alpha".to_owned(),
                primary_url: "postgres://localhost/alpha".to_owned(),
                slots: None,
                replica_url: None,
                primary_pool_size: Some(4),
                replica_pool_size: None,
                replica_fallback: None,
            },
            crate::config::ShardConfig {
                name: "beta".to_owned(),
                primary_url: "postgres://localhost/beta".to_owned(),
                slots: None,
                replica_url: Some("postgres://localhost/beta_ro".to_owned()),
                primary_pool_size: None,
                replica_pool_size: Some(2),
                replica_fallback: None,
            },
        ],
        ..Default::default()
    };
    state.shards = crate::sharding::create_shard_set(
        &config,
        std::sync::Arc::new(crate::sharding::HashShardRouter),
    )
    .expect("lazy pools build");

    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();

    let shards = json
        .get("database_shards")
        .expect("sharded state exposes database_shards");
    assert_eq!(shards["alpha"]["pool_size"], 4);
    assert_eq!(shards["alpha"]["slots"], 8192);
    assert_eq!(shards["beta"]["replica"]["pool_size"], 2);
}

#[tokio::test]
#[cfg(feature = "db")]
async fn actuator_metrics_returns_db_stats_when_pool_present() {
    use diesel_async::pooled_connection::AsyncDieselConnectionManager;
    use diesel_async::pooled_connection::deadpool::Pool;

    let mut state = test_state();

    // `RuntimeConnection` differs per backend and this test runs on both. Building the manager
    // directly skips `create_pool`'s backend check, so the URL comes from `test_urls`. deadpool
    // is lazy, so no connection is opened.
    let manager = AsyncDieselConnectionManager::<crate::db::RuntimeConnection>::new(
        crate::test_urls::primary("actuator_metrics"),
    );
    let pool = Pool::builder(manager).build().unwrap();

    state.pool = Some(pool);

    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();

    assert!(json.get("database").is_some());
}

async fn scrape_prometheus(state: TestActuatorState) -> String {
    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/prometheus")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8(body.to_vec()).unwrap()
}

/// The value of the one sample line that starts with `prefix`.
fn sample_value(text: &str, prefix: &str) -> f64 {
    let line = text
        .lines()
        .find(|l| l.starts_with(prefix))
        .unwrap_or_else(|| panic!("no sample `{prefix}` in:\n{text}"));
    line.rsplit(' ').next().unwrap().parse().unwrap()
}

#[tokio::test]
async fn prometheus_exports_job_queue_gauges_and_dead_letters() {
    let state = test_state();
    let jobs = state.job_registry.clone();
    jobs.register_on_queue("send_mail", "mail");
    jobs.register_on_queue("resize", "media");
    let now = jobs.now_ms();
    jobs.record_enqueue_scheduled("send_mail", now - 5_000);
    jobs.record_enqueue_scheduled("send_mail", now - 1_000);
    jobs.record_enqueue("resize");
    jobs.record_start("resize");
    jobs.record_failure("resize", "boom".into(), true);

    let text = scrape_prometheus(state).await;

    assert!(
        text.contains("# TYPE autumn_jobs_queue_depth gauge\n"),
        "{text}"
    );
    assert!(
        text.contains("# TYPE autumn_jobs_oldest_age_seconds gauge\n"),
        "{text}"
    );
    assert!(
        text.contains("# TYPE autumn_jobs_dead_letter_total counter\n"),
        "{text}"
    );
    let depth = "autumn_jobs_queue_depth{version=\"stable\",queue=\"mail\"} ";
    assert!((sample_value(&text, depth) - 2.0).abs() < f64::EPSILON);
    let empty = "autumn_jobs_queue_depth{version=\"stable\",queue=\"media\"} ";
    assert!(sample_value(&text, empty).abs() < f64::EPSILON);
    let age = "autumn_jobs_oldest_age_seconds{version=\"stable\",queue=\"mail\"} ";
    assert!(sample_value(&text, age) >= 4.9, "oldest job waited 5s");
    let dead = "autumn_jobs_dead_letter_total{version=\"stable\",job=\"resize\"} ";
    assert!((sample_value(&text, dead) - 1.0).abs() < f64::EPSILON);
    let none = "autumn_jobs_dead_letter_total{version=\"stable\",job=\"send_mail\"} ";
    assert!(sample_value(&text, none).abs() < f64::EPSILON);
}

#[tokio::test]
async fn prometheus_exports_db_pool_wait_histogram() {
    let state = test_state();
    state
        .metrics
        .record_db_pool_wait(std::time::Duration::from_micros(300));
    state
        .metrics
        .record_db_pool_wait(std::time::Duration::from_millis(120));

    let text = scrape_prometheus(state).await;

    assert!(
        text.contains("# TYPE autumn_db_pool_wait_seconds histogram\n"),
        "{text}"
    );
    let first = "autumn_db_pool_wait_seconds_bucket{version=\"stable\",le=\"0.001\"} ";
    assert!((sample_value(&text, first) - 1.0).abs() < f64::EPSILON);
    let inf = "autumn_db_pool_wait_seconds_bucket{version=\"stable\",le=\"+Inf\"} ";
    assert!((sample_value(&text, inf) - 2.0).abs() < f64::EPSILON);
    let count = "autumn_db_pool_wait_seconds_count{version=\"stable\"} ";
    assert!((sample_value(&text, count) - 2.0).abs() < f64::EPSILON);
    let sum = "autumn_db_pool_wait_seconds_sum{version=\"stable\"} ";
    assert!((sample_value(&text, sum) - 0.1203).abs() < 1e-9);
}

#[tokio::test]
#[cfg(feature = "db")]
async fn prometheus_exports_db_pool_gauges() {
    use diesel_async::pooled_connection::AsyncDieselConnectionManager;
    use diesel_async::pooled_connection::deadpool::Pool;

    let mut state = test_state();
    // deadpool is lazy, so no connection is opened.
    let manager = AsyncDieselConnectionManager::<crate::db::RuntimeConnection>::new(
        crate::test_urls::primary("actuator_prometheus_pool"),
    );
    state.pool = Some(Pool::builder(manager).max_size(7).build().unwrap());
    let replica = AsyncDieselConnectionManager::<crate::db::RuntimeConnection>::new(
        crate::test_urls::primary("actuator_prometheus_replica"),
    );
    state.replica_pool = Some(Pool::builder(replica).max_size(3).build().unwrap());

    let text = scrape_prometheus(state).await;
    let replica_max = "autumn_db_pool_max_size{version=\"stable\",pool=\"replica\"} ";
    assert!((sample_value(&text, replica_max) - 3.0).abs() < f64::EPSILON);

    for (name, value) in [
        ("autumn_db_pool_max_size", 7.0),
        ("autumn_db_pool_size", 0.0),
        ("autumn_db_pool_available", 0.0),
        ("autumn_db_pool_waiting", 0.0),
    ] {
        assert!(text.contains(&format!("# TYPE {name} gauge\n")), "{text}");
        let prefix = format!("{name}{{version=\"stable\",pool=\"primary\"}} ");
        assert!((sample_value(&text, &prefix) - value).abs() < f64::EPSILON);
    }
}

#[test]
fn builtin_family_names_cover_queue_and_pool_metrics() {
    for name in [
        "autumn_jobs_queue_depth",
        "autumn_jobs_oldest_age_seconds",
        "autumn_jobs_dead_letter_total",
        "autumn_db_pool_max_size",
        "autumn_db_pool_size",
        "autumn_db_pool_available",
        "autumn_db_pool_waiting",
        "autumn_db_pool_wait_seconds",
        "autumn_db_pool_wait_seconds_bucket",
        "autumn_db_pool_wait_seconds_sum",
        "autumn_db_pool_wait_seconds_count",
    ] {
        assert!(BUILTIN_METRIC_FAMILY_NAMES.contains(&name), "{name}");
    }
}

// ── Config properties endpoint tests ───────────────────────

#[tokio::test]
async fn actuator_configprops_returns_properties() {
    let app = actuator_router(true).with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/configprops")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["active_profile"], "dev");
    assert!(json["properties"].is_object());
}

#[tokio::test]
async fn actuator_configprops_hidden_in_nonsensitive_mode() {
    let app = actuator_router(false).with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/configprops")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[test]
fn configprops_redacts_sensitive_values() {
    let mut props = HashMap::new();
    ConfigProperties::track_property(
        &mut props,
        "database.url",
        "postgres://user:pass@host/db",
        "",
        "dev",
    );
    assert_eq!(props["database.url"].value, "****");
}

#[test]
fn configprops_tracks_default_source() {
    let mut props = HashMap::new();
    ConfigProperties::track_property(&mut props, "server.port", "3000", "3000", "dev");
    assert_eq!(props["server.port"].source, "default");
    assert_eq!(props["server.port"].value, "3000");
}

#[test]
fn configprops_tracks_profile_source() {
    let mut props = HashMap::new();
    ConfigProperties::track_property(&mut props, "log.level", "debug", "info", "dev");
    assert_eq!(props["log.level"].source, "profile_default:dev");
}

// ── Loggers endpoint tests ─────────────────────────────────

#[tokio::test]
async fn actuator_loggers_get_returns_levels() {
    let app = actuator_router(true).with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/loggers")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["current_level"], "info");
    assert!(json["available_levels"].is_array());
}

#[tokio::test]
async fn actuator_loggers_put_changes_level() {
    let state = test_state();
    let app = actuator_router(true).with_state(state.clone());
    let resp = app
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/actuator/loggers/autumn_web")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"level": "debug"}"#))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    // `test_state()` has no reloadable subscriber, so the change is recorded, not applied
    // (#1044). `actuator_loggers_live_reload` covers the `ok` path.
    assert_eq!(json["status"], "recorded");
    assert_eq!(json["applied"], false);

    let overrides = state.log_levels().logger_overrides();
    assert_eq!(
        overrides.get("autumn_web").map(String::as_str),
        Some("debug")
    );
}

#[tokio::test]
async fn actuator_loggers_put_rejects_invalid_level() {
    let app = actuator_router(true).with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/actuator/loggers/autumn_web")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"level": "banana"}"#))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["status"], "error");
}

#[tokio::test]
async fn actuator_loggers_put_rejects_invalid_name() {
    // A name carrying an `EnvFilter` metacharacter (`=`, `,`, whitespace) is rejected with 400
    // and never recorded (#1044). axum's `Path` decodes `has%20space` to a space, which must
    // still be rejected.
    let state = test_state();
    for bogus in ["a=b", "a,b", "has%20space", "a::b=trace"] {
        let app = actuator_router(true).with_state(state.clone());
        let resp = app
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/actuator/loggers/{bogus}"))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"level": "debug"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "logger name {bogus:?} should be rejected"
        );
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["status"], "error");
    }

    // GET /loggers must not list any of the bogus overrides.
    let app = actuator_router(true).with_state(state.clone());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/loggers")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let loggers = json["loggers"].as_object().unwrap();
    assert!(
        loggers.is_empty(),
        "no bogus override should be recorded, got {loggers:?}"
    );
}

#[tokio::test]
async fn actuator_loggers_put_accepts_dotted_and_hyphenated_names() {
    // `.` and `-` appear in real targets (`tower-http`, `my.custom.target`) and are not
    // `EnvFilter` metacharacters, so these names are recorded, not rejected.
    let state = test_state();
    for name in ["tower-http", "my.custom.target", "h2::proto"] {
        let app = actuator_router(true).with_state(state.clone());
        let resp = app
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/actuator/loggers/{name}"))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"level": "debug"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "logger name {name:?} should be accepted, not rejected as invalid"
        );
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        // With no live subscriber a valid name is "recorded"; the point is it is not "error".
        assert_ne!(
            json["status"], "error",
            "valid name {name:?} must not hit the invalid-name error path"
        );
    }

    // GET /loggers must now list the accepted overrides.
    let app = actuator_router(true).with_state(state.clone());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/loggers")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let loggers = json["loggers"].as_object().unwrap();
    for name in ["tower-http", "my.custom.target", "h2::proto"] {
        assert!(
            loggers.contains_key(name),
            "accepted override {name:?} should be recorded, got {loggers:?}"
        );
    }
}

#[tokio::test]
async fn actuator_loggers_put_applied_ok_with_live_subscriber() {
    // With a reloadable subscriber, a valid change reports `{"status":"ok","applied":true}`
    // (#1044). The no-op handle accepts any valid directive.
    let state = test_state();
    state
        .log_levels()
        .attach_reload_handle(crate::telemetry::FilterReloadHandle::accept_all_for_test());

    let app = actuator_router(true).with_state(state.clone());
    let resp = app
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/actuator/loggers/autumn_web")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"level": "debug"}"#))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["status"], "ok");
    assert_eq!(json["applied"], true);

    let overrides = state.log_levels().logger_overrides();
    assert_eq!(
        overrides.get("autumn_web").map(String::as_str),
        Some("debug")
    );
}

#[tokio::test]
async fn actuator_loggers_hidden_in_nonsensitive_mode() {
    let app = actuator_router(false).with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/loggers")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[test]
fn log_levels_set_and_get() {
    let levels = LogLevels::new("info");
    assert_eq!(levels.current_level(), "info");

    let _ = levels.set_logger_level("my_crate", "debug");
    let overrides = levels.logger_overrides();
    assert_eq!(overrides.get("my_crate").map(String::as_str), Some("debug"));
}

#[test]
fn log_levels_root_updates_current() {
    let levels = LogLevels::new("info");
    let change = levels.set_logger_level("root", "trace");
    assert_eq!(change.previous(), Some("info"));
    assert_eq!(levels.current_level(), "trace");
}

#[test]
fn root_level_change_preserves_startup_per_target_directives() {
    // `PUT /actuator/loggers/root` replaces only the global level, so the startup per-target
    // directives must survive it.
    let levels = LogLevels::new("info,tower_http=warn,my_app=debug");
    levels.attach_reload_handle(crate::telemetry::FilterReloadHandle::accept_all_for_test());

    // The startup per-target directives are seeded as overrides, leaving
    // only the bare global level in `current_level`.
    let seeded = levels.logger_overrides();
    assert_eq!(seeded.get("tower_http").map(String::as_str), Some("warn"));
    assert_eq!(seeded.get("my_app").map(String::as_str), Some("debug"));
    assert_eq!(levels.current_level(), "info");

    // Raising the root level must NOT wipe the module-specific directives.
    let change = levels.set_logger_level("root", "warn");
    assert!(matches!(change, LogLevelChange::Applied { .. }));
    assert_eq!(levels.current_level(), "warn");

    let overrides = levels.logger_overrides();
    assert_eq!(
        overrides.get("tower_http").map(String::as_str),
        Some("warn"),
        "tower_http directive must survive a root-level change"
    );
    assert_eq!(
        overrides.get("my_app").map(String::as_str),
        Some("debug"),
        "my_app directive must survive a root-level change"
    );

    // The rebuilt live directive still carries both per-target directives.
    let directive = levels.rebuilt_directive_for_test();
    assert!(
        directive.contains("tower_http=warn"),
        "rebuilt directive dropped tower_http: {directive}"
    );
    assert!(
        directive.contains("my_app=debug"),
        "rebuilt directive dropped my_app: {directive}"
    );
}

#[test]
fn bare_non_level_segment_is_a_trace_target_not_the_global_level() {
    // `EnvFilter` semantics: in `info,my_app`, `info` is the global level and the bare `my_app`
    // is a target directive at trace.
    let levels = LogLevels::new("info,my_app");
    assert_eq!(levels.current_level(), "info");
    let overrides = levels.logger_overrides();
    assert_eq!(
        overrides.get("my_app").map(String::as_str),
        Some("trace"),
        "bare non-level segment must become a trace target"
    );

    // The rebuilt directive is equivalent to `info,my_app=trace`.
    assert_eq!(levels.rebuilt_directive_for_test(), "info,my_app=trace");

    // A subsequent root PUT to `warn` keeps `my_app` as a target.
    levels.attach_reload_handle(crate::telemetry::FilterReloadHandle::accept_all_for_test());
    let change = levels.set_logger_level("root", "warn");
    assert!(matches!(change, LogLevelChange::Applied { .. }));
    assert_eq!(levels.current_level(), "warn");
    assert_eq!(
        levels.logger_overrides().get("my_app").map(String::as_str),
        Some("trace"),
        "my_app target must survive a root-level change"
    );
}

#[test]
fn mixed_bare_level_explicit_target_and_bare_target() {
    // `debug,tower_http=warn,my_app`: global=debug, explicit tower_http=warn,
    // and the bare `my_app` becomes a trace target.
    let levels = LogLevels::new("debug,tower_http=warn,my_app");
    assert_eq!(levels.current_level(), "debug");
    let overrides = levels.logger_overrides();
    assert_eq!(
        overrides.get("tower_http").map(String::as_str),
        Some("warn")
    );
    assert_eq!(overrides.get("my_app").map(String::as_str), Some("trace"));

    // Targets are emitted sorted after the global level.
    assert_eq!(
        levels.rebuilt_directive_for_test(),
        "debug,my_app=trace,tower_http=warn"
    );
}

#[test]
fn purely_bare_level_config_has_no_target_overrides() {
    let levels = LogLevels::new("info");
    assert_eq!(levels.current_level(), "info");
    assert!(levels.logger_overrides().is_empty());
    assert_eq!(levels.rebuilt_directive_for_test(), "info");
}

// ── Prometheus endpoint tests ──────────────────────────────

#[tokio::test]
async fn actuator_prometheus_returns_metrics() {
    let state = test_state();
    state.metrics().record("GET", "/test", 200, 10);
    state.metrics().record("POST", "/test", 500, 50);

    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/prometheus")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers().get("content-type").unwrap(),
        "text/plain; version=0.0.4"
    );

    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();

    assert!(text.contains("# HELP autumn_http_requests_total Total number of HTTP requests"));
    assert!(text.contains("# TYPE autumn_http_requests_total counter"));
    assert!(text.contains("autumn_http_requests_total{version=\"stable\"} 2"));

    assert!(text.contains("autumn_http_requests_active{version=\"stable\"} "));
    assert!(text.contains("autumn_http_responses_total{version=\"stable\",status=\"2xx\"} 1"));
    assert!(text.contains("autumn_http_responses_total{version=\"stable\",status=\"5xx\"} 1"));

    // Latency is a histogram in seconds, labelled by version, method,
    // route and status class. The deprecated summary keeps the quantiles.
    assert!(text.contains("# TYPE autumn_http_request_duration_seconds histogram"));
    assert!(text.contains(
            "autumn_http_request_duration_seconds_count{version=\"stable\",method=\"GET\",route=\"/test\",status_class=\"2xx\"} 1"
        ));
    assert!(text.contains(
            "autumn_http_request_duration_seconds_count{version=\"stable\",method=\"POST\",route=\"/test\",status_class=\"5xx\"} 1"
        ));
    assert!(text.contains("# TYPE autumn_http_request_duration_quantiles_seconds summary"));
    assert!(text.contains(
        "autumn_http_request_duration_quantiles_seconds{version=\"stable\",quantile=\"0.99\"}"
    ));

    assert!(text.contains(
        "autumn_http_route_requests_total{version=\"stable\",method=\"GET\",route=\"/test\"} 1"
    ));
    assert!(text.contains(
        "autumn_http_route_requests_total{version=\"stable\",method=\"POST\",route=\"/test\"} 1"
    ));

    assert!(text.contains("# HELP autumn_request_timeouts_total"));
    assert!(text.contains("# TYPE autumn_request_timeouts_total counter"));
    assert!(text.contains("autumn_request_timeouts_total{version=\"stable\"} 0"));

    assert!(text.contains("# HELP autumn_read_your_writes_pins_total"));
    assert!(text.contains("# TYPE autumn_read_your_writes_pins_total counter"));
    assert!(text.contains("autumn_read_your_writes_pins_total{version=\"stable\"} 0"));

    assert!(text.contains("# HELP autumn_db_connections_discarded_total"));
    assert!(text.contains("# TYPE autumn_db_connections_discarded_total counter"));
    assert!(text.contains("autumn_db_connections_discarded_total{version=\"stable\"} 0"));

    assert!(text.contains("# HELP autumn_requests_shed_total"));
    assert!(text.contains("# TYPE autumn_requests_shed_total counter"));
    assert!(text.contains("autumn_requests_shed_total{version=\"stable\"} 0"));

    assert!(text.contains("# TYPE autumn_admission_limit gauge"));
    assert!(text.contains("autumn_admission_limit{version=\"stable\"} 0"));
    assert!(text.contains("# TYPE autumn_admission_shed_total counter"));
    assert!(
        text.contains(
            "autumn_admission_shed_total{version=\"stable\",criticality=\"sheddable\"} 0"
        )
    );
    assert!(text.contains("# TYPE autumn_tenant_bulkhead_rejections_total counter"));
    assert!(text.contains(
        "autumn_tenant_bulkhead_rejections_total{version=\"stable\",kind=\"request\"} 0"
    ));
    assert!(
        text.contains("autumn_tenant_bulkhead_rejections_total{version=\"stable\",kind=\"db\"} 0")
    );
}

/// Issue #3055: clones share one dead-letter trim counter.
#[test]
fn job_registry_dead_letter_trim_counter_is_shared() {
    let registry = JobRegistry::new();
    let clone = registry.clone();
    assert_eq!(registry.dead_letter_trimmed_total(), 0);

    clone.record_dead_letter_trimmed(3);
    registry.record_dead_letter_trimmed(0);
    registry.record_dead_letter_trimmed(2);
    assert_eq!(registry.dead_letter_trimmed_total(), 5);
    assert_eq!(clone.dead_letter_trimmed_total(), 5);
}

/// Issue #3055: the trim counter is a built-in Prometheus family.
#[tokio::test]
async fn prometheus_includes_dead_letter_trimmed_counter() {
    const NAME: &str = "autumn_jobs_dead_letter_trimmed_total";
    assert!(BUILTIN_METRIC_FAMILY_NAMES.contains(&NAME));

    let state = test_state();
    let scrape = |state: TestActuatorState| async move {
        let resp = actuator_router(true)
            .with_state(state)
            .oneshot(
                Request::builder()
                    .uri("/actuator/prometheus")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8(body.to_vec()).unwrap()
    };

    // A zero sample exists before the first trim, so an alert can use rate().
    let text = scrape(state.clone()).await;
    assert!(text.contains(&format!("# TYPE {NAME} counter")), "{text}");
    assert!(
        text.contains(&format!("{NAME}{{version=\"stable\"}} 0\n")),
        "{text}"
    );

    state.job_registry.record_dead_letter_trimmed(7);
    let text = scrape(state).await;
    assert!(
        text.contains(&format!("{NAME}{{version=\"stable\"}} 7\n")),
        "{text}"
    );
}

#[cfg(feature = "cache-moka")]
#[tokio::test]
async fn prometheus_includes_cache_read_through_counters() {
    // read_through_metrics() is a process-wide singleton shared with other
    // tests in this crate; assert presence and a monotonic delta rather
    // than an absolute value.
    let before = crate::cache::read_through_metrics().snapshot();
    let cache: std::sync::Arc<dyn crate::cache::Cache> =
        std::sync::Arc::new(crate::cache::MokaCache::new(10, None));
    let key = format!("actuator-prometheus-cache-test-{before:?}");
    let _: i32 =
        crate::cache::get_or_compute(&cache, &key, None, || async move { Ok::<i32, String>(1) })
            .await
            .unwrap();
    let after = crate::cache::read_through_metrics().snapshot();
    assert!(after.fills > before.fills, "fills counter must increase");

    let state = test_state();
    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/prometheus")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();

    for name in [
        "autumn_cache_read_through_hits_total",
        "autumn_cache_read_through_misses_total",
        "autumn_cache_read_through_coalesced_waits_total",
        "autumn_cache_read_through_fills_total",
        "autumn_cache_read_through_fill_failures_total",
        "autumn_cache_read_through_stale_serves_total",
        "autumn_cache_fill_lock_acquires_total",
        "autumn_cache_fill_lock_contended_total",
        "autumn_cache_read_through_stale_if_error_serves_total",
        "autumn_cache_invalidation_failures_total",
    ] {
        assert!(
            text.contains(&format!("# TYPE {name} counter")),
            "missing TYPE line for {name} in:\n{text}"
        );
        assert!(
            text.contains(&format!("{name}{{version=\"stable\"}}")),
            "missing value line for {name} in:\n{text}"
        );
    }
}

#[cfg(feature = "cache-moka")]
#[tokio::test]
async fn metrics_json_includes_cache_section() {
    let cache: std::sync::Arc<dyn crate::cache::Cache> =
        std::sync::Arc::new(crate::cache::MokaCache::new(10, None));
    let key = "actuator-metrics-json-cache-test";
    let _: i32 =
        crate::cache::get_or_compute(&cache, key, None, || async move { Ok::<i32, String>(1) })
            .await
            .unwrap();

    let state = test_state();
    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(json["cache"]["fills"].as_u64().unwrap() >= 1);
    assert!(json["cache"]["hits"].is_u64());
    assert!(json["cache"]["misses"].is_u64());
    assert!(json["cache"]["coalesced_waits"].is_u64());
    assert!(json["cache"]["fill_failures"].is_u64());
    assert!(json["cache"]["stale_serves"].is_u64());
    assert!(json["cache"]["fill_lock_acquires"].is_u64());
    assert!(json["cache"]["fill_lock_contended"].is_u64());
    assert!(json["cache"]["stale_if_error_serves"].is_u64());
    assert!(json["cache"]["invalidation_failures"].is_u64());
}

#[tokio::test]
async fn actuator_prometheus_labels_metrics_with_canary_version() {
    // A replica whose deploy_version() is "canary" must tag its metric
    // families with version="canary" so a controller can compare cohorts.
    let mut state = test_state();
    state.deploy_version = crate::canary::CANARY.to_owned();
    // Latencies in ms: spread so p50 < p95/p99 and the slowest is 1200 ms.
    state.metrics().record("GET", "/test", 200, 10);
    state.metrics().record("GET", "/test", 200, 20);
    state.metrics().record("GET", "/test", 500, 1200);

    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/prometheus")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();

    assert!(text.contains("autumn_http_requests_total{version=\"canary\"} 3"));
    assert!(text.contains("autumn_http_responses_total{version=\"canary\",status=\"5xx\"} 1"));
    // Must not leak the default "stable" label when running as canary.
    assert!(!text.contains("version=\"stable\""));

    // Quantiles are reported in seconds (ms / 1000) and satisfy p50 <= p95 <= p99.
    let quantile = |q: &str| -> f64 {
        let needle = format!(
            "autumn_http_request_duration_quantiles_seconds{{version=\"canary\",quantile=\"{q}\"}} "
        );
        let line = text
            .lines()
            .find(|l| l.starts_with(&needle))
            .unwrap_or_else(|| panic!("missing duration line for quantile {q}"));
        line[needle.len()..].trim().parse().unwrap()
    };
    let (p50, p95, p99) = (quantile("0.5"), quantile("0.95"), quantile("0.99"));
    assert!(p50 <= p95, "p50 ({p50}) must be <= p95 ({p95})");
    assert!(p95 <= p99, "p95 ({p95}) must be <= p99 ({p99})");
    // Slowest sample was 1200 ms, so the top quantile must read 1.2 seconds.
    assert!(
        (p99 - 1.2).abs() < f64::EPSILON,
        "p99 should be 1.2s, got {p99}"
    );
}

#[tokio::test]
async fn actuator_prometheus_available_in_nonsensitive_mode() {
    let app = actuator_router(false).with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/prometheus")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn actuator_prometheus_available_when_export_enabled_and_nonsensitive() {
    // Metrics export is decoupled from sensitive: prometheus is reachable while
    // env/configprops/loggers/tasks are not.
    let app = actuator_router_with_prefix(
        "/actuator",
        ActuatorExposure {
            sensitive: false,
            prometheus: true,
        },
    )
    .with_state(test_state());
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/actuator/prometheus")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Sensitive surfaces stay closed under the non-sensitive metrics config.
    for sensitive_path in [
        "/actuator/env",
        "/actuator/configprops",
        "/actuator/loggers",
        "/actuator/tasks",
        "/actuator/jobs",
        "/actuator/ui/tasks",
    ] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(sensitive_path)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "{sensitive_path} should be unavailable when actuator is non-sensitive"
        );
    }
}

#[tokio::test]
async fn actuator_prometheus_unavailable_when_export_disabled() {
    let app = actuator_router_with_prefix(
        "/actuator",
        ActuatorExposure {
            sensitive: false,
            prometheus: false,
        },
    )
    .with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/prometheus")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn actuator_prometheus_unavailable_when_export_disabled_even_if_sensitive() {
    // Disabling export wins even when sensitive endpoints are enabled.
    let app = actuator_router_with_prefix(
        "/actuator",
        ActuatorExposure {
            sensitive: true,
            prometheus: false,
        },
    )
    .with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/prometheus")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[test]
fn actuator_endpoint_paths_respects_prometheus_toggle() {
    let enabled = actuator_endpoint_paths(
        "/actuator",
        ActuatorExposure {
            sensitive: false,
            prometheus: true,
        },
    );
    assert!(
        enabled.iter().any(|p| p == "/actuator/prometheus"),
        "prometheus path should be listed when export is enabled: {enabled:?}"
    );

    let disabled = actuator_endpoint_paths(
        "/actuator",
        ActuatorExposure {
            sensitive: false,
            prometheus: false,
        },
    );
    assert!(
        !disabled.iter().any(|p| p == "/actuator/prometheus"),
        "prometheus path should be absent when export is disabled: {disabled:?}"
    );
}

// ── Tasks endpoint tests ───────────────────────────────────

#[tokio::test]
async fn actuator_tasks_returns_registered_tasks() {
    let state = test_state();
    state.task_registry().register("cleanup", "every 5m");
    state.task_registry().record_start("cleanup");
    state.task_registry().record_success("cleanup", 150);

    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/tasks")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let task = &json["scheduled_tasks"]["cleanup"];
    assert_eq!(task["schedule"], "every 5m");
    assert_eq!(task["status"], "idle");
    assert_eq!(task["total_runs"], 1);
    assert_eq!(task["total_failures"], 0);
    assert_eq!(task["last_result"], "ok");
    assert_eq!(task["last_duration_ms"], 150);
}

#[tokio::test]
async fn actuator_jobs_returns_registered_jobs() {
    let state = test_state();
    state.job_registry().register("send_email");
    state.job_registry().record_enqueue("send_email");
    state.job_registry().record_start("send_email");
    state.job_registry().record_success("send_email");

    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/jobs")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let job = &json["jobs"]["send_email"];
    assert_eq!(job["queued"], 0);
    assert_eq!(job["in_flight"], 0);
    assert_eq!(job["total_successes"], 1);
    assert_eq!(job["total_failures"], 0);
}

#[cfg(feature = "ws")]
#[tokio::test]
async fn actuator_channels_returns_metrics() {
    let state = test_state();
    let mut rx = state.channels().subscribe("feed");
    state
        .channels()
        .broadcast()
        .publish("feed", "hello")
        .expect("publish should succeed");
    rx.try_recv().expect("subscriber should receive payload");

    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/channels")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let feed = &json["channels"]["feed"];
    assert_eq!(feed["subscriber_count"], 1);
    assert_eq!(feed["lifetime_publish_count"], 1);
    assert_eq!(feed["dropped_count"], 0);
    assert_eq!(feed["lagged_count"], 0);
}

#[tokio::test]
async fn actuator_tasks_hidden_in_nonsensitive_mode() {
    let app = actuator_router(false).with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/tasks")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[test]
fn task_registry_records_failure() {
    let registry = TaskRegistry::new();
    registry.register("my_task", "cron 0 * * * *");
    registry.record_start("my_task");
    registry.record_failure("my_task", 200, "connection refused");

    let snapshot = registry.snapshot();
    let task = &snapshot["my_task"];
    assert_eq!(task.status, "idle");
    assert_eq!(task.total_runs, 1);
    assert_eq!(task.total_failures, 1);
    assert_eq!(task.last_result.as_deref(), Some("failed"));
    assert_eq!(task.last_error.as_deref(), Some("connection refused"));
}

#[test]
fn task_registry_empty_snapshot() {
    let registry = TaskRegistry::new();
    assert!(registry.snapshot().is_empty());
}
#[test]
fn log_levels_rejects_new_key_at_capacity() {
    let levels = LogLevels::new("info");
    // Fill to capacity
    for i in 0..1000 {
        let _ = levels.set_logger_level(&format!("logger_{i}"), "debug");
    }

    let result = levels.set_logger_level("logger_1000", "warn");
    assert!(matches!(result, LogLevelChange::Rejected { .. }));
    assert_eq!(levels.logger_overrides().len(), 1000);
    assert_eq!(levels.logger_overrides().get("logger_1000"), None);
}

#[test]
fn log_levels_accepts_existing_key_at_capacity() {
    let levels = LogLevels::new("info");
    // Fill to capacity
    for i in 0..1000 {
        let _ = levels.set_logger_level(&format!("logger_{i}"), "debug");
    }

    let change = levels.set_logger_level("logger_999", "warn");
    assert_eq!(change.previous(), Some("debug"));
    assert_eq!(levels.logger_overrides().len(), 1000);
    assert_eq!(
        levels
            .logger_overrides()
            .get("logger_999")
            .map(String::as_str),
        Some("warn")
    );
}

#[test]
fn task_registry_records_multiple_successes_and_failures() {
    let registry = TaskRegistry::new();
    registry.register("my_task", "cron * * * * *");

    registry.record_start("my_task");
    registry.record_success("my_task", 100);

    registry.record_start("my_task");
    registry.record_success("my_task", 110);

    let snapshot = registry.snapshot();
    let task = &snapshot["my_task"];
    assert_eq!(task.total_runs, 2);
    assert_eq!(task.total_failures, 0);

    registry.record_start("my_task");
    registry.record_failure("my_task", 50, "failed");

    let snapshot2 = registry.snapshot();
    let task2 = &snapshot2["my_task"];
    assert_eq!(task2.total_runs, 3);
    assert_eq!(task2.total_failures, 1);
}

#[test]
fn configprops_tracks_custom_profile() {
    let mut props = HashMap::new();
    ConfigProperties::track_property(&mut props, "log.level", "debug", "info", "custom_profile");
    assert_eq!(props["log.level"].source, "autumn.toml");
}

#[test]
fn configprops_tracks_dev_prod_profiles() {
    let mut props = HashMap::new();
    ConfigProperties::track_property(&mut props, "log.level", "debug", "info", "dev");
    assert_eq!(props["log.level"].source, "profile_default:dev");

    ConfigProperties::track_property(&mut props, "log.format", "json", "text", "prod");
    assert_eq!(props["log.format"].source, "profile_default:prod");
}

#[test]
fn configprops_returns_default_when_values_match() {
    let mut props = HashMap::new();
    ConfigProperties::track_property(&mut props, "log.level", "info", "info", "dev");
    assert_eq!(props["log.level"].source, "default");
}

#[tokio::test]
async fn actuator_ui_dashboard_returns_html_or_unimplemented() {
    let app = actuator_router(true).with_state(test_state());

    let res = app
        .oneshot(
            Request::builder()
                .uri("/actuator/ui")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    if cfg!(feature = "maud") {
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.headers().get("content-type").unwrap(),
            "text/html; charset=utf-8"
        );
    } else {
        assert_eq!(res.status(), StatusCode::NOT_IMPLEMENTED);
    }
}

#[tokio::test]
async fn actuator_ui_metrics_returns_html_or_unimplemented() {
    let app = actuator_router(true).with_state(test_state());

    let res = app
        .oneshot(
            Request::builder()
                .uri("/actuator/ui/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    if cfg!(feature = "maud") {
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.headers().get("content-type").unwrap(),
            "text/html; charset=utf-8"
        );
    } else {
        assert_eq!(res.status(), StatusCode::NOT_IMPLEMENTED);
    }
}

#[tokio::test]
async fn actuator_ui_tasks_returns_html_or_unimplemented() {
    let app = actuator_router(true).with_state(test_state());

    let res = app
        .oneshot(
            Request::builder()
                .uri("/actuator/ui/tasks")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    if cfg!(feature = "maud") {
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.headers().get("content-type").unwrap(),
            "text/html; charset=utf-8"
        );
    } else {
        assert_eq!(res.status(), StatusCode::NOT_IMPLEMENTED);
    }
}

#[tokio::test]
async fn test_actuator_router_calls_prefix_variant() {
    let app = actuator_router(false).with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
}

// ── /actuator/a11y endpoint ───────────────────────────────

#[tokio::test]
async fn actuator_a11y_returns_posture_json() {
    let app = actuator_router(false).with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/a11y")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(json["lang_set"].is_boolean(), "{json}");
    assert!(json["skip_link_present"].is_boolean(), "{json}");
    assert!(json["landmark_regions_present"].is_boolean(), "{json}");
}

#[tokio::test]
async fn actuator_a11y_available_in_nonsensitive_mode() {
    let app = actuator_router(false).with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/a11y")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn actuator_a11y_posture_default_values() {
    let app = actuator_router(true).with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/a11y")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["lang_set"], false, "{json}");
    assert_eq!(json["skip_link_present"], false, "{json}");
    assert_eq!(json["landmark_regions_present"], false, "{json}");
}

#[test]
fn a11y_posture_all_passing_is_compliant() {
    let posture = A11yPosture {
        lang_set: true,
        skip_link_present: true,
        landmark_regions_present: true,
    };
    assert!(posture.is_compliant());
}

#[test]
fn a11y_posture_missing_lang_is_not_compliant() {
    let posture = A11yPosture {
        lang_set: false,
        skip_link_present: true,
        landmark_regions_present: true,
    };
    assert!(!posture.is_compliant());
}

#[tokio::test]
async fn actuator_a11y_endpoint_paths_includes_a11y() {
    let paths = actuator_endpoint_paths(
        "/actuator",
        ActuatorExposure {
            sensitive: false,
            prometheus: true,
        },
    );
    assert!(
        paths.iter().any(|p| p == "/actuator/a11y"),
        "a11y path not found in: {paths:?}"
    );
}

// ── MetricsSource / MetricsSourceRegistry tests ────────────

#[test]
fn metrics_source_registry_registers_and_collects() {
    struct FixedSource;
    impl MetricsSource for FixedSource {
        fn collect(&self) -> Vec<MetricFamily> {
            vec![MetricFamily {
                name: "plugin_requests_total".to_string(),
                help: "Plugin request count".to_string(),
                kind: MetricKind::Counter,
                samples: vec![MetricSample {
                    labels: vec![],
                    value: 42.0,
                }],
            }]
        }
    }

    let registry = MetricsSourceRegistry::new();
    registry
        .register("myplugin", Arc::new(FixedSource))
        .unwrap();

    let all = registry.collect_all();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].0, "myplugin");
    assert_eq!(all[0].1[0].name, "plugin_requests_total");
    assert!((all[0].1[0].samples[0].value - 42.0).abs() < f64::EPSILON);
}

#[test]
fn metrics_source_registry_rejects_duplicate_name() {
    struct EmptySource;
    impl MetricsSource for EmptySource {
        fn collect(&self) -> Vec<MetricFamily> {
            vec![]
        }
    }

    let registry = MetricsSourceRegistry::new();
    registry.register("dup", Arc::new(EmptySource)).unwrap();
    let result = registry.register("dup", Arc::new(EmptySource));
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("dup"));
}

#[test]
fn metrics_source_registry_isolates_panicking_source() {
    struct PanickingSource;
    impl MetricsSource for PanickingSource {
        fn collect(&self) -> Vec<MetricFamily> {
            panic!("source panicked!")
        }
    }

    let registry = MetricsSourceRegistry::new();
    registry
        .register("panicker", Arc::new(PanickingSource))
        .unwrap();

    let all = registry.collect_all();
    assert_eq!(all.len(), 1);
    assert_eq!(
        all[0].1.len(),
        0,
        "panicking source should yield no families"
    );

    let errors = registry.error_counts();
    assert_eq!(errors.get("panicker"), Some(&1));
}

#[tokio::test]
async fn prometheus_endpoint_includes_plugin_source_families() {
    struct GaugeSource;
    impl MetricsSource for GaugeSource {
        fn collect(&self) -> Vec<MetricFamily> {
            vec![MetricFamily {
                name: "plugin_queue_depth".to_string(),
                help: "Plugin queue depth".to_string(),
                kind: MetricKind::Gauge,
                samples: vec![MetricSample {
                    labels: vec![("shard".to_string(), "a".to_string())],
                    value: 7.0,
                }],
            }]
        }
    }

    let state = test_state();
    state
        .metrics_source_registry
        .register("gauge_plugin", Arc::new(GaugeSource))
        .unwrap();

    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/prometheus")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();

    assert!(
        text.contains("# HELP plugin_queue_depth Plugin queue depth"),
        "missing HELP line in:\n{text}"
    );
    assert!(
        text.contains("# TYPE plugin_queue_depth gauge"),
        "missing TYPE line in:\n{text}"
    );
    assert!(
        text.contains("plugin_queue_depth{shard=\"a\"} 7"),
        "missing sample line in:\n{text}"
    );
}

#[tokio::test]
async fn prometheus_endpoint_emits_error_counter_for_panicking_source() {
    struct PanickingSource;
    impl MetricsSource for PanickingSource {
        fn collect(&self) -> Vec<MetricFamily> {
            panic!("oops")
        }
    }

    let state = test_state();
    state
        .metrics_source_registry
        .register("panic_src", Arc::new(PanickingSource))
        .unwrap();

    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/prometheus")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();

    assert!(
        text.contains("autumn_metrics_source_errors_total{source=\"panic_src\"} 1"),
        "missing error counter in:\n{text}"
    );
}

#[tokio::test]
async fn metrics_endpoint_includes_sources_section() {
    struct SampleSource;
    impl MetricsSource for SampleSource {
        fn collect(&self) -> Vec<MetricFamily> {
            vec![MetricFamily {
                name: "custom_counter".to_string(),
                help: "A custom counter".to_string(),
                kind: MetricKind::Counter,
                samples: vec![MetricSample {
                    labels: vec![],
                    value: 5.0,
                }],
            }]
        }
    }

    let state = test_state();
    state
        .metrics_source_registry
        .register("my_source", Arc::new(SampleSource))
        .unwrap();

    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();

    assert!(
        json.get("sources").is_some(),
        "metrics JSON missing 'sources' key"
    );
    assert!(
        json["sources"].get("my_source").is_some(),
        "sources missing 'my_source' key"
    );
}

#[test]
fn metrics_source_registry_preserves_insertion_order() {
    struct NamedSource(&'static str);
    impl MetricsSource for NamedSource {
        fn collect(&self) -> Vec<MetricFamily> {
            vec![MetricFamily {
                name: self.0.to_string(),
                help: String::new(),
                kind: MetricKind::Counter,
                samples: vec![],
            }]
        }
    }

    let registry = MetricsSourceRegistry::new();
    registry
        .register("alpha", Arc::new(NamedSource("alpha_metric")))
        .unwrap();
    registry
        .register("beta", Arc::new(NamedSource("beta_metric")))
        .unwrap();
    registry
        .register("gamma", Arc::new(NamedSource("gamma_metric")))
        .unwrap();

    let all = registry.collect_all();
    assert_eq!(all[0].0, "alpha");
    assert_eq!(all[1].0, "beta");
    assert_eq!(all[2].0, "gamma");
}

// ── render_plugin_sources edge-case coverage ──────────────────────────

#[test]
fn escape_help_text_escapes_backslash_and_newline() {
    assert_eq!(escape_help_text("a\\b\nc"), "a\\\\b\\nc");
    assert_eq!(escape_help_text("plain"), "plain");
    assert_eq!(escape_help_text(""), "");
}

#[test]
fn format_sample_value_handles_special_floats() {
    assert_eq!(format_sample_value(f64::INFINITY), "+Inf");
    assert_eq!(format_sample_value(f64::NEG_INFINITY), "-Inf");
    assert_eq!(format_sample_value(f64::NAN), "NaN");
    assert_eq!(format_sample_value(0.0), "0");
    assert_eq!(format_sample_value(1.5), "1.5");
}

#[test]
fn is_valid_metric_name_accepts_valid_and_rejects_invalid() {
    assert!(is_valid_metric_name("http_requests_total"));
    assert!(is_valid_metric_name("_private"));
    assert!(is_valid_metric_name("ns:metric"));
    assert!(!is_valid_metric_name(""));
    assert!(!is_valid_metric_name("0starts_with_digit"));
    assert!(!is_valid_metric_name("has-hyphen"));
}

proptest::proptest! {
    /// The byte readers give the answer the grammar gives when it is
    /// read by character, for any string: ASCII, other scripts, and
    /// letters that are alphabetic but not ASCII.
    #[test]
    fn name_grammars_read_by_byte_match_the_grammar_by_character(
        s in "[a-zA-Z0-9_:\\-. éßЖ中𝒜\u{0}\u{7f}\u{85}]{0,12}",
    ) {
        let metric_by_char = {
            let mut it = s.chars();
            matches!(it.next(), Some(c) if c.is_ascii_alphabetic() || c == '_' || c == ':')
                && it.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':')
        };
        let label_by_char = {
            let mut it = s.chars();
            matches!(it.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
                && it.all(|c| c.is_ascii_alphanumeric() || c == '_')
        };
        proptest::prop_assert_eq!(is_valid_metric_name(&s), metric_by_char, "{:?}", s);
        proptest::prop_assert_eq!(is_valid_label_name(&s), label_by_char, "{:?}", s);
    }
}

#[test]
fn name_grammars_reject_letters_outside_ascii() {
    for name in ["é", "aé", "éa", "a\u{85}", "ж_total", "a中", "_𝒜"] {
        assert!(!is_valid_metric_name(name), "{name}");
        assert!(!is_valid_label_name(name), "{name}");
    }
}

#[test]
fn is_valid_label_name_accepts_valid_and_rejects_invalid() {
    assert!(is_valid_label_name("shard"));
    assert!(is_valid_label_name("_internal"));
    assert!(is_valid_label_name("a1"));
    assert!(!is_valid_label_name(""));
    assert!(!is_valid_label_name("0starts_digit"));
    assert!(!is_valid_label_name("has-hyphen"));
    assert!(!is_valid_label_name("has.dot"));
}

#[tokio::test]
async fn prometheus_endpoint_skips_family_with_invalid_metric_name() {
    struct BadNameSource;
    impl MetricsSource for BadNameSource {
        fn collect(&self) -> Vec<MetricFamily> {
            vec![
                MetricFamily {
                    name: "invalid-name".to_string(),
                    help: "should be skipped".to_string(),
                    kind: MetricKind::Counter,
                    samples: vec![],
                },
                MetricFamily {
                    name: "valid_name".to_string(),
                    help: "should appear".to_string(),
                    kind: MetricKind::Counter,
                    samples: vec![MetricSample {
                        labels: vec![],
                        value: 1.0,
                    }],
                },
            ]
        }
    }

    let state = test_state();
    state
        .metrics_source_registry
        .register("bad_name_src", Arc::new(BadNameSource))
        .unwrap();

    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/prometheus")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();

    assert!(
        !text.contains("invalid-name"),
        "invalid family must be skipped:\n{text}"
    );
    assert!(
        text.contains("valid_name"),
        "valid family must appear:\n{text}"
    );
}

#[tokio::test]
async fn prometheus_endpoint_skips_sample_with_invalid_label_key() {
    // A sample containing an invalid label key (bad-key) must be skipped
    // entirely — not emitted with the bad key dropped — to avoid creating
    // a phantom duplicate series in the Prometheus scrape.
    struct DirtyLabelsSource;
    impl MetricsSource for DirtyLabelsSource {
        fn collect(&self) -> Vec<MetricFamily> {
            vec![MetricFamily {
                name: "dirty_labels_metric".to_string(),
                help: "test".to_string(),
                kind: MetricKind::Counter,
                samples: vec![
                    MetricSample {
                        labels: vec![
                            ("good".to_string(), "a".to_string()),
                            ("bad-key".to_string(), "b".to_string()),
                        ],
                        value: 1.0,
                    },
                    MetricSample {
                        labels: vec![("good".to_string(), "a".to_string())],
                        value: 2.0,
                    },
                ],
            }]
        }
    }

    let state = test_state();
    state
        .metrics_source_registry
        .register("dirty", Arc::new(DirtyLabelsSource))
        .unwrap();

    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/prometheus")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();

    assert!(
        !text.contains("dirty_labels_metric{good=\"a\"} 1"),
        "sample with invalid label key must be skipped:\n{text}"
    );
    assert!(
        text.contains("dirty_labels_metric{good=\"a\"} 2"),
        "clean sample must appear:\n{text}"
    );
}

#[tokio::test]
async fn prometheus_endpoint_deduplicates_label_keys() {
    struct DupLabelSource;
    impl MetricsSource for DupLabelSource {
        fn collect(&self) -> Vec<MetricFamily> {
            vec![MetricFamily {
                name: "dup_label_metric".to_string(),
                help: "test".to_string(),
                kind: MetricKind::Counter,
                samples: vec![MetricSample {
                    labels: vec![
                        ("env".to_string(), "prod".to_string()),
                        ("env".to_string(), "staging".to_string()),
                    ],
                    value: 5.0,
                }],
            }]
        }
    }

    let state = test_state();
    state
        .metrics_source_registry
        .register("dup_src", Arc::new(DupLabelSource))
        .unwrap();

    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/prometheus")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();

    assert!(
        text.contains("dup_label_metric{env=\"prod\"} 5"),
        "first env value must be kept:\n{text}"
    );
    assert!(
        !text.contains("staging"),
        "duplicate env key value must be dropped:\n{text}"
    );
}

#[tokio::test]
async fn prometheus_endpoint_escapes_help_text_and_formats_inf() {
    struct SpecialSource;
    impl MetricsSource for SpecialSource {
        fn collect(&self) -> Vec<MetricFamily> {
            vec![MetricFamily {
                name: "inf_gauge".to_string(),
                help: "has\\backslash and\nnewline".to_string(),
                kind: MetricKind::Gauge,
                samples: vec![
                    MetricSample {
                        labels: vec![("dir".to_string(), "pos".to_string())],
                        value: f64::INFINITY,
                    },
                    MetricSample {
                        labels: vec![("dir".to_string(), "neg".to_string())],
                        value: f64::NEG_INFINITY,
                    },
                ],
            }]
        }
    }

    let state = test_state();
    state
        .metrics_source_registry
        .register("special", Arc::new(SpecialSource))
        .unwrap();

    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/prometheus")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();

    assert!(
        text.contains("# HELP inf_gauge has\\\\backslash and\\nnewline"),
        "help text must be escaped in:\n{text}"
    );
    assert!(
        text.contains("inf_gauge{dir=\"pos\"} +Inf"),
        "must render +Inf in:\n{text}"
    );
    assert!(
        text.contains("inf_gauge{dir=\"neg\"} -Inf"),
        "must render -Inf in:\n{text}"
    );
}

#[tokio::test]
async fn prometheus_endpoint_skips_duplicate_family_name_across_sources() {
    struct FirstSource;
    impl MetricsSource for FirstSource {
        fn collect(&self) -> Vec<MetricFamily> {
            vec![MetricFamily {
                name: "shared_counter".to_string(),
                help: "from first".to_string(),
                kind: MetricKind::Counter,
                samples: vec![MetricSample {
                    labels: vec![],
                    value: 1.0,
                }],
            }]
        }
    }
    struct SecondSource;
    impl MetricsSource for SecondSource {
        fn collect(&self) -> Vec<MetricFamily> {
            vec![MetricFamily {
                name: "shared_counter".to_string(),
                help: "from second".to_string(),
                kind: MetricKind::Counter,
                samples: vec![MetricSample {
                    labels: vec![],
                    value: 2.0,
                }],
            }]
        }
    }

    let state = test_state();
    state
        .metrics_source_registry
        .register("first", Arc::new(FirstSource))
        .unwrap();
    state
        .metrics_source_registry
        .register("second", Arc::new(SecondSource))
        .unwrap();

    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/prometheus")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();

    let occurrences = text.matches("# HELP shared_counter").count();
    assert_eq!(
        occurrences, 1,
        "must emit exactly one HELP block for shared_counter:\n{text}"
    );
}

#[tokio::test]
async fn prometheus_endpoint_skips_builtin_name_collision() {
    struct ShadowSource;
    impl MetricsSource for ShadowSource {
        fn collect(&self) -> Vec<MetricFamily> {
            vec![MetricFamily {
                name: "autumn_http_requests_total".to_string(),
                help: "plugin trying to shadow built-in".to_string(),
                kind: MetricKind::Counter,
                samples: vec![MetricSample {
                    labels: vec![],
                    value: 999.0,
                }],
            }]
        }
    }

    let state = test_state();
    state
        .metrics_source_registry
        .register("shadow", Arc::new(ShadowSource))
        .unwrap();

    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/prometheus")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();

    let occurrences = text.matches("# HELP autumn_http_requests_total").count();
    assert_eq!(
        occurrences, 1,
        "built-in must not be shadowed by plugin:\n{text}"
    );
    assert!(
        !text.contains("999"),
        "plugin shadow value must not appear:\n{text}"
    );
}

#[tokio::test]
async fn prometheus_endpoint_skips_builtin_duration_family_collision() {
    // The built-in latency family must be in the duplicate guard, so a plugin emitting it
    // cannot add a second HELP/TYPE block.
    struct ShadowLatency;
    impl MetricsSource for ShadowLatency {
        fn collect(&self) -> Vec<MetricFamily> {
            vec![MetricFamily {
                name: "autumn_http_request_duration_seconds".to_string(),
                help: "plugin trying to shadow built-in latency".to_string(),
                kind: MetricKind::Gauge,
                samples: vec![MetricSample {
                    labels: vec![],
                    value: 999.0,
                }],
            }]
        }
    }

    let state = test_state();
    state
        .metrics_source_registry
        .register("shadow_latency", Arc::new(ShadowLatency))
        .unwrap();

    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/prometheus")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();

    let occurrences = text
        .matches("# HELP autumn_http_request_duration_seconds")
        .count();
    assert_eq!(
        occurrences, 1,
        "built-in latency family must not be shadowed by plugin:\n{text}"
    );
    assert!(
        !text.contains("999"),
        "plugin shadow value must not appear:\n{text}"
    );
}

#[tokio::test]
async fn prometheus_endpoint_skips_duplicate_series_within_family() {
    struct DupSeriesSource;
    impl MetricsSource for DupSeriesSource {
        fn collect(&self) -> Vec<MetricFamily> {
            vec![MetricFamily {
                name: "dup_series_metric".to_string(),
                help: "test".to_string(),
                kind: MetricKind::Counter,
                samples: vec![
                    MetricSample {
                        labels: vec![("region".to_string(), "us".to_string())],
                        value: 10.0,
                    },
                    MetricSample {
                        labels: vec![("region".to_string(), "us".to_string())],
                        value: 20.0,
                    },
                ],
            }]
        }
    }

    let state = test_state();
    state
        .metrics_source_registry
        .register("dup_series", Arc::new(DupSeriesSource))
        .unwrap();

    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/prometheus")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();

    assert!(
        text.contains("dup_series_metric{region=\"us\"} 10"),
        "first sample must appear:\n{text}"
    );
    assert!(
        !text.contains("dup_series_metric{region=\"us\"} 20"),
        "duplicate series must be dropped:\n{text}"
    );
}

// ── /actuator/logfile endpoint ─────────────────────────

fn make_log_buffer_with_entries() -> crate::log::capture::LogBuffer {
    use crate::log::capture::{CapturedLogEntry, LogBuffer};
    use crate::log::filter::ParameterFilter;
    let buf = LogBuffer::new(100, ParameterFilter::default());
    buf.push(CapturedLogEntry {
        timestamp: "2024-01-01T00:00:00.000Z".to_owned(),
        level: "INFO".to_owned(),
        target: "myapp::orders".to_owned(),
        message: "order created".to_owned(),
        fields: {
            let mut m = serde_json::Map::new();
            m.insert("order_id".to_owned(), serde_json::json!("A-1001"));
            m
        },
        request_id: Some("req-abc".to_owned()),
    });
    buf.push(CapturedLogEntry {
        timestamp: "2024-01-01T00:00:01.000Z".to_owned(),
        level: "WARN".to_owned(),
        target: "myapp::payments".to_owned(),
        message: "payment slow".to_owned(),
        fields: serde_json::Map::new(),
        request_id: None,
    });
    buf.push(CapturedLogEntry {
        timestamp: "2024-01-01T00:00:02.000Z".to_owned(),
        level: "ERROR".to_owned(),
        target: "myapp::payments".to_owned(),
        message: "payment failed".to_owned(),
        fields: serde_json::Map::new(),
        request_id: None,
    });
    buf
}

#[tokio::test]
async fn green_logfile_returns_empty_when_capture_disabled() {
    let state = test_state(); // log_buffer = None
    let response = logfile_endpoint(State(state), axum::extract::Query(LogfileQuery::default()))
        .await
        .unwrap();
    let body = response.0;
    assert!(!body.capture_enabled);
    assert!(body.entries.is_empty());
    assert_eq!(body.total, 0);
}

#[tokio::test]
async fn green_logfile_returns_all_entries_when_no_filter() {
    let mut state = test_state();
    state.log_buffer = Some(make_log_buffer_with_entries());

    let response = logfile_endpoint(State(state), axum::extract::Query(LogfileQuery::default()))
        .await
        .unwrap();
    let body = response.0;
    assert!(body.capture_enabled);
    assert_eq!(body.total, 3);
    assert_eq!(body.entries.len(), 3);
    // newest-last ordering
    assert_eq!(body.entries[0].level, "INFO");
    assert_eq!(body.entries[2].level, "ERROR");
}

#[tokio::test]
async fn green_logfile_level_filter_excludes_info_when_min_warn() {
    let mut state = test_state();
    state.log_buffer = Some(make_log_buffer_with_entries());

    let response = logfile_endpoint(
        State(state),
        axum::extract::Query(LogfileQuery {
            level: Some("warn".to_owned()),
            limit: None,
        }),
    )
    .await
    .unwrap();
    let body = response.0;
    assert_eq!(body.entries.len(), 2);
    assert!(body.entries.iter().all(|e| e.level != "INFO"));
}

#[tokio::test]
async fn green_logfile_limit_returns_most_recent_n() {
    let mut state = test_state();
    state.log_buffer = Some(make_log_buffer_with_entries());

    let response = logfile_endpoint(
        State(state),
        axum::extract::Query(LogfileQuery {
            level: None,
            limit: Some(2),
        }),
    )
    .await
    .unwrap();
    let body = response.0;
    assert_eq!(body.entries.len(), 2);
    // Most recent 2 = WARN and ERROR
    assert_eq!(body.entries[0].level, "WARN");
    assert_eq!(body.entries[1].level, "ERROR");
}

#[tokio::test]
async fn green_logfile_sensitive_fields_in_response_are_served_scrubbed() {
    use crate::log::capture::{CapturedLogEntry, LogBuffer};
    use crate::log::filter::{FILTERED_PLACEHOLDER, ParameterFilter};
    let buf = LogBuffer::new(10, ParameterFilter::default());
    // The layer scrubs before storage; simulate stored entry with scrubbed value.
    buf.push(CapturedLogEntry {
        timestamp: "2024-01-01T00:00:00.000Z".to_owned(),
        level: "INFO".to_owned(),
        target: "auth".to_owned(),
        message: "login attempt".to_owned(),
        fields: {
            let mut m = serde_json::Map::new();
            m.insert(
                "password".to_owned(),
                serde_json::Value::String(FILTERED_PLACEHOLDER.to_owned()),
            );
            m
        },
        request_id: None,
    });

    let mut state = test_state();
    state.log_buffer = Some(buf);

    let response = logfile_endpoint(State(state), axum::extract::Query(LogfileQuery::default()))
        .await
        .unwrap();
    let body = response.0;
    assert_eq!(
        body.entries[0].fields["password"].as_str().unwrap(),
        FILTERED_PLACEHOLDER,
        "sensitive value must remain scrubbed in the response"
    );
}

#[tokio::test]
async fn green_logfile_invalid_level_returns_400() {
    let state = test_state();
    let result = logfile_endpoint(
        State(state),
        axum::extract::Query(LogfileQuery {
            level: Some("warning".to_owned()), // invalid — should be "warn"
            limit: None,
        }),
    )
    .await;
    let (status, _body) = result.unwrap_err();
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn green_logfile_endpoint_in_sensitive_router() {
    let state = test_state();
    let app = actuator_router::<TestActuatorState>(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/logfile")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn green_logfile_endpoint_not_in_non_sensitive_router() {
    let state = test_state();
    let app = actuator_router::<TestActuatorState>(false).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/logfile")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn green_logfile_structured_fields_preserved() {
    let mut state = test_state();
    state.log_buffer = Some(make_log_buffer_with_entries());

    let response = logfile_endpoint(State(state), axum::extract::Query(LogfileQuery::default()))
        .await
        .unwrap();
    let body = response.0;
    let first = &body.entries[0];
    assert_eq!(first.target, "myapp::orders");
    assert_eq!(first.fields["order_id"].as_str().unwrap(), "A-1001");
    assert_eq!(first.request_id.as_deref(), Some("req-abc"));
}

// ── App-metrics facade exposition (issue #1378) ───────────────────────
//
// The facade registry is process-global, so every test here records into
// instrument names built with `metrics::testing::unique_name` and asserts
// with `contains()` on those names. Never assert whole-body equality or
// the absence of unrelated families.

/// Fetch a body from the actuator router mounted at `/actuator`.
async fn actuator_body(uri: &str) -> String {
    let app = actuator_router(true).with_state(test_state());
    let resp = app
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8(body.to_vec()).unwrap()
}

#[tokio::test]
async fn prometheus_endpoint_renders_facade_counter_gauge_and_histogram() {
    use crate::metrics::testing::unique_name;

    let counter_name = unique_name("facade_expo_orders_total");
    crate::metrics::describe_counter(&counter_name, "Orders placed");
    crate::metrics::counter(&counter_name)
        .with_label("status", "paid")
        .with_label("region", "eu")
        .increment(3);

    let gauge_name = unique_name("facade_expo_queue_depth");
    crate::metrics::describe_gauge(&gauge_name, "Queue depth");
    crate::metrics::gauge(&gauge_name).set(2.5);

    let hist_name = unique_name("facade_expo_work_seconds");
    crate::metrics::describe_histogram(&hist_name, "Work duration");
    let hist = crate::metrics::histogram(&hist_name).with_label("route", "/x");
    hist.record(0.25);
    hist.record(0.75);

    let text = actuator_body("/actuator/prometheus").await;

    // Counter: HELP/TYPE plus an integer-rendered sample with sorted labels.
    assert!(
        text.contains(&format!("# HELP {counter_name} Orders placed")),
        "missing counter HELP in:\n{text}"
    );
    assert!(
        text.contains(&format!("# TYPE {counter_name} counter")),
        "missing counter TYPE in:\n{text}"
    );
    assert!(
        text.contains(&format!(
            "{counter_name}{{region=\"eu\",status=\"paid\"}} 3"
        )),
        "counter must render as an integer with sorted labels in:\n{text}"
    );

    assert!(
        text.contains(&format!("# TYPE {gauge_name} gauge")),
        "missing gauge TYPE in:\n{text}"
    );
    assert!(
        text.contains(&format!("{gauge_name} 2.5")),
        "missing gauge sample in:\n{text}"
    );

    // Histogram: one TYPE line for the base name, cumulative buckets with
    // `le` appended after the user labels, then `_sum` and `_count`.
    assert!(
        text.contains(&format!("# HELP {hist_name} Work duration")),
        "missing histogram HELP in:\n{text}"
    );
    assert!(
        text.contains(&format!("# TYPE {hist_name} histogram")),
        "missing histogram TYPE in:\n{text}"
    );
    for (le, value) in [
        ("0.005", 0),
        ("0.01", 0),
        ("0.025", 0),
        ("0.05", 0),
        ("0.1", 0),
        ("0.25", 1),
        ("0.5", 1),
        ("1", 2),
        ("2.5", 2),
        ("5", 2),
        ("10", 2),
        ("+Inf", 2),
    ] {
        let line = format!("{hist_name}_bucket{{route=\"/x\",le=\"{le}\"}} {value}");
        assert!(
            text.contains(&line),
            "missing bucket line `{line}` in:\n{text}"
        );
    }
    assert!(
        text.contains(&format!("{hist_name}_sum{{route=\"/x\"}} 1")),
        "missing histogram sum in:\n{text}"
    );
    assert!(
        text.contains(&format!("{hist_name}_count{{route=\"/x\"}} 2")),
        "missing histogram count in:\n{text}"
    );
    // `le="+Inf"` must structurally equal `_count`.
    assert!(
        text.contains(&format!("{hist_name}_bucket{{route=\"/x\",le=\"+Inf\"}} 2")),
        "+Inf bucket must equal _count in:\n{text}"
    );
    // Exactly one TYPE block per family, no duplicates.
    assert_eq!(
        text.matches(&format!("# TYPE {counter_name} counter"))
            .count(),
        1,
        "duplicate TYPE line for {counter_name} in:\n{text}"
    );
}

#[tokio::test]
async fn prometheus_endpoint_prefers_facade_over_colliding_plugin_family() {
    use crate::metrics::testing::unique_name;

    struct CollidingSource(String);
    impl MetricsSource for CollidingSource {
        fn collect(&self) -> Vec<MetricFamily> {
            vec![MetricFamily {
                name: self.0.clone(),
                help: "From the plugin".to_string(),
                kind: MetricKind::Gauge,
                samples: vec![MetricSample {
                    labels: vec![],
                    value: 99.0,
                }],
            }]
        }
    }

    let name = unique_name("facade_expo_collision_total");
    crate::metrics::describe_counter(&name, "From the facade");
    crate::metrics::counter(&name).increment(1);

    let state = test_state();
    state
        .metrics_source_registry
        .register("colliding_plugin", Arc::new(CollidingSource(name.clone())))
        .unwrap();

    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/prometheus")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();

    assert!(
        text.contains(&format!("# HELP {name} From the facade")),
        "the facade family must win the name in:\n{text}"
    );
    assert!(
        !text.contains(&format!("# HELP {name} From the plugin")),
        "the plugin family must be skipped in:\n{text}"
    );
    assert_eq!(
        text.matches(&format!("# TYPE {name} ")).count(),
        1,
        "exactly one TYPE line for {name} in:\n{text}"
    );
    assert!(
        !text.contains(&format!("{name} 99")),
        "the plugin sample must not be emitted in:\n{text}"
    );
}

#[tokio::test]
async fn prometheus_endpoint_skips_plugin_family_colliding_with_facade_histogram_count() {
    use crate::metrics::testing::unique_name;

    struct DerivedSource(String);
    impl MetricsSource for DerivedSource {
        fn collect(&self) -> Vec<MetricFamily> {
            vec![MetricFamily {
                name: self.0.clone(),
                help: "Plugin shadowing a derived name".to_string(),
                kind: MetricKind::Counter,
                samples: vec![MetricSample {
                    labels: vec![],
                    value: 77.0,
                }],
            }]
        }
    }

    let base = unique_name("facade_expo_derived_seconds");
    crate::metrics::histogram(&base).record(0.25);
    let derived = format!("{base}_count");

    let state = test_state();
    state
        .metrics_source_registry
        .register("derived_plugin", Arc::new(DerivedSource(derived.clone())))
        .unwrap();

    let app = actuator_router(true).with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/prometheus")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();

    assert!(
        !text.contains("Plugin shadowing a derived name"),
        "a plugin family named after a facade histogram's derived family must be skipped in:\n{text}"
    );
    assert!(
        !text.contains(&format!("{derived} 77")),
        "the plugin sample must not be emitted in:\n{text}"
    );
    assert!(
        text.contains(&format!("{derived} 1")),
        "the facade's own derived count must still be present in:\n{text}"
    );
}

#[tokio::test]
async fn prometheus_endpoint_skips_plugin_family_colliding_with_builtin_summary_derived_name() {
    // A histogram owns `_bucket`, `_sum` and `_count`. A summary owns
    // `_sum` and `_count`. A plugin family under any of these names puts a
    // second `# HELP` line for that family into the document, and
    // Prometheus' own parser rejects the whole scrape when that happens.
    struct DerivedSummarySource(&'static str);
    impl MetricsSource for DerivedSummarySource {
        fn collect(&self) -> Vec<MetricFamily> {
            vec![MetricFamily {
                name: self.0.to_string(),
                help: "Plugin shadowing a builtin summary's derived family".to_string(),
                kind: MetricKind::Counter,
                samples: vec![MetricSample {
                    labels: vec![],
                    value: 4242.0,
                }],
            }]
        }
    }

    for derived in [
        "autumn_http_request_duration_seconds_bucket",
        "autumn_http_request_duration_seconds_sum",
        "autumn_http_request_duration_seconds_count",
        "autumn_http_request_duration_quantiles_seconds_sum",
        "autumn_http_request_duration_quantiles_seconds_count",
    ] {
        let state = test_state();
        state
            .metrics_source_registry
            .register(
                "derived_summary_plugin",
                Arc::new(DerivedSummarySource(derived)),
            )
            .unwrap();

        let app = actuator_router(true).with_state(state);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/actuator/prometheus")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();

        assert!(
            !text.contains(&format!("# HELP {derived} ")),
            "a plugin family named `{derived}` must be skipped in:\n{text}"
        );
        assert!(
            !text.contains("4242"),
            "the plugin sample must not be emitted in:\n{text}"
        );
    }
}

#[tokio::test]
async fn metrics_endpoint_includes_app_section_for_facade_metrics() {
    use crate::metrics::testing::unique_name;

    let counter_name = unique_name("facade_json_orders_total");
    crate::metrics::describe_counter(&counter_name, "Orders placed");
    crate::metrics::counter(&counter_name)
        .with_label("status", "paid")
        .increment(3);

    let hist_name = unique_name("facade_json_work_seconds");
    crate::metrics::histogram(&hist_name).record(0.25);
    crate::metrics::histogram(&hist_name).record(0.75);

    let text = actuator_body("/actuator/metrics").await;
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();

    let app = json
        .get("app")
        .unwrap_or_else(|| panic!("missing top-level `app` key in:\n{text}"));
    let instruments = app
        .as_array()
        .unwrap_or_else(|| panic!("`app` must be an array in:\n{text}"));

    let entry = instruments
        .iter()
        .find(|i| i["name"] == serde_json::json!(counter_name))
        .unwrap_or_else(|| panic!("missing {counter_name} in:\n{text}"));
    assert_eq!(entry["kind"], serde_json::json!("counter"));
    assert_eq!(entry["help"], serde_json::json!("Orders placed"));
    assert_eq!(entry["dropped_series"], serde_json::json!(0));
    assert_eq!(
        entry["series"][0]["labels"]["status"],
        serde_json::json!("paid")
    );
    assert_eq!(
        entry["series"][0]["value"]["value"].as_u64(),
        Some(3),
        "the JSON view must match the prometheus view"
    );

    let hist = instruments
        .iter()
        .find(|i| i["name"] == serde_json::json!(hist_name))
        .unwrap_or_else(|| panic!("missing {hist_name} in:\n{text}"));
    assert_eq!(hist["kind"], serde_json::json!("histogram"));
    let value = &hist["series"][0]["value"];
    assert_eq!(value["count"].as_u64(), Some(2));
    assert!(
        (value["sum"].as_f64().unwrap() - 1.0).abs() < f64::EPSILON,
        "unexpected histogram sum in:\n{text}"
    );
    let buckets = value["buckets"]
        .as_array()
        .unwrap_or_else(|| panic!("missing histogram buckets in:\n{text}"));
    let last = buckets.last().unwrap();
    assert_eq!(last[0], serde_json::json!("+Inf"));
    assert_eq!(last[1].as_u64(), Some(2), "+Inf must equal count");
}

#[tokio::test]
async fn actuator_prometheus_disabled_hides_facade_metrics() {
    use crate::metrics::testing::unique_name;

    // Recording always works; only exposure is gated. With the scrape
    // endpoint disabled there must be no route that leaks the facade.
    let name = unique_name("facade_gated_total");
    crate::metrics::counter(&name).increment(1);

    let app = actuator_router_with_prefix(
        "/actuator",
        ActuatorExposure {
            sensitive: false,
            prometheus: false,
        },
    )
    .with_state(test_state());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/actuator/prometheus")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

// ── Data capsules (issue #1811) ─────────────────────────────────────────

fn capsule_state(dir: &std::path::Path) -> TestActuatorState {
    use crate::gdpr::portability::{
        CapsuleModel, CapsuleService, CapsuleSigner, FieldSpec, MemoryCapsuleStore,
    };
    let store = MemoryCapsuleStore::new().table(
        "users",
        vec![
            FieldSpec::new("id", "bigint"),
            FieldSpec::new("email", "text"),
        ],
    );
    store.insert(
        "users",
        serde_json::json!({"id": 7, "email": "ada@example.com"}),
    );
    let service = CapsuleService::new(
        vec![CapsuleModel::new("users", "id")],
        std::sync::Arc::new(store),
        CapsuleSigner::new(b"actuator-capsule-secret-0123456789"),
    )
    .with_dir(dir);
    let mut state = test_state();
    state.data_capsules = Some(service);
    state
}

async fn post_json(
    state: TestActuatorState,
    sensitive: bool,
    path: &str,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let resp = actuator_router(sensitive)
        .with_state(state)
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

#[tokio::test]
async fn actuator_capsules_are_not_mounted_when_not_sensitive() {
    let dir = tempfile::tempdir().unwrap();
    let (status, _) = post_json(
        capsule_state(dir.path()),
        false,
        "/actuator/capsules/export",
        serde_json::json!({"subject": "7"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn actuator_capsules_answer_501_when_not_configured() {
    let (status, json) = post_json(
        test_state(),
        true,
        "/actuator/capsules/export",
        serde_json::json!({"subject": "7"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{json}");
    assert_eq!(json["status"], "error");
}

#[tokio::test]
async fn actuator_capsule_export_verify_import() {
    let dir = tempfile::tempdir().unwrap();
    let (status, json) = post_json(
        capsule_state(dir.path()),
        true,
        "/actuator/capsules/export",
        serde_json::json!({"subject": "7"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["report"]["records"], 1);
    let name = json["capsule"].as_str().expect("capsule name").to_owned();
    assert!(dir.path().join(&name).join("viewer/index.html").is_file());

    let (status, json) = post_json(
        capsule_state(dir.path()),
        true,
        "/actuator/capsules/verify",
        serde_json::json!({"capsule": name}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["report"]["subject"], "7");

    // The row is already in the store, so import conflicts.
    let (status, json) = post_json(
        capsule_state(dir.path()),
        true,
        "/actuator/capsules/import",
        serde_json::json!({"capsule": name}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{json}");
}

#[tokio::test]
async fn actuator_capsule_import_into_an_empty_store_succeeds() {
    use crate::gdpr::portability::{
        CapsuleModel, CapsuleService, CapsuleSigner, FieldSpec, MemoryCapsuleStore,
    };
    let dir = tempfile::tempdir().unwrap();
    let (_, json) = post_json(
        capsule_state(dir.path()),
        true,
        "/actuator/capsules/export",
        serde_json::json!({"subject": "7"}),
    )
    .await;
    let name = json["capsule"].as_str().unwrap().to_owned();

    let empty = std::sync::Arc::new(MemoryCapsuleStore::new().table(
        "users",
        vec![
            FieldSpec::new("id", "bigint"),
            FieldSpec::new("email", "text"),
        ],
    ));
    let mut state = test_state();
    state.data_capsules = Some(
        CapsuleService::new(
            vec![CapsuleModel::new("users", "id")],
            empty.clone(),
            CapsuleSigner::new(b"actuator-capsule-secret-0123456789"),
        )
        .with_dir(dir.path()),
    );
    let (status, json) = post_json(
        state,
        true,
        "/actuator/capsules/import",
        serde_json::json!({"capsule": name}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["summary"]["records"], 1);
    assert_eq!(json["summary"]["tables"][0]["table"], "users");
    assert_eq!(empty.rows("users").len(), 1);
}

#[tokio::test]
async fn actuator_capsule_export_rejects_an_empty_subject_with_400() {
    let dir = tempfile::tempdir().unwrap();
    let (status, json) = post_json(
        capsule_state(dir.path()),
        true,
        "/actuator/capsules/export",
        serde_json::json!({"subject": ""}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{json}");
}

#[cfg(unix)]
#[tokio::test]
async fn actuator_capsule_verify_does_not_follow_a_symlinked_entry() {
    // A signed capsule outside the directory, linked in by name.
    let outside = tempfile::tempdir().unwrap();
    let (_, json) = post_json(
        capsule_state(outside.path()),
        true,
        "/actuator/capsules/export",
        serde_json::json!({"subject": "7"}),
    )
    .await;
    let name = json["capsule"].as_str().unwrap().to_owned();
    let dir = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path().join(&name), dir.path().join("linked")).unwrap();
    for endpoint in ["verify", "import"] {
        let (status, json) = post_json(
            capsule_state(dir.path()),
            true,
            &format!("/actuator/capsules/{endpoint}"),
            serde_json::json!({"capsule": "linked"}),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{endpoint}: {json}");
    }
}

#[tokio::test]
async fn actuator_capsule_import_accepts_only_a_plain_name() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["../etc", "/tmp/x", "a/b"] {
        let (status, json) = post_json(
            capsule_state(dir.path()),
            true,
            "/actuator/capsules/import",
            serde_json::json!({"capsule": name}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}: {json}");
    }
}

#[tokio::test]
async fn actuator_capsule_verify_answers_404_for_an_unknown_capsule() {
    let dir = tempfile::tempdir().unwrap();
    let (status, _) = post_json(
        capsule_state(dir.path()),
        true,
        "/actuator/capsules/verify",
        serde_json::json!({"capsule": "missing"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn actuator_capsule_verify_reports_tampering_as_422() {
    let dir = tempfile::tempdir().unwrap();
    let (_, json) = post_json(
        capsule_state(dir.path()),
        true,
        "/actuator/capsules/export",
        serde_json::json!({"subject": "7"}),
    )
    .await;
    let name = json["capsule"].as_str().unwrap().to_owned();
    std::fs::write(dir.path().join(&name).join("records/users.json"), "[]").unwrap();
    let (status, json) = post_json(
        capsule_state(dir.path()),
        true,
        "/actuator/capsules/verify",
        serde_json::json!({"capsule": name}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{json}");
}

#[test]
fn actuator_capsule_routes_are_listed_only_in_sensitive_mode() {
    for suffix in ["export", "import", "verify"] {
        let path = format!("/actuator/capsules/{suffix}");
        assert!(
            actuator_endpoint_paths(
                "/actuator",
                ActuatorExposure {
                    sensitive: true,
                    prometheus: false
                }
            )
            .contains(&path)
        );
        assert!(
            !actuator_endpoint_paths(
                "/actuator",
                ActuatorExposure {
                    sensitive: false,
                    prometheus: false
                }
            )
            .contains(&path)
        );
        assert!(actuator_mutating_routes("/actuator", true).contains(&("POST", path.clone())));
        assert!(!actuator_mutating_routes("/actuator", false).contains(&("POST", path)));
    }
}
