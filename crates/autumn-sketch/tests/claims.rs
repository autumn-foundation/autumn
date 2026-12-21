//! Property tests for the promises the module docs make.
//!
//! Each test names the claim it checks, and checks it against an exact answer
//! computed beside the sketch: the true sample at a rank, the true count of a
//! key, the sketch of the whole stream, the exact Kolmogorov-Smirnov distance.
//! The unit tests in each module check fixed examples; these let proptest
//! look for the input that breaks the claim, and shrink it when it finds one.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "ranks and shares of a few hundred samples are exact in f64"
)]

use autumn_sketch::bloom::BloomFilter;
use autumn_sketch::distinct::HyperLogLog;
use autumn_sketch::drift;
use autumn_sketch::frequency::CountMinSketch;
use autumn_sketch::heavy_hitters::SpaceSaving;
use autumn_sketch::minhash::MinHash;
use autumn_sketch::quantiles::DdSketch;
use autumn_sketch::reservoir::Reservoir;
use proptest::prelude::*;
use std::collections::{HashMap, HashSet};

/// A value a latency or size stream can hold: zeros, small integers, wide
/// magnitudes and any non-negative finite `f64`.
fn value() -> impl Strategy<Value = f64> {
    prop_oneof![
        Just(0.0),
        1e-9_f64..1e9,
        (1_u32..2_000).prop_map(f64::from),
        any::<f64>().prop_filter("non-negative and finite", |v| v.is_finite() && *v >= 0.0),
    ]
}

fn sketch_of(values: &[f64], alpha: f64, cap: usize) -> DdSketch {
    let mut sketch = DdSketch::new(alpha).with_max_buckets(cap);
    for &value in values {
        sketch.observe(value);
    }
    sketch
}

fn sorted(values: &[f64]) -> Vec<f64> {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted
}

/// The largest gap between the empirical CDFs of two sorted samples.
fn exact_ks(a: &[f64], b: &[f64]) -> f64 {
    a.iter()
        .chain(b)
        .map(|&point| {
            let fa = a.partition_point(|x| *x <= point) as f64 / a.len() as f64;
            let fb = b.partition_point(|x| *x <= point) as f64 / b.len() as f64;
            (fa - fb).abs()
        })
        .fold(0.0, f64::max)
}

proptest! {
    /// quantiles: "Every quantile is within `α` of the true sample at its
    /// rank", rank `floor(q * (n - 1))`, while the sketch has not folded.
    /// The bound is checked with a 1e-9 relative slack for float rounding at
    /// a bucket edge.
    #[test]
    fn every_quantile_is_within_alpha_of_the_sample_at_its_rank(
        values in prop::collection::vec(value(), 1..200),
        alpha in 0.0001_f64..0.5,
        q in 0.0_f64..=1.0,
    ) {
        let sketch = sketch_of(&values, alpha, usize::MAX);
        prop_assume!(!sketch.is_collapsed());
        let alpha = sketch.relative_accuracy();
        let sorted = sorted(&values);
        let truth = sorted[(q * (sorted.len() - 1) as f64).floor() as usize];
        let got = sketch.quantile(q).unwrap();
        prop_assert!(
            (got - truth).abs() <= alpha * truth * (1.0 + 1e-9),
            "q={q} got={got} truth={truth} alpha={alpha}"
        );
    }

    /// quantiles: "`q = 0` and `q = 1` return the exact minimum and maximum",
    /// folded or not.
    #[test]
    fn the_end_quantiles_are_the_exact_min_and_max(
        values in prop::collection::vec(value(), 1..200),
        cap in 1_usize..8,
    ) {
        let sketch = sketch_of(&values, 0.01, cap);
        let sorted = sorted(&values);
        prop_assert_eq!(sketch.quantile(0.0), sorted.first().copied());
        prop_assert_eq!(sketch.quantile(1.0), sorted.last().copied());
    }

    /// quantiles: a higher `q` never reads a lower value, folded or not.
    #[test]
    fn quantiles_never_decrease_with_q(
        values in prop::collection::vec(value(), 1..200),
        q1 in 0.0_f64..=1.0,
        q2 in 0.0_f64..=1.0,
        cap in 1_usize..8,
    ) {
        let sketch = sketch_of(&values, 0.01, cap);
        let (low, high) = if q1 <= q2 { (q1, q2) } else { (q2, q1) };
        prop_assert!(sketch.quantile(low).unwrap() <= sketch.quantile(high).unwrap());
    }

    /// quantiles: "Sketches merge exactly ... the sum equals the sketch of
    /// both streams", including two sketches folded under the same cap.
    #[test]
    fn merging_two_quantile_sketches_equals_sketching_both_streams(
        a in prop::collection::vec(value(), 0..100),
        b in prop::collection::vec(value(), 0..100),
        cap in prop_oneof![Just(2_048_usize), 1_usize..10],
    ) {
        let mut merged = sketch_of(&a, 0.02, cap);
        merged.merge(&sketch_of(&b, 0.02, cap)).unwrap();
        let both: Vec<f64> = a.iter().chain(&b).copied().collect();
        let whole = sketch_of(&both, 0.02, cap);
        prop_assert_eq!(merged.count(), whole.count());
        prop_assert_eq!(merged.is_collapsed(), whole.is_collapsed());
        for q in [0.0, 0.1, 0.25, 0.5, 0.75, 0.9, 0.99, 1.0] {
            prop_assert_eq!(merged.quantile(q), whole.quantile(q), "q={}", q);
        }
    }

    /// distinct: "Inserting a key twice changes nothing", "merge into the
    /// sketch of the union", and `from_bytes(to_bytes(x))` is `x`.
    #[test]
    fn hyperloglog_merges_to_the_union_and_round_trips(
        a in prop::collection::vec(any::<u32>(), 0..300),
        b in prop::collection::vec(any::<u32>(), 0..300),
        precision in 0_u8..30,
    ) {
        let mut left = HyperLogLog::new(precision);
        let mut right = HyperLogLog::new(precision);
        let mut union = HyperLogLog::new(precision);
        for key in &a {
            left.insert(key);
            union.insert(key);
        }
        for key in &b {
            right.insert(key);
            union.insert(key);
        }
        left.merge(&right).unwrap();
        prop_assert_eq!(left.to_bytes(), union.to_bytes());

        let restored = HyperLogLog::from_bytes(&union.to_bytes()).unwrap();
        prop_assert_eq!(restored.to_bytes(), union.to_bytes());

        let before = union.to_bytes();
        for key in &a {
            union.insert(key);
        }
        prop_assert_eq!(union.to_bytes(), before);
    }

    /// frequency: "Never an undercount", "merge into the sketch of both
    /// streams, exactly", and the bytes round-trip.
    #[test]
    fn count_min_never_undercounts_and_merges_exactly(
        items in prop::collection::vec((0_u8..40, 0_u64..1_000), 0..300),
        epsilon in 0.0_f64..0.6,
        delta in 0.0_f64..0.6,
    ) {
        let mut whole = CountMinSketch::new(epsilon, delta);
        let mut even = CountMinSketch::new(epsilon, delta);
        let mut odd = CountMinSketch::new(epsilon, delta);
        let mut truth: HashMap<u8, u64> = HashMap::new();
        for (i, (key, weight)) in items.iter().enumerate() {
            whole.add(key, *weight);
            *truth.entry(*key).or_default() += weight;
            if i % 2 == 0 {
                even.add(key, *weight);
            } else {
                odd.add(key, *weight);
            }
        }
        for (key, count) in &truth {
            prop_assert!(whole.estimate(key) >= *count, "key {} undercounted", key);
        }
        even.merge(&odd).unwrap();
        prop_assert_eq!(even.to_bytes(), whole.to_bytes());
        let restored = CountMinSketch::from_bytes(&whole.to_bytes()).unwrap();
        prop_assert_eq!(restored.to_bytes(), whole.to_bytes());
    }

    /// heavy_hitters: "`count` is never below the key's true total",
    /// "`count - error` is never above it", "every key whose true total is
    /// above `total / capacity` is in it", and `frequent` has "No key in the
    /// answer [that] is a false positive".
    #[test]
    fn space_saving_keeps_its_bounds(
        items in prop::collection::vec((0_u8..30, 1_u64..50), 0..300),
        capacity in 0_usize..12,
    ) {
        let mut table = SpaceSaving::new(capacity);
        let mut truth: HashMap<u8, u64> = HashMap::new();
        for (key, weight) in &items {
            table.observe_n(*key, *weight);
            *truth.entry(*key).or_default() += weight;
        }
        let total: u64 = truth.values().sum();
        prop_assert_eq!(table.total(), total);
        let capacity = table.capacity() as u64;
        for (key, count) in &truth {
            match table.estimate(key) {
                Some(hitter) => {
                    prop_assert!(hitter.count >= *count);
                    prop_assert!(hitter.guaranteed() <= *count);
                }
                None => prop_assert!(*count <= total / capacity, "key {} missing", key),
            }
        }
        for share_ppm in [0_u32, 1, 10_000, 100_000, 500_000, 1_000_000] {
            for hitter in table.frequent(share_ppm) {
                let count = u128::from(truth[&hitter.key]);
                prop_assert!(
                    count * 1_000_000 >= u128::from(share_ppm) * u128::from(total),
                    "key {} reported over {} ppm", hitter.key, share_ppm
                );
            }
        }
    }

    /// heavy_hitters: per-replica tables "merge", also once rebuilt with
    /// `from_hitters` on another process, and the merged table keeps
    /// every promise a single table makes for the streams together: `count`
    /// is never below the true total, `count - error` never above it, a key
    /// over `total / capacity` is never missing, and observing more after the
    /// merge keeps all three.
    #[test]
    fn merged_space_saving_tables_keep_their_bounds(
        replicas in prop::collection::vec(
            prop::collection::vec((0_u8..30, 1_u64..50), 0..200),
            1..4,
        ),
        after in prop::collection::vec((0_u8..30, 1_u64..50), 0..100),
        capacity in 1_usize..12,
        ship in any::<bool>(),
    ) {
        let mut truth: HashMap<u8, u64> = HashMap::new();
        let mut tables = replicas.iter().map(|stream| {
            let mut table = SpaceSaving::new(capacity);
            for (key, weight) in stream {
                table.observe_n(*key, *weight);
                *truth.entry(*key).or_default() += weight;
            }
            table
        });
        let mut fleet = tables.next().unwrap();
        for table in tables {
            // A replica's table reaches the collector as its hitters and total.
            let table = if ship {
                SpaceSaving::from_hitters(capacity, table.total(), table.top(capacity)).unwrap()
            } else {
                table
            };
            fleet.merge(&table).unwrap();
        }
        for (key, weight) in &after {
            fleet.observe_n(*key, *weight);
            *truth.entry(*key).or_default() += weight;
        }
        let total: u64 = truth.values().sum();
        prop_assert_eq!(fleet.total(), total);
        prop_assert!(fleet.top(usize::MAX).len() <= capacity);
        let full = fleet.top(usize::MAX).len() == capacity;
        let floor = fleet.top(usize::MAX).last().map_or(0, |hitter| hitter.count);
        for (key, count) in &truth {
            if let Some(hitter) = fleet.estimate(key) {
                prop_assert!(hitter.count >= *count, "key {} undercounted", key);
                prop_assert!(hitter.guaranteed() <= *count, "key {} overpromised", key);
            } else {
                prop_assert!(*count <= total / capacity as u64, "key {} missing", key);
                prop_assert!(full && *count <= floor, "key {} above the floor", key);
            }
        }
        for share_ppm in [0_u32, 1, 10_000, 100_000, 500_000, 1_000_000] {
            for hitter in fleet.frequent(share_ppm) {
                let count = u128::from(truth[&hitter.key]);
                prop_assert!(
                    count * 1_000_000 >= u128::from(share_ppm) * u128::from(total),
                    "key {} reported over {} ppm", hitter.key, share_ppm
                );
            }
        }
    }

    /// bloom: "No false negatives", "merge into the filter of the union",
    /// and a filter read back from its bytes still holds every key.
    #[test]
    fn bloom_filter_has_no_false_negatives_and_merges_to_the_union(
        keys in prop::collection::vec(any::<u64>(), 0..300),
        expected in 0_usize..500,
        rate in 0.0_f64..0.7,
    ) {
        let mut whole = BloomFilter::new(expected, rate);
        let mut even = BloomFilter::new(expected, rate);
        let mut odd = BloomFilter::new(expected, rate);
        for (i, key) in keys.iter().enumerate() {
            whole.insert(key);
            if i % 2 == 0 {
                even.insert(key);
            } else {
                odd.insert(key);
            }
        }
        let restored = BloomFilter::from_bytes(&whole.to_bytes()).unwrap();
        for key in &keys {
            prop_assert!(whole.contains(key));
            prop_assert!(restored.contains(key));
        }
        even.merge(&odd).unwrap();
        prop_assert_eq!(even.to_bytes(), whole.to_bytes());
    }

    /// minhash: "Order and repeats do not change a sketch", `jaccard` is in
    /// `0..=1`, symmetric and 1 for a set against itself, and "merge into
    /// the sketch of the union, exactly".
    #[test]
    fn minhash_ignores_order_and_merges_to_the_union(
        a in prop::collection::vec(any::<u16>(), 0..200),
        b in prop::collection::vec(any::<u16>(), 0..200),
        slots in 0_usize..300,
    ) {
        let mut left = MinHash::new(slots);
        let mut right = MinHash::new(slots);
        let mut union = MinHash::new(slots);
        let mut reversed = MinHash::new(slots);
        for key in &a {
            left.insert(key);
            union.insert(key);
        }
        for key in &b {
            right.insert(key);
            union.insert(key);
        }
        for key in a.iter().rev() {
            reversed.insert(key);
            reversed.insert(key);
        }
        prop_assert_eq!(reversed.to_bytes(), left.to_bytes());

        let similarity = left.jaccard(&right).unwrap();
        prop_assert!((0.0..=1.0).contains(&similarity));
        prop_assert_eq!(similarity.to_bits(), right.jaccard(&left).unwrap().to_bits());
        prop_assert_eq!(left.jaccard(&left).unwrap().to_bits(), 1.0_f64.to_bits());

        left.merge(&right).unwrap();
        prop_assert_eq!(left.to_bytes(), union.to_bytes());
        prop_assert_eq!(MinHash::from_bytes(&union.to_bytes()).unwrap().to_bytes(), union.to_bytes());
    }

    /// reservoir: it holds `min(seen, capacity)` items, every one of them
    /// offered, and a merge counts what both sides saw.
    #[test]
    fn reservoir_holds_offered_items_and_merges_what_both_saw(
        a in prop::collection::vec(any::<u32>(), 0..100),
        b in prop::collection::vec(any::<u32>(), 0..100),
        capacity in 0_usize..20,
        seed in any::<u64>(),
    ) {
        let mut left = Reservoir::with_seed(capacity, seed);
        let mut right = Reservoir::with_seed(capacity, seed ^ 1);
        for &item in &a {
            left.offer(item);
        }
        for &item in &b {
            right.offer(item);
        }
        prop_assert_eq!(left.len(), a.len().min(left.capacity()));
        left.merge(&right).unwrap();
        prop_assert_eq!(left.seen(), (a.len() + b.len()) as u64);
        prop_assert_eq!(left.len(), (a.len() + b.len()).min(left.capacity()));
        let offered: HashSet<u32> = a.iter().chain(&b).copied().collect();
        for item in left.as_slice() {
            prop_assert!(offered.contains(item));
        }
    }

    /// reservoir: a share's interval holds its estimate (to the item), stays inside what
    /// the sample proves, is exact for a reservoir with room, and a sample
    /// rebuilt with `from_sample` reports the same share.
    #[test]
    fn reservoir_share_interval_stays_inside_what_the_sample_proves(
        items in prop::collection::vec(any::<u8>(), 0..300),
        capacity in 0_usize..40,
        threshold in any::<u8>(),
        confidence in prop_oneof![Just(0.95_f64), 0.0_f64..1.0],
        seed in any::<u64>(),
    ) {
        let mut reservoir = Reservoir::with_seed(capacity, seed);
        for &item in &items {
            reservoir.offer(item);
        }
        let share = reservoir.share(|&item| item < threshold);
        let (low, high) = share.interval(confidence);
        let fraction = share.fraction();
        // The bounds are whole stream counts, so the estimate may sit up to
        // one item outside them.
        let step = 1.0 / share.seen().max(1) as f64 + 1e-12;
        prop_assert!(low <= high, "({low}, {high})");
        prop_assert!(low <= fraction + step && fraction <= high + step, "{fraction} outside ({low}, {high})");
        if share.seen() > 0 {
            let seen = share.seen() as f64;
            prop_assert!(low >= share.matched() as f64 / seen - 1e-12);
            prop_assert!(high <= 1.0 - (share.sampled() - share.matched()) as f64 / seen + 1e-12);
        }
        if share.is_exact() && share.seen() > 0 {
            let truth = items.iter().filter(|&&item| item < threshold).count() as f64
                / items.len() as f64;
            prop_assert!((low - truth).abs() < 1e-12 && (high - truth).abs() < 1e-12);
        }
        let rebuilt = Reservoir::from_sample(
            reservoir.capacity(),
            reservoir.seen(),
            reservoir.as_slice().to_vec(),
        )
        .unwrap();
        prop_assert_eq!(rebuilt.share(|&item| item < threshold), share);
    }

    /// drift: "The measured distance is therefore never larger than the
    /// exact one", folded or not, and it is a distance: in `0..=1`,
    /// symmetric, and 0 from a sketch to itself.
    #[test]
    fn drift_never_exceeds_the_exact_ks_distance(
        a in prop::collection::vec(value(), 1..150),
        b in prop::collection::vec(value(), 1..150),
        cap in prop_oneof![Just(2_048_usize), 1_usize..6],
    ) {
        let left = sketch_of(&a, 0.01, cap);
        let right = sketch_of(&b, 0.01, cap);
        let forward = drift::compare(&left, &right).unwrap().unwrap().distance();
        let backward = drift::compare(&right, &left).unwrap().unwrap().distance();
        prop_assert!((0.0..=1.0).contains(&forward));
        prop_assert!((forward - backward).abs() < 1e-12, "{forward} vs {backward}");
        let to_itself = drift::compare(&left, &left).unwrap().unwrap().distance();
        prop_assert!(to_itself.abs() < f64::EPSILON);
        let exact = exact_ks(&sorted(&a), &sorted(&b));
        prop_assert!(forward <= exact + 1e-12, "sketch {forward} > exact {exact}");
    }
}
