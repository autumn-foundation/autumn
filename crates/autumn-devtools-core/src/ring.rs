//! The bounded, sequenced buffer of request records (invariants I1 and I6).
//!
//! **I1.** The buffer holds at most `capacity` items; each push gets the next
//! [`Seq`], strictly greater than every earlier one; and eviction removes only
//! the oldest item. Because every push takes the next number and only the
//! front is ever removed, the held numbers are always one contiguous run,
//! `oldest..=newest`.
//!
//! **I6.** A client that has seen everything up to `after` and asks again
//! ([`RingBuffer::since`]) gets every held item numbered above `after`, in
//! order, plus at most one [`Gap`] naming exactly the numbers it lost to
//! eviction. Nothing is silently skipped.
//!
//! `verification/devtools_ring.rs` proves I1 for `push`. The proptests below
//! check I1 and I6 on this implementation.

use std::collections::VecDeque;
use std::fmt;
use std::num::NonZeroUsize;

use crate::protocol::{Gap, Seq};

/// The buffer has handed out `u64::MAX`, so it cannot number another item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeqExhausted;

impl fmt::Display for SeqExhausted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the devtools sequence number reached u64::MAX")
    }
}

impl std::error::Error for SeqExhausted {}

/// A bounded buffer that numbers each item and drops the oldest when full.
#[derive(Debug, Clone)]
pub struct RingBuffer<T> {
    capacity: NonZeroUsize,
    items: VecDeque<(Seq, T)>,
    next_seq: Seq,
}

/// What a client resuming after a cursor receives.
#[derive(Debug, PartialEq, Eq)]
pub struct Resume<'a, T> {
    /// Numbers above the cursor that were evicted, if any.
    pub gap: Option<Gap>,
    /// Held items above the cursor, oldest first.
    pub items: Vec<(Seq, &'a T)>,
}

impl<T> RingBuffer<T> {
    /// An empty buffer that keeps at most `capacity` items. The first item
    /// gets `Seq(1)`.
    #[must_use]
    pub fn new(capacity: NonZeroUsize) -> Self {
        Self {
            capacity,
            items: VecDeque::with_capacity(capacity.get().min(1024)),
            next_seq: Seq(1),
        }
    }

    /// The most items the buffer keeps.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity.get()
    }

    /// How many items it holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether it holds nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The number the next push gets.
    #[must_use]
    pub const fn next_seq(&self) -> Seq {
        self.next_seq
    }

    /// The oldest held number.
    #[must_use]
    pub fn oldest_seq(&self) -> Option<Seq> {
        self.items.front().map(|(seq, _)| *seq)
    }

    /// The newest held number.
    #[must_use]
    pub fn newest_seq(&self) -> Option<Seq> {
        self.items.back().map(|(seq, _)| *seq)
    }

    /// Store `item`, dropping the oldest when full. Returns its number.
    ///
    /// # Errors
    ///
    /// [`SeqExhausted`] when the buffer has already numbered `u64::MAX`
    /// items. The buffer is left unchanged.
    pub fn push(&mut self, item: T) -> Result<Seq, SeqExhausted> {
        self.push_with(|_| item)
    }

    /// Store the item `make` builds from its number, dropping the oldest when
    /// full. Use it when an item records its own [`Seq`].
    ///
    /// # Errors
    ///
    /// [`SeqExhausted`] when the buffer has already numbered `u64::MAX`
    /// items. `make` is not called and the buffer is left unchanged.
    pub fn push_with(&mut self, make: impl FnOnce(Seq) -> T) -> Result<Seq, SeqExhausted> {
        let seq = self.next_seq;
        let next = seq.next().ok_or(SeqExhausted)?;
        if self.items.len() >= self.capacity.get() {
            self.items.pop_front();
        }
        self.items.push_back((seq, make(seq)));
        self.next_seq = next;
        Ok(seq)
    }

    /// The item numbered `seq`, if it is still held.
    #[must_use]
    pub fn get(&self, seq: Seq) -> Option<&T> {
        // Held numbers are contiguous (I1), so the position is an offset.
        let oldest = self.oldest_seq()?;
        let offset = usize::try_from(seq.0.checked_sub(oldest.0)?).ok()?;
        self.items.get(offset).map(|(_, item)| item)
    }

    /// The newest held item matching `pred`.
    pub fn find_newest(&self, mut pred: impl FnMut(&T) -> bool) -> Option<(Seq, &T)> {
        self.items
            .iter()
            .rev()
            .find(|(_, item)| pred(item))
            .map(|(seq, item)| (*seq, item))
    }

    /// Held items, oldest first.
    #[must_use = "iterators are lazy"]
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (Seq, &T)> + ExactSizeIterator {
        self.items.iter().map(|(seq, item)| (*seq, item))
    }

    /// Whether `after` is a cursor this buffer could have handed out: one
    /// below the next number or lower. A larger cursor came from another
    /// server run; resume such a client from [`Seq::ZERO`].
    #[must_use]
    pub fn knows(&self, after: Seq) -> bool {
        after < self.next_seq
    }

    /// Everything held above `after`, and the evicted numbers above it (I6).
    ///
    /// A cursor this buffer does not [`know`](Self::knows) gets no items and
    /// no gap; the caller decides whether to restart it from zero.
    #[must_use]
    pub fn since(&self, after: Seq) -> Resume<'_, T> {
        let Some(oldest) = self.oldest_seq() else {
            return Resume {
                gap: None,
                items: Vec::new(),
            };
        };
        if !self.knows(after) {
            return Resume {
                gap: None,
                items: Vec::new(),
            };
        }
        // `after < next_seq <= u64::MAX`, so `after + 1` cannot overflow.
        let first_wanted = Seq(after.0 + 1);
        let gap = (first_wanted < oldest).then(|| Gap {
            from: first_wanted,
            to: Seq(oldest.0 - 1),
        });
        let items = self
            .items
            .iter()
            .filter(|(seq, _)| *seq > after)
            .map(|(seq, item)| (*seq, item))
            .collect();
        Resume { gap, items }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn cap(n: usize) -> NonZeroUsize {
        NonZeroUsize::new(n).expect("non-zero")
    }

    #[test]
    fn first_push_is_seq_one() {
        let mut ring = RingBuffer::new(cap(2));
        assert_eq!(ring.push("a"), Ok(Seq(1)));
        assert_eq!(ring.oldest_seq(), Some(Seq(1)));
        assert_eq!(ring.newest_seq(), Some(Seq(1)));
    }

    #[test]
    fn a_full_buffer_drops_the_oldest() {
        let mut ring = RingBuffer::new(cap(2));
        for item in ["a", "b", "c"] {
            ring.push(item).expect("push");
        }
        assert_eq!(
            ring.iter().collect::<Vec<_>>(),
            [(Seq(2), &"b"), (Seq(3), &"c")]
        );
        assert_eq!(ring.get(Seq(1)), None);
        assert_eq!(ring.get(Seq(3)), Some(&"c"));
        assert_eq!(ring.get(Seq(4)), None);
    }

    #[test]
    fn push_with_hands_the_item_its_own_number() {
        let mut ring = RingBuffer::new(cap(3));
        ring.push_with(|seq| seq.0 * 10).expect("push");
        ring.push_with(|seq| seq.0 * 10).expect("push");
        assert_eq!(ring.get(Seq(2)), Some(&20));
    }

    #[test]
    fn an_exhausted_buffer_refuses_and_stays_unchanged() {
        let mut ring = RingBuffer::new(cap(2));
        ring.push(1).expect("push");
        ring.next_seq = Seq(u64::MAX);
        let mut called = false;
        assert_eq!(
            ring.push_with(|_| {
                called = true;
                2
            }),
            Err(SeqExhausted)
        );
        assert!(!called);
        assert_eq!(ring.len(), 1);
    }

    #[test]
    fn since_names_the_evicted_range() {
        let mut ring = RingBuffer::new(cap(2));
        for item in 1..=5 {
            ring.push(item).expect("push");
        }
        let resume = ring.since(Seq(1));
        assert_eq!(
            resume.gap,
            Some(Gap {
                from: Seq(2),
                to: Seq(3)
            })
        );
        assert_eq!(resume.items, [(Seq(4), &4), (Seq(5), &5)]);
    }

    #[test]
    fn since_an_unknown_cursor_returns_nothing() {
        let mut ring = RingBuffer::new(cap(2));
        ring.push(1).expect("push");
        assert!(!ring.knows(Seq(2)));
        let resume = ring.since(Seq(9));
        assert_eq!(resume.gap, None);
        assert!(resume.items.is_empty());
    }

    #[test]
    fn find_newest_prefers_the_latest_match() {
        let mut ring = RingBuffer::new(cap(4));
        for item in ["x", "y", "x"] {
            ring.push(item).expect("push");
        }
        assert_eq!(ring.find_newest(|i| *i == "x"), Some((Seq(3), &"x")));
        assert_eq!(ring.find_newest(|i| *i == "z"), None);
    }

    proptest! {
        /// I1: bounded, strictly increasing, contiguous, and only the oldest
        /// is ever evicted.
        #[test]
        fn i1_bounded_increasing_oldest_evicted(capacity in 1usize..8, pushes in 0usize..40) {
            let mut ring = RingBuffer::new(cap(capacity));
            for n in 0..pushes {
                let before: Vec<Seq> = ring.iter().map(|(s, _)| s).collect();
                let seq = ring.push(n).expect("push");
                prop_assert_eq!(seq, Seq(n as u64 + 1));
                let after: Vec<Seq> = ring.iter().map(|(s, _)| s).collect();
                prop_assert!(after.len() <= capacity);
                prop_assert!(after.windows(2).all(|w| w[1].0 == w[0].0 + 1));
                prop_assert_eq!(after.last().copied(), Some(seq));
                // Every survivor was held before, and the dropped ones are a
                // prefix of what was held.
                let kept = &after[..after.len() - 1];
                prop_assert!(before.ends_with(kept));
            }
        }

        /// I6: the gap and the items together cover every number above the
        /// cursor up to the newest, once each, in order.
        #[test]
        fn i6_resume_never_skips_silently(capacity in 1usize..6, pushes in 0u64..30, cursor in 0u64..32) {
            let mut ring = RingBuffer::new(cap(capacity));
            for n in 0..pushes {
                ring.push(n).expect("push");
            }
            let resume = ring.since(Seq(cursor));
            if !ring.knows(Seq(cursor)) || pushes == 0 {
                prop_assert!(resume.items.is_empty());
                prop_assert_eq!(resume.gap, None);
                return Ok(());
            }
            let mut covered: Vec<u64> = Vec::new();
            if let Some(gap) = resume.gap {
                prop_assert!(gap.from <= gap.to);
                covered.extend(gap.from.0..=gap.to.0);
            }
            covered.extend(resume.items.iter().map(|(s, _)| s.0));
            let expected: Vec<u64> = (cursor + 1..=pushes).collect();
            prop_assert_eq!(covered, expected);
            // The payload of each item is the one pushed under that number.
            for (seq, item) in &resume.items {
                prop_assert_eq!(**item, seq.0 - 1);
            }
        }
    }
}
