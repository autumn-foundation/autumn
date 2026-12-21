//! Bounded-memory samples: a fair handful of a stream too long to keep.
//!
//! "Show me some of the requests that hit this endpoint today", "keep a few
//! example payloads that failed validation", "which tenants are in this
//! cohort, roughly?" Counting answers *how many*; a sample answers *which
//! ones look like what*. Keeping every item grows with the traffic. Keeping
//! the first `k`, or the last `k`, is biased toward the start or the end of
//! the window. [`Reservoir`] keeps `k` items, and every item the stream
//! offered had the same `k / n` chance of being one of them, however long
//! the stream ran.
//!
//! It is reservoir sampling (Vitter's Algorithm R, 1985): the first `k`
//! items fill the reservoir, and the `n`th item after that replaces a random
//! slot with probability `k / n`.
//!
//! - Memory is the `k` items and three integers, whatever `n` is.
//! - [`offer`](Reservoir::offer) says whether the item was kept, so a caller
//!   can capture something expensive (a full trace, a request body) only for
//!   the items that made it in.
//! - Two reservoirs of the same capacity [`merge`](Reservoir::merge) into a
//!   uniform sample of both streams together. The merge weighs each side by
//!   how many items it *saw*, not how many it holds, so a quiet replica's
//!   items are not over-represented next to a busy one's. Offering more
//!   items after a merge keeps the sample uniform over everything.
//! - [`share`](Reservoir::share) answers "what share of the stream matched
//!   this?" from the sample, with a [`Share::standard_error`] and a
//!   [`Share::interval`] that account for sampling without replacement. The
//!   interval is exact (hypergeometric), so it keeps its coverage for rare
//!   matches, is a point while the reservoir has room, and never claims
//!   fewer matches than the sample itself shows.
//! - [`Reservoir::from_sample`] rebuilds a reservoir from a stored sample and
//!   its [`seen`](Reservoir::seen) count (after a restart, or from another
//!   process), so a later merge still weighs it by its whole stream.
//! - [`Reservoir::with_seed`] replays a stream to the same sample, for tests
//!   and simulations. [`Reservoir::new`] seeds itself from the standard
//!   library's per-process randomness, so a client cannot predict which of
//!   its requests will be sampled. The generator is not cryptographic.
//!
//! [`Sampler`] is the shared form: a [`Reservoir`] behind a mutex, to put in
//! an `Arc` and offer to from every handler.
//!
//! ```rust
//! use autumn_sketch::reservoir::Reservoir;
//!
//! let mut slow_requests = Reservoir::with_seed(3, 42);
//! for path in ["/a", "/b", "/c", "/d", "/e", "/f"] {
//!     slow_requests.offer(path);
//! }
//! assert_eq!(slow_requests.len(), 3);
//! assert_eq!(slow_requests.seen(), 6);
//!
//! // 10,000 requests, 2,000 of them from bots: what share are bots?
//! let mut requests = Reservoir::with_seed(500, 7);
//! for id in 0..10_000_u32 {
//!     requests.offer(id % 5 == 0);
//! }
//! let bots = requests.share(|&is_bot| is_bot);
//! let (low, high) = bots.interval(0.95);
//! assert!(low < 0.2 && 0.2 < high);
//! assert!(high - low < 0.08);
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

use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::BuildHasher;
use std::sync::{Mutex, PoisonError};

/// Two reservoirs of different capacities cannot be merged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapacityMismatch {
    /// The capacity of the reservoir merged into.
    pub expected: usize,
    /// The capacity of the reservoir offered.
    pub found: usize,
}

impl fmt::Display for CapacityMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "cannot merge a capacity-{} reservoir into a capacity-{} reservoir",
            self.found, self.expected
        )
    }
}

impl std::error::Error for CapacityMismatch {}

/// A stored sample and count that no reservoir could hold. See
/// [`Reservoir::from_sample`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidSample {
    /// More items than the capacity.
    TooMany {
        /// The capacity asked for.
        capacity: usize,
        /// The number of items given.
        found: usize,
    },
    /// A `seen` count below the number of items.
    SeenBelowHeld {
        /// The `seen` count given.
        seen: u64,
        /// The number of items given.
        held: usize,
    },
    /// A reservoir with room that dropped items: until it fills, a
    /// reservoir keeps every item it is offered, so `seen` equals the
    /// number held.
    DroppedWithRoom {
        /// The `seen` count given.
        seen: u64,
        /// The number of items given.
        held: usize,
    },
}

impl fmt::Display for InvalidSample {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooMany { capacity, found } => {
                write!(
                    f,
                    "{found} items do not fit a capacity-{capacity} reservoir"
                )
            }
            Self::SeenBelowHeld { seen, held } => {
                write!(
                    f,
                    "a reservoir holding {held} items saw at least {held}, not {seen}"
                )
            }
            Self::DroppedWithRoom { seen, held } => write!(
                f,
                "a reservoir with room keeps every item, so {held} items mean {held} seen, not {seen}"
            ),
        }
    }
}

impl std::error::Error for InvalidSample {}

/// How much of a stream matched a test, estimated from a [`Reservoir`]'s
/// sample. See [`Reservoir::share`].
///
/// The sample is a uniform draw of [`sampled`](Self::sampled) items, without
/// replacement, from the [`seen`](Self::seen) items of the stream. The
/// estimate is unbiased, and its error shrinks both as the sample grows and
/// as the sample covers more of the stream: a reservoir that never filled
/// holds the whole stream, and its share is exact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Share {
    matched: usize,
    sampled: usize,
    seen: u64,
}

impl Share {
    /// How many sampled items matched.
    #[must_use]
    pub const fn matched(&self) -> usize {
        self.matched
    }

    /// How many items the sample held.
    #[must_use]
    pub const fn sampled(&self) -> usize {
        self.sampled
    }

    /// How many items the stream offered.
    #[must_use]
    pub const fn seen(&self) -> u64 {
        self.seen
    }

    /// Whether the sample is the whole stream, so the share is exact.
    #[must_use]
    pub fn is_exact(&self) -> bool {
        u64::try_from(self.sampled).is_ok_and(|sampled| sampled == self.seen)
    }

    /// The estimated share of the stream that matched, `matched / sampled`:
    /// 0.0 when nothing was sampled.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn fraction(&self) -> f64 {
        if self.sampled == 0 {
            return 0.0;
        }
        self.matched as f64 / self.sampled as f64
    }

    /// The estimated number of matching items in the stream:
    /// [`fraction`](Self::fraction) times [`seen`](Self::seen).
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn estimated_count(&self) -> f64 {
        self.fraction() * self.seen as f64
    }

    /// The standard error of [`fraction`](Self::fraction):
    /// `sqrt(p (1 - p) / n · (N - n) / (N - 1))` for a sample of `n` of `N`
    /// items, which is 0 when the sample is the whole stream. With nothing
    /// sampled it is 0.5, the largest a share's spread can be.
    #[must_use]
    pub fn standard_error(&self) -> f64 {
        if self.sampled == 0 {
            return 0.5;
        }
        let p = self.fraction();
        (p * (1.0 - p) * self.correction()).sqrt()
    }

    /// A confidence interval for the share of the stream that matched, at
    /// `confidence` (0.95 for 95 %).
    ///
    /// It is exact, not an approximation: the sample is a draw without
    /// replacement, so the number of matches in it follows a hypergeometric
    /// distribution, and the interval holds every stream count of matches
    /// that is not ruled out at `(1 - confidence) / 2` in either tail (the
    /// finite-population form of the Clopper-Pearson interval). It covers the
    /// true share at least `confidence` of the time, for rare matches too,
    /// and it never leaves what the sample proves: at least `matched` of the
    /// stream matched and at least `sampled - matched` did not. A sample of
    /// the whole stream gives the exact share at both ends. A `confidence`
    /// outside `0..1`, or NaN, gives that proven range alone.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn interval(&self, confidence: f64) -> (f64, f64) {
        if self.seen == 0 {
            return (0.0, 1.0);
        }
        let population = self.seen;
        let sampled = u64::try_from(self.sampled).unwrap_or(u64::MAX);
        let matched = u64::try_from(self.matched).unwrap_or(u64::MAX);
        let floor = matched;
        let ceiling = population.saturating_sub(sampled.saturating_sub(matched));
        let (mut low, mut high) = (floor, ceiling.max(floor));
        // NaN fails both comparisons.
        if sampled > 0 && confidence > 0.0 && confidence < 1.0 {
            let tail = (1.0 - confidence) / 2.0;
            // Fewer matches in the sample get likelier as the stream holds
            // fewer, so each bound is a binary search over the stream count.
            high = last_where(low, high, |count| {
                at_most(population, count, sampled, matched) > tail
            });
            low = first_where(low, high, |count| {
                at_most(
                    population,
                    population.saturating_sub(count),
                    sampled,
                    sampled.saturating_sub(matched),
                ) > tail
            });
        }
        let population = population as f64;
        (low as f64 / population, high as f64 / population)
    }

    /// `(N - n) / (n (N - 1))`: the variance of a sample share per unit of
    /// `p (1 - p)`, for `n` items drawn without replacement from `N`.
    #[allow(clippy::cast_precision_loss)]
    fn correction(&self) -> f64 {
        let n = self.sampled as f64;
        let population = self.seen as f64;
        if population <= n || n == 0.0 {
            return 0.0;
        }
        (population - n) / (n * (population - 1.0))
    }
}

/// The largest value in `low..=high` where `keep` holds, for a `keep` that
/// holds at `low` and, once false, stays false.
fn last_where(mut low: u64, mut high: u64, keep: impl Fn(u64) -> bool) -> u64 {
    while low < high {
        let mid = low.saturating_add(high.saturating_sub(low).saturating_add(1).wrapping_shr(1));
        if keep(mid) {
            low = mid;
        } else {
            high = mid.saturating_sub(1);
        }
    }
    low
}

/// The smallest value in `low..=high` where `keep` holds, for a `keep` that
/// holds at `high` and, once true, stays true.
fn first_where(mut low: u64, mut high: u64, keep: impl Fn(u64) -> bool) -> u64 {
    while low < high {
        let mid = low.saturating_add(high.saturating_sub(low).wrapping_shr(1));
        if keep(mid) {
            high = mid;
        } else {
            low = mid.saturating_add(1);
        }
    }
    low
}

/// `P(X <= k)` for `X` the matches in `n` items drawn without replacement
/// from `population` items of which `marked` match (hypergeometric).
#[allow(clippy::cast_precision_loss)]
fn at_most(population: u64, marked: u64, n: u64, k: u64) -> f64 {
    let n = n.min(population);
    let marked = marked.min(population);
    let lowest = n.saturating_sub(population.saturating_sub(marked));
    let highest = n.min(marked);
    if k < lowest {
        return 0.0;
    }
    if k >= highest {
        return 1.0;
    }
    // Sum the shorter side, term by term from its first: each term is the
    // last times `P(x + 1) / P(x)`, kept in logs so none underflows.
    let below = k.saturating_sub(lowest) <= highest.saturating_sub(k);
    let (first, last) = if below {
        (lowest, k)
    } else {
        (k.saturating_add(1), highest)
    };
    let mut log_term = ln_pmf(population, marked, n, first);
    // `N - M` is taken in integers: as floats, two huge counts would cancel.
    let (rest, m, n) = (
        population.saturating_sub(marked) as f64,
        marked as f64,
        n as f64,
    );
    let mut sum = 0.0_f64;
    let mut x = first;
    loop {
        sum += log_term.exp();
        if x >= last {
            break;
        }
        let xf = x as f64;
        log_term += ((m - xf) * (n - xf) / ((xf + 1.0) * (rest - n + xf + 1.0))).ln();
        x = x.saturating_add(1);
    }
    let sum = sum.clamp(0.0, 1.0);
    if below { sum } else { 1.0 - sum }
}

/// `ln P(X = x)` for the hypergeometric `X` of [`at_most`], with `x` in its
/// support.
///
/// `C(M, x) C(N - M, n - x) / C(N, n)` is written as `C(n, x)` times `n`
/// ratios of falling factors, each in `0..=1`, so no two huge logarithms are
/// subtracted: it stays precise for any stream count, in `O(n)`.
#[allow(clippy::cast_precision_loss)]
fn ln_pmf(population: u64, marked: u64, n: u64, x: u64) -> f64 {
    let rest = population.saturating_sub(marked);
    let mut sum = 0.0_f64;
    // `C(n, x)`, over the shorter side.
    let short = x.min(n.saturating_sub(x));
    for i in 0..short {
        sum += (n.saturating_sub(i) as f64 / i.saturating_add(1) as f64).ln();
    }
    // `M (M - 1) … (M - x + 1) / (N (N - 1) … (N - x + 1))`.
    for i in 0..x {
        sum += (marked.saturating_sub(i) as f64 / population.saturating_sub(i) as f64).ln();
    }
    // `(N - M) … (N - M - (n - x) + 1) / ((N - x) … (N - n + 1))`.
    let below = population.saturating_sub(x);
    for j in 0..n.saturating_sub(x) {
        sum += (rest.saturating_sub(j) as f64 / below.saturating_sub(j) as f64).ln();
    }
    sum
}

/// A fixed-size uniform sample of a stream. See the [module docs](self).
#[derive(Debug, Clone)]
pub struct Reservoir<T> {
    capacity: usize,
    seen: u64,
    items: Vec<T>,
    rng: SplitMix64,
}

impl<T> Reservoir<T> {
    /// An empty reservoir of `capacity` items (at least 1), seeded from the
    /// standard library's per-process randomness.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self::with_seed(capacity, RandomState::new().hash_one(0_u8))
    }

    /// An empty reservoir of `capacity` items (at least 1) whose choices
    /// follow from `seed`: the same stream offered to the same seed keeps
    /// the same sample.
    #[must_use]
    pub fn with_seed(capacity: usize, seed: u64) -> Self {
        let capacity = capacity.max(1);
        Self {
            capacity,
            seen: 0,
            // A large capacity is reserved as it fills, not up front.
            items: Vec::with_capacity(capacity.min(1024)),
            rng: SplitMix64(seed),
        }
    }

    /// A reservoir rebuilt from a sample it held and how many items it had
    /// seen, for example after a restart or from another process's
    /// [`as_slice`](Self::as_slice) and [`seen`](Self::seen). It merges and
    /// takes offers as the original would have, weighed by all it saw.
    /// Seeded like [`new`](Self::new).
    ///
    /// # Errors
    ///
    /// [`InvalidSample`] when no reservoir could have held this: more items
    /// than `capacity` (`0` is taken as `1`), a `seen` below the number of
    /// items, or fewer items than `capacity` with more seen (a reservoir
    /// with room keeps every item).
    pub fn from_sample(capacity: usize, seen: u64, items: Vec<T>) -> Result<Self, InvalidSample> {
        Self::from_sample_with_seed(capacity, seen, items, RandomState::new().hash_one(0_u8))
    }

    /// [`from_sample`](Self::from_sample) with the choices that follow from
    /// `seed`, like [`with_seed`](Self::with_seed).
    ///
    /// # Errors
    ///
    /// [`InvalidSample`], as for [`from_sample`](Self::from_sample).
    // `seen` and `seed` are the names the rest of the type uses.
    #[allow(clippy::similar_names)]
    pub fn from_sample_with_seed(
        capacity: usize,
        seen: u64,
        items: Vec<T>,
        seed: u64,
    ) -> Result<Self, InvalidSample> {
        let capacity = capacity.max(1);
        let held = items.len();
        if held > capacity {
            return Err(InvalidSample::TooMany {
                capacity,
                found: held,
            });
        }
        let held_count = u64::try_from(held).unwrap_or(u64::MAX);
        if seen < held_count {
            return Err(InvalidSample::SeenBelowHeld { seen, held });
        }
        if held < capacity && seen > held_count {
            return Err(InvalidSample::DroppedWithRoom { seen, held });
        }
        Ok(Self {
            capacity,
            seen,
            items,
            rng: SplitMix64(seed),
        })
    }

    /// The most items the reservoir holds.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// How many items have been offered (or merged in) since the reservoir
    /// was made or cleared.
    #[must_use]
    pub const fn seen(&self) -> u64 {
        self.seen
    }

    /// How many items the reservoir holds: `min(seen, capacity)`.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether nothing has been offered.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The sample, in no meaningful order.
    #[must_use]
    pub fn as_slice(&self) -> &[T] {
        &self.items
    }

    /// The sample, in no meaningful order.
    #[must_use]
    pub fn into_vec(self) -> Vec<T> {
        self.items
    }

    /// Offers `item` to the sample. Returns whether it was kept; a kept
    /// item may still be replaced by a later one.
    pub fn offer(&mut self, item: T) -> bool {
        self.seen = self.seen.saturating_add(1);
        if self.items.len() < self.capacity {
            self.items.push(item);
            return true;
        }
        let slot = usize::try_from(self.rng.below(self.seen)).unwrap_or(usize::MAX);
        self.items.get_mut(slot).is_some_and(|kept| {
            *kept = item;
            true
        })
    }

    /// Folds `other` in, so this reservoir is a uniform sample of both
    /// streams together, as if every item had been offered to it.
    ///
    /// Which items survive is a random draw from this reservoir's own
    /// generator. Two reservoirs built [`with_seed`](Self::with_seed) and the
    /// same seed merge the same inputs to the same sample; with other seeds
    /// the sample differs, and each is uniform.
    ///
    /// # Errors
    ///
    /// [`CapacityMismatch`] when the capacities differ; nothing changes.
    pub fn merge(&mut self, other: &Self) -> Result<(), CapacityMismatch>
    where
        T: Clone,
    {
        if self.capacity != other.capacity {
            return Err(CapacityMismatch {
                expected: self.capacity,
                found: other.capacity,
            });
        }
        // A uniform `k`-subset of both streams takes a hypergeometric number
        // of its items from each: draw `k` times without replacement from
        // the two populations, by the items each side saw.
        let take = self
            .capacity
            .min(self.items.len().saturating_add(other.items.len()));
        let (mut left, mut right) = (self.seen, other.seen);
        let (mut from_self, mut from_other) = (0_usize, 0_usize);
        for _ in 0..take {
            if self.rng.below(left.saturating_add(right)) < left {
                from_self = from_self.saturating_add(1);
                left = left.saturating_sub(1);
            } else {
                from_other = from_other.saturating_add(1);
                right = right.saturating_sub(1);
            }
        }
        // Each side's sample is uniform over its own stream, so a uniform
        // subset of that sample is too. The other side is cloned before this
        // sample is touched, so a panicking `clone` leaves it intact.
        let mut theirs = other.items.clone();
        keep_random(&mut theirs, from_other, &mut self.rng);
        keep_random(&mut self.items, from_self, &mut self.rng);
        self.items.append(&mut theirs);
        self.seen = self.seen.saturating_add(other.seen);
        Ok(())
    }

    /// How much of the stream matched `test`, estimated from the sample,
    /// with its standard error and a confidence interval. See [`Share`].
    pub fn share(&self, mut test: impl FnMut(&T) -> bool) -> Share {
        Share {
            matched: self.items.iter().filter(|item| test(item)).count(),
            sampled: self.items.len(),
            seen: self.seen,
        }
    }

    /// Empties the reservoir and resets [`seen`](Self::seen).
    pub fn clear(&mut self) {
        self.items.clear();
        self.seen = 0;
    }
}

/// Keeps a uniformly random `count` of `items` (a partial Fisher–Yates
/// shuffle), dropping the rest.
fn keep_random<T>(items: &mut Vec<T>, count: usize, rng: &mut SplitMix64) {
    let count = count.min(items.len());
    for i in 0..count {
        let remaining = u64::try_from(items.len().saturating_sub(i)).unwrap_or(u64::MAX);
        let offset = usize::try_from(rng.below(remaining)).unwrap_or(0);
        items.swap(i, i.saturating_add(offset));
    }
    items.truncate(count);
}

/// Steele, Lea and Flood's `SplitMix64`: small, fast, and enough for
/// sampling. Not for secrets.
#[derive(Debug, Clone)]
struct SplitMix64(u64);

impl SplitMix64 {
    const fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ z.wrapping_shr(30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ z.wrapping_shr(27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ z.wrapping_shr(31)
    }

    /// A uniform value in `0..bound` (0 when `bound` is 0), by Lemire's
    /// multiply-and-reject, so no value is favoured.
    fn below(&mut self, bound: u64) -> u64 {
        if bound == 0 {
            return 0;
        }
        let threshold = bound.wrapping_neg().checked_rem(bound).unwrap_or(0);
        loop {
            let product = u128::from(self.next()).wrapping_mul(u128::from(bound));
            // The low half decides rejection, the high half is the value.
            #[allow(clippy::cast_possible_truncation)]
            let low = product as u64;
            if low >= threshold {
                #[allow(clippy::cast_possible_truncation)]
                return product.wrapping_shr(64) as u64;
            }
        }
    }
}

/// A [`Reservoir`] to share across handlers and threads: put it in an `Arc`
/// and [`offer`](Self::offer) from anywhere.
///
/// A poisoned lock is recovered: every step of an offer or a merge leaves
/// the items a valid sample of what was seen.
#[derive(Debug)]
pub struct Sampler<T> {
    reservoir: Mutex<Reservoir<T>>,
}

impl<T> Sampler<T> {
    /// An empty shared reservoir. See [`Reservoir::new`].
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self::from_reservoir(Reservoir::new(capacity))
    }

    /// An empty shared reservoir with a fixed seed. See
    /// [`Reservoir::with_seed`].
    #[must_use]
    pub fn with_seed(capacity: usize, seed: u64) -> Self {
        Self::from_reservoir(Reservoir::with_seed(capacity, seed))
    }

    /// A shared reservoir that starts from `reservoir`, for example one
    /// rebuilt with [`Reservoir::from_sample`] after a restart.
    #[must_use]
    pub const fn from_reservoir(reservoir: Reservoir<T>) -> Self {
        Self {
            reservoir: Mutex::new(reservoir),
        }
    }

    /// See [`Reservoir::offer`].
    pub fn offer(&self, item: T) -> bool {
        self.with(|reservoir| reservoir.offer(item))
    }

    /// See [`Reservoir::seen`].
    #[must_use]
    pub fn seen(&self) -> u64 {
        self.with(|reservoir| reservoir.seen())
    }

    /// See [`Reservoir::merge`].
    ///
    /// # Errors
    ///
    /// [`CapacityMismatch`] when the capacities differ.
    pub fn merge(&self, other: &Reservoir<T>) -> Result<(), CapacityMismatch>
    where
        T: Clone,
    {
        self.with(|reservoir| reservoir.merge(other))
    }

    /// See [`Reservoir::share`].
    pub fn share(&self, test: impl FnMut(&T) -> bool) -> Share {
        self.with(|reservoir| reservoir.share(test))
    }

    /// A copy of the current sample.
    #[must_use]
    pub fn snapshot(&self) -> Vec<T>
    where
        T: Clone,
    {
        self.with(|reservoir| reservoir.items.clone())
    }

    /// Hands back the reservoir and starts an empty one of the same
    /// capacity, in one step: no item falls between the two windows.
    #[must_use]
    pub fn take(&self) -> Reservoir<T> {
        self.with(|reservoir| {
            let fresh = Reservoir::with_seed(reservoir.capacity, reservoir.rng.next());
            std::mem::replace(reservoir, fresh)
        })
    }

    fn with<R>(&self, f: impl FnOnce(&mut Reservoir<T>) -> R) -> R {
        let mut reservoir = self
            .reservoir
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        f(&mut reservoir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill(reservoir: &mut Reservoir<u32>, items: std::ops::Range<u32>) {
        for item in items {
            reservoir.offer(item);
        }
    }

    /// How often each of `0..population` lands in the sample, over `trials`
    /// seeded runs of `build`.
    fn inclusion_counts(
        population: u32,
        trials: u64,
        build: impl Fn(u64) -> Reservoir<u32>,
    ) -> Vec<u32> {
        let mut counts = vec![0_u32; population as usize];
        for seed in 0..trials {
            for &item in build(seed).as_slice() {
                counts[item as usize] += 1;
            }
        }
        counts
    }

    fn assert_uniform(counts: &[u32], expected: f64) {
        for (item, &count) in counts.iter().enumerate() {
            let ratio = f64::from(count) / expected;
            assert!(
                (0.85..1.15).contains(&ratio),
                "item {item} sampled {count} times, expected about {expected}"
            );
        }
    }

    #[test]
    fn keeps_everything_until_full() {
        let mut reservoir = Reservoir::with_seed(5, 1);
        for item in 0..3 {
            assert!(reservoir.offer(item));
        }
        assert_eq!(reservoir.as_slice(), &[0, 1, 2]);
        assert_eq!(reservoir.seen(), 3);
        assert_eq!(reservoir.len(), 3);
        assert!(!reservoir.is_empty());
    }

    #[test]
    fn never_holds_more_than_capacity() {
        let mut reservoir = Reservoir::with_seed(4, 7);
        fill(&mut reservoir, 0..10_000);
        assert_eq!(reservoir.len(), 4);
        assert_eq!(reservoir.capacity(), 4);
        assert_eq!(reservoir.seen(), 10_000);
    }

    #[test]
    fn capacity_zero_is_clamped_to_one() {
        let mut reservoir = Reservoir::with_seed(0, 1);
        assert_eq!(reservoir.capacity(), 1);
        fill(&mut reservoir, 0..10);
        assert_eq!(reservoir.len(), 1);
    }

    #[test]
    fn offer_reports_whether_the_item_was_kept() {
        let mut reservoir = Reservoir::with_seed(2, 3);
        let mut kept = 0;
        for item in 0..1_000 {
            if reservoir.offer(item) {
                kept += 1;
                assert!(reservoir.as_slice().contains(&item));
            } else {
                assert!(!reservoir.as_slice().contains(&item));
            }
        }
        // About k (1 + ln(n / k)) items are ever kept: 2 * (1 + ln 500) ~ 14.
        assert!((2..60).contains(&kept), "kept {kept}");
    }

    #[test]
    fn same_seed_same_sample() {
        let run = |seed| {
            let mut reservoir = Reservoir::with_seed(8, seed);
            fill(&mut reservoir, 0..5_000);
            reservoir.into_vec()
        };
        assert_eq!(run(42), run(42));
        assert_ne!(run(42), run(43));
    }

    #[test]
    fn every_item_is_equally_likely() {
        // 10 of 100 items: each lands in the sample 10 % of the time.
        let counts = inclusion_counts(100, 20_000, |seed| {
            let mut reservoir = Reservoir::with_seed(10, seed);
            fill(&mut reservoir, 0..100);
            reservoir
        });
        assert_uniform(&counts, 2_000.0);
    }

    #[test]
    fn merge_of_unequal_streams_stays_uniform() {
        // Replica A saw 90 items, replica B saw 10. Taking half the merged
        // sample from each would sample B's items nine times too often.
        let counts = inclusion_counts(100, 20_000, |seed| {
            let mut a = Reservoir::with_seed(10, seed);
            fill(&mut a, 0..90);
            let mut b = Reservoir::with_seed(10, seed.wrapping_add(1 << 32));
            fill(&mut b, 90..100);
            a.merge(&b).unwrap();
            assert_eq!(a.len(), 10);
            assert_eq!(a.seen(), 100);
            a
        });
        assert_uniform(&counts, 2_000.0);
    }

    #[test]
    fn merge_then_keep_offering_stays_uniform() {
        let counts = inclusion_counts(60, 20_000, |seed| {
            let mut a = Reservoir::with_seed(6, seed);
            fill(&mut a, 0..20);
            let mut b = Reservoir::with_seed(6, !seed);
            fill(&mut b, 20..30);
            a.merge(&b).unwrap();
            fill(&mut a, 30..60);
            a
        });
        assert_uniform(&counts, 2_000.0);
    }

    #[test]
    fn merge_of_small_streams_keeps_both() {
        let mut a = Reservoir::with_seed(10, 1);
        fill(&mut a, 0..3);
        let mut b = Reservoir::with_seed(10, 2);
        fill(&mut b, 3..7);
        a.merge(&b).unwrap();
        let mut merged = a.into_vec();
        merged.sort_unstable();
        assert_eq!(merged, vec![0, 1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn merge_with_empty_changes_nothing() {
        let mut a = Reservoir::with_seed(4, 1);
        fill(&mut a, 0..100);
        let before = a.as_slice().to_vec();
        a.merge(&Reservoir::with_seed(4, 9)).unwrap();
        let mut after = a.as_slice().to_vec();
        let mut expected = before;
        after.sort_unstable();
        expected.sort_unstable();
        assert_eq!(after, expected);
        assert_eq!(a.seen(), 100);
    }

    #[test]
    fn merge_refuses_a_different_capacity() {
        let mut a = Reservoir::<u32>::with_seed(4, 1);
        let b = Reservoir::with_seed(5, 1);
        let err = a.merge(&b).unwrap_err();
        assert_eq!(
            err,
            CapacityMismatch {
                expected: 4,
                found: 5
            }
        );
        assert_eq!(
            err.to_string(),
            "cannot merge a capacity-5 reservoir into a capacity-4 reservoir"
        );
    }

    #[test]
    fn clear_starts_over() {
        let mut reservoir = Reservoir::with_seed(3, 1);
        fill(&mut reservoir, 0..10);
        reservoir.clear();
        assert!(reservoir.is_empty());
        assert_eq!(reservoir.seen(), 0);
        assert!(reservoir.offer(99));
        assert_eq!(reservoir.as_slice(), &[99]);
    }

    #[test]
    fn unseeded_reservoirs_differ() {
        let run = || {
            let mut reservoir = Reservoir::new(8);
            fill(&mut reservoir, 0..10_000);
            reservoir.into_vec()
        };
        assert_ne!(run(), run());
    }

    #[test]
    fn below_is_in_range() {
        let mut rng = SplitMix64(5);
        for bound in [1_u64, 2, 3, 7, 1 << 40, u64::MAX] {
            for _ in 0..200 {
                assert!(rng.below(bound) < bound);
            }
        }
    }

    #[test]
    fn sampler_shares_one_reservoir() {
        let sampler = std::sync::Arc::new(Sampler::with_seed(3, 11));
        std::thread::scope(|scope| {
            for worker in 0..4_u32 {
                let sampler = &sampler;
                scope.spawn(move || {
                    for item in 0..250 {
                        sampler.offer(worker * 1_000 + item);
                    }
                });
            }
        });
        assert_eq!(sampler.seen(), 1_000);
        assert_eq!(sampler.snapshot().len(), 3);
    }

    #[test]
    fn sampler_take_starts_a_fresh_window() {
        let sampler = Sampler::with_seed(2, 1);
        for item in 0..10 {
            sampler.offer(item);
        }
        let window = sampler.take();
        assert_eq!(window.seen(), 10);
        assert_eq!(window.len(), 2);
        assert_eq!(sampler.seen(), 0);
        assert!(sampler.snapshot().is_empty());
        assert!(sampler.offer(7));
        assert_eq!(sampler.snapshot(), vec![7]);

        let mut fleet = Reservoir::with_seed(2, 5);
        fleet.merge(&window).unwrap();
        sampler.merge(&fleet).unwrap();
        assert_eq!(sampler.seen(), 11);
    }

    #[test]
    fn a_rebuilt_reservoir_merges_by_what_it_saw() {
        // Replica A saw 90 items and restarted; it is rebuilt from its stored
        // sample and count. Rebuilt from its items alone, it would count 10
        // seen, and B's 10 items would fill half the merged sample.
        let counts = inclusion_counts(100, 20_000, |seed| {
            let mut a = Reservoir::with_seed(10, seed);
            fill(&mut a, 0..90);
            let (seen, items) = (a.seen(), a.into_vec());
            let mut rebuilt =
                Reservoir::from_sample_with_seed(10, seen, items, seed ^ 0xA5).unwrap();
            let mut b = Reservoir::with_seed(10, seed.wrapping_add(1 << 32));
            fill(&mut b, 90..100);
            rebuilt.merge(&b).unwrap();
            assert_eq!(rebuilt.seen(), 100);
            rebuilt
        });
        assert_uniform(&counts, 2_000.0);
    }

    #[test]
    fn a_rebuilt_reservoir_keeps_offering_uniformly() {
        let counts = inclusion_counts(50, 20_000, |seed| {
            let mut a = Reservoir::with_seed(5, seed);
            fill(&mut a, 0..20);
            let mut rebuilt =
                Reservoir::from_sample_with_seed(5, a.seen(), a.into_vec(), !seed).unwrap();
            fill(&mut rebuilt, 20..50);
            rebuilt
        });
        assert_uniform(&counts, 2_000.0);
    }

    #[test]
    fn from_sample_refuses_what_no_reservoir_holds() {
        assert_eq!(
            Reservoir::from_sample(2, 10, vec![1, 2, 3]).unwrap_err(),
            InvalidSample::TooMany {
                capacity: 2,
                found: 3
            }
        );
        assert_eq!(
            Reservoir::from_sample(0, 5, vec![1, 2]).unwrap_err(),
            InvalidSample::TooMany {
                capacity: 1,
                found: 2
            }
        );
        assert_eq!(
            Reservoir::from_sample(3, 2, vec![1, 2, 3]).unwrap_err(),
            InvalidSample::SeenBelowHeld { seen: 2, held: 3 }
        );
        assert_eq!(
            Reservoir::from_sample(5, 9, vec![1, 2, 3]).unwrap_err(),
            InvalidSample::DroppedWithRoom { seen: 9, held: 3 }
        );
        assert_eq!(
            InvalidSample::TooMany {
                capacity: 2,
                found: 3
            }
            .to_string(),
            "3 items do not fit a capacity-2 reservoir"
        );
        assert_eq!(
            InvalidSample::SeenBelowHeld { seen: 2, held: 3 }.to_string(),
            "a reservoir holding 3 items saw at least 3, not 2"
        );
        assert_eq!(
            InvalidSample::DroppedWithRoom { seen: 9, held: 3 }.to_string(),
            "a reservoir with room keeps every item, so 3 items mean 3 seen, not 9"
        );
    }

    #[test]
    fn from_sample_accepts_what_a_reservoir_holds() {
        let full = Reservoir::from_sample(3, 1_000, vec![7, 8, 9]).unwrap();
        assert_eq!((full.capacity(), full.seen(), full.len()), (3, 1_000, 3));
        let mut partial = Reservoir::from_sample(5, 2, vec![1, 2]).unwrap();
        assert!(partial.offer(3));
        assert_eq!(partial.as_slice(), &[1, 2, 3]);
        let empty = Reservoir::<u8>::from_sample(0, 0, Vec::new()).unwrap();
        assert_eq!((empty.capacity(), empty.seen()), (1, 0));
    }

    #[test]
    fn a_reservoir_with_room_reports_the_exact_share() {
        let mut reservoir = Reservoir::with_seed(100, 1);
        fill(&mut reservoir, 0..40);
        let share = reservoir.share(|&item| item < 10);
        assert!(share.is_exact());
        assert_eq!(
            (share.matched(), share.sampled(), share.seen()),
            (10, 40, 40)
        );
        assert!((share.fraction() - 0.25).abs() < 1e-12);
        assert!((share.estimated_count() - 10.0).abs() < 1e-9);
        assert!(share.standard_error().abs() < 1e-12);
        assert_eq!(share.interval(0.95), (0.25, 0.25));
    }

    #[test]
    fn an_empty_share_knows_nothing() {
        let share = Reservoir::<u32>::with_seed(4, 1).share(|_| true);
        assert!(share.fraction().abs() < f64::EPSILON);
        assert!((share.standard_error() - 0.5).abs() < f64::EPSILON);
        assert_eq!(share.interval(0.95), (0.0, 1.0));
    }

    #[test]
    fn the_interval_stays_inside_what_the_sample_proves() {
        // Every one of 10 sampled items matched, out of 11 seen: at least 10
        // of the 11 matched.
        let mut reservoir = Reservoir::with_seed(10, 3);
        fill(&mut reservoir, 0..11);
        let share = reservoir.share(|_| true);
        let (low, high) = share.interval(0.95);
        assert!(low >= 10.0 / 11.0 - 1e-12, "low {low}");
        assert!((high - 1.0).abs() < 1e-12);
        // A confidence that is not one gives the proven range alone.
        let none = reservoir.share(|&item| item == 0 || item == 1);
        for confidence in [f64::NAN, -1.0, 0.0, 1.0, f64::INFINITY] {
            let (low, high) = none.interval(confidence);
            assert!(low <= none.fraction() && none.fraction() <= high);
            assert!(low >= 0.0 && high <= 1.0 - 8.0 / 11.0 + 1e-12);
        }
    }

    /// The share of `trials` seeded reservoirs of `capacity` over `population`
    /// items (the first `matching` of them match) whose 95 % interval covers
    /// the true share, and the spread of their estimates over their mean
    /// reported standard error.
    fn coverage(population: u32, matching: u32, capacity: usize, trials: u64) -> (f64, f64) {
        let truth = f64::from(matching) / f64::from(population);
        let (mut covered, mut squares, mut errors) = (0_u32, 0.0, 0.0);
        for seed in 0..trials {
            let mut reservoir = Reservoir::with_seed(capacity, seed);
            fill(&mut reservoir, 0..population);
            let share = reservoir.share(|&item| item < matching);
            let (low, high) = share.interval(0.95);
            if low <= truth && truth <= high {
                covered += 1;
            }
            squares += (share.fraction() - truth).powi(2);
            errors += share.standard_error();
        }
        #[allow(clippy::cast_precision_loss)]
        let trials = trials as f64;
        (
            f64::from(covered) / trials,
            (squares / trials).sqrt() / (errors / trials),
        )
    }

    #[test]
    fn a_95_percent_interval_covers_the_share_at_least_95_percent_of_the_time() {
        let (covered, spread) = coverage(5_000, 1_500, 200, 2_000);
        assert!((0.95..0.99).contains(&covered), "covered {covered}");
        assert!((0.9..1.1).contains(&spread), "spread {spread}");
    }

    #[test]
    fn a_sample_of_most_of_the_stream_is_narrower_than_a_binomial_one() {
        // 400 of 500: the finite-population correction shrinks the error by
        // sqrt(100 / 499) ~ 0.45. Without it, a 95 % interval covers almost
        // every time.
        let (covered, spread) = coverage(500, 150, 400, 2_000);
        assert!((0.95..0.99).contains(&covered), "covered {covered}");
        assert!((0.9..1.1).contains(&spread), "spread {spread}");
    }

    #[test]
    fn a_rare_match_the_sample_missed_stays_inside_the_interval() {
        // One match in 500, a sample of 400: the sample misses it 20 % of the
        // time, and a 95 % interval must still reach 1 / 500 then.
        let (covered, _) = coverage(500, 1, 400, 2_000);
        assert!(covered >= 0.95, "covered {covered}");
        let missed = Share {
            matched: 0,
            sampled: 400,
            seen: 500,
        };
        let (low, high) = missed.interval(0.95);
        assert!(low.abs() < f64::EPSILON);
        assert!(high >= 1.0 / 500.0, "high {high}");
    }

    #[test]
    fn rare_matches_in_a_long_stream_are_covered() {
        let (covered, _) = coverage(20_000, 20, 300, 2_000);
        assert!(covered >= 0.95, "covered {covered}");
    }

    /// `P(X <= k)` by summing every term from exact binomials.
    #[allow(clippy::cast_precision_loss)]
    fn exact_at_most(population: u64, marked: u64, n: u64, k: u64) -> f64 {
        fn choose(a: u64, b: u64) -> f64 {
            if b > a {
                return 0.0;
            }
            (0..b).fold(1.0, |acc, i| acc * (a - i) as f64 / (i + 1) as f64)
        }
        let total = choose(population, n);
        (0..=k.min(n))
            .map(|x| choose(marked, x) * choose(population - marked, n - x) / total)
            .sum()
    }

    #[test]
    fn at_most_matches_the_exact_hypergeometric() {
        for (population, n) in [(20_u64, 7_u64), (60, 30), (100, 99), (5, 5)] {
            for marked in 0..=population {
                for k in 0..=n {
                    let fast = at_most(population, marked, n, k);
                    let exact = exact_at_most(population, marked, n, k).min(1.0);
                    assert!(
                        (fast - exact).abs() < 1e-9,
                        "N {population} M {marked} n {n} k {k}: {fast} vs {exact}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_huge_stream_with_a_large_sample_keeps_its_interval() {
        // 2,500 of 5,000 sampled items match, from a stream of 10^16: the
        // share is 0.5 within about ±0.014, however long the stream.
        let items: Vec<bool> = (0..5_000).map(|i| i % 2 == 0).collect();
        let reservoir =
            Reservoir::from_sample_with_seed(5_000, 10_000_000_000_000_000, items, 1).unwrap();
        let (low, high) = reservoir.share(|&hit| hit).interval(0.95);
        assert!((0.484..0.488).contains(&low), "low {low}");
        assert!((0.512..0.516).contains(&high), "high {high}");
    }

    #[test]
    fn ln_pmf_is_precise_for_huge_streams() {
        // With N far above n the hypergeometric is the binomial:
        // P(X = 1) for n = 2 and M / N = 1 / 2 is 1 / 2.
        let n = 10_000_000_000_000_000_u64;
        let p = ln_pmf(n, n / 2, 2, 1).exp();
        assert!((p - 0.5).abs() < 1e-12, "{p}");
        // And a sum of the whole support is 1.
        let total: f64 = (0..=50).map(|x| ln_pmf(n, n / 5, 50, x).exp()).sum();
        assert!((total - 1.0).abs() < 1e-9, "{total}");
    }

    #[test]
    fn a_share_of_a_merged_fleet_counts_both_replicas() {
        let mut a = Reservoir::with_seed(300, 1);
        fill(&mut a, 0..9_000);
        let mut b = Reservoir::with_seed(300, 2);
        fill(&mut b, 9_000..10_000);
        a.merge(&b).unwrap();
        // B's 1,000 items are 10 % of the fleet, not half of it.
        let share = a.share(|&item| item >= 9_000);
        assert_eq!(share.seen(), 10_000);
        let (low, high) = share.interval(0.99);
        assert!(low < 0.1 && 0.1 < high, "({low}, {high})");
    }

    #[test]
    fn sampler_shares_and_rebuilds() {
        let rebuilt = Reservoir::from_sample_with_seed(4, 400, vec![1, 2, 3, 40], 9).unwrap();
        let sampler = Sampler::from_reservoir(rebuilt);
        assert_eq!(sampler.seen(), 400);
        let share = sampler.share(|&item| item < 10);
        assert_eq!(
            (share.matched(), share.sampled(), share.seen()),
            (3, 4, 400)
        );
    }

    #[test]
    fn a_panicking_clone_leaves_the_sample_intact() {
        #[derive(Debug, PartialEq)]
        struct Fragile(u32);
        impl Clone for Fragile {
            fn clone(&self) -> Self {
                assert!(self.0 != 13, "clone of 13 fails");
                Self(self.0)
            }
        }
        let sampler = Sampler::with_seed(10, 1);
        for item in 0..20 {
            sampler.offer(Fragile(item));
        }
        let mut other = Reservoir::with_seed(10, 2);
        for item in 10..30 {
            other.offer(Fragile(item));
        }
        assert!(other.as_slice().contains(&Fragile(13)));
        let merged =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sampler.merge(&other)));
        assert!(merged.is_err());
        // The lock is poisoned and recovered; the sample still matches `seen`.
        assert_eq!(sampler.seen(), 20);
        assert_eq!(sampler.take().len(), 10);
    }
}
