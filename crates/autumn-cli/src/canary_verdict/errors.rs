//! `autumn canary verdict --errors`: does the canary fail more requests than
//! stable?
//!
//! The latency test alone passes a canary that answers `500` at once: its
//! requests finish *faster*. This module counts the requests of each log that
//! carry a `status`, and the ones that are server errors (`5xx`), and runs a
//! one-sided Fisher exact test on the two counts. The test is exact at every
//! size, so a handful of errors in a small canary is judged as fairly as
//! thousands in a large one: one `500` among a thousand canary requests is
//! within chance, a hundred are not.

use std::fmt::Write as _;

use super::Samples;

/// The request and server error counts of the two logs, and the chance of
/// seeing that many canary errors if both sides failed at the same rate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ErrorTest {
    pub baseline_requests: u64,
    pub baseline_errors: u64,
    pub candidate_requests: u64,
    pub candidate_errors: u64,
    /// One-sided Fisher exact p-value: the chance, under one shared error
    /// rate, that the canary holds at least `candidate_errors` of the errors.
    pub p_value: f64,
    pub significance: f64,
}

impl ErrorTest {
    /// Compares the error counts of two logs at `significance`.
    ///
    /// `None` when either log holds no request with a status.
    #[must_use]
    pub fn compare(baseline: &Samples, candidate: &Samples, significance: f64) -> Option<Self> {
        Self::from_counts(
            (baseline.with_status, baseline.server_errors),
            (candidate.with_status, candidate.server_errors),
            significance,
        )
    }

    /// Compares two `(requests, server errors)` counts at `significance`.
    ///
    /// `None` when either side holds no request.
    #[must_use]
    pub fn from_counts(
        (baseline_requests, baseline_errors): (u64, u64),
        (candidate_requests, candidate_errors): (u64, u64),
        significance: f64,
    ) -> Option<Self> {
        if baseline_requests == 0 || candidate_requests == 0 {
            return None;
        }
        Some(Self {
            baseline_requests,
            baseline_errors,
            candidate_requests,
            candidate_errors,
            p_value: fisher_greater(
                baseline_errors,
                baseline_requests,
                candidate_errors,
                candidate_requests,
            ),
            significance,
        })
    }

    /// Whether the canary fails more requests than chance allows.
    #[must_use]
    pub fn has_more_errors(&self) -> bool {
        self.p_value < self.significance
    }

    /// The two server error rates, stable's then the canary's.
    #[must_use]
    pub fn rates(&self) -> (f64, f64) {
        (
            rate(self.baseline_errors, self.baseline_requests),
            rate(self.candidate_errors, self.candidate_requests),
        )
    }

    /// The report lines of the test.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::new();
        let (stable, canary) = self.rates();
        let _ = writeln!(
            out,
            "   5xx      stable {}/{} ({})  canary {}/{} ({})",
            self.baseline_errors,
            self.baseline_requests,
            fmt_rate(stable),
            self.candidate_errors,
            self.candidate_requests,
            fmt_rate(canary),
        );
        let _ = writeln!(
            out,
            "            p = {}  (more errors when p < {})",
            fmt_p(self.p_value),
            fmt_significance(self.significance)
        );
        out
    }
}

/// `true` for a server error status.
#[must_use]
pub const fn is_server_error(status: u16) -> bool {
    status >= 500 && status < 600
}

/// `errors` out of `requests`, `0` when there were none.
#[allow(clippy::cast_precision_loss)]
#[must_use]
pub fn rate(errors: u64, requests: u64) -> f64 {
    if requests == 0 {
        0.0
    } else {
        errors as f64 / requests as f64
    }
}

fn fmt_rate(rate: f64) -> String {
    format!("{:.2}%", rate * 100.0)
}

/// A significance level to three significant digits, without trailing
/// zeros: `0.005`, `0.00333`, `1.67e-6`.
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn fmt_significance(alpha: f64) -> String {
    if !(alpha > 0.0 && alpha.is_finite()) {
        return format!("{alpha}");
    }
    if alpha < 1e-4 {
        return format!("{alpha:.2e}");
    }
    let decimals = (2 - alpha.log10().floor() as i32).max(0) as usize;
    let text = format!("{alpha:.decimals$}");
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        text
    }
}

/// A p-value at three decimals, or in scientific notation below 0.001.
#[must_use]
pub fn fmt_p(p: f64) -> String {
    if p >= 0.001 {
        format!("{p:.3}")
    } else {
        format!("{p:.1e}")
    }
}

/// The one-sided Fisher exact p-value that the candidate's error rate is
/// higher than the baseline's.
///
/// With both logs pooled (`N` requests, `K` errors), the canary's error count
/// is hypergeometric: `n` requests drawn from `N` without replacement. The
/// p-value is `P(X >= candidate_errors)`. The tail is summed from its large
/// end, with the ratio of neighbouring terms, so the sum never overflows and
/// stops once the terms no longer change it.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn fisher_greater(
    baseline_errors: u64,
    baseline_requests: u64,
    candidate_errors: u64,
    candidate_requests: u64,
) -> f64 {
    let total = baseline_requests.saturating_add(candidate_requests);
    let errors = baseline_errors.saturating_add(candidate_errors).min(total);
    let drawn = candidate_requests;
    let observed = candidate_errors.min(drawn);
    let lowest = drawn.saturating_sub(total - errors);
    let highest = errors.min(drawn);
    if observed <= lowest {
        return 1.0;
    }
    if observed > highest {
        return 0.0;
    }
    let (n_total, n_errors, n_drawn) = (total as f64, errors as f64, drawn as f64);
    let mode = ((n_drawn + 1.0) * (n_errors + 1.0) / (n_total + 2.0)).floor();
    // P(X = k+1) / P(X = k).
    let up = |k: f64| {
        (n_errors - k) * (n_drawn - k) / ((k + 1.0) * (n_total - n_errors - n_drawn + k + 1.0))
    };
    if observed as f64 > mode {
        // Upper tail past the mode: the terms only shrink from here.
        let first = ln_probability(observed, total, errors, drawn);
        let mut term = 1.0;
        let mut sum = 1.0;
        let mut k = observed;
        while k < highest {
            term *= up(k as f64);
            sum += term;
            k += 1;
            if term < sum * 1e-17 {
                break;
            }
        }
        (first + sum.ln()).exp().min(1.0)
    } else {
        // At or below the mode: sum the lower tail P(X < observed), whose
        // terms shrink going down, and take its complement.
        let start = observed - 1;
        let first = ln_probability(start, total, errors, drawn);
        let mut term = 1.0;
        let mut sum = 1.0;
        let mut k = start;
        while k > lowest {
            term /= up((k - 1) as f64);
            sum += term;
            k -= 1;
            if term < sum * 1e-17 {
                break;
            }
        }
        (1.0 - (first + sum.ln()).exp()).clamp(0.0, 1.0)
    }
}

/// `ln P(X = k)` for the hypergeometric draw of `drawn` from `total` holding
/// `errors`.
#[allow(clippy::cast_precision_loss)]
fn ln_probability(k: u64, total: u64, errors: u64, drawn: u64) -> f64 {
    ln_choose(errors, k) + ln_choose(total - errors, drawn - k) - ln_choose(total, drawn)
}

#[allow(clippy::cast_precision_loss)]
fn ln_choose(n: u64, k: u64) -> f64 {
    let ln_factorial = |x: u64| crate::srm::ln_gamma(x as f64 + 1.0);
    ln_factorial(n) - ln_factorial(k) - ln_factorial(n - k)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(actual: f64, expected: f64) -> bool {
        (actual - expected).abs() <= 1e-9_f64.max(expected * 1e-9)
    }

    #[test]
    fn matches_hand_computed_tails() {
        // 0/10 stable, 5/10 canary: C(15,5) / C(20,10).
        let p = fisher_greater(0, 10, 5, 10);
        assert!(close(p, 3003.0 / 184_756.0), "{p}");
        // 1/6 stable, 8/10 canary: (9·21 + 7) / C(16,10).
        let p = fisher_greater(1, 6, 8, 10);
        assert!(close(p, 196.0 / 8008.0), "{p}");
    }

    #[test]
    fn matches_exact_big_integer_tails() {
        // Each reference summed with exact integer binomials.
        for (args, expected) in [
            ((10, 10_000, 100, 1_000), 1.356_861_274_784_089e-93),
            ((20, 10_000, 5, 1_000), 0.070_817_616_840_894_58),
            ((20, 10_000, 2, 1_000), 0.607_151_124_129_252_9),
            ((400, 1_000, 42, 100), 0.387_016_538_348_399),
            ((30, 3_000, 8, 500), 0.165_316_131_463_837_17),
        ] {
            let (eb, nb, ec, nc) = args;
            let p = fisher_greater(eb, nb, ec, nc);
            assert!(
                (p - expected).abs() <= expected * 1e-9,
                "{args:?}: {p} vs {expected}"
            );
        }
    }

    #[test]
    fn below_the_mode_uses_the_complement() {
        // 3/6 stable, 1/2 canary: P(X >= 1) = 1 - C(4,2)/C(8,2) = 1 - 6/28.
        let p = fisher_greater(3, 6, 1, 2);
        assert!(close(p, 1.0 - 6.0 / 28.0), "{p}");
    }

    #[test]
    fn the_tail_is_monotone_and_bounded() {
        let mut last = 1.0;
        for errors in 0..=100 {
            let p = fisher_greater(20, 10_000, errors, 1_000);
            assert!((0.0..=1.0).contains(&p), "{errors}: {p}");
            assert!(p <= last + 1e-12, "{errors}: {p} > {last}");
            last = p;
        }
        assert!(close(fisher_greater(20, 10_000, 0, 1_000), 1.0));
    }

    #[test]
    fn edges() {
        assert!(close(fisher_greater(0, 100, 0, 100), 1.0));
        // Every request an error on both sides: nothing to tell apart.
        assert!(close(fisher_greater(100, 100, 100, 100), 1.0));
        // Canary holds every error there is, at its most extreme.
        let p = fisher_greater(0, 1, 1, 1);
        assert!(close(p, 0.5), "{p}");
    }

    #[test]
    fn large_logs_stay_finite_and_fast() {
        // A million requests a side, error rates 0.1% vs 0.2%.
        let p = fisher_greater(1_000, 1_000_000, 2_000, 1_000_000);
        assert!(p < 1e-20, "{p}");
        // Same rate on both sides: far from significant.
        let p = fisher_greater(1_000, 1_000_000, 1_000, 1_000_000);
        assert!(p > 0.4 && p < 0.6, "{p}");
        // A heavily failing pair still sums from the large end.
        let p = fisher_greater(400_000, 1_000_000, 401_000, 1_000_000);
        assert!(p > 0.05 && p < 0.2, "{p}");
    }

    #[test]
    fn one_error_in_a_small_canary_is_chance_and_many_are_not() {
        assert!(fisher_greater(10, 10_000, 1, 1_000) > 0.5);
        assert!(fisher_greater(10, 10_000, 100, 1_000) < 1e-12);
    }

    #[test]
    fn significance_prints_three_significant_digits() {
        assert_eq!(fmt_significance(0.01), "0.01");
        assert_eq!(fmt_significance(0.005), "0.005");
        assert_eq!(fmt_significance(0.01 / 3.0), "0.00333");
        assert_eq!(fmt_significance(0.5), "0.5");
        assert_eq!(fmt_significance(1.0), "1");
        assert_eq!(fmt_significance(0.01 / 600.0), "1.67e-5");
        assert_eq!(fmt_significance(0.0), "0");
    }

    #[test]
    fn only_5xx_is_a_server_error() {
        assert!(is_server_error(500));
        assert!(is_server_error(503));
        assert!(is_server_error(599));
        assert!(!is_server_error(499));
        assert!(!is_server_error(404));
        assert!(!is_server_error(600));
    }

    #[test]
    fn renders_both_rates_and_the_p_value() {
        let test = ErrorTest {
            baseline_requests: 1_000,
            baseline_errors: 1,
            candidate_requests: 100,
            candidate_errors: 40,
            p_value: 1e-30,
            significance: 0.005,
        };
        assert!(test.has_more_errors());
        let report = test.render();
        assert!(report.contains("stable 1/1000 (0.10%)"), "{report}");
        assert!(report.contains("canary 40/100 (40.00%)"), "{report}");
        assert!(report.contains("p = 1.0e-30"), "{report}");
        let calm = ErrorTest {
            p_value: 0.25,
            ..test
        };
        assert!(!calm.has_more_errors());
        assert!(calm.render().contains("p = 0.250"));
    }
}
