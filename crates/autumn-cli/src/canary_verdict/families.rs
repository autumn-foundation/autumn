//! `autumn canary verdict --log-families`: does the canary log a warning or
//! an error more often than stable, per request?
//!
//! A canary can be as fast as stable and answer `200` as often, and still be
//! broken: it swallows a failed payment webhook, retries a query that never
//! used to fail, or falls back to a default every time. Those show up in the
//! application log, not in the access log. This module groups the `WARN` and
//! `ERROR` events of both logs into one set of families, with the grouping
//! of `autumn logs triage` ([`logs_triage::group_pair`]), so a family has the
//! same boundaries on both sides. It then asks of each family whether the
//! canary logs it more often per request than stable does.
//!
//! The test is exact. Under "both versions log this family at the same rate
//! per request", the canary's share of the family's `k` events is binomial,
//! `k` draws with probability `n_c / (n_c + n_s)` (the canary's share of the
//! requests). The p-value is the chance of the canary holding at least as
//! many of the events as it does. A family stable never logged is the
//! extreme case: forty canary events and none on stable, at a tenth of the
//! traffic, is `0.1^40`.
//!
//! Every family seen in either log is a test, so the significance is split
//! over them, with Tarone's refinement of Bonferroni: a family too rare to
//! ever be significant (one event, at any traffic share) cannot raise a false
//! alarm, so it is not counted in the split. Whether a family can reach a
//! level depends only on its events in both logs together, never on which
//! side holds them, so the set of tests does not depend on their outcomes.
//! The smallest divisor `K` with at most `K` families able to reach
//! `alpha / K` is used, and those families are tested at `alpha / K`. The
//! family-wise false-alarm rate stays at `alpha`.

use std::fmt::Write as _;

use crate::logs_triage::{Level, Pair};

use super::errors::{fmt_p, fmt_significance, ln_choose};

/// One family and how often each side logged it.
#[derive(Debug, Clone, PartialEq)]
pub struct FamilyRow {
    pub level: Level,
    pub target: String,
    pub template: String,
    pub site: Option<String>,
    /// Events of the family in the canary's log.
    pub candidate: u64,
    /// Events of the family in stable's log.
    pub baseline: u64,
    /// Whether stable never logged the family.
    pub new: bool,
    /// The chance, under one shared rate per request, of the canary holding
    /// at least `candidate` of the family's events.
    pub p_value: f64,
    /// The smallest p-value the family's event count allows, reached when
    /// the canary holds every event.
    pub min_p_value: f64,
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
    /// Every family of either log, most events first.
    pub rows: Vec<FamilyRow>,
    /// The significance of the whole group of family tests.
    pub significance: f64,
    /// Tarone's divisor: each testable family is judged at
    /// `significance / divisor`.
    pub divisor: usize,
}

impl FamilyTest {
    /// Tests each family of `pair`, with the request counts of the two logs
    /// as the exposure.
    #[must_use]
    pub fn compare(
        pair: &Pair,
        (baseline_requests, candidate_requests): (u64, u64),
        significance: f64,
    ) -> Self {
        let rows: Vec<FamilyRow> = pair
            .families
            .iter()
            .map(|family| {
                let [baseline, candidate] = family.sides();
                FamilyRow {
                    level: family.level,
                    target: family.target.clone(),
                    template: family.template.clone(),
                    site: family.site.clone(),
                    candidate,
                    baseline,
                    new: baseline == 0,
                    p_value: rate_greater(
                        baseline,
                        baseline_requests,
                        candidate,
                        candidate_requests,
                    ),
                    min_p_value: rate_greater(
                        0,
                        baseline_requests,
                        candidate.saturating_add(baseline),
                        candidate_requests,
                    ),
                }
            })
            .collect();
        let divisor = tarone_divisor(rows.iter().map(|row| row.min_p_value), significance);
        Self {
            min_level: pair.min_level,
            baseline_requests,
            candidate_requests,
            baseline_events: pair.events[0],
            candidate_events: pair.events[1],
            rows,
            significance,
            divisor,
        }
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
            self.rows.len(),
            if self.rows.len() == 1 {
                "family"
            } else {
                "families"
            }
        );
        let testable = self.rows.iter().filter(|row| self.is_testable(row)).count();
        let _ = writeln!(
            out,
            "            {testable} frequent enough to test, each at p < {}",
            fmt_significance(self.per_family())
        );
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
            let _ = writeln!(
                out,
                "      {} {target}  canary {}, {stable}  (p = {})",
                row.level.as_str(),
                row.candidate,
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
                format!(
                    "{} {} \"{}\" logged {} times vs stable {} (p {:.1e} < {})",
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

/// The one-sided p-value that the canary's events per request outnumber
/// stable's: `P(X >= candidate_events)` for `X ~ Binomial(k, q)`, with `k`
/// the events of both logs and `q` the canary's share of the requests.
///
/// The tail is summed from its large end with the ratio of neighbouring
/// terms, as `fisher_greater` does, so it never overflows.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn rate_greater(
    baseline_events: u64,
    baseline_requests: u64,
    candidate_events: u64,
    candidate_requests: u64,
) -> f64 {
    if candidate_events == 0 || baseline_requests == 0 || candidate_requests == 0 {
        return 1.0;
    }
    let requests = baseline_requests.saturating_add(candidate_requests);
    let total = baseline_events.saturating_add(candidate_events);
    let q = candidate_requests as f64 / requests as f64;
    let (ln_q, ln_rest) = (q.ln(), (-q).ln_1p());
    let ln_pmf =
        |j: u64| ln_choose(total, j) + (j as f64).mul_add(ln_q, (total - j) as f64 * ln_rest);
    let odds = q / (1.0 - q);
    if candidate_events as f64 >= total as f64 * q {
        // At or above the mean: the terms only shrink going up.
        let mut term = 1.0;
        let mut sum = 1.0;
        let mut j = candidate_events;
        while j < total {
            term *= (total - j) as f64 / (j + 1) as f64 * odds;
            sum += term;
            j += 1;
            if term < sum * 1e-17 {
                break;
            }
        }
        (ln_pmf(candidate_events) + sum.ln()).exp().min(1.0)
    } else {
        // Below the mean: sum the lower tail P(X < candidate_events), whose
        // terms shrink going down, and take its complement.
        let start = candidate_events - 1;
        let mut term = 1.0;
        let mut sum = 1.0;
        let mut j = start;
        while j > 0 {
            term *= j as f64 / (total - j + 1) as f64 / odds;
            sum += term;
            j -= 1;
            if term < sum * 1e-17 {
                break;
            }
        }
        (1.0 - (ln_pmf(start) + sum.ln()).exp()).clamp(0.0, 1.0)
    }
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
    use crate::logs_triage::{TriageConfig, Triager, group_pair};

    fn close(actual: f64, expected: f64) -> bool {
        (actual - expected).abs() <= 1e-12_f64.max(expected * 1e-9)
    }

    fn log(lines: &[(&str, usize)]) -> Triager {
        let mut triager = Triager::new(TriageConfig::new(Level::Warn));
        for (line, times) in lines {
            for _ in 0..*times {
                triager.push(line);
            }
        }
        triager
    }

    fn test(stable: Triager, canary: Triager, requests: (u64, u64)) -> FamilyTest {
        FamilyTest::compare(&group_pair(stable, canary, 0.7), requests, 0.01)
    }

    const PAYMENT: &str = r#"{"level":"ERROR","target":"shop::payments","fields":{"message":"webhook signature mismatch for order 42"}}"#;
    const POOL: &str =
        r#"{"level":"WARN","target":"autumn_web::db","fields":{"message":"pool checkout slow"}}"#;

    #[test]
    fn matches_hand_computed_binomial_tails() {
        // Equal traffic (q = 1/2): all 3 events on the canary is 1/8.
        assert!(close(rate_greater(0, 100, 3, 100), 0.125));
        // 2 of 3 on the canary: P(X >= 2) = (3 + 1) / 8.
        assert!(close(rate_greater(1, 100, 2, 100), 0.5));
        // Canary a tenth of the traffic (q = 1/11): 40 of 40 is q^40.
        let p = rate_greater(0, 1_000, 40, 100);
        assert!(close(p, (1.0_f64 / 11.0).powi(40)), "{p}");
        // Below the mean uses the complement: q = 1/2, 1 of 4 on the canary,
        // P(X >= 1) = 1 - 1/16.
        assert!(close(rate_greater(3, 100, 1, 100), 15.0 / 16.0));
    }

    #[test]
    fn the_tail_is_monotone_bounded_and_fast_on_large_counts() {
        let mut last = 1.0;
        for events in 0..=200 {
            let p = rate_greater(100, 100_000, events, 10_000);
            assert!((0.0..=1.0).contains(&p), "{events}: {p}");
            assert!(p <= last + 1e-12, "{events}: {p} > {last}");
            last = p;
        }
        assert!(close(rate_greater(5, 10, 0, 10), 1.0));
        // A million events a side at the same rate: far from significant.
        let p = rate_greater(1_000_000, 1_000_000, 1_000_000, 1_000_000);
        assert!(p > 0.4 && p < 0.6, "{p}");
        // Twice the rate on a million requests: vanishing.
        assert!(rate_greater(1_000, 1_000_000, 2_000, 1_000_000) < 1e-20);
    }

    #[test]
    fn an_empty_side_tests_nothing() {
        assert!(close(rate_greater(0, 0, 5, 100), 1.0));
        assert!(close(rate_greater(0, 100, 5, 0), 1.0));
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
}
