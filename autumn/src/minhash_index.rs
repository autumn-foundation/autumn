//! Near-duplicate lookup: "which of the sets we kept look like this one?"
//! without comparing against every one of them.
//!
//! [`MinHash`] answers "how alike are these two sets?" in one comparison. A
//! moderation queue, a dedup pass over a feed or a "you already asked this"
//! check asks it against thousands of stored sketches, and a loop over all of
//! them costs one comparison per sketch on every lookup. [`MinHashIndex`]
//! files each sketch so that a lookup only compares against the few that are
//! likely to match.
//!
//! It is locality-sensitive hashing by banding (Indyk and Motwani, 1998;
//! the `MinHash` form is from Leskovec, Rajaraman and Ullman's *Mining of
//! Massive Datasets*, chapter 3). The slots of a sketch are cut into `bands`
//! runs of `rows` slots each, and each run is filed under its hash in its own
//! table. Two sketches land in the same bucket of a band only when all `rows`
//! slots of that band agree, which for sets of similarity `s` happens with
//! probability `s^rows`. They become candidates when any band agrees:
//!
//! ```text
//! P(candidate) = 1 - (1 - s^rows)^bands
//! ```
//!
//! That curve is an S: near zero below the
//! [`threshold`](MinHashIndex::threshold) `(1/bands)^(1/rows)`, near one
//! above it. [`for_threshold`](MinHashIndex::for_threshold) picks the bands
//! for a threshold you name, and [`probability`](MinHashIndex::probability)
//! reads the curve at any similarity.
//!
//! - [`candidates`](MinHashIndex::candidates) returns every stored key that
//!   shares a band with the query: cheap, approximate, with false positives.
//! - [`similar`](MinHashIndex::similar) checks those candidates with
//!   [`MinHash::jaccard`] and keeps the ones at or above a similarity you
//!   give, most similar first. A pair well above the threshold is found
//!   almost always; one well below it is never compared.
//! - The index keeps every sketch it was given, so memory grows with the
//!   entries: `slots × 8` bytes plus `bands` bucket entries each. A lookup
//!   costs `bands` hash probes plus one comparison per candidate.
//!
//! ```rust
//! use autumn_web::minhash::MinHash;
//! use autumn_web::minhash_index::MinHashIndex;
//!
//! let mut removed = MinHashIndex::for_threshold(128, 0.5);
//! removed.insert(1, MinHash::of_text("Buy cheap watches now at the best price in town", 2, 128))?;
//! removed.insert(2, MinHash::of_text("Win a free cruise, click the link to claim your prize", 2, 128))?;
//!
//! let incoming = MinHash::of_text("buy CHEAP watches now, at the best price in town!!", 2, 128);
//! let hits = removed.similar(&incoming, 0.8)?;
//! assert_eq!(hits.len(), 1);
//! assert_eq!(*hits[0].0, 1); // the reworded watch spam
//! # Ok::<(), autumn_web::minhash::SlotMismatch>(())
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

use crate::bloom::mix;
use crate::minhash::{MinHash, SlotMismatch};

/// An index of [`MinHash`] sketches, all of one slot count, that finds the
/// stored ones similar to a query without comparing against each. See the
/// [module docs](self).
#[derive(Debug, Clone)]
pub struct MinHashIndex<K> {
    slots: usize,
    bands: usize,
    rows: usize,
    // One table per band: the hash of that band's slots -> entry positions.
    tables: Vec<HashMap<u64, Vec<usize>>>,
    entries: Vec<(K, MinHash)>,
}

impl<K> MinHashIndex<K> {
    /// An empty index for sketches of `slots` slots, cut into `bands` bands
    /// of `slots / bands` slots each. `slots` is clamped as
    /// [`MinHash::new`] clamps it and `bands` to `1..=slots`. Slots left over
    /// when `bands` does not divide `slots` take no part in the lookup;
    /// [`similar`](Self::similar) still compares every slot.
    #[must_use]
    pub fn new(slots: usize, bands: usize) -> Self {
        let slots = slots.clamp(1, MinHash::MAX_SLOTS);
        let bands = bands.clamp(1, slots);
        let rows = slots.checked_div(bands).unwrap_or(1);
        Self {
            slots,
            bands,
            rows,
            tables: std::iter::repeat_with(HashMap::new).take(bands).collect(),
            entries: Vec::new(),
        }
    }

    /// An empty index whose [`threshold`](Self::threshold) is as close to
    /// `threshold` as `slots` allows: pairs more similar than it become
    /// candidates, pairs less similar mostly do not. A `threshold` outside
    /// `0.0..=1.0` is clamped into it.
    #[must_use]
    pub fn for_threshold(slots: usize, threshold: f64) -> Self {
        let slots = slots.clamp(1, MinHash::MAX_SLOTS);
        let target = if threshold.is_nan() {
            0.5
        } else {
            threshold.clamp(0.0, 1.0)
        };
        let bands = (1..=slots)
            .min_by(|&a, &b| {
                let gap = |bands: usize| {
                    let rows = slots.checked_div(bands).unwrap_or(1);
                    (band_threshold(bands, rows) - target).abs()
                };
                gap(a).total_cmp(&gap(b))
            })
            .unwrap_or(1);
        Self::new(slots, bands)
    }

    /// The slot count every sketch in this index has.
    #[must_use]
    pub const fn slots(&self) -> usize {
        self.slots
    }

    /// The number of bands.
    #[must_use]
    pub const fn bands(&self) -> usize {
        self.bands
    }

    /// The number of slots in each band.
    #[must_use]
    pub const fn rows(&self) -> usize {
        self.rows
    }

    /// The number of sketches stored.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.entries.len()
    }

    /// `true` when nothing is stored.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The similarity at which the candidate curve is steepest,
    /// `(1/bands)^(1/rows)`: about where a pair goes from "rarely a
    /// candidate" to "almost always one".
    #[must_use]
    pub fn threshold(&self) -> f64 {
        band_threshold(self.bands, self.rows)
    }

    /// The probability that a stored set of Jaccard similarity `jaccard` to
    /// the query becomes a [candidate](Self::candidates):
    /// `1 - (1 - jaccard^rows)^bands`.
    #[must_use]
    pub fn probability(&self, jaccard: f64) -> f64 {
        let s = jaccard.clamp(0.0, 1.0);
        1.0 - (1.0 - s.powi(saturating_i32(self.rows))).powi(saturating_i32(self.bands))
    }

    /// Stores `sketch` under `key`. The same key may be stored more than
    /// once; each is a separate entry.
    ///
    /// # Errors
    ///
    /// [`SlotMismatch`] when `sketch` does not have [`slots`](Self::slots)
    /// slots. Nothing is stored.
    pub fn insert(&mut self, key: K, sketch: MinHash) -> Result<(), SlotMismatch> {
        self.check(&sketch)?;
        let position = self.entries.len();
        for (table, hash) in self
            .tables
            .iter_mut()
            .zip(band_hashes(self.rows, self.bands, &sketch))
        {
            table.entry(hash).or_default().push(position);
        }
        self.entries.push((key, sketch));
        Ok(())
    }

    /// Every stored key that shares at least one band with `sketch`, in the
    /// order they were stored, each entry once. Approximate in both
    /// directions: see [`probability`](Self::probability).
    ///
    /// # Errors
    ///
    /// [`SlotMismatch`] when `sketch` does not have [`slots`](Self::slots)
    /// slots.
    pub fn candidates(&self, sketch: &MinHash) -> Result<Vec<&K>, SlotMismatch> {
        Ok(self
            .candidate_entries(sketch)?
            .map(|(key, _)| key)
            .collect())
    }

    /// The stored keys whose estimated Jaccard similarity to `sketch` is at
    /// least `min_jaccard`, with that similarity, most similar first. Only
    /// [candidates](Self::candidates) are compared, so a match below the
    /// index's [`threshold`](Self::threshold) can be missed.
    ///
    /// # Errors
    ///
    /// [`SlotMismatch`] when `sketch` does not have [`slots`](Self::slots)
    /// slots.
    pub fn similar(
        &self,
        sketch: &MinHash,
        min_jaccard: f64,
    ) -> Result<Vec<(&K, f64)>, SlotMismatch> {
        let mut hits = Vec::new();
        for (key, stored) in self.candidate_entries(sketch)? {
            let jaccard = stored.jaccard(sketch)?;
            if jaccard >= min_jaccard {
                hits.push((key, jaccard));
            }
        }
        // Stable, so equal scores keep the order they were stored in.
        hits.sort_by(|a, b| b.1.total_cmp(&a.1));
        Ok(hits)
    }

    fn candidate_entries(
        &self,
        sketch: &MinHash,
    ) -> Result<impl Iterator<Item = &(K, MinHash)>, SlotMismatch> {
        self.check(sketch)?;
        let mut positions: Vec<usize> = self
            .tables
            .iter()
            .zip(band_hashes(self.rows, self.bands, sketch))
            .filter_map(|(table, hash)| table.get(&hash))
            .flatten()
            .copied()
            .collect();
        positions.sort_unstable();
        positions.dedup();
        Ok(positions
            .into_iter()
            .filter_map(|position| self.entries.get(position)))
    }

    const fn check(&self, sketch: &MinHash) -> Result<(), SlotMismatch> {
        if sketch.slots() == self.slots {
            Ok(())
        } else {
            Err(SlotMismatch {
                expected: self.slots,
                found: sketch.slots(),
            })
        }
    }
}

// Each band's slots folded into one hash, band by band.
fn band_hashes(rows: usize, bands: usize, sketch: &MinHash) -> impl Iterator<Item = u64> + '_ {
    sketch
        .values()
        .chunks_exact(rows)
        .take(bands)
        .map(|band| band.iter().fold(0_u64, |hash, &slot| mix(hash ^ slot)))
}

#[allow(clippy::cast_precision_loss)]
fn band_threshold(bands: usize, rows: usize) -> f64 {
    (1.0 / bands.max(1) as f64).powf(1.0 / rows.max(1) as f64)
}

fn saturating_i32(n: usize) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(range: std::ops::Range<u64>, slots: usize) -> MinHash {
        let mut sketch = MinHash::new(slots);
        for key in range {
            sketch.insert(&key);
        }
        sketch
    }

    #[test]
    fn bands_and_rows_follow_slots() {
        let index = MinHashIndex::<u32>::new(128, 16);
        assert_eq!((index.slots(), index.bands(), index.rows()), (128, 16, 8));
        let clamped = MinHashIndex::<u32>::new(0, 0);
        assert_eq!(
            (clamped.slots(), clamped.bands(), clamped.rows()),
            (1, 1, 1)
        );
        let too_many_bands = MinHashIndex::<u32>::new(8, 100);
        assert_eq!((too_many_bands.bands(), too_many_bands.rows()), (8, 1));
        let leftover = MinHashIndex::<u32>::new(10, 3);
        assert_eq!((leftover.bands(), leftover.rows()), (3, 3));
    }

    #[test]
    fn threshold_is_one_over_bands_to_the_one_over_rows() {
        // (1/16)^(1/8) = 0.7071…
        let index = MinHashIndex::<u32>::new(128, 16);
        assert!((index.threshold() - 0.5_f64.sqrt()).abs() < 1e-12);
    }

    #[test]
    fn for_threshold_lands_near_the_target() {
        for target in [0.25, 0.5, 0.7, 0.9] {
            let index = MinHashIndex::<u32>::for_threshold(256, target);
            assert!(
                (index.threshold() - target).abs() < 0.05,
                "asked {target}, got {} ({} bands × {} rows)",
                index.threshold(),
                index.bands(),
                index.rows()
            );
        }
        let nan = MinHashIndex::<u32>::for_threshold(128, f64::NAN);
        assert!((nan.threshold() - 0.5).abs() < 0.1);
    }

    #[test]
    fn probability_is_an_s_curve() {
        let index = MinHashIndex::<u32>::new(128, 16);
        assert!(index.probability(0.0).abs() < f64::EPSILON);
        assert!((index.probability(1.0) - 1.0).abs() < f64::EPSILON);
        assert!(index.probability(0.3) < 0.01);
        assert!(index.probability(0.9) > 0.99);
        assert!(index.probability(0.6) < index.probability(0.8));
        assert!(index.probability(-1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn an_identical_set_is_always_a_candidate() {
        let mut index = MinHashIndex::new(64, 8);
        index.insert("a", set(0..500, 64)).unwrap();
        index.insert("b", set(10_000..10_500, 64)).unwrap();
        assert_eq!(index.len(), 2);
        assert_eq!(index.candidates(&set(0..500, 64)).unwrap(), vec![&"a"]);
    }

    #[test]
    fn similar_sets_are_found_and_unrelated_ones_are_not_compared() {
        let mut index = MinHashIndex::for_threshold(128, 0.5);
        for doc in 0..200_u64 {
            let start = doc * 1_000;
            index.insert(doc, set(start..start + 1_000, 128)).unwrap();
        }
        // Shares 900 of 1100 keys with doc 42: Jaccard ≈ 0.82.
        let query = set(42_100..43_100, 128);
        let candidates = index.candidates(&query).unwrap();
        assert!(candidates.contains(&&42));
        assert!(
            candidates.len() < 10,
            "{} of 200 entries were candidates",
            candidates.len()
        );
        let hits = index.similar(&query, 0.7).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(*hits[0].0, 42);
        assert!(hits[0].1 > 0.7);
    }

    #[test]
    fn similar_ranks_the_closest_first() {
        let mut index = MinHashIndex::for_threshold(256, 0.4);
        index.insert("half", set(300..1_300, 256)).unwrap();
        index.insert("same", set(0..1_000, 256)).unwrap();
        index.insert("most", set(100..1_100, 256)).unwrap();
        let hits = index.similar(&set(0..1_000, 256), 0.2).unwrap();
        let keys: Vec<&str> = hits.iter().map(|(key, _)| **key).collect();
        assert_eq!(keys, ["same", "most", "half"]);
        assert!(hits.windows(2).all(|pair| pair[0].1 >= pair[1].1));
    }

    #[test]
    fn a_key_stored_twice_is_two_entries() {
        let mut index = MinHashIndex::new(32, 4);
        index.insert(7, set(0..100, 32)).unwrap();
        index.insert(7, set(0..100, 32)).unwrap();
        assert_eq!(index.candidates(&set(0..100, 32)).unwrap(), vec![&7, &7]);
    }

    #[test]
    fn mismatched_slots_are_refused() {
        let mut index = MinHashIndex::new(64, 8);
        let wrong = set(0..10, 128);
        let err = index.insert(1, wrong.clone()).unwrap_err();
        assert_eq!(
            err,
            SlotMismatch {
                expected: 64,
                found: 128
            }
        );
        assert!(index.is_empty());
        assert_eq!(index.candidates(&wrong).unwrap_err(), err);
        assert_eq!(index.similar(&wrong, 0.5).unwrap_err(), err);
    }

    #[test]
    fn an_empty_index_finds_nothing() {
        let index = MinHashIndex::<u8>::new(64, 8);
        assert!(index.is_empty());
        assert!(index.candidates(&set(0..10, 64)).unwrap().is_empty());
        assert!(index.similar(&set(0..10, 64), 0.0).unwrap().is_empty());
    }

    #[test]
    fn near_duplicate_text_is_found() {
        let mut index = MinHashIndex::for_threshold(128, 0.5);
        let posts = [
            "The quick brown fox jumps over the lazy dog while the cat sleeps by the warm fire",
            "Quarterly revenue grew eleven percent on strong subscription renewals in Europe",
            "Our new release adds dark mode, faster search and a redesigned settings page",
        ];
        for (id, post) in posts.iter().enumerate() {
            index.insert(id, MinHash::of_text(post, 2, 128)).unwrap();
        }
        let reworded = MinHash::of_text(
            "the quick brown fox JUMPS over the lazy dog, while the cat naps by the warm fire!",
            2,
            128,
        );
        let hits = index.similar(&reworded, 0.5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(*hits[0].0, 0);
    }
}
