//! Did this distribution move? Two quantile sketches, one verdict.
//!
//! A canary's p99 matches the baseline's, so the deploy looks fine. But the
//! median doubled, or a second hump of slow requests appeared under p99, and
//! one percentile cannot see that. [`compare`] looks at the whole shape: it
//! is the two-sample Kolmogorov-Smirnov test, run on two
//! `DdSketch`es instead of two sorted arrays.
//!
//! The distance is the largest gap between the two cumulative distributions:
//! `0` when they agree everywhere, `1` when every value of one sits below
//! every value of the other. [`Drift::is_significant`] says whether the gap
//! is bigger than chance gives for samples of these sizes.
//!
//! The sketches are compared bucket by bucket. Both sketches put a value in
//! the same bucket, so mapping each sample to its bucket is the same monotone
//! map on both sides, and a monotone map never widens the gap between two
//! cumulative distributions. The measured distance is therefore **never larger
//! than the exact one**: quantization alone never raises a false alarm. The
//! price is that a shift smaller than the relative accuracy can go unseen.
//! When a bucket cap has folded low buckets together, both sketches are
//! coarsened to the same floor (the higher folded one) and everything at or
//! under it counts as one bucket, so the map stays shared and the bound holds.
//!
//! ```rust
//! use autumn_sketch::drift;
//! use autumn_sketch::quantiles::DdSketch;
//!
//! let mut baseline = DdSketch::new(0.01);
//! let mut canary = DdSketch::new(0.01);
//! for ms in 1..=1_000 {
//!     baseline.observe(f64::from(ms));
//!     canary.observe(f64::from(ms) * 1.5); // every request 50 % slower
//! }
//! let drift = drift::compare(&baseline, &canary).unwrap().unwrap();
//! assert!(drift.distance() > 0.3);
//! assert!(drift.is_significant(0.01));
//! ```

// autumn-panic-gate: request-path module — production code path must be panic-free.
// See CONTRIBUTING.md "Request-path panic gate".
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented,
        clippy::indexing_slicing,
        clippy::string_slice,
        clippy::arithmetic_side_effects,
    )
)]

use crate::quantiles::{DdSketch, IncompatibleSketch};

/// How far apart two distributions are. See the [module docs](self).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Drift {
    distance: f64,
    baseline: u64,
    candidate: u64,
}

impl Drift {
    /// The largest gap between the two cumulative distributions, in `0..=1`.
    #[must_use]
    pub const fn distance(&self) -> f64 {
        self.distance
    }

    /// The number of values in the baseline sketch.
    #[must_use]
    pub const fn baseline_count(&self) -> u64 {
        self.baseline
    }

    /// The number of values in the candidate sketch.
    #[must_use]
    pub const fn candidate_count(&self) -> u64 {
        self.candidate
    }

    /// The distance that samples of these sizes, drawn from one distribution,
    /// exceed with probability `significance` (the asymptotic two-sample
    /// Kolmogorov-Smirnov bound). `significance` is clamped to `1e-12..=1`; a
    /// NaN is taken as `0.05`.
    #[must_use]
    pub fn critical_distance(&self, significance: f64) -> f64 {
        let alpha = if significance.is_nan() {
            0.05
        } else {
            significance.clamp(1e-12, 1.0)
        };
        #[allow(
            clippy::cast_precision_loss,
            reason = "a count past 2^53 samples is approximate either way"
        )]
        let (n, m) = (self.baseline as f64, self.candidate as f64);
        let c = (-(alpha / 2.0).ln() / 2.0).sqrt();
        c * ((n + m) / (n * m)).sqrt()
    }

    /// Whether the distance is too large to be chance at `significance`
    /// (`0.01` for a 1 % false-alarm rate). See
    /// [`critical_distance`](Self::critical_distance).
    #[must_use]
    pub fn is_significant(&self, significance: f64) -> bool {
        self.distance > self.critical_distance(significance)
    }
}

/// Compares `candidate` against `baseline`. `Ok(None)` when either sketch is
/// empty: an empty stream has no distribution to compare.
///
/// # Errors
///
/// [`IncompatibleSketch`] when the accuracies differ: their buckets have
/// different bounds, so they cannot be compared bucket by bucket.
pub fn compare(
    baseline: &DdSketch,
    candidate: &DdSketch,
) -> Result<Option<Drift>, IncompatibleSketch> {
    if baseline.relative_accuracy().to_bits() != candidate.relative_accuracy().to_bits() {
        return Err(IncompatibleSketch {
            ours: baseline.relative_accuracy(),
            theirs: candidate.relative_accuracy(),
        });
    }
    let (n, m) = (baseline.count(), candidate.count());
    if n == 0 || m == 0 {
        return Ok(None);
    }
    #[allow(clippy::cast_precision_loss, reason = "as in critical_distance")]
    let (nf, mf) = (n as f64, m as f64);
    let fraction = |seen_a: u64, seen_b: u64| {
        #[allow(clippy::cast_precision_loss, reason = "as above")]
        let gap = (seen_a as f64 / nf - seen_b as f64 / mf).abs();
        gap
    };

    // A folded sketch knows only that its folded values sit at or below its
    // fold floor, which a merge can carry under lower buckets. Coarsen both
    // sides to the higher floor, so the bucket map stays shared and monotone.
    let floor = baseline.fold_floor().max(candidate.fold_floor());

    let mut seen_a = baseline.zero_count();
    let mut seen_b = candidate.zero_count();
    let mut distance = fraction(seen_a, seen_b);
    let mut a = baseline.buckets().peekable();
    let mut b = candidate.buckets().peekable();
    loop {
        let key = match (a.peek(), b.peek()) {
            (Some(&(ka, _)), Some(&(kb, _))) => ka.min(kb),
            (Some(&(ka, _)), None) => ka,
            (None, Some(&(kb, _))) => kb,
            (None, None) => break,
        };
        if let Some((_, count)) = a.next_if(|&(k, _)| k == key) {
            seen_a = seen_a.saturating_add(count);
        }
        if let Some((_, count)) = b.next_if(|&(k, _)| k == key) {
            seen_b = seen_b.saturating_add(count);
        }
        // At or below the floor the two sketches do not share bucket bounds,
        // so the gap is read only once everything up to the floor is counted.
        if floor.is_none_or(|floor| key >= floor) {
            distance = distance.max(fraction(seen_a, seen_b));
        }
    }
    Ok(Some(Drift {
        distance: distance.clamp(0.0, 1.0),
        baseline: n,
        candidate: m,
    }))
}

#[cfg(test)]
#[allow(clippy::float_cmp, reason = "identical streams give exactly zero")]
mod tests {
    use super::*;

    /// A deterministic uniform `[0, 1)` stream (`SplitMix64`), so every run
    /// draws the same samples.
    struct Uniform(u64);

    impl Uniform {
        fn next(&mut self) -> f64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            #[allow(clippy::cast_precision_loss)]
            let unit = (z >> 11) as f64 / (1u64 << 53) as f64;
            unit
        }

        /// An exponential latency in seconds with the given mean.
        fn latency(&mut self, mean: f64) -> f64 {
            -mean * (1.0 - self.next()).ln()
        }
    }

    fn sketch_of(values: impl IntoIterator<Item = f64>) -> DdSketch {
        let mut sketch = DdSketch::new(0.01);
        for x in values {
            sketch.observe(x);
        }
        sketch
    }

    /// The exact two-sample KS distance of two sample sets.
    fn exact_distance(baseline: &[f64], candidate: &[f64]) -> f64 {
        let mut lo = baseline.to_vec();
        let mut hi = candidate.to_vec();
        lo.sort_by(f64::total_cmp);
        hi.sort_by(f64::total_cmp);
        let (mut seen_lo, mut seen_hi, mut distance) = (0usize, 0usize, 0f64);
        #[allow(clippy::cast_precision_loss)]
        let (len_lo, len_hi) = (lo.len() as f64, hi.len() as f64);
        while seen_lo < lo.len() && seen_hi < hi.len() {
            let next = lo[seen_lo].min(hi[seen_hi]);
            while seen_lo < lo.len() && lo[seen_lo] <= next {
                seen_lo += 1;
            }
            while seen_hi < hi.len() && hi[seen_hi] <= next {
                seen_hi += 1;
            }
            #[allow(clippy::cast_precision_loss)]
            let gap = (seen_lo as f64 / len_lo - seen_hi as f64 / len_hi).abs();
            distance = distance.max(gap);
        }
        distance
    }

    #[test]
    fn an_empty_sketch_has_no_drift() {
        let empty = DdSketch::new(0.01);
        let full = sketch_of([1.0, 2.0]);
        assert_eq!(compare(&empty, &full), Ok(None));
        assert_eq!(compare(&full, &empty), Ok(None));
        assert_eq!(compare(&empty, &empty), Ok(None));
    }

    #[test]
    fn sketches_of_other_accuracies_do_not_compare() {
        let a = sketch_of([1.0]);
        let mut b = DdSketch::new(0.02);
        b.observe(1.0);
        assert_eq!(
            compare(&a, &b),
            Err(IncompatibleSketch {
                ours: 0.01,
                theirs: 0.02
            })
        );
    }

    #[test]
    fn identical_streams_have_zero_distance() {
        let mut rng = Uniform(7);
        let values: Vec<f64> = (0..5_000).map(|_| rng.latency(0.05)).collect();
        let a = sketch_of(values.iter().copied());
        let b = sketch_of(values.iter().copied());
        let drift = compare(&a, &b).unwrap().unwrap();
        assert_eq!(drift.distance(), 0.0);
        assert!(!drift.is_significant(0.01));
        assert_eq!(drift.baseline_count(), 5_000);
        assert_eq!(drift.candidate_count(), 5_000);
    }

    #[test]
    fn disjoint_streams_have_distance_one() {
        let low = sketch_of((1..=100).map(f64::from));
        let high = sketch_of((1_000..=1_100).map(f64::from));
        let drift = compare(&low, &high).unwrap().unwrap();
        assert_eq!(drift.distance(), 1.0);
        assert!(drift.is_significant(1e-6));
        // Symmetric.
        assert_eq!(compare(&high, &low).unwrap().unwrap().distance(), 1.0);
    }

    #[test]
    fn zeros_count_as_the_lowest_values() {
        let zeros = sketch_of([0.0; 50]);
        let ones = sketch_of([1.0; 50]);
        assert_eq!(compare(&zeros, &ones).unwrap().unwrap().distance(), 1.0);
        let half = sketch_of([0.0, 0.0, 1.0, 1.0]);
        assert_eq!(compare(&half, &ones).unwrap().unwrap().distance(), 0.5);
    }

    #[test]
    fn two_draws_of_one_distribution_are_not_significant() {
        // A 1 % test over 40 seeds: the asymptotic bound is conservative for
        // equal sample sizes, and bucketing only shrinks the distance.
        let mut alarms = 0;
        for seed in 0..40 {
            let mut rng = Uniform(seed);
            let a = sketch_of((0..2_000).map(|_| rng.latency(0.05)));
            let b = sketch_of((0..3_000).map(|_| rng.latency(0.05)));
            if compare(&a, &b).unwrap().unwrap().is_significant(0.01) {
                alarms += 1;
            }
        }
        assert!(alarms <= 2, "{alarms} false alarms in 40 at 1 %");
    }

    #[test]
    fn a_slower_median_with_the_same_p99_is_caught() {
        // Baseline: latencies spread evenly over 10..1000 ms. Candidate: the
        // fast half got slower (10..500 → 250..500), the slow half untouched.
        // p99 is the same; the shape is not.
        let mut rng = Uniform(11);
        let baseline: Vec<f64> = (0..4_000)
            .map(|_| 990.0f64.mul_add(rng.next(), 10.0))
            .collect();
        let candidate: Vec<f64> = baseline
            .iter()
            .map(|&x| {
                if x < 500.0 {
                    250.0 + (x - 10.0) * 250.0 / 490.0
                } else {
                    x
                }
            })
            .collect();
        let a = sketch_of(baseline.iter().copied());
        let b = sketch_of(candidate.iter().copied());
        let p99 = |s: &DdSketch| s.quantile(0.99).unwrap();
        assert_eq!(p99(&a), p99(&b));

        let drift = compare(&a, &b).unwrap().unwrap();
        assert!(drift.distance() > 0.2, "distance {}", drift.distance());
        assert!(drift.is_significant(0.001));
    }

    #[test]
    fn the_sketched_distance_never_exceeds_the_exact_one() {
        for seed in 0..25 {
            let mut rng = Uniform(seed);
            let shift = rng.next().mul_add(0.2, 1.0);
            let a: Vec<f64> = (0..1_000).map(|_| rng.latency(0.05)).collect();
            let b: Vec<f64> = (0..1_500).map(|_| rng.latency(0.05) * shift).collect();
            let sketched = compare(&sketch_of(a.iter().copied()), &sketch_of(b.iter().copied()))
                .unwrap()
                .unwrap()
                .distance();
            let exact = exact_distance(&a, &b);
            assert!(
                sketched <= exact + 1e-12,
                "seed {seed}: sketched {sketched} > exact {exact}"
            );
            // And it stays close: each sample moves by at most one bucket.
            assert!(
                exact - sketched < 0.05,
                "seed {seed}: {sketched} vs {exact}"
            );
        }
    }

    #[test]
    fn folded_sketches_compare_on_a_shared_floor() {
        // Cap 1 folds everything into the top bucket: 99 ones plus a 2 in one
        // sketch, 99 ones plus a 3 in the other. Their exact distance is 0.01;
        // comparing each sketch's own folded bucket would read 1.0.
        let folded = |last: f64| {
            let mut sketch = DdSketch::new(0.01).with_max_buckets(1);
            for _ in 0..99 {
                sketch.observe(1.0);
            }
            sketch.observe(last);
            sketch
        };
        let (a, b) = (folded(2.0), folded(3.0));
        assert!(a.is_collapsed() && b.is_collapsed());
        let drift = compare(&a, &b).unwrap().unwrap();
        assert!(drift.distance() <= 0.01 + 1e-12, "{}", drift.distance());
        assert!(!drift.is_significant(0.01));
        assert_eq!(compare(&b, &a), Ok(Some(drift)));
    }

    #[test]
    fn a_fold_merged_under_lower_buckets_keeps_its_floor() {
        // A cap-1 sketch folds 99 ones and a 2 into one bucket; merging it into
        // a full-cap sketch holding 0.5 puts a lower bucket beside the folded
        // one. Against an exact sketch of the same 101 values the distance is
        // zero; reading the gap at the 0.5 bucket would say 0.98.
        let mut folded = DdSketch::new(0.01).with_max_buckets(1);
        for _ in 0..99 {
            folded.observe(1.0);
        }
        folded.observe(2.0);
        let mut merged = sketch_of([0.5]);
        merged.merge(&folded).unwrap();
        let exact = sketch_of(
            std::iter::once(0.5)
                .chain(std::iter::repeat_n(1.0, 99))
                .chain(std::iter::once(2.0)),
        );
        let drift = compare(&merged, &exact).unwrap().unwrap();
        assert!(drift.distance() <= 1e-12, "{}", drift.distance());
        assert!(!drift.is_significant(0.01));
        assert_eq!(compare(&exact, &merged), Ok(Some(drift)));
    }

    #[test]
    fn one_folded_sketch_never_exceeds_the_exact_distance() {
        for seed in 0..25 {
            let mut rng = Uniform(seed);
            let a: Vec<f64> = (0..1_000).map(|_| rng.latency(0.05)).collect();
            let b: Vec<f64> = (0..1_000).map(|_| rng.latency(0.06)).collect();
            let mut capped = DdSketch::new(0.01).with_max_buckets(40);
            for &x in &a {
                capped.observe(x);
            }
            assert!(capped.is_collapsed());
            let full = sketch_of(b.iter().copied());
            let exact = exact_distance(&a, &b);
            for drift in [compare(&capped, &full), compare(&full, &capped)] {
                let sketched = drift.unwrap().unwrap().distance();
                assert!(
                    sketched <= exact + 1e-12,
                    "seed {seed}: {sketched} > {exact}"
                );
            }
        }
    }

    #[test]
    fn the_critical_distance_shrinks_with_more_samples() {
        let small = Drift {
            distance: 0.0,
            baseline: 100,
            candidate: 100,
        };
        let large = Drift {
            distance: 0.0,
            baseline: 10_000,
            candidate: 10_000,
        };
        assert!(large.critical_distance(0.05) < small.critical_distance(0.05));
        // The textbook value: c(0.05) = 1.358, times sqrt(2 / 100).
        assert!((small.critical_distance(0.05) - 0.192_1).abs() < 1e-3);
        // A stricter test needs a larger gap; NaN means 0.05.
        assert!(small.critical_distance(0.001) > small.critical_distance(0.05));
        assert_eq!(
            small.critical_distance(f64::NAN),
            small.critical_distance(0.05)
        );
    }

    #[test]
    fn merged_replica_sketches_compare_like_one_stream() {
        let mut rng = Uniform(3);
        let values: Vec<f64> = (0..3_000).map(|_| rng.latency(0.02)).collect();
        let whole = sketch_of(values.iter().copied());
        let mut merged = sketch_of(values[..1_000].iter().copied());
        merged
            .merge(&sketch_of(values[1_000..].iter().copied()))
            .unwrap();
        let other = sketch_of((0..3_000).map(|_| rng.latency(0.03)));
        assert_eq!(compare(&whole, &other), compare(&merged, &other));
    }
}
