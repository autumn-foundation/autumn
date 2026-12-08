//! The start block of each heap-order batch (#3889).
//!
//! A heap-order batch selects stale rows at or after its start block. Postgres
//! 14 and later can read them in block order with a Tid Range Scan. A full
//! batch moves the start to the highest block that it selected, so the next
//! batch does not read again the pages that earlier batches emptied.
//!
//! A sequential scan can start in the middle of the table and wrap
//! (`synchronize_seqscans`). A concurrent update can move a stale row before
//! the start block. So a short batch starts a new lap at block 0. The pass ends
//! only when a batch from block 0 deletes nothing, which is the stop rule of a
//! sweep with no start block.
//!
//! `verification/retention_heap_cursor.rs` is a copy of [`next_start`] with a
//! Verus spec and proofs. Change the two together.

/// A Postgres heap block number (`BlockNumber`, 32 bits).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct HeapBlock(u32);

impl HeapBlock {
    /// The first block of the table. Each pass starts here.
    pub(super) const FIRST: Self = Self(0);

    /// The block of a tuple id in its text form, `(block,offset)`. `None` if
    /// the text is not a tuple id.
    pub(super) fn of_tid(tid: &str) -> Option<Self> {
        let (block, offset) = tid.strip_prefix('(')?.strip_suffix(')')?.split_once(',')?;
        offset.parse::<u16>().ok()?;
        block.parse().ok().map(Self)
    }

    /// The first tuple id of this block, in text form: the SQL `$3` of a
    /// heap-order `SELECT`.
    pub(super) fn first_tid(self) -> String {
        format!("({},0)", self.0)
    }
}

/// What one batch did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BatchResult {
    /// The rows that the batch selected.
    pub(super) selected: u64,
    /// The rows that the batch deleted. A row that changed after the select
    /// is not deleted, so this can be less than `selected`.
    pub(super) deleted: u64,
    /// The highest block that the batch selected. `None` for an index-order
    /// batch, for an empty batch, and for a tuple id that does not parse.
    pub(super) last: Option<HeapBlock>,
}

/// The start block of the next batch, or `None` when the pass is complete.
///
/// `limit` is the batch size. The pass ends on rows deleted, as a sweep with no
/// start block does. The start moves on rows selected: the select read every
/// stale row up to `last`, and a row that it selected but did not delete has a
/// new tuple id, which a later lap reads. A full batch with no `last`, or with
/// a `last` before `start`, starts a new lap. That is always safe.
pub(super) fn next_start(start: HeapBlock, batch: BatchResult, limit: u64) -> Option<HeapBlock> {
    if batch.deleted == 0 && start == HeapBlock::FIRST {
        return None;
    }
    match batch.last {
        Some(last) if batch.selected >= limit && last >= start => Some(last),
        _ => Some(HeapBlock::FIRST),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const LIMIT: u64 = 500;

    fn block(n: u32) -> HeapBlock {
        HeapBlock(n)
    }

    /// A batch that deleted each row that it selected.
    fn clean(rows: u64, last: Option<u32>) -> BatchResult {
        BatchResult {
            selected: rows,
            deleted: rows,
            last: last.map(block),
        }
    }

    #[test]
    fn the_pass_ends_only_after_an_empty_batch_from_block_0() {
        assert_eq!(next_start(HeapBlock::FIRST, clean(0, None), LIMIT), None);
        assert_eq!(
            next_start(block(7), clean(0, None), LIMIT),
            Some(HeapBlock::FIRST),
            "an empty batch after block 0 starts a new lap"
        );
    }

    #[test]
    fn a_short_batch_starts_a_new_lap() {
        assert_eq!(
            next_start(block(7), clean(3, Some(9)), LIMIT),
            Some(HeapBlock::FIRST)
        );
        assert_eq!(
            next_start(HeapBlock::FIRST, clean(3, Some(9)), LIMIT),
            Some(HeapBlock::FIRST),
            "a short batch from block 0 does not end the pass: rows can move"
        );
    }

    #[test]
    fn a_full_batch_moves_to_its_last_block() {
        assert_eq!(
            next_start(block(7), clean(LIMIT, Some(12)), LIMIT),
            Some(block(12))
        );
        assert_eq!(
            next_start(block(7), clean(LIMIT, Some(7)), LIMIT),
            Some(block(7))
        );
    }

    #[test]
    fn a_full_select_moves_on_when_some_rows_changed_before_the_delete() {
        let changed = BatchResult {
            selected: LIMIT,
            deleted: LIMIT - 3,
            last: Some(block(12)),
        };
        assert_eq!(next_start(block(7), changed, LIMIT), Some(block(12)));
    }

    #[test]
    fn a_full_select_from_block_0_that_deletes_nothing_ends_the_pass() {
        let changed = BatchResult {
            selected: LIMIT,
            deleted: 0,
            last: Some(block(12)),
        };
        assert_eq!(
            next_start(HeapBlock::FIRST, changed, LIMIT),
            None,
            "the same stop rule as an index-order batch; the count reports `truncated`"
        );
    }

    #[test]
    fn a_full_batch_with_no_usable_last_block_starts_a_new_lap() {
        assert_eq!(
            next_start(block(7), clean(LIMIT, None), LIMIT),
            Some(HeapBlock::FIRST)
        );
        assert_eq!(
            next_start(block(7), clean(LIMIT, Some(6)), LIMIT),
            Some(HeapBlock::FIRST),
            "a block before the start breaks the SQL filter; restart, do not go back"
        );
    }

    #[test]
    fn a_tuple_id_names_its_block() {
        assert_eq!(HeapBlock::of_tid("(0,1)"), Some(block(0)));
        assert_eq!(HeapBlock::of_tid("(12,34)"), Some(block(12)));
        assert_eq!(HeapBlock::of_tid("(4294967295,1)"), Some(block(u32::MAX)));
        for bad in [
            "",
            "(",
            "12,34",
            "(12)",
            "(x,1)",
            "(-1,1)",
            "(4294967296,1)",
            "(1,2",
        ] {
            assert_eq!(HeapBlock::of_tid(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_start_block_is_the_first_tuple_id_of_the_block() {
        assert_eq!(block(0).first_tid(), "(0,0)");
        assert_eq!(block(48_741).first_tid(), "(48741,0)");
    }

    /// A concurrent update of up to `rows` stale rows. It gives each row a new
    /// tuple id in block `to`. The rows stay stale.
    #[derive(Debug, Clone, Copy, Default)]
    struct Update {
        to: usize,
        rows: u64,
    }

    /// Move up to `rows` stale rows from block `from` to block `to`.
    fn update(stale: &mut [u64], from: usize, Update { to, rows }: Update) {
        let blocks = stale.len();
        let rows = rows.min(stale[from % blocks]);
        stale[from % blocks] -= rows;
        stale[to % blocks] += rows;
    }

    /// One batch over a model heap: `stale[b]` stale rows sit in block `b`. The
    /// scan starts at block `rotation` and wraps, as a synchronized sequential
    /// scan does; `rotation == 0` is block order, as a Tid Range Scan reads. It
    /// keeps blocks at or after `start` and selects at most `limit` rows.
    /// Before the delete, `during` updates selected rows, but at most all but
    /// one: a batch from block 0 that deletes nothing ends the pass.
    fn batch(
        stale: &mut [u64],
        start: HeapBlock,
        rotation: usize,
        limit: u64,
        during: Update,
    ) -> BatchResult {
        let blocks = stale.len();
        let rotation = rotation % blocks;
        let mut selected = 0;
        let mut last = None;
        for b in (rotation..blocks).chain(0..rotation) {
            let at = block(u32::try_from(b).expect("a small model heap"));
            if at < start || selected == limit {
                continue;
            }
            let take = stale[b].min(limit - selected);
            if take > 0 {
                stale[b] -= take;
                selected += take;
                last = last.max(Some(at));
            }
        }
        let changed = during.rows.min(selected.saturating_sub(1));
        stale[during.to % blocks] += changed;
        BatchResult {
            selected,
            deleted: selected - changed,
            last,
        }
    }

    /// Run one pass over `heap`. Before batch `i`, `between[i]` moves rows from
    /// its block; during batch `i`, `during[i]` changes selected rows. Returns
    /// the rows deleted. Fails after `bound` batches, or if the last batch is
    /// not an empty one from block 0.
    fn pass(
        heap: &mut [u64],
        rotations: &[usize],
        limit: u64,
        between: &[(usize, Update)],
        during: &[Update],
        bound: usize,
    ) -> Result<u64, TestCaseError> {
        let mut start = HeapBlock::FIRST;
        let mut batches = 0;
        let mut removed = 0;
        loop {
            prop_assert!(batches < bound, "more than {bound} batches");
            if let Some(&(from, moved)) = between.get(batches) {
                update(heap, from, moved);
            }
            let rotation = rotations[batches % rotations.len()];
            let changed = during.get(batches).copied().unwrap_or_default();
            let result = batch(heap, start, rotation, limit, changed);
            batches += 1;
            removed += result.deleted;
            match next_start(start, result, limit) {
                Some(next) => start = next,
                None => {
                    prop_assert_eq!((start, result.deleted), (HeapBlock::FIRST, 0));
                    return Ok(removed);
                }
            }
        }
    }

    fn updates(blocks: usize) -> impl Strategy<Value = Update> {
        (0..blocks, 0u64..40).prop_map(|(to, rows)| Update { to, rows })
    }

    proptest! {
        #[test]
        fn a_pass_deletes_every_stale_row_in_bounded_batches(
            stale in prop::collection::vec(0u64..40, 1..200),
            rotations in prop::collection::vec(0usize..200, 1..16),
            limit in 1u64..64,
        ) {
            let mut heap = stale.clone();
            let total: u64 = stale.iter().sum();
            let full_batches = usize::try_from(total / limit).expect("a small model heap");
            let removed = pass(&mut heap, &rotations, limit, &[], &[], 2 * full_batches + 3)?;
            prop_assert_eq!(removed, total);
            prop_assert!(heap.iter().all(|&rows| rows == 0));
        }

        #[test]
        fn a_pass_deletes_every_stale_row_that_concurrent_updates_move(
            stale in prop::collection::vec(0u64..40, 1..200),
            rotations in prop::collection::vec(0usize..200, 1..16),
            limit in 1u64..64,
            between in prop::collection::vec((0usize..200, updates(200)), 0..12),
            during in prop::collection::vec(updates(200), 0..12),
        ) {
            let mut heap = stale.clone();
            let total: u64 = stale.iter().sum();
            let full_batches = usize::try_from(total / limit).expect("a small model heap");
            // Each update can cost the rest of a lap and one more lap.
            let updates = between.len().max(during.len());
            let bound = (updates + 2) * (2 * full_batches + 3);
            let removed = pass(&mut heap, &rotations, limit, &between, &during, bound)?;
            prop_assert_eq!(removed, total);
            prop_assert!(heap.iter().all(|&rows| rows == 0));
        }
    }
}
