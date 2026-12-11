//! Sample ratio mismatch (SRM) check for `autumn experiments srm`.
//!
//! An experiment whose weights say 50/50 should assign about half its actors
//! to each variant. When the observed split is too far from the weights for
//! chance to explain, something upstream is dropping or duplicating actors
//! for one variant: a redirect that loses a cookie, a crash on one branch, a
//! bot filter that only sees one side. The experiment's results are then
//! untrustworthy whatever they say, so this is the first thing to check
//! before reading them.
//!
//! The check is Pearson's chi-square goodness-of-fit test of the observed
//! assignment counts against the counts the weights predict. This module is
//! pure: it takes counts and returns a [`Report`]. The database half lives in
//! `experiments.rs`.

// Assignment counts become f64 for the test. Counts past 2^52 would round,
// which moves a chi-square statistic by far less than its own sampling noise.
#![allow(clippy::cast_precision_loss)]

use std::fmt::Write as _;

/// The significance level used when the caller gives none.
///
/// Deliberately strict. An SRM check runs on every experiment, often many
/// times, and a false alarm stops a healthy experiment; a real mismatch
/// usually shows a p-value many orders of magnitude below this.
pub const DEFAULT_ALPHA: f64 = 0.0005;

/// The smallest expected count per variant for the chi-square approximation
/// to hold.
const MIN_EXPECTED: f64 = 5.0;

/// One configured variant and how many actors were bucketed into it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arm {
    /// The variant name.
    pub name: String,
    /// The variant's relative weight.
    pub weight: u32,
    /// Actors assigned to it by bucketing (overrides excluded).
    pub observed: u64,
}

/// The outcome of a check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The split is consistent with the weights.
    Healthy,
    /// The split is not consistent with the weights.
    Mismatch,
    /// There is too little to test.
    Inconclusive,
}

impl Verdict {
    /// The verdict as the lowercase word the JSON report uses.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Mismatch => "mismatch",
            Self::Inconclusive => "inconclusive",
        }
    }
}

/// One variant's line in a [`Report`].
#[derive(Debug, Clone, PartialEq)]
pub struct ArmReport {
    /// The variant name.
    pub name: String,
    /// The variant's relative weight.
    pub weight: u32,
    /// How many of the bucketer's 10,000 buckets map to it.
    pub buckets: u64,
    /// Actors assigned to it.
    pub observed: u64,
    /// Actors the weights predict for it.
    pub expected: f64,
}

/// The result of [`judge`].
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    /// One line per configured variant, in configuration order.
    pub arms: Vec<ArmReport>,
    /// Assignments to variant names that are not configured.
    pub unknown: Vec<(String, u64)>,
    /// Actors counted in the test: every assignment to a variant with a
    /// positive weight.
    pub total: u64,
    /// Pearson's chi-square statistic over the positive-weight variants.
    pub chi_square: f64,
    /// Degrees of freedom: positive-weight variants minus one.
    pub degrees_of_freedom: u32,
    /// The probability of a split at least this far from the weights if the
    /// assignment were fair.
    pub p_value: f64,
    /// The significance level the verdict used.
    pub alpha: f64,
    /// The outcome.
    pub verdict: Verdict,
    /// Why the verdict is what it is, in one sentence.
    pub reason: String,
}

/// Test `arms` (and any assignments to `unknown` variant names) against the
/// weights at significance level `alpha`.
///
/// An assignment to a variant whose weight is zero, or to a name that is not
/// configured at all, cannot come from bucketing under these weights, so any
/// such assignment is a mismatch whatever the p-value says.
pub fn judge(arms: &[Arm], unknown: &[(String, u64)], alpha: f64) -> Report {
    let weights: Vec<u32> = arms.iter().map(|a| a.weight).collect();
    let buckets = bucket_counts(&weights);
    let total: u64 = arms
        .iter()
        .zip(&buckets)
        .filter(|(_, b)| **b > 0)
        .map(|(a, _)| a.observed)
        .sum();
    let stray: u64 = arms
        .iter()
        .zip(&buckets)
        .filter(|(_, b)| **b == 0)
        .map(|(a, _)| a.observed)
        .chain(unknown.iter().map(|(_, n)| *n))
        .sum();

    let arm_reports: Vec<ArmReport> = arms
        .iter()
        .zip(&buckets)
        .map(|(a, b)| ArmReport {
            name: a.name.clone(),
            weight: a.weight,
            buckets: *b,
            observed: a.observed,
            expected: total as f64 * *b as f64 / BUCKETS as f64,
        })
        .collect();

    let positive: Vec<&ArmReport> = arm_reports.iter().filter(|a| a.buckets > 0).collect();
    let chi_square: f64 = positive
        .iter()
        .filter(|a| a.expected > 0.0)
        .map(|a| {
            let diff = a.observed as f64 - a.expected;
            diff * diff / a.expected
        })
        .sum();
    let degrees_of_freedom = u32::try_from(positive.len().saturating_sub(1)).unwrap_or(u32::MAX);
    let p_value = chi_square_survival(chi_square, degrees_of_freedom);
    let min_expected = positive
        .iter()
        .map(|a| a.expected)
        .fold(f64::INFINITY, f64::min);

    let (verdict, reason) = if stray > 0 {
        (
            Verdict::Mismatch,
            format!(
                "{stray} assignment(s) went to variants the bucketer gives no buckets, \
                 which bucketing cannot do"
            ),
        )
    } else if positive.len() < 2 {
        (
            Verdict::Inconclusive,
            "fewer than two variants receive buckets, so there is no split to test".to_owned(),
        )
    } else if min_expected < MIN_EXPECTED {
        (
            Verdict::Inconclusive,
            format!(
                "too few assignments: the smallest variant expects {min_expected:.1}, \
                 the test needs at least {MIN_EXPECTED}"
            ),
        )
    } else if p_value < alpha {
        (
            Verdict::Mismatch,
            format!(
                "a split this far from the weights happens by chance with probability \
                 {p_value:.3e}, below alpha {alpha}"
            ),
        )
    } else {
        (
            Verdict::Healthy,
            format!("the split is consistent with the weights (p = {p_value:.4}, alpha {alpha})"),
        )
    };

    Report {
        arms: arm_reports,
        unknown: unknown.to_vec(),
        total,
        chi_square,
        degrees_of_freedom,
        p_value,
        alpha,
        verdict,
        reason,
    }
}

/// Buckets in the framework's assignment space (`experiment_bucket` in
/// autumn-web hashes each actor into `[0, 10_000)`).
const BUCKETS: u64 = 10_000;

/// How many of the [`BUCKETS`] buckets each weight receives, by the
/// framework's own rule (`select_variant` in autumn-web): bucket `b` goes to
/// the first variant whose cumulative weight exceeds
/// `b * total_weight / 10_000`, in integer arithmetic. Weights that do not
/// divide the space evenly get a share that differs from `weight / total`,
/// and a tiny weight can get no bucket at all, so the test's expectation
/// comes from this count rather than from the weight ratio.
pub fn bucket_counts(weights: &[u32]) -> Vec<u64> {
    let mut counts = vec![0; weights.len()];
    let total_weight: u64 = weights.iter().copied().map(u64::from).sum();
    if total_weight == 0 {
        return counts;
    }
    for bucket in 0..BUCKETS {
        let threshold = bucket * total_weight / BUCKETS;
        let mut cumulative = 0u64;
        let mut chosen = weights.len() - 1;
        for (i, w) in weights.iter().enumerate() {
            cumulative += u64::from(*w);
            if threshold < cumulative {
                chosen = i;
                break;
            }
        }
        counts[chosen] += 1;
    }
    counts
}

/// Render `report` for a terminal. `experiment` and `window` head it.
pub fn render_text(experiment: &str, window: &str, report: &Report) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Sample ratio check: {experiment} ({window}, overrides excluded)\n"
    );
    let name_width = report
        .arms
        .iter()
        .map(|a| a.name.len())
        .chain(report.unknown.iter().map(|(n, _)| n.len()))
        .chain(std::iter::once("variant".len()))
        .max()
        .unwrap_or(7);
    let _ = writeln!(
        out,
        "  {:<name_width$}  {:>6}  {:>12}  {:>10}  {:>9}",
        "variant", "weight", "expected", "observed", "deviation"
    );
    for arm in &report.arms {
        let deviation = if arm.expected > 0.0 {
            format!(
                "{:+.2}%",
                (arm.observed as f64 / arm.expected - 1.0) * 100.0
            )
        } else if arm.observed > 0 {
            "stray".to_owned()
        } else {
            "-".to_owned()
        };
        let _ = writeln!(
            out,
            "  {:<name_width$}  {:>6}  {:>12.1}  {:>10}  {:>9}",
            arm.name, arm.weight, arm.expected, arm.observed, deviation
        );
    }
    for (name, observed) in &report.unknown {
        let _ = writeln!(
            out,
            "  {name:<name_width$}  {:>6}  {:>12}  {observed:>10}  {:>9}",
            "-", "-", "unknown"
        );
    }
    let _ = writeln!(
        out,
        "\n  chi-square {:.3} on {} df, p = {:.3e}",
        report.chi_square, report.degrees_of_freedom, report.p_value
    );
    let mark = match report.verdict {
        Verdict::Healthy => "✓ No sample ratio mismatch",
        Verdict::Mismatch => {
            "✗ Sample ratio mismatch: do not trust this experiment's results until you find why"
        }
        Verdict::Inconclusive => "? Inconclusive",
    };
    let _ = writeln!(out, "  {mark}: {}.", report.reason);
    out
}

/// Render `report` as JSON.
pub fn render_json(experiment: &str, since: Option<&str>, report: &Report) -> serde_json::Value {
    serde_json::json!({
        "experiment": experiment,
        "since": since,
        "verdict": report.verdict.as_str(),
        "reason": report.reason,
        "total": report.total,
        "chi_square": report.chi_square,
        "degrees_of_freedom": report.degrees_of_freedom,
        "p_value": report.p_value,
        "alpha": report.alpha,
        "variants": report.arms.iter().map(|a| serde_json::json!({
            "name": a.name,
            "weight": a.weight,
            "buckets": a.buckets,
            "observed": a.observed,
            "expected": a.expected,
        })).collect::<Vec<_>>(),
        "unknown_variants": report.unknown.iter().map(|(name, observed)| serde_json::json!({
            "name": name,
            "observed": observed,
        })).collect::<Vec<_>>(),
    })
}

/// Parse `--alpha`: a probability strictly between 0 and 1.
pub fn parse_alpha(s: &str) -> Result<f64, String> {
    let alpha: f64 = s
        .trim()
        .parse()
        .map_err(|_| format!("{s:?} is not a number"))?;
    if alpha > 0.0 && alpha < 1.0 {
        Ok(alpha)
    } else {
        Err(format!("alpha must be between 0 and 1 exclusive, got {s}"))
    }
}

/// `P(X >= x)` for `X` chi-square distributed with `df` degrees of freedom.
///
/// Zero degrees of freedom is a point mass at zero, so the answer is 1.
pub fn chi_square_survival(x: f64, df: u32) -> f64 {
    if df == 0 || x <= 0.0 {
        return 1.0;
    }
    regularized_gamma_q(f64::from(df) / 2.0, x / 2.0)
}

/// The regularized upper incomplete gamma function `Q(a, x)`, for `a > 0`
/// and `x > 0`: a power series below `x = a + 1`, a continued fraction
/// (modified Lentz) above it, each converging fast on its side.
///
/// The names follow the textbook recurrence, which is easier to check
/// against than descriptive names would be.
#[allow(clippy::many_single_char_names)]
fn regularized_gamma_q(a: f64, x: f64) -> f64 {
    const EPS: f64 = 1e-15;
    const TINY: f64 = 1e-300;
    const MAX_ITER: u32 = 10_000;

    let log_prefix = a.mul_add(x.ln(), -x) - ln_gamma(a);
    if x < a + 1.0 {
        let mut term = 1.0 / a;
        let mut sum = term;
        let mut ap = a;
        for _ in 0..MAX_ITER {
            ap += 1.0;
            term *= x / ap;
            sum += term;
            if term.abs() < sum.abs() * EPS {
                break;
            }
        }
        (-sum).mul_add(log_prefix.exp(), 1.0).clamp(0.0, 1.0)
    } else {
        let mut b = x + 1.0 - a;
        let mut c = 1.0 / TINY;
        let mut d = 1.0 / b;
        let mut h = d;
        for i in 1..=MAX_ITER {
            let i = f64::from(i);
            let an = -i * (i - a);
            b += 2.0;
            d = an.mul_add(d, b);
            if d.abs() < TINY {
                d = TINY;
            }
            c = b + an / c;
            if c.abs() < TINY {
                c = TINY;
            }
            d = 1.0 / d;
            let delta = d * c;
            h *= delta;
            if (delta - 1.0).abs() < EPS {
                break;
            }
        }
        (log_prefix.exp() * h).clamp(0.0, 1.0)
    }
}

/// `ln Γ(x)` for `x > 0`, by the Lanczos approximation (g = 7, n = 9),
/// accurate to about 15 significant digits.
pub fn ln_gamma(x: f64) -> f64 {
    const G: f64 = 7.0;
    const COEF: [f64; 9] = [
        0.999_999_999_999_809_9,
        676.520_368_121_885_1,
        -1_259.139_216_722_402_8,
        771.323_428_777_653_1,
        -176.615_029_162_140_6,
        12.507_343_278_686_905,
        -0.138_571_095_265_720_12,
        9.984_369_578_019_572e-6,
        1.505_632_735_149_311_6e-7,
    ];
    if x < 0.5 {
        // Reflection: Γ(x)Γ(1−x) = π / sin(πx).
        return (std::f64::consts::PI / (std::f64::consts::PI * x).sin()).ln() - ln_gamma(1.0 - x);
    }
    let x = x - 1.0;
    let mut sum = COEF[0];
    for (i, c) in COEF.iter().enumerate().skip(1) {
        sum += c / (x + i as f64);
    }
    let t = x + G + 0.5;
    0.5f64.mul_add(
        (2.0 * std::f64::consts::PI).ln(),
        (x + 0.5).mul_add(t.ln(), -t),
    ) + sum.ln()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arm(name: &str, weight: u32, observed: u64) -> Arm {
        Arm {
            name: name.to_owned(),
            weight,
            observed,
        }
    }

    fn close(actual: f64, expected: f64, rel: f64) -> bool {
        (actual - expected).abs() <= rel * expected.abs().max(f64::MIN_POSITIVE)
    }

    // Reference values from the chi-square table (and scipy.stats.chi2.sf).

    #[test]
    fn survival_matches_the_five_percent_critical_values() {
        for (x, df) in [
            (3.841_458_820_694_124, 1),
            (5.991_464_547_107_979, 2),
            (7.814_727_903_251_178, 3),
            (18.307_038_053_275_146, 10),
        ] {
            let p = chi_square_survival(x, df);
            assert!(close(p, 0.05, 1e-9), "df {df}: sf({x}) = {p}");
        }
    }

    #[test]
    fn survival_matches_known_tail_values() {
        // sf(10, 3) and sf(1, 5), from scipy.stats.chi2.sf.
        assert!(close(
            chi_square_survival(10.0, 3),
            0.018_566_135_463_043_24,
            1e-9
        ));
        assert!(close(
            chi_square_survival(1.0, 5),
            0.962_565_773_247_296_4,
            1e-9
        ));
        // Deep tail: sf(50, 1) = 1.5374597944280e-12.
        assert!(close(
            chi_square_survival(50.0, 1),
            1.537_459_794_428_035e-12,
            1e-6
        ));
    }

    #[test]
    fn survival_edges() {
        assert!((chi_square_survival(0.0, 3) - 1.0).abs() < f64::EPSILON);
        assert!((chi_square_survival(5.0, 0) - 1.0).abs() < f64::EPSILON);
        assert!(chi_square_survival(1e6, 2) < 1e-300);
    }

    #[test]
    fn survival_is_monotone_in_x() {
        let mut last = 1.0;
        for i in 1..400 {
            let p = chi_square_survival(f64::from(i) * 0.1, 4);
            assert!(p <= last, "sf not monotone at {i}");
            last = p;
        }
    }

    #[test]
    fn ln_gamma_matches_factorials() {
        let mut fact = 1.0f64;
        for n in 1..20u32 {
            assert!(
                close(ln_gamma(f64::from(n)), fact.ln(), 1e-12) || fact.ln().abs() < 1e-12,
                "ln Γ({n})"
            );
            fact *= f64::from(n);
        }
        // Γ(1/2) = √π.
        assert!(close(
            ln_gamma(0.5),
            std::f64::consts::PI.sqrt().ln(),
            1e-12
        ));
    }

    #[test]
    fn an_even_split_is_healthy() {
        let r = judge(
            &[arm("control", 50, 5_020), arm("treatment", 50, 4_980)],
            &[],
            DEFAULT_ALPHA,
        );
        assert_eq!(r.verdict, Verdict::Healthy, "{}", r.reason);
        assert_eq!(r.total, 10_000);
        assert_eq!(r.degrees_of_freedom, 1);
        assert!(close(r.chi_square, 0.16, 1e-9), "{}", r.chi_square);
    }

    #[test]
    fn a_lopsided_split_is_a_mismatch() {
        // 50/50 weights, 52/48 split over 100k actors: chi-square 160.
        let r = judge(
            &[arm("control", 50, 52_000), arm("treatment", 50, 48_000)],
            &[],
            DEFAULT_ALPHA,
        );
        assert_eq!(r.verdict, Verdict::Mismatch, "{}", r.reason);
        assert!(close(r.chi_square, 160.0, 1e-9));
        assert!(r.p_value < 1e-30);
    }

    #[test]
    fn uneven_weights_are_honoured() {
        // 90/10 weights with a 90/10 split is healthy; the same counts under
        // 50/50 are not.
        let arms = [arm("control", 90, 9_000), arm("treatment", 10, 1_000)];
        assert_eq!(judge(&arms, &[], DEFAULT_ALPHA).verdict, Verdict::Healthy);
        let even = [arm("control", 50, 9_000), arm("treatment", 50, 1_000)];
        assert_eq!(judge(&even, &[], DEFAULT_ALPHA).verdict, Verdict::Mismatch);
    }

    #[test]
    fn three_arms_use_two_degrees_of_freedom() {
        let r = judge(
            &[arm("a", 1, 1_000), arm("b", 1, 1_000), arm("c", 2, 2_000)],
            &[],
            DEFAULT_ALPHA,
        );
        assert_eq!(r.degrees_of_freedom, 2);
        assert!(r.chi_square.abs() < 1e-12);
        assert!((r.p_value - 1.0).abs() < 1e-12);
        assert_eq!(r.verdict, Verdict::Healthy);
    }

    #[test]
    fn alpha_moves_the_line() {
        // chi-square 8.0 on 1 df: p ≈ 0.0047.
        let arms = [arm("a", 1, 2_600), arm("b", 1, 2_400)];
        assert_eq!(judge(&arms, &[], 0.05).verdict, Verdict::Mismatch);
        assert_eq!(judge(&arms, &[], DEFAULT_ALPHA).verdict, Verdict::Healthy);
    }

    #[test]
    fn traffic_to_a_zero_weight_variant_is_a_mismatch() {
        let r = judge(
            &[
                arm("control", 50, 500),
                arm("treatment", 50, 500),
                arm("off", 0, 1),
            ],
            &[],
            DEFAULT_ALPHA,
        );
        assert_eq!(r.verdict, Verdict::Mismatch);
        assert!(r.reason.contains("no buckets"), "{}", r.reason);
        // The stray actor is not in the tested total.
        assert_eq!(r.total, 1_000);
    }

    #[test]
    fn traffic_to_an_unknown_variant_is_a_mismatch_even_with_few_assignments() {
        let r = judge(
            &[arm("control", 50, 1), arm("treatment", 50, 1)],
            &[("removed".to_owned(), 3)],
            DEFAULT_ALPHA,
        );
        assert_eq!(r.verdict, Verdict::Mismatch);
        assert_eq!(r.unknown, vec![("removed".to_owned(), 3)]);
    }

    #[test]
    fn too_few_assignments_is_inconclusive_not_healthy() {
        let r = judge(
            &[arm("control", 50, 4), arm("treatment", 50, 0)],
            &[],
            DEFAULT_ALPHA,
        );
        assert_eq!(r.verdict, Verdict::Inconclusive);
        assert!(r.reason.contains("too few"), "{}", r.reason);
    }

    #[test]
    fn a_single_weighted_variant_is_inconclusive() {
        let r = judge(
            &[arm("control", 100, 1_000), arm("off", 0, 0)],
            &[],
            DEFAULT_ALPHA,
        );
        assert_eq!(r.verdict, Verdict::Inconclusive);
        assert_eq!(r.degrees_of_freedom, 0);
    }

    #[test]
    fn no_variants_at_all_is_inconclusive() {
        let r = judge(&[], &[], DEFAULT_ALPHA);
        assert_eq!(r.verdict, Verdict::Inconclusive);
        assert_eq!(r.total, 0);
    }

    #[test]
    fn all_zero_weights_with_traffic_is_a_mismatch() {
        let r = judge(&[arm("a", 0, 10), arm("b", 0, 0)], &[], DEFAULT_ALPHA);
        assert_eq!(r.verdict, Verdict::Mismatch);
        assert!(r.arms.iter().all(|a| a.expected == 0.0));
    }

    #[test]
    fn text_report_names_every_variant_and_the_verdict() {
        let r = judge(
            &[arm("control", 50, 52_000), arm("treatment", 50, 48_000)],
            &[("ghost".to_owned(), 2)],
            DEFAULT_ALPHA,
        );
        let text = render_text("checkout_v2", "all assignments", &r);
        assert!(text.contains("checkout_v2"));
        assert!(text.contains("control"));
        assert!(text.contains("+4.00%"), "{text}");
        assert!(text.contains("-4.00%"), "{text}");
        assert!(text.contains("ghost"));
        assert!(text.contains("unknown"));
        assert!(text.contains("✗ Sample ratio mismatch"));

        let healthy = judge(&[arm("a", 1, 500), arm("b", 1, 500)], &[], DEFAULT_ALPHA);
        assert!(render_text("x", "w", &healthy).contains("✓ No sample ratio mismatch"));
        let none = judge(&[arm("a", 1, 1), arm("b", 0, 0)], &[], DEFAULT_ALPHA);
        let text = render_text("x", "w", &none);
        assert!(text.contains("? Inconclusive"), "{text}");
        assert!(
            text.contains(" -\n") || text.contains("        -"),
            "{text}"
        );
    }

    #[test]
    fn text_report_marks_a_stray_zero_weight_variant() {
        let r = judge(
            &[arm("a", 1, 500), arm("b", 1, 500), arm("off", 0, 2)],
            &[],
            DEFAULT_ALPHA,
        );
        assert!(render_text("x", "w", &r).contains("stray"));
    }

    #[test]
    fn json_report_round_trips_the_numbers() {
        let r = judge(
            &[arm("control", 50, 5_020), arm("treatment", 50, 4_980)],
            &[("ghost".to_owned(), 0)],
            DEFAULT_ALPHA,
        );
        let v = render_json("checkout_v2", Some("2026-12-01 00:00:00+00"), &r);
        assert_eq!(v["experiment"], "checkout_v2");
        assert_eq!(v["since"], "2026-12-01 00:00:00+00");
        assert_eq!(v["verdict"], "healthy");
        assert_eq!(v["total"], 10_000);
        assert_eq!(v["degrees_of_freedom"], 1);
        assert_eq!(v["variants"][1]["name"], "treatment");
        assert_eq!(v["variants"][1]["observed"], 4_980);
        assert_eq!(v["unknown_variants"][0]["name"], "ghost");
        let none = render_json("x", None, &r);
        assert!(none["since"].is_null());
    }

    #[test]
    fn alpha_parsing() {
        assert!((parse_alpha("0.01").unwrap() - 0.01).abs() < f64::EPSILON);
        assert!((parse_alpha(" 0.0005 ").unwrap() - 0.0005).abs() < f64::EPSILON);
        assert!(parse_alpha("0").is_err());
        assert!(parse_alpha("1").is_err());
        assert!(parse_alpha("-0.1").is_err());
        assert!(parse_alpha("NaN").is_err());
        assert!(parse_alpha("lots").unwrap_err().contains("not a number"));
    }

    #[test]
    fn bucket_counts_follow_the_framework_bucketer() {
        assert_eq!(bucket_counts(&[50, 50]), vec![5_000, 5_000]);
        assert_eq!(bucket_counts(&[1, 1, 1]), vec![3_334, 3_333, 3_333]);
        assert_eq!(bucket_counts(&[90, 0, 10]), vec![9_000, 0, 1_000]);
        assert_eq!(bucket_counts(&[0, 0]), vec![0, 0]);
        assert_eq!(bucket_counts(&[]), Vec::<u64>::new());
        // A weight too small for one bucket's width gets none, and the
        // rounding moves its share to the neighbour.
        assert_eq!(bucket_counts(&[1, 99_999]), vec![1, 9_999]);
        assert_eq!(bucket_counts(&[1, 999_999]), vec![1, 9_999]);
        assert_eq!(bucket_counts(&[999_999, 1]), vec![10_000, 0]);
        for weights in [&[1u32, 2, 3][..], &[7, 13], &[1, 99_999], &[33, 33, 34]] {
            assert_eq!(bucket_counts(weights).iter().sum::<u64>(), 10_000);
        }
    }

    #[test]
    fn expectations_use_the_bucket_share_not_the_weight_ratio() {
        // Weights 1:99,999 give the first arm 1 bucket in 10,000 (0.01%), not
        // 0.001%. A healthy million assignments follows the buckets.
        let r = judge(
            &[arm("rare", 1, 100), arm("common", 99_999, 999_900)],
            &[],
            DEFAULT_ALPHA,
        );
        assert_eq!(r.arms[0].buckets, 1);
        assert!(close(r.arms[0].expected, 100.0, 1e-12));
        assert_eq!(r.verdict, Verdict::Healthy, "{}", r.reason);
    }

    #[test]
    fn a_positive_weight_with_no_bucket_is_stray() {
        // 999,999:1 gives the second arm no bucket, so bucketing cannot reach it.
        let r = judge(
            &[arm("a", 999_999, 10_000), arm("b", 1, 1)],
            &[],
            DEFAULT_ALPHA,
        );
        assert_eq!(r.arms[1].buckets, 0);
        assert_eq!(r.verdict, Verdict::Mismatch);
        assert!(r.reason.contains("no buckets"), "{}", r.reason);
    }

    #[test]
    fn verdict_words() {
        assert_eq!(Verdict::Healthy.as_str(), "healthy");
        assert_eq!(Verdict::Mismatch.as_str(), "mismatch");
        assert_eq!(Verdict::Inconclusive.as_str(), "inconclusive");
    }
}
