//! Joining what the browser, the page and the server know about one request
//! (invariants I4 and I7).
//!
//! The panel learns about a request from three sources, in any order: the
//! devtools network log (`browser`), the page probe's htmx swap record
//! (`swap`), and the server's protocol feed (`server`). Each is keyed by the
//! request's `X-Request-Id` within one server run, so a [`RowKey`] is the pair
//! `(BootId, RequestId)`.
//!
//! **I4.** [`Row::merge`] takes each field from whichever side has it. When
//! the two sides fill disjoint fields it is commutative, associative and
//! idempotent, so the arrival order never changes the row. [`RowTable`]
//! keeps the fields disjoint by dropping a second message from the same
//! source for the same key, and it never merges rows of two boots.
//!
//! **I7.** A [`RowTable`] holds at most its capacity
//! ([`crate::protocol::MAX_PANEL_ROWS`] in the panel) and evicts the row that
//! arrived first.
//!
//! `verification/devtools_join.rs` proves the I4 lemmas; the proptests below
//! check I4 and I7 on this implementation.

use std::collections::{HashMap, VecDeque};
use std::num::NonZeroUsize;

use crate::protocol::{BootId, RequestId};

/// Identifies one request across the three sources.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RowKey {
    /// The server run that served the request.
    pub boot: BootId,
    /// The request's `X-Request-Id`.
    pub id: RequestId,
}

/// Which source a fact came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    /// The devtools network log.
    Browser,
    /// The page probe's htmx swap record.
    Swap,
    /// The server's protocol feed.
    Server,
}

/// One fact about a request, from one source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part<B, S, R> {
    /// From the network log.
    Browser(B),
    /// From the page probe.
    Swap(S),
    /// From the server.
    Server(R),
}

impl<B, S, R> Part<B, S, R> {
    /// The source of this fact.
    pub const fn source(&self) -> Source {
        match self {
            Self::Browser(_) => Source::Browser,
            Self::Swap(_) => Source::Swap,
            Self::Server(_) => Source::Server,
        }
    }
}

/// Everything known about one request so far.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row<B, S, R> {
    /// Which request.
    pub key: RowKey,
    /// The network-log entry.
    pub browser: Option<B>,
    /// The swap record.
    pub swap: Option<S>,
    /// The server record.
    pub server: Option<R>,
}

impl<B, S, R> Row<B, S, R> {
    /// A row with nothing known yet.
    #[must_use]
    pub const fn empty(key: RowKey) -> Self {
        Self {
            key,
            browser: None,
            swap: None,
            server: None,
        }
    }

    /// A row holding one fact.
    #[must_use]
    pub fn from_part(key: RowKey, part: Part<B, S, R>) -> Self {
        let mut row = Self::empty(key);
        match part {
            Part::Browser(b) => row.browser = Some(b),
            Part::Swap(s) => row.swap = Some(s),
            Part::Server(r) => row.server = Some(r),
        }
        row
    }

    /// Whether this row already holds a fact from `source`.
    pub const fn has(&self, source: Source) -> bool {
        match source {
            Source::Browser => self.browser.is_some(),
            Source::Swap => self.swap.is_some(),
            Source::Server => self.server.is_some(),
        }
    }

    /// Combine two rows of one request, field by field, preferring `self`.
    /// `None` when the keys differ: rows of two requests, or of two boots,
    /// never merge.
    #[must_use]
    pub fn merge(self, other: Self) -> Option<Self> {
        if self.key != other.key {
            return None;
        }
        Some(Self {
            key: self.key,
            browser: self.browser.or(other.browser),
            swap: self.swap.or(other.swap),
            server: self.server.or(other.server),
        })
    }
}

/// What [`RowTable::ingest`] did with a fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ingested {
    /// The fact started a new row.
    New,
    /// The fact filled an empty field of an existing row.
    Merged,
    /// The row already had a fact from this source; the new one was dropped.
    Duplicate,
}

/// The panel's rows, in arrival order, bounded (I7).
#[derive(Debug, Clone)]
pub struct RowTable<B, S, R> {
    capacity: NonZeroUsize,
    order: VecDeque<RowKey>,
    rows: HashMap<RowKey, Row<B, S, R>>,
}

impl<B, S, R> RowTable<B, S, R> {
    /// An empty table keeping at most `capacity` rows.
    #[must_use]
    pub fn new(capacity: NonZeroUsize) -> Self {
        Self {
            capacity,
            order: VecDeque::new(),
            rows: HashMap::new(),
        }
    }

    /// How many rows it holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.order.len()
    }

    /// Whether it holds none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    /// The row for `key`.
    #[must_use]
    pub fn get(&self, key: &RowKey) -> Option<&Row<B, S, R>> {
        self.rows.get(key)
    }

    /// Rows in arrival order, oldest first.
    pub fn iter(&self) -> impl Iterator<Item = &Row<B, S, R>> {
        self.order.iter().filter_map(|key| self.rows.get(key))
    }

    /// Add one fact. A new key that overflows the table evicts the row that
    /// arrived first.
    pub fn ingest(&mut self, key: RowKey, part: Part<B, S, R>) -> Ingested {
        if let Some(row) = self.rows.get_mut(&key) {
            if row.has(part.source()) {
                return Ingested::Duplicate;
            }
            match part {
                Part::Browser(b) => row.browser = Some(b),
                Part::Swap(s) => row.swap = Some(s),
                Part::Server(r) => row.server = Some(r),
            }
            return Ingested::Merged;
        }
        if self.order.len() >= self.capacity.get()
            && let Some(oldest) = self.order.pop_front()
        {
            self.rows.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.rows.insert(key.clone(), Row::from_part(key, part));
        Ingested::New
    }

    /// Drop every row.
    pub fn clear(&mut self) {
        self.order.clear();
        self.rows.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    type TestRow = Row<u8, u8, u8>;

    fn key(boot: &str, id: &str) -> RowKey {
        RowKey {
            boot: BootId(boot.to_owned()),
            id: RequestId(id.to_owned()),
        }
    }

    fn cap(n: usize) -> NonZeroUsize {
        NonZeroUsize::new(n).expect("non-zero")
    }

    #[test]
    fn rows_of_two_boots_never_merge() {
        let a: TestRow = Row::from_part(key("b1", "r"), Part::Server(1));
        let b: TestRow = Row::from_part(key("b2", "r"), Part::Browser(2));
        assert_eq!(a.merge(b), None);
    }

    #[test]
    fn ingest_fills_each_source_once() {
        let mut table: RowTable<u8, u8, u8> = RowTable::new(cap(4));
        let k = key("b", "r");
        assert_eq!(table.ingest(k.clone(), Part::Server(1)), Ingested::New);
        assert_eq!(table.ingest(k.clone(), Part::Browser(2)), Ingested::Merged);
        assert_eq!(
            table.ingest(k.clone(), Part::Server(9)),
            Ingested::Duplicate
        );
        let row = table.get(&k).expect("row");
        assert_eq!(
            (row.browser, row.swap, row.server),
            (Some(2), None, Some(1))
        );
    }

    #[test]
    fn the_same_request_id_in_a_new_boot_is_a_new_row() {
        let mut table: RowTable<u8, u8, u8> = RowTable::new(cap(4));
        table.ingest(key("b1", "r"), Part::Server(1));
        assert_eq!(table.ingest(key("b2", "r"), Part::Server(2)), Ingested::New);
        assert_eq!(table.len(), 2);
    }

    #[test]
    fn clear_drops_everything() {
        let mut table: RowTable<u8, u8, u8> = RowTable::new(cap(4));
        table.ingest(key("b", "r"), Part::Swap(1));
        table.clear();
        assert!(table.is_empty());
        assert_eq!(table.iter().count(), 0);
    }

    fn arb_row() -> impl Strategy<Value = TestRow> {
        (
            prop::option::of(any::<u8>()),
            prop::option::of(any::<u8>()),
            prop::option::of(any::<u8>()),
        )
            .prop_map(|(browser, swap, server)| Row {
                key: key("b", "r"),
                browser,
                swap,
                server,
            })
    }

    fn disjoint(a: &TestRow, b: &TestRow) -> bool {
        !(a.browser.is_some() && b.browser.is_some()
            || a.swap.is_some() && b.swap.is_some()
            || a.server.is_some() && b.server.is_some())
    }

    proptest! {
        /// I4: merge of disjoint rows is commutative and associative; merge
        /// with itself is the identity.
        #[test]
        fn i4_merge_laws(a in arb_row(), b in arb_row(), c in arb_row()) {
            prop_assert_eq!(a.clone().merge(a.clone()), Some(a.clone()));
            if disjoint(&a, &b) {
                prop_assert_eq!(a.clone().merge(b.clone()), b.clone().merge(a.clone()));
            }
            let left = a.clone().merge(b.clone()).and_then(|ab| ab.merge(c.clone()));
            let right = b.merge(c).and_then(|bc| a.merge(bc));
            prop_assert_eq!(left, right);
        }

        /// I4 on the table: any arrival order of one fact per source per key
        /// gives the same rows.
        #[test]
        fn i4_arrival_order_does_not_matter(
            facts in prop::collection::vec((0u8..4, 0u8..3, any::<u8>()), 0..12),
            seed in any::<u64>(),
        ) {
            // One fact per (request, source): later duplicates are dropped
            // before shuffling, as the table would drop them.
            let mut seen = std::collections::HashSet::new();
            let facts: Vec<_> = facts.into_iter().filter(|(r, s, _)| seen.insert((*r, *s))).collect();
            let mut shuffled = facts.clone();
            // A deterministic Fisher-Yates driven by the seed.
            let mut state = seed | 1;
            for i in (1..shuffled.len()).rev() {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let j = usize::try_from(state % (i as u64 + 1)).unwrap_or(0);
                shuffled.swap(i, j);
            }
            let build = |order: &[(u8, u8, u8)]| {
                let mut table: RowTable<u8, u8, u8> = RowTable::new(cap(16));
                for (r, s, v) in order {
                    let part = match s { 0 => Part::Browser(*v), 1 => Part::Swap(*v), _ => Part::Server(*v) };
                    table.ingest(key("b", &r.to_string()), part);
                }
                let mut rows: Vec<TestRow> = table.iter().cloned().collect();
                rows.sort_by(|x, y| x.key.cmp(&y.key));
                rows
            };
            prop_assert_eq!(build(&facts), build(&shuffled));
        }

        /// I7: the table never exceeds its capacity and evicts the row that
        /// arrived first.
        #[test]
        fn i7_bounded_and_evicts_the_oldest(capacity in 1usize..6, ids in prop::collection::vec(0u16..20, 0..40)) {
            let mut table: RowTable<u8, u8, u8> = RowTable::new(cap(capacity));
            let mut arrivals: Vec<u16> = Vec::new();
            for id in ids {
                if table.ingest(key("b", &id.to_string()), Part::Server(0)) == Ingested::New {
                    arrivals.push(id);
                }
                prop_assert!(table.len() <= capacity);
                let start = arrivals.len().saturating_sub(capacity);
                let expected: Vec<String> = arrivals[start..].iter().map(ToString::to_string).collect();
                let held: Vec<String> = table.iter().map(|r| r.key.id.0.clone()).collect();
                prop_assert_eq!(held, expected);
            }
        }
    }
}
