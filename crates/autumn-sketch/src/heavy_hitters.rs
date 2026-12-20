//! Bounded-memory heavy hitters: the top keys of an endless stream.
//!
//! "Which tenant sends the most requests?", "which route burns the most
//! bytes?", "which client IP is hammering the login form?" An exact answer
//! needs one counter per key ever seen, and a stream of client IPs never stops
//! growing. [`SpaceSaving`] answers the same questions in a fixed number of
//! counters, with error bounds you can read off each answer.
//!
//! It is the Space-Saving algorithm (Metwally, Agrawal and El Abbadi, 2005).
//! The table holds `capacity` counters. A key already in the table adds to its
//! counter. A new key, when the table is full, takes over the smallest
//! counter: it inherits that count as its `error`, then adds its own weight.
//!
//! Each [`Hitter`] then carries two numbers:
//!
//! - `count` is never below the key's true total.
//! - `count - error` ([`Hitter::guaranteed`]) is never above it.
//!
//! And one promise holds for the whole table: **every key whose true total is
//! above `total / capacity` is in it.** So a table of 100 counters cannot miss
//! a key that carries more than 1 % of the stream.
//!
//! [`SpaceSaving::frequent`] uses the guaranteed count, so it never reports a
//! key that is not really over the share you ask for. Ties break by slot
//! order, never by hash order, so the same stream gives the same table on
//! every run (simulation tests replay byte-identically).
//!
//! Two tables of the same capacity [`merge`](SpaceSaving::merge) into one
//! that keeps all three promises for both streams together, so each replica
//! counts its own traffic and the merged table names the fleet's top keys. A
//! key one table no longer holds is charged that table's smallest count (an
//! upper bound on what it saw of the key) in both `count` and `error`, then
//! the `capacity` highest counts are kept. This is the merge of Agarwal et al.,
//! "Mergeable Summaries" (2012), in Space-Saving form; observing more after a
//! merge keeps the bounds.
//!
//! [`HeavyHitters`] is the shared form: a [`SpaceSaving`] behind a mutex, to
//! put in an `Arc` and record from every handler.
//!
//! ```rust
//! use autumn_sketch::heavy_hitters::HeavyHitters;
//!
//! let hot = HeavyHitters::new(64);
//! for tenant in ["acme", "acme", "globex", "acme", "initech"] {
//!     hot.observe(tenant);
//! }
//! let top = hot.top(1);
//! assert_eq!(top[0].key, "acme");
//! assert_eq!(top[0].count, 3);
//! ```
//!
//! Each replica counts its own window; the collector rebuilds what they send
//! and merges it into the fleet's answer:
//!
//! ```rust
//! use autumn_sketch::heavy_hitters::SpaceSaving;
//!
//! let mut east = SpaceSaving::new(2);
//! let mut west = SpaceSaving::new(2);
//! for ip in ["10.0.0.9", "10.0.0.1", "10.0.0.9", "10.0.0.2"] {
//!     east.observe(ip);
//! }
//! for ip in ["10.0.0.9", "10.0.0.3", "10.0.0.9"] {
//!     west.observe(ip);
//! }
//! // `top(capacity)` and `total()` are what crosses the wire.
//! let (hitters, total) = (west.top(2), west.total());
//! let west = SpaceSaving::from_hitters(2, total, hitters)?;
//! east.merge(&west)?;
//! let fleet = east.top(1);
//! assert_eq!(fleet[0].key, "10.0.0.9");
//! assert_eq!(fleet[0].guaranteed(), 4);
//! # Ok::<(), Box<dyn std::error::Error>>(())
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

use std::collections::HashMap;
use std::fmt;
use std::hash::Hash;
use std::sync::{Mutex, PoisonError};

/// Two tables of different capacities cannot be merged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapacityMismatch {
    /// The capacity of the table merged into.
    pub expected: usize,
    /// The capacity of the table offered.
    pub found: usize,
}

impl fmt::Display for CapacityMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "cannot merge a capacity-{} table into a capacity-{} table",
            self.found, self.expected
        )
    }
}

impl std::error::Error for CapacityMismatch {}

/// Hitters that no Space-Saving table could hold, refused by
/// [`SpaceSaving::from_hitters`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidHitters {
    /// More hitters than the capacity.
    TooMany {
        /// The capacity asked for.
        capacity: usize,
        /// The number of hitters given.
        found: usize,
    },
    /// The same key twice.
    DuplicateKey,
    /// A hitter whose `error` is above its `count`.
    ErrorAboveCount,
    /// Counts that add up to more than the total.
    CountsAboveTotal,
    /// A table with room whose counts are not exact: every `error` is `0`
    /// and the counts add up to the total until a table fills.
    InexactWithRoom,
}

impl fmt::Display for InvalidHitters {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooMany { capacity, found } => {
                write!(f, "{found} hitters do not fit a capacity-{capacity} table")
            }
            Self::DuplicateKey => f.write_str("a key appears twice"),
            Self::ErrorAboveCount => f.write_str("a hitter's error is above its count"),
            Self::CountsAboveTotal => f.write_str("the counts add up to more than the total"),
            Self::InexactWithRoom => {
                f.write_str("a table with room must hold exact counts that add up to the total")
            }
        }
    }
}

impl std::error::Error for InvalidHitters {}

/// One key of the table and its bounds. See the [module docs](self).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hitter<K> {
    /// The key.
    pub key: K,
    /// An upper bound on the key's true total.
    pub count: u64,
    /// How much of `count` the key may have inherited from evicted keys.
    pub error: u64,
}

impl<K> Hitter<K> {
    /// A lower bound on the key's true total: `count - error`.
    #[must_use]
    pub const fn guaranteed(&self) -> u64 {
        self.count.saturating_sub(self.error)
    }
}

#[derive(Debug, Clone)]
struct Slot<K> {
    key: K,
    count: u64,
    error: u64,
}

/// A fixed-size Space-Saving table. See the [module docs](self).
#[derive(Debug, Clone)]
pub struct SpaceSaving<K> {
    capacity: usize,
    slots: Vec<Slot<K>>,
    index: HashMap<K, usize>,
    total: u64,
    saturated: bool,
}

impl<K: Eq + Hash + Clone> SpaceSaving<K> {
    /// An empty table of `capacity` counters. A capacity of `0` is taken as `1`.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            capacity,
            slots: Vec::with_capacity(capacity),
            index: HashMap::with_capacity(capacity),
            total: 0,
            saturated: false,
        }
    }

    /// Rebuilds a table from what another one reported: its
    /// <code>[top](Self::top)(capacity)</code> and its [`total`](Self::total).
    ///
    /// This is how a table crosses a process: each replica sends its hitters
    /// and total (in any encoding the app likes), and the collector rebuilds
    /// and [`merge`](Self::merge)s them. The rebuilt table keeps every bound
    /// the original had. A saturated table cannot be rebuilt faithfully, since
    /// its total understates the stream: check
    /// [`is_saturated`](Self::is_saturated) before sending one.
    ///
    /// # Errors
    ///
    /// [`InvalidHitters`] when no table could have reported these hitters:
    /// more than `capacity` of them (`0` is taken as `1`), a key twice, an
    /// `error` above its `count`, counts that add up to more than `total`, or
    /// a table with room whose counts are not exact.
    pub fn from_hitters(
        capacity: usize,
        total: u64,
        hitters: impl IntoIterator<Item = Hitter<K>>,
    ) -> Result<Self, InvalidHitters> {
        let mut table = Self::new(capacity);
        let mut sum: u128 = 0;
        let mut exact = true;
        for hitter in hitters {
            if table.slots.len() >= table.capacity {
                return Err(InvalidHitters::TooMany {
                    capacity: table.capacity,
                    found: table.slots.len().saturating_add(1),
                });
            }
            if hitter.error > hitter.count {
                return Err(InvalidHitters::ErrorAboveCount);
            }
            if table.index.contains_key(&hitter.key) {
                return Err(InvalidHitters::DuplicateKey);
            }
            sum = sum.saturating_add(u128::from(hitter.count));
            exact &= hitter.error == 0;
            table.index.insert(hitter.key.clone(), table.slots.len());
            table.slots.push(Slot {
                key: hitter.key,
                count: hitter.count,
                error: hitter.error,
            });
        }
        if sum > u128::from(total) {
            return Err(InvalidHitters::CountsAboveTotal);
        }
        // A table fills before it evicts, and a merge with room is exact, so
        // a table with room holds every key it saw, at its true total.
        if table.slots.len() < table.capacity && (!exact || sum != u128::from(total)) {
            return Err(InvalidHitters::InexactWithRoom);
        }
        table.total = total;
        Ok(table)
    }

    /// The number of counters.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// The sum of every weight observed. Saturates at `u64::MAX`.
    #[must_use]
    pub const fn total(&self) -> u64 {
        self.total
    }

    /// Whether the weights observed passed `u64::MAX`. From then on
    /// [`total`](Self::total) understates the stream, so
    /// [`frequent`](Self::frequent) answers nothing rather than a share it
    /// cannot vouch for. [`clear`](Self::clear) resets it.
    #[must_use]
    pub const fn is_saturated(&self) -> bool {
        self.saturated
    }

    /// Counts one occurrence of `key`.
    pub fn observe(&mut self, key: K) {
        self.observe_n(key, 1);
    }

    /// Counts `weight` occurrences of `key` (for example a response's bytes).
    /// A weight of `0` changes nothing.
    pub fn observe_n(&mut self, key: K, weight: u64) {
        if weight == 0 {
            return;
        }
        self.add_to_total(weight);

        if let Some(slot) = self.index.get(&key).and_then(|&at| self.slots.get_mut(at)) {
            slot.count = slot.count.saturating_add(weight);
            return;
        }

        if self.slots.len() < self.capacity {
            self.index.insert(key.clone(), self.slots.len());
            self.slots.push(Slot {
                key,
                count: weight,
                error: 0,
            });
            return;
        }

        // The first slot with the smallest count, so ties break by slot order.
        let Some((at, _)) = self
            .slots
            .iter()
            .enumerate()
            .min_by_key(|(_, slot)| slot.count)
        else {
            return;
        };
        let Some(slot) = self.slots.get_mut(at) else {
            return;
        };
        let evicted = std::mem::replace(&mut slot.key, key.clone());
        slot.error = slot.count;
        slot.count = slot.count.saturating_add(weight);
        self.index.remove(&evicted);
        self.index.insert(key, at);
    }

    /// The bounds for `key`, or `None` when the table does not hold it.
    ///
    /// `None` means the key's true total is at most the smallest count in a
    /// full table (or `0` when the table is not full).
    #[must_use]
    pub fn estimate(&self, key: &K) -> Option<Hitter<K>> {
        let slot = self.index.get(key).and_then(|&at| self.slots.get(at))?;
        Some(Self::hitter(slot))
    }

    /// The `n` keys with the highest counts, highest first.
    #[must_use]
    pub fn top(&self, n: usize) -> Vec<Hitter<K>> {
        let mut ranked: Vec<&Slot<K>> = self.slots.iter().collect();
        // A stable sort keeps slot order between equal entries.
        ranked.sort_by(|a, b| b.count.cmp(&a.count).then(a.error.cmp(&b.error)));
        ranked.into_iter().take(n).map(Self::hitter).collect()
    }

    /// Every key whose guaranteed count is at least `share_ppm` parts per
    /// million of [`total`](Self::total), highest first.
    ///
    /// No key in the answer is a false positive. A key over the share can be
    /// missing only when the share is at most `1_000_000 / capacity` ppm or
    /// its error hides it; a larger table narrows both.
    ///
    /// Empty once the table [is saturated](Self::is_saturated).
    #[must_use]
    pub fn frequent(&self, share_ppm: u32) -> Vec<Hitter<K>> {
        if self.saturated {
            return Vec::new();
        }
        let threshold = u128::from(self.total).saturating_mul(u128::from(share_ppm));
        let mut hits: Vec<Hitter<K>> = self
            .top(self.capacity)
            .into_iter()
            .filter(|hit| u128::from(hit.guaranteed()).saturating_mul(1_000_000) >= threshold)
            .collect();
        hits.sort_by_key(|hit| std::cmp::Reverse(hit.guaranteed()));
        hits
    }

    /// Folds `other` in, so this table answers for both streams together.
    ///
    /// Every promise in the [module docs](self) holds for the merged table
    /// and the two streams it saw, and keeps holding as it observes more.
    /// The merge is deterministic: the same two tables merge to the same
    /// table on every run.
    ///
    /// # Errors
    ///
    /// [`CapacityMismatch`] when the capacities differ; nothing changes.
    pub fn merge(&mut self, other: &Self) -> Result<(), CapacityMismatch> {
        if self.capacity != other.capacity {
            return Err(CapacityMismatch {
                expected: self.capacity,
                found: other.capacity,
            });
        }
        // A key a full table does not hold saw at most that table's smallest
        // count; a table with room holds every key it saw. Charging the floor
        // to both `count` and `error` keeps `count` an upper bound and leaves
        // `count - error` a lower bound.
        let (floor_self, floor_other) = (self.floor(), other.floor());
        let mut merged: Vec<Slot<K>> =
            Vec::with_capacity(self.slots.len().saturating_add(other.slots.len()));
        for slot in &self.slots {
            let (count, error) = other
                .index
                .get(&slot.key)
                .and_then(|&at| other.slots.get(at))
                .map_or((floor_other, floor_other), |theirs| {
                    (theirs.count, theirs.error)
                });
            merged.push(Slot {
                key: slot.key.clone(),
                count: slot.count.saturating_add(count),
                error: slot.error.saturating_add(error),
            });
        }
        for slot in &other.slots {
            if !self.index.contains_key(&slot.key) {
                merged.push(Slot {
                    key: slot.key.clone(),
                    count: slot.count.saturating_add(floor_self),
                    error: slot.error.saturating_add(floor_self),
                });
            }
        }
        // Keep the `capacity` highest counts. With m = floor_self +
        // floor_other, the counts minus m sum to at most total - capacity * m,
        // so the highest count dropped is at most (total + m) / (capacity + 1),
        // which is at most total / capacity since each floor is at most its
        // table's total / capacity. The kept counts sum to at most total, so
        // later evictions keep the single-table bounds. A stable sort breaks
        // ties by merge order: this table's slots, then the other's.
        merged.sort_by(|a, b| b.count.cmp(&a.count).then(a.error.cmp(&b.error)));
        merged.truncate(self.capacity);

        self.index = merged
            .iter()
            .enumerate()
            .map(|(at, slot)| (slot.key.clone(), at))
            .collect();
        self.slots = merged;
        self.add_to_total(other.total);
        self.saturated |= other.saturated;
        Ok(())
    }

    const fn add_to_total(&mut self, weight: u64) {
        if let Some(total) = self.total.checked_add(weight) {
            self.total = total;
        } else {
            self.total = u64::MAX;
            self.saturated = true;
        }
    }

    /// The smallest count of a full table, else `0`: an upper bound on the
    /// true total of any key the table does not hold.
    fn floor(&self) -> u64 {
        if self.slots.len() < self.capacity {
            return 0;
        }
        self.slots.iter().map(|slot| slot.count).min().unwrap_or(0)
    }

    /// Empties the table, for example at the end of a reporting window.
    pub fn clear(&mut self) {
        self.slots.clear();
        self.index.clear();
        self.total = 0;
        self.saturated = false;
    }

    fn hitter(slot: &Slot<K>) -> Hitter<K> {
        Hitter {
            key: slot.key.clone(),
            count: slot.count,
            error: slot.error,
        }
    }
}

/// A [`SpaceSaving`] table to share between tasks. Every method takes `&self`.
#[derive(Debug)]
pub struct HeavyHitters<K> {
    table: Mutex<SpaceSaving<K>>,
}

impl<K: Eq + Hash + Clone> HeavyHitters<K> {
    /// An empty shared table of `capacity` counters.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            table: Mutex::new(SpaceSaving::new(capacity)),
        }
    }

    /// See [`SpaceSaving::observe`].
    pub fn observe(&self, key: K) {
        self.with(|table| table.observe(key));
    }

    /// See [`SpaceSaving::observe_n`].
    pub fn observe_n(&self, key: K, weight: u64) {
        self.with(|table| table.observe_n(key, weight));
    }

    /// See [`SpaceSaving::total`].
    #[must_use]
    pub fn total(&self) -> u64 {
        self.with(|table| table.total())
    }

    /// See [`SpaceSaving::is_saturated`].
    #[must_use]
    pub fn is_saturated(&self) -> bool {
        self.with(|table| table.is_saturated())
    }

    /// See [`SpaceSaving::estimate`].
    #[must_use]
    pub fn estimate(&self, key: &K) -> Option<Hitter<K>> {
        self.with(|table| table.estimate(key))
    }

    /// See [`SpaceSaving::top`].
    #[must_use]
    pub fn top(&self, n: usize) -> Vec<Hitter<K>> {
        self.with(|table| table.top(n))
    }

    /// See [`SpaceSaving::frequent`].
    #[must_use]
    pub fn frequent(&self, share_ppm: u32) -> Vec<Hitter<K>> {
        self.with(|table| table.frequent(share_ppm))
    }

    /// See [`SpaceSaving::merge`].
    ///
    /// # Errors
    ///
    /// [`CapacityMismatch`] when the capacities differ.
    pub fn merge(&self, other: &SpaceSaving<K>) -> Result<(), CapacityMismatch> {
        self.with(|table| table.merge(other))
    }

    /// Returns the table as it stands and starts an empty one, so each
    /// reporting window counts from zero.
    #[must_use]
    pub fn take(&self) -> SpaceSaving<K> {
        self.with(|table| {
            let fresh = SpaceSaving::new(table.capacity());
            std::mem::replace(table, fresh)
        })
    }

    fn with<R>(&self, f: impl FnOnce(&mut SpaceSaving<K>) -> R) -> R {
        // A panic while counting leaves the table consistent enough to read:
        // every write is a single saturating add or a slot swap.
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        f(&mut table)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn counts_are_exact_while_the_table_has_room() {
        let mut table = SpaceSaving::new(4);
        for key in ["a", "b", "a", "c", "a", "b"] {
            table.observe(key);
        }
        assert_eq!(table.total(), 6);
        let top = table.top(4);
        let summary: Vec<_> = top.iter().map(|h| (h.key, h.count, h.error)).collect();
        assert_eq!(summary, vec![("a", 3, 0), ("b", 2, 0), ("c", 1, 0)]);
    }

    #[test]
    fn a_new_key_takes_over_the_smallest_counter() {
        let mut table = SpaceSaving::new(2);
        table.observe_n("a", 5);
        table.observe_n("b", 2);
        table.observe("c");
        assert_eq!(table.estimate(&"b"), None);
        assert_eq!(
            table.estimate(&"c"),
            Some(Hitter {
                key: "c",
                count: 3,
                error: 2
            })
        );
        assert_eq!(table.estimate(&"c").map(|h| h.guaranteed()), Some(1));
    }

    #[test]
    fn ties_evict_the_first_slot_so_runs_replay() {
        let mut table = SpaceSaving::new(3);
        for key in ["x", "y", "z", "w"] {
            table.observe(key);
        }
        assert_eq!(table.estimate(&"x"), None);
        assert!(table.estimate(&"y").is_some());
        assert!(table.estimate(&"z").is_some());
        let top: Vec<_> = table.top(3).into_iter().map(|h| h.key).collect();
        assert_eq!(top, vec!["w", "y", "z"]);
    }

    /// A long tail of one-off keys around three hot ones. Every key over
    /// `total / capacity` must stay in the table, and its bounds must hold.
    #[test]
    fn keys_over_total_over_capacity_are_never_lost() {
        let capacity = 10;
        let mut table = SpaceSaving::new(capacity);
        let mut truth: HashMap<String, u64> = HashMap::new();
        for i in 0..5_000u32 {
            let key = match i % 10 {
                0..=2 => "hot-a".to_owned(),
                3 | 4 => "hot-b".to_owned(),
                5 => "hot-c".to_owned(),
                _ => format!("tail-{i}"),
            };
            *truth.entry(key.clone()).or_default() += 1;
            table.observe(key);
        }
        let floor = table.total() / capacity as u64;
        for (key, &real) in &truth {
            if real > floor {
                let hit = table.estimate(key).expect("heavy key evicted");
                assert!(hit.count >= real, "{key}: count below truth");
                assert!(hit.guaranteed() <= real, "{key}: guarantee above truth");
            }
        }
        let top: Vec<_> = table.top(3).into_iter().map(|h| h.key).collect();
        assert_eq!(top, vec!["hot-a", "hot-b", "hot-c"]);
    }

    #[test]
    fn frequent_reports_only_keys_surely_over_the_share() {
        let mut table = SpaceSaving::new(4);
        table.observe_n("big".to_owned(), 60);
        table.observe_n("mid".to_owned(), 25);
        for i in 0..15 {
            table.observe(format!("one-off-{i}"));
        }
        let keys: Vec<_> = table.frequent(200_000).into_iter().map(|h| h.key).collect();
        assert_eq!(keys, vec!["big", "mid"]);
        let keys: Vec<_> = table.frequent(500_000).into_iter().map(|h| h.key).collect();
        assert_eq!(keys, vec!["big"]);
        assert!(table.frequent(1_000_000).is_empty());
    }

    #[test]
    fn zero_weight_and_zero_capacity_are_harmless() {
        let mut table = SpaceSaving::new(0);
        assert_eq!(table.capacity(), 1);
        table.observe_n("a", 0);
        assert_eq!(table.total(), 0);
        assert!(table.top(5).is_empty());
        table.observe_n("a", u64::MAX);
        table.observe("a");
        assert_eq!(table.total(), u64::MAX);
        assert_eq!(table.estimate(&"a").map(|h| h.count), Some(u64::MAX));
    }

    #[test]
    fn a_saturated_total_reports_no_share() {
        let mut table = SpaceSaving::new(2);
        table.observe_n("a", u64::MAX);
        assert!(!table.is_saturated());
        table.observe_n("b", u64::MAX);
        assert!(table.is_saturated());
        assert!(table.frequent(1_000_000).is_empty());
        assert!(table.frequent(0).is_empty());
        table.clear();
        assert!(!table.is_saturated());
    }

    #[test]
    fn clear_starts_over() {
        let mut table = SpaceSaving::new(2);
        table.observe("a");
        table.clear();
        assert_eq!(table.total(), 0);
        assert_eq!(table.estimate(&"a"), None);
    }

    fn table_of(capacity: usize, stream: &[(&'static str, u64)]) -> SpaceSaving<&'static str> {
        let mut table = SpaceSaving::new(capacity);
        for &(key, weight) in stream {
            table.observe_n(key, weight);
        }
        table
    }

    #[test]
    fn merging_tables_with_room_adds_exact_counts() {
        let mut a = table_of(4, &[("a", 3), ("b", 1)]);
        let b = table_of(4, &[("b", 2), ("c", 5)]);
        a.merge(&b).expect("same capacity");
        assert_eq!(a.total(), 11);
        let top: Vec<_> = a
            .top(4)
            .into_iter()
            .map(|h| (h.key, h.count, h.error))
            .collect();
        assert_eq!(top, vec![("c", 5, 0), ("a", 3, 0), ("b", 3, 0)]);
    }

    #[test]
    fn a_key_evicted_on_one_replica_is_charged_that_replica_floor() {
        // Replica `a` is full and no longer holds "login": its floor (5) is
        // an upper bound on what it saw of it, so the merge adds 5 to the
        // count and the same 5 to the error.
        let mut a = table_of(
            2,
            &[("upload", 5), ("search", 2), ("login", 1), ("search", 3)],
        );
        assert_eq!(a.estimate(&"login"), None);
        let b = table_of(2, &[("login", 9)]);
        a.merge(&b).expect("same capacity");
        let login = a.estimate(&"login").expect("fleet hot key kept");
        assert_eq!((login.count, login.error), (14, 5));
        assert_eq!(login.guaranteed(), 9);
        assert_eq!(a.top(1)[0].key, "login");
        assert_eq!(a.top(usize::MAX).len(), 2);
    }

    #[test]
    fn merging_an_empty_table_changes_nothing() {
        let mut a = table_of(3, &[("a", 4), ("b", 1), ("c", 1), ("d", 2)]);
        let before = a.top(3);
        a.merge(&SpaceSaving::new(3)).expect("same capacity");
        assert_eq!(a.top(3), before);
        assert_eq!(a.total(), 8);

        let mut empty = SpaceSaving::new(3);
        empty.merge(&a).expect("same capacity");
        assert_eq!(empty.top(3), before);
    }

    #[test]
    fn merge_refuses_a_different_capacity() {
        let mut a = table_of(3, &[("a", 1)]);
        let b = table_of(4, &[("b", 1)]);
        assert_eq!(
            a.merge(&b),
            Err(CapacityMismatch {
                expected: 3,
                found: 4
            })
        );
        assert_eq!(a.total(), 1);
        assert_eq!(a.estimate(&"b"), None);
        assert_eq!(
            CapacityMismatch {
                expected: 3,
                found: 4
            }
            .to_string(),
            "cannot merge a capacity-4 table into a capacity-3 table"
        );
    }

    #[test]
    fn merge_is_deterministic_and_carries_saturation() {
        let stream = [("a", 2), ("b", 2), ("c", 2), ("d", 2), ("e", 1)];
        let merged = || {
            let mut a = table_of(2, &stream);
            a.merge(&table_of(2, &stream[1..])).expect("same capacity");
            a.top(2)
        };
        assert_eq!(merged(), merged());

        let mut a = table_of(2, &[("a", u64::MAX)]);
        a.merge(&table_of(2, &[("a", 1)])).expect("same capacity");
        assert!(a.is_saturated());
        assert_eq!(a.total(), u64::MAX);
        assert_eq!(a.estimate(&"a").map(|h| h.count), Some(u64::MAX));
    }

    #[test]
    fn a_table_rebuilt_from_its_hitters_answers_and_merges_the_same() {
        let a = table_of(3, &[("a", 4), ("b", 1), ("c", 1), ("d", 2), ("e", 1)]);
        let rebuilt = SpaceSaving::from_hitters(3, a.total(), a.top(3)).expect("valid");
        assert_eq!(rebuilt.top(3), a.top(3));
        assert_eq!(rebuilt.total(), a.total());
        for key in ["a", "b", "c", "d", "e"] {
            assert_eq!(rebuilt.estimate(&key), a.estimate(&key));
        }

        let b = table_of(3, &[("e", 6), ("a", 1)]);
        let mut direct = b.clone();
        direct.merge(&a).expect("same capacity");
        let mut shipped = b;
        shipped.merge(&rebuilt).expect("same capacity");
        assert_eq!(shipped.top(3), direct.top(3));

        let room = table_of(4, &[("a", 2), ("b", 1)]);
        let rebuilt = SpaceSaving::from_hitters(4, 3, room.top(4)).expect("valid");
        assert_eq!(rebuilt.top(4), room.top(4));
        assert!(SpaceSaving::<&str>::from_hitters(0, 0, []).is_ok());
    }

    #[test]
    fn from_hitters_refuses_what_no_table_reports() {
        let hit = |key, count, error| Hitter { key, count, error };
        let cases = [
            (
                SpaceSaving::from_hitters(1, 9, [hit("a", 1, 0), hit("b", 1, 0)]),
                InvalidHitters::TooMany {
                    capacity: 1,
                    found: 2,
                },
                "2 hitters do not fit a capacity-1 table",
            ),
            (
                SpaceSaving::from_hitters(2, 9, [hit("a", 1, 0), hit("a", 1, 0)]),
                InvalidHitters::DuplicateKey,
                "a key appears twice",
            ),
            (
                SpaceSaving::from_hitters(2, 9, [hit("a", 1, 2), hit("b", 1, 0)]),
                InvalidHitters::ErrorAboveCount,
                "a hitter's error is above its count",
            ),
            (
                SpaceSaving::from_hitters(1, 4, [hit("a", 5, 1)]),
                InvalidHitters::CountsAboveTotal,
                "the counts add up to more than the total",
            ),
            (
                SpaceSaving::from_hitters(3, 3, [hit("a", 2, 1), hit("b", 1, 0)]),
                InvalidHitters::InexactWithRoom,
                "a table with room must hold exact counts that add up to the total",
            ),
            (
                SpaceSaving::from_hitters(3, 4, [hit("a", 2, 0), hit("b", 1, 0)]),
                InvalidHitters::InexactWithRoom,
                "a table with room must hold exact counts that add up to the total",
            ),
        ];
        for (result, expected, message) in cases {
            assert_eq!(result.map(|t| t.total()), Err(expected));
            assert_eq!(expected.to_string(), message);
        }
    }

    #[test]
    fn shared_table_merges_a_replica() {
        let hot = HeavyHitters::new(4);
        hot.observe_n("tenant:acme", 3);
        hot.merge(&table_of(4, &[("tenant:acme", 2), ("tenant:globex", 1)]))
            .expect("same capacity");
        assert_eq!(hot.total(), 6);
        assert_eq!(hot.estimate(&"tenant:acme").map(|h| h.count), Some(5));
        assert!(hot.merge(&SpaceSaving::new(5)).is_err());
    }

    #[test]
    fn shared_table_counts_every_thread_and_take_resets_it() {
        let hot = Arc::new(HeavyHitters::new(8));
        let workers: Vec<_> = (0..4)
            .map(|_| {
                let hot = Arc::clone(&hot);
                std::thread::spawn(move || {
                    for _ in 0..250 {
                        hot.observe("route:/login");
                    }
                    hot.observe_n("route:/upload", 10);
                })
            })
            .collect();
        for worker in workers {
            worker.join().expect("worker panicked");
        }
        assert_eq!(hot.total(), 1_040);
        assert_eq!(hot.estimate(&"route:/login").map(|h| h.count), Some(1_000));
        assert_eq!(hot.frequent(900_000).len(), 1);

        let window = hot.take();
        assert_eq!(window.top(1)[0].key, "route:/login");
        assert_eq!(hot.total(), 0);
        assert!(hot.top(1).is_empty());
    }
}
