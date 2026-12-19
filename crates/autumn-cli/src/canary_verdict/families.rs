//! `autumn canary verdict --log-families`: does the canary log a warning or
//! an error more often than stable, per request?
//!
//! A canary can be as fast as stable and answer `200` as often, and still be
//! broken: it swallows a failed payment webhook, retries a query that never
//! used to fail, or falls back to a default every time. Those show up in the
//! application log, not in the access log. This module groups the `WARN` and
//! `ERROR` events of both logs into one set of families, with the grouping
//! of `autumn logs triage` ([`crate::logs_triage::group_pair`]), so a family has the
//! same boundaries on both sides. It then asks of each family whether the
//! canary logs it more often per request than stable does.
//!
//! The unit is the request, not the line: a request that retries a query
//! ten times and warns ten times is one request that logged the family, so
//! one unlucky request cannot look like ten. Events are tied to their request
//! by its `request_id` (Autumn's JSON log carries it on the request span, and
//! tracing's compact and full text formats as a `request_id=` span field).
//!
//! Requests the access log recorded are tested out of the access-log
//! requests that carry an id: both counts then come from one population.
//! The rest of a family's events cannot be counted against requests: an
//! event in a request the access log skips (an `/actuator` scrape that warns
//! on every hit) or with no request id at all (a background job, or the
//! pretty format, which writes spans on lines of their own). Twenty scrape
//! warnings on each side are not twenty failed requests out of the canary's
//! hundred.
//!
//! Those events are tested against time instead. Background work runs per
//! replica, not per request, so one build logs it in as many minutes on a
//! canary taking a tenth of the traffic as on stable. The wall-clock
//! minutes both logs cover (from the later first timestamp to the earlier
//! last one, so a canary started late or a log cut short compares like with
//! like) are counted, and each family is tested on "minutes in which it was
//! logged outside the access log" out of those minutes, on each side. As
//! with requests, a job that logs a burst of thirty lines in one run is one
//! minute, not thirty. An event with no timestamp in that time is reported
//! as not tested.
//!
//! The minute test assumes each log holds as many replicas as the other, or
//! stable more: a canary log merged from three replicas against one stable
//! replica logs per-replica work three times as often. A fleet-coordinated
//! `#[scheduled]` task that runs on one replica at a time lands on one side
//! only; one that warns every minute and lands on the canary fails it.
//!
//! Both tests are the one-sided Fisher exact test of `--errors`
//! ([`super::errors::fisher_greater`]) on "requests (or minutes) that logged
//! the family" out of each log's requests (or the shared minutes). A family
//! stable never logged is the extreme case.
//!
//! Every family seen in either log is a test, and so is every family logged
//! outside the access log in the shared minutes, so the significance is split
//! over them, with Tarone's refinement of Bonferroni: a family too rare to
//! ever be significant (one event, at any traffic share) cannot raise a false
//! alarm, so it is not counted in the split. Whether a family can reach a
//! level depends only on its events in both logs together, never on which
//! side holds them, so the set of tests does not depend on their outcomes.
//! The smallest divisor `K` with at most `K` families able to reach
//! `alpha / K` is used, and those families are tested at `alpha / K`. The
//! family-wise false-alarm rate stays at `alpha`.

use std::collections::HashSet;
use std::fmt::Write as _;

use crate::logs_triage::{Family, Level, Pair, Window};

use super::errors::{fisher_greater, fmt_p, fmt_significance};

/// What a family's events are counted in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    /// Access-logged requests that logged the family.
    Requests,
    /// Minutes of the time both logs cover in which the family was logged
    /// outside the access log (background work, excluded routes).
    Minutes,
}

/// One family and how often each side logged it, in one [`Unit`].
#[derive(Debug, Clone, PartialEq)]
pub struct FamilyRow {
    pub level: Level,
    pub target: String,
    pub template: String,
    pub site: Option<String>,
    pub unit: Unit,
    /// Canary requests (or minutes) that logged the family.
    pub candidate: u64,
    /// Stable requests (or minutes) that logged the family.
    pub baseline: u64,
    /// Whether stable never logged the family in this unit.
    pub new: bool,
    /// The chance, under one shared rate per request (or minute), of the
    /// canary holding at least `candidate` of the requests (or minutes)
    /// that logged the family.
    pub p_value: f64,
    /// The smallest p-value the family's count allows, reached when the
    /// canary holds as many of them as it can.
    pub min_p_value: f64,
}

impl FamilyRow {
    /// The row of `family` with `[baseline, candidate]` hits out of
    /// `exposure` requests or minutes on each side.
    fn new(
        family: &Family,
        unit: Unit,
        [baseline, candidate]: [u64; 2],
        exposure: [u64; 2],
    ) -> Self {
        Self {
            level: family.level,
            target: family.target.clone(),
            template: family.template.clone(),
            site: family.site.clone(),
            unit,
            candidate,
            baseline,
            new: baseline == 0,
            p_value: fisher_greater(baseline, exposure[0], candidate, exposure[1]),
            min_p_value: min_fisher(baseline + candidate, exposure[0], exposure[1]),
        }
    }
}

/// Every canary family, tested against stable's.
#[derive(Debug, Clone, PartialEq)]
pub struct FamilyTest {
    pub min_level: Level,
    pub baseline_requests: u64,
    pub candidate_requests: u64,
    /// Events at or above `min_level` in each log.
    pub baseline_events: u64,
    pub candidate_events: u64,
    /// Requests outside the access log, and events with no request id, that
    /// logged a family, `[baseline, candidate]`: tested per minute.
    pub outside: [u64; 2],
    /// The time both logs cover, when both carry timestamps and meet.
    pub window: Option<Window>,
    /// Events outside the access log with no timestamp in `window`,
    /// `[baseline, candidate]`: reported, not tested.
    pub untested: [u64; 2],
    /// Every family of either log, most events first.
    pub rows: Vec<FamilyRow>,
    /// The significance of the whole group of family tests.
    pub significance: f64,
    /// Tarone's divisor: each testable family is judged at
    /// `significance / divisor`.
    pub divisor: usize,
}

impl FamilyTest {
    /// Tests each family of `pair` on the requests each log's access log
    /// recorded, and outside them on the minutes both logs cover: `access`
    /// holds the access-log request ids of each log, `[baseline,
    /// candidate]`, as [`crate::logs_triage::request_key`] keys them, and
    /// their counts are the exposure.
    #[must_use]
    pub fn compare(pair: &Pair, access: [&HashSet<u64>; 2], significance: f64) -> Self {
        let count = |ids: &HashSet<u64>| u64::try_from(ids.len()).unwrap_or(u64::MAX);
        let requests = [count(access[0]), count(access[1])];
        let window = pair.overlap();
        let minutes = window.map_or(0, Window::minutes);
        let mut outside = [0_u64; 2];
        let mut untested = [0_u64; 2];
        let mut rows = Vec::new();
        for family in &pair.families {
            let sides = family.request_sides(access, window);
            for (i, side) in sides.iter().enumerate() {
                outside[i] = outside[i].saturating_add(side.outside);
                untested[i] = untested[i].saturating_add(side.untested);
            }
            rows.push(FamilyRow::new(
                family,
                Unit::Requests,
                sides.map(|side| side.inside),
                requests,
            ));
            let in_minutes = sides.map(|side| side.minutes);
            if in_minutes.iter().any(|&n| n > 0) {
                rows.push(FamilyRow::new(
                    family,
                    Unit::Minutes,
                    in_minutes,
                    [minutes; 2],
                ));
            }
        }
        let divisor = tarone_divisor(rows.iter().map(|row| row.min_p_value), significance);
        Self {
            min_level: pair.min_level,
            baseline_requests: requests[0],
            candidate_requests: requests[1],
            baseline_events: pair.events[0],
            candidate_events: pair.events[1],
            outside,
            window,
            untested,
            rows,
            significance,
            divisor,
        }
    }

    /// How many families either log holds: each has one row counted in
    /// requests.
    #[must_use]
    pub fn families(&self) -> u64 {
        let n = self
            .rows
            .iter()
            .filter(|row| row.unit == Unit::Requests)
            .count();
        u64::try_from(n).unwrap_or(u64::MAX)
    }

    /// The level each family is judged at.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn per_family(&self) -> f64 {
        self.significance / self.divisor.max(1) as f64
    }

    /// Whether a family's event count lets it reach `per_family` at all.
    #[must_use]
    pub fn is_testable(&self, row: &FamilyRow) -> bool {
        row.min_p_value < self.per_family()
    }

    /// The families the canary logs more often than chance allows.
    pub fn louder(&self) -> impl Iterator<Item = &FamilyRow> {
        let level = self.per_family();
        self.rows.iter().filter(move |row| row.p_value < level)
    }

    /// Whether any family is logged more often than chance allows.
    #[must_use]
    pub fn has_louder_family(&self) -> bool {
        self.louder().next().is_some()
    }

    /// The report lines of the test.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::new();
        let levels = if self.min_level >= Level::Error {
            "ERROR"
        } else {
            "WARN/ERROR"
        };
        let _ = writeln!(
            out,
            "   logs     stable {} {levels} events  canary {}  ({} {} across both logs)",
            self.baseline_events,
            self.candidate_events,
            self.families(),
            plural(self.families(), "family", "families")
        );
        let testable = self.rows.iter().filter(|row| self.is_testable(row)).count();
        let _ = writeln!(
            out,
            "            {testable} frequent enough to test, each at p < {}",
            fmt_significance(self.per_family())
        );
        if self.outside.iter().all(|&n| n == 0) {
            return out;
        }
        match self.window {
            Some(window) => {
                let minutes = window.minutes();
                let _ = writeln!(
                    out,
                    "            stable {} canary {} outside access-logged requests (background \
                     work, excluded routes), tested per minute over the {minutes} {} both logs \
                     cover",
                    self.outside[0],
                    self.outside[1],
                    plural(minutes, "minute", "minutes")
                );
                if self.untested.iter().any(|&n| n > 0) {
                    let _ = writeln!(
                        out,
                        "            not tested: stable {} canary {} of their events, with no \
                         timestamp in those minutes",
                        self.untested[0], self.untested[1]
                    );
                }
            }
            None => {
                let _ = writeln!(
                    out,
                    "            not tested: stable {} canary {} outside access-logged requests \
                     (background work, excluded routes; timestamps on both logs test them per \
                     minute)",
                    self.outside[0], self.outside[1]
                );
            }
        }
        out
    }

    /// The lines naming each louder family.
    #[must_use]
    pub fn render_louder(&self) -> String {
        let mut out = String::new();
        for row in self.louder() {
            let target = if row.target.is_empty() {
                "-"
            } else {
                &row.target
            };
            let stable = if row.new {
                "stable never".to_owned()
            } else {
                format!("stable {}", row.baseline)
            };
            let canary = match (row.unit, self.window) {
                (Unit::Minutes, Some(window)) => format!(
                    "outside requests in {} of {} minutes",
                    row.candidate,
                    window.minutes()
                ),
                _ => row.candidate.to_string(),
            };
            let _ = writeln!(
                out,
                "      {} {target}  canary {canary}, {stable}  (p = {})",
                row.level.as_str(),
                fmt_p(row.p_value)
            );
            let _ = writeln!(out, "        {}", row.template);
            if let Some(site) = &row.site {
                let _ = writeln!(out, "        at {site}");
            }
        }
        out
    }

    /// A one-line reason per louder family, for the rollback flag.
    #[must_use]
    pub fn reasons(&self) -> Vec<String> {
        self.louder()
            .map(|row| {
                let unit = match row.unit {
                    Unit::Requests => "requests",
                    Unit::Minutes => "minutes outside requests",
                };
                format!(
                    "{} {} \"{}\" logged in {} {unit} vs stable {} (p {:.1e} < {})",
                    row.level.as_str(),
                    row.target,
                    row.template,
                    row.candidate,
                    row.baseline,
                    row.p_value,
                    fmt_significance(self.per_family())
                )
            })
            .collect()
    }
}

const fn plural<'a>(n: u64, one: &'a str, many: &'a str) -> &'a str {
    if n == 1 { one } else { many }
}

/// The smallest one-sided Fisher p-value `total` requests that logged a
/// family allow: the canary holds as many of them as it has requests.
#[must_use]
pub fn min_fisher(total: u64, baseline_requests: u64, candidate_requests: u64) -> f64 {
    let on_canary = total.min(candidate_requests);
    fisher_greater(
        total - on_canary,
        baseline_requests,
        on_canary,
        candidate_requests,
    )
}

/// Tarone's divisor: the smallest `K >= 1` such that at most `K` of the
/// tests can reach a p-value below `significance / K`. `0` when there is no
/// test.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn tarone_divisor(min_p_values: impl IntoIterator<Item = f64>, significance: f64) -> usize {
    let mut sorted: Vec<f64> = min_p_values.into_iter().collect();
    sorted.sort_by(f64::total_cmp);
    (1..=sorted.len())
        .find(|&k| {
            let level = significance / k as f64;
            sorted.partition_point(|&p| p < level) <= k
        })
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logs_triage::{TriageConfig, Triager, group_pair, request_key};

    fn close(actual: f64, expected: f64) -> bool {
        (actual - expected).abs() <= 1e-12_f64.max(expected * 1e-9)
    }

    /// `line` logged in the request `id`.
    fn in_request(line: &str, id: &str) -> String {
        let mut value: serde_json::Value = serde_json::from_str(line).unwrap();
        value["span"] = serde_json::json!({ "request_id": id, "name": "request" });
        value.to_string()
    }

    fn triager() -> Triager {
        Triager::new(TriageConfig {
            by_request: true,
            ..TriageConfig::new(Level::Warn)
        })
    }

    /// A log whose every event is logged in a request of its own, `0`,
    /// `1`, … in order, all of them access-logged.
    fn log(lines: &[(&str, usize)]) -> Triager {
        let mut triager = triager();
        let mut next = 0;
        for (line, times) in lines {
            for _ in 0..*times {
                triager.push(&in_request(line, &next.to_string()));
                next += 1;
            }
        }
        triager
    }

    /// The access-log ids of a log that served `requests`: `0`, `1`, ….
    fn access(requests: u64) -> HashSet<u64> {
        (0..requests).map(|i| request_key(&i.to_string())).collect()
    }

    fn test(stable: Triager, canary: Triager, (base, cand): (u64, u64)) -> FamilyTest {
        FamilyTest::compare(
            &group_pair(stable, canary, 0.7),
            [&access(base), &access(cand)],
            0.01,
        )
    }

    const PAYMENT: &str = r#"{"level":"ERROR","target":"shop::payments","fields":{"message":"webhook signature mismatch for order 42"}}"#;
    const POOL: &str =
        r#"{"level":"WARN","target":"autumn_web::db","fields":{"message":"pool checkout slow"}}"#;

    #[test]
    fn the_smallest_p_puts_every_request_it_can_on_the_canary() {
        // 3 requests at equal traffic: all three on the canary.
        assert!(close(
            min_fisher(3, 100, 100),
            fisher_greater(0, 100, 3, 100)
        ));
        // One request can never be rare enough at a tenth of the traffic.
        assert!(close(min_fisher(1, 1_000, 100), 100.0 / 1_100.0));
        // More requests than the canary has: the rest stay on stable.
        assert!(close(
            min_fisher(15, 100, 10),
            fisher_greater(5, 100, 10, 10)
        ));
        assert!(close(min_fisher(0, 100, 100), 1.0));
    }

    #[test]
    fn a_burst_of_lines_from_one_request_is_one_request() {
        // One canary request retries ten times and warns each time; stable
        // never warned. Ten lines, one request: never significant.
        let retry = r#"{"level":"WARN","target":"shop::db","fields":{"message":"retrying query"}}"#;
        let mut burst = triager();
        for _ in 0..10 {
            burst.push(&in_request(retry, "1"));
        }
        let one = test(log(&[]), burst, (1_000, 1_000));
        let row = &one.rows[0];
        assert_eq!((row.candidate, row.baseline), (1, 0));
        assert!(!one.has_louder_family(), "{one:?}");
        // Ten different requests that warn once each are ten.
        let ten = test(log(&[]), log(&[(retry, 10)]), (1_000, 1_000));
        assert_eq!(ten.rows[0].candidate, 10);
        assert!(ten.has_louder_family());
    }

    #[test]
    fn tarone_skips_tests_that_can_never_fire() {
        // Five rare families (min p 0.5) and two strong ones: dividing by 2,
        // not 7.
        let mins = [0.5, 0.5, 0.5, 0.5, 0.5, 1e-9, 1e-6];
        assert_eq!(tarone_divisor(mins, 0.01), 2);
        // Every family strong: plain Bonferroni.
        assert_eq!(tarone_divisor([1e-9; 4], 0.01), 4);
        // Nothing can fire: divisor 1 (nothing passes 0.01 / 1).
        assert_eq!(tarone_divisor([0.5, 0.9], 0.01), 1);
        assert_eq!(tarone_divisor([], 0.01), 0);
    }

    #[test]
    fn a_new_error_family_on_the_canary_is_louder() {
        let stable = log(&[(POOL, 20)]);
        let canary = log(&[(POOL, 2), (PAYMENT, 30)]);
        let test = test(stable, canary, (1_000, 100));
        let louder: Vec<_> = test.louder().collect();
        assert_eq!(louder.len(), 1, "{test:?}");
        let row = louder[0];
        assert_eq!(row.target, "shop::payments");
        assert!(row.new);
        assert_eq!((row.candidate, row.baseline), (30, 0));
        assert!(row.template.contains("order <*>"), "{}", row.template);
        // The pool warning is at stable's rate: present, not louder.
        let pool = test
            .rows
            .iter()
            .find(|r| r.target == "autumn_web::db")
            .unwrap();
        assert!(!pool.new && pool.baseline == 20 && pool.p_value > 0.1);
        assert!(test.has_louder_family());
        let reasons = test.reasons();
        assert!(reasons[0].contains("shop::payments"), "{reasons:?}");
        let report = test.render() + &test.render_louder();
        assert!(report.contains("canary 30, stable never"), "{report}");
    }

    #[test]
    fn a_known_family_logged_far_more_often_is_louder_too() {
        // Stable warns 10 times in 10,000 requests, the canary 50 in 1,000.
        let stable = log(&[(POOL, 10)]);
        let canary = log(&[(POOL, 50)]);
        let test = test(stable, canary, (10_000, 1_000));
        let row = test.louder().next().expect("louder");
        assert!(!row.new);
        assert_eq!((row.candidate, row.baseline), (50, 10));
    }

    #[test]
    fn the_same_logs_at_the_same_rate_pass() {
        let stable = log(&[(POOL, 40), (PAYMENT, 4)]);
        let canary = log(&[(POOL, 4), (PAYMENT, 1)]);
        let test = test(stable, canary, (1_000, 100));
        assert!(!test.has_louder_family(), "{test:?}");
        assert!(test.reasons().is_empty());
    }

    #[test]
    fn one_new_event_is_never_enough() {
        // A single unseen error on the canary at a tenth of the traffic has
        // p = 1/11: it cannot fire, and it does not dilute the others.
        let stable = log(&[(POOL, 10)]);
        let canary = log(&[(PAYMENT, 1)]);
        let test = test(stable, canary, (1_000, 100));
        assert!(!test.has_louder_family());
        let payment = test
            .rows
            .iter()
            .find(|r| r.target == "shop::payments")
            .unwrap();
        assert!(!test.is_testable(payment));
        // Only the pool warning, with ten events, can reach the level.
        assert!(test.render().contains("1 frequent enough to test"));
    }

    #[test]
    fn no_warning_on_either_side_passes() {
        let test = test(log(&[]), log(&[]), (100, 100));
        assert!(test.rows.is_empty() && !test.has_louder_family());
        assert_eq!(test.divisor, 0);
        assert!(close(test.per_family(), 0.01));
    }

    fn retry(tail: &str) -> String {
        format!(
            r#"{{"level":"WARN","target":"shop::db","fields":{{"message":"database connection retry failed {tail}"}}}}"#
        )
    }

    #[test]
    fn both_logs_share_one_set_of_family_boundaries() {
        // "alpha beta" and "alpha gamma" overlap 5/7, "alpha gamma" and
        // "gamma delta" 4/8. Grouped alone, the order templates are met in
        // decides whether "alpha gamma" joins the first or forms one family
        // with the rest; grouped together, both logs get the same families.
        let (beta, gamma, delta) = (
            retry("alpha beta"),
            retry("alpha gamma"),
            retry("gamma delta"),
        );
        let stable = log(&[(&beta, 100), (&gamma, 100), (&delta, 100)]);
        let canary = log(&[(&gamma, 100), (&beta, 100), (&delta, 100)]);
        let test = test(stable, canary, (1_000, 1_000));
        assert!(!test.has_louder_family(), "{test:?}");
        let total: u64 = test.rows.iter().map(|row| row.candidate).sum();
        assert_eq!(total, 300);
        for row in &test.rows {
            assert_eq!(row.baseline, row.candidate, "{row:?}");
        }
    }

    #[test]
    fn families_only_stable_logged_count_in_the_split() {
        // A hundred one-event families on a canary with a thousandth of the
        // traffic: each one landing on the canary has p of about 0.001. The
        // split counts all hundred, not only the five the canary happened to
        // log, so none of the five fires.
        let line = |i: usize| {
            format!(r#"{{"level":"WARN","target":"shop::m{i}","fields":{{"message":"rare"}}}}"#)
        };
        let lines: Vec<String> = (0..100).map(line).collect();
        let stable: Vec<(&str, usize)> = lines[5..].iter().map(|l| (l.as_str(), 1)).collect();
        let canary: Vec<(&str, usize)> = lines[..5].iter().map(|l| (l.as_str(), 1)).collect();
        let test = test(log(&stable), log(&canary), (1_000_000, 1_000));
        assert_eq!(test.rows.len(), 100);
        assert!(
            test.rows
                .iter()
                .filter(|row| row.candidate == 1)
                .all(|row| row.p_value < 0.0011)
        );
        assert!(!test.has_louder_family(), "divisor {}", test.divisor);
    }

    #[test]
    fn requests_the_access_log_skips_are_not_tested() {
        // An `/actuator` scrape warns on every hit and is never access-logged.
        // Both versions get 20 scrapes; stable serves 10,000 logged requests
        // and the canary 100. Same behaviour, so no alarm.
        const SCRAPE: &str = r#"{"level":"WARN","target":"autumn_web::actuator","fields":{"message":"invalid metric name"}}"#;
        let scrapes = |side: &str| {
            let mut triager = triager();
            for i in 0..20 {
                triager.push(&in_request(SCRAPE, &format!("{side}-scrape-{i}")));
            }
            triager
        };
        let test = test(scrapes("s"), scrapes("c"), (10_000, 100));
        assert!(!test.has_louder_family(), "{test:?}");
        let row = &test.rows[0];
        assert_eq!((row.baseline, row.candidate), (0, 0));
        assert_eq!(test.outside, [20, 20]);
        assert!(
            test.render()
                .contains("not tested: stable 20 canary 20 outside access-logged requests"),
            "{}",
            test.render()
        );
    }

    #[test]
    fn events_with_no_request_id_are_not_tested() {
        // A background job warns 4 times on each replica; the canary took 1
        // request in 11. Counting each event as a request failed it.
        const STALE: &str = r#"{"level":"WARN","target":"shop::rates","fields":{"message":"exchange rate feed stale"}}"#;
        let background = || {
            let mut triager = triager();
            for _ in 0..4 {
                triager.push(STALE);
            }
            triager
        };
        let test = test(background(), background(), (40, 4));
        assert!(!test.has_louder_family(), "{test:?}");
        assert_eq!(test.outside, [4, 4]);
        assert_eq!(test.divisor, 1);
    }

    #[test]
    fn a_family_outside_the_access_log_does_not_hide_one_inside() {
        // The canary logs the payment error in 30 access-logged requests and
        // also in background work; only the 30 are tested, and they fail it.
        let mut canary = log(&[(PAYMENT, 30)]);
        for i in 0..50 {
            canary.push(&in_request(PAYMENT, &format!("job-{i}")));
        }
        let test = test(log(&[(POOL, 20)]), canary, (1_000, 100));
        let row = test.louder().next().expect("louder");
        assert_eq!((row.candidate, row.baseline), (30, 0));
        assert_eq!(test.outside, [0, 50]);
    }

    /// Seconds past `2026-12-18T10:00:00Z` as a timestamp.
    fn stamp(second: i64) -> String {
        jiff::Timestamp::from_second(1_797_588_000 + second)
            .unwrap()
            .to_string()
    }

    /// `line` with the timestamp `second`.
    fn timed(line: &str, second: i64) -> String {
        let mut value: serde_json::Value = serde_json::from_str(line).unwrap();
        value["timestamp"] = serde_json::json!(stamp(second));
        value.to_string()
    }

    const TICK: &str =
        r#"{"level":"INFO","target":"autumn::access","fields":{"message":"request served"}}"#;
    const EXPORT: &str =
        r#"{"level":"ERROR","target":"shop::jobs","fields":{"message":"invoice export failed"}}"#;
    const STALE: &str = r#"{"level":"WARN","target":"shop::rates","fields":{"message":"exchange rate feed stale"}}"#;

    /// A log spanning `minutes` minutes from `from` (an info line opens
    /// and closes it), with background `line` logged at each second in
    /// `at`, with no request id.
    fn background(from: i64, minutes: i64, line: &str, at: &[i64]) -> Triager {
        let mut triager = triager();
        triager.push(&timed(TICK, from * 60));
        for &second in at {
            triager.push(&timed(line, second));
        }
        triager.push(&timed(TICK, (from + minutes) * 60 - 1));
        triager
    }

    /// The second at the start of each minute in `minutes`.
    fn each_minute(minutes: std::ops::Range<i64>) -> Vec<i64> {
        minutes.map(|minute| minute * 60 + 7).collect()
    }

    #[test]
    fn a_new_error_only_the_canary_s_background_work_logs_is_louder() {
        // Same traffic, but the canary's job fails once a minute for 30
        // minutes. No request logged it, so only time can test it.
        let stable = background(0, 30, EXPORT, &[]);
        let canary = background(0, 30, EXPORT, &each_minute(0..30));
        let test = test(stable, canary, (1_000, 1_000));
        let row = test.louder().next().expect("louder");
        assert_eq!(row.unit, Unit::Minutes);
        assert_eq!((row.candidate, row.baseline), (30, 0));
        assert!(row.new && row.target == "shop::jobs");
        assert_eq!(test.window.map(Window::minutes), Some(30));
        assert_eq!(test.outside, [0, 30]);
        assert_eq!(test.untested, [0, 0]);
        let report = test.render() + &test.render_louder();
        assert!(
            report.contains("tested per minute over the 30 minutes both logs cover"),
            "{report}"
        );
        assert!(
            report.contains("canary outside requests in 30 of 30 minutes, stable never"),
            "{report}"
        );
        assert!(
            test.reasons()[0].contains("logged in 30 minutes outside requests vs stable 0"),
            "{:?}",
            test.reasons()
        );
    }

    #[test]
    fn background_work_at_the_same_pace_passes_whatever_the_traffic_split() {
        // A per-replica task warns every minute on both versions; the
        // canary takes a tenth of the traffic. Same build, no alarm.
        let stable = background(0, 30, STALE, &each_minute(0..30));
        let canary = background(0, 30, STALE, &each_minute(0..30));
        let test = test(stable, canary, (10_000, 1_000));
        assert!(!test.has_louder_family(), "{test:?}");
        let row = test.rows.iter().find(|row| row.unit == Unit::Minutes);
        assert_eq!(row.map(|row| (row.baseline, row.candidate)), Some((30, 30)));
        assert_eq!(test.families(), 1);
    }

    #[test]
    fn a_burst_in_one_minute_is_one_minute() {
        // Thirty lines from one run of a job, in one minute: never
        // significant, as one request that logs thirty times is one request.
        let burst: Vec<i64> = (0..30).map(|i| 600 + i).collect();
        let test = test(
            background(0, 30, EXPORT, &[]),
            background(0, 30, EXPORT, &burst),
            (1_000, 1_000),
        );
        let row = test
            .rows
            .iter()
            .find(|row| row.unit == Unit::Minutes)
            .unwrap();
        assert_eq!((row.baseline, row.candidate), (0, 1));
        assert!(!test.has_louder_family());
    }

    #[test]
    fn only_the_time_both_logs_cover_is_compared() {
        // An upstream feed went stale ten hours into stable's log, as the
        // canary started: both warn every minute since. Over stable's whole
        // log the canary warned in 30 of 30 minutes and stable in 30 of 630;
        // over the 30 minutes both cover, the same.
        let stable = background(0, 630, STALE, &each_minute(600..630));
        let canary = background(600, 30, STALE, &each_minute(600..630));
        let test = test(stable, canary, (10_000, 1_000));
        assert_eq!(test.window.map(Window::minutes), Some(30));
        assert!(!test.has_louder_family(), "{test:?}");
    }

    #[test]
    fn events_without_a_timestamp_in_the_shared_minutes_are_not_tested() {
        let mut canary = background(0, 30, EXPORT, &each_minute(0..30));
        // A canary event past the end of stable's log, and one with no
        // timestamp at all.
        canary.push(&timed(EXPORT, 3_000));
        canary.push(EXPORT);
        let test = test(background(0, 30, EXPORT, &[]), canary, (1_000, 1_000));
        assert_eq!(test.untested, [0, 2]);
        assert_eq!(test.outside, [0, 32]);
        assert!(
            test.render()
                .contains("not tested: stable 0 canary 2 of their events, with no timestamp"),
            "{}",
            test.render()
        );
        assert!(test.has_louder_family());
    }

    #[test]
    fn windows_meet_widen_and_count_minutes() {
        let window = Window::widen(Some(Window::widen(None, 100)), 10);
        assert_eq!(
            window,
            Window {
                start: 10,
                end: 100
            }
        );
        assert_eq!(window.minutes(), 91);
        assert_eq!(
            (window.index(10), window.index(70), window.index(101)),
            (Some(0), Some(60), None)
        );
        let other = Some(Window {
            start: 50,
            end: 500,
        });
        assert_eq!(
            Window::overlap(Some(window), other),
            Some(Window {
                start: 50,
                end: 100
            })
        );
        assert_eq!(
            Window::overlap(
                Some(window),
                Some(Window {
                    start: 101,
                    end: 200
                })
            ),
            None
        );
        assert_eq!(Window::overlap(None, other), None);
    }

    #[test]
    fn an_error_storm_keeps_one_entry_per_request_and_minute() {
        // A hundred thousand background lines in two minutes, and a thousand in one
        // request: counted in full, kept as three entries.
        let mut storm = background(0, 30, EXPORT, &[]);
        for i in 0..100_000 {
            storm.push(&timed(EXPORT, 600 + i % 120));
        }
        let in_request = in_request(&timed(EXPORT, 900), "job-1");
        for _ in 0..1_000 {
            storm.push(&in_request);
        }
        let test = test(background(0, 30, EXPORT, &[]), storm, (1_000, 1_000));
        assert_eq!(test.outside, [0, 100_001]);
        let row = test
            .rows
            .iter()
            .find(|row| row.unit == Unit::Minutes)
            .unwrap();
        assert_eq!(row.candidate, 3);
    }
}
