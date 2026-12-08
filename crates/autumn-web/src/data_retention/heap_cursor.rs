//! The start block of each heap-order batch (#3889).
//!
//! A heap-order batch selects stale rows at or after its start block. Postgres
//! 14 and later read them in block order with a Tid Range Scan. A full batch
//! moves the start to the highest block that it selected, so the next batch
//! does not read again the pages that earlier batches emptied.
//!
//! A sequential scan can start in the middle of the table and wrap
//! (`synchronize_seqscans`). A concurrent update can move a stale row before
//! the start block. So a short batch starts a new lap at block 0. The pass ends
//! only when a batch from block 0 deletes nothing, which is the stop rule of a
//! sweep with no start block. `verification/retention_heap_cursor.rs` proves
//! these rules.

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

/// The start block of the next batch, or `None` when the pass is complete.
///
/// `deleted` is the count of rows the batch deleted, and `last` the highest
/// block that it selected. `limit` is the batch size. A full batch with no
/// `last`, or with a `last` before `start`, starts a new lap: that is always
/// safe.
pub(super) fn next_start(
    start: HeapBlock,
    deleted: u64,
    last: Option<HeapBlock>,
    limit: u64,
) -> Option<HeapBlock> {
    if deleted == 0 && start == HeapBlock::FIRST {
        return None;
    }
    match last {
        Some(last) if deleted >= limit && last >= start => Some(last),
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

    #[test]
    fn the_pass_ends_only_after_an_empty_batch_from_block_0() {
        assert_eq!(next_start(HeapBlock::FIRST, 0, None, LIMIT), None);
        assert_eq!(
            next_start(block(7), 0, None, LIMIT),
            Some(HeapBlock::FIRST),
            "an empty batch after block 0 starts a new lap"
        );
    }

    #[test]
    fn a_short_batch_starts_a_new_lap() {
        assert_eq!(
            next_start(block(7), 3, Some(block(9)), LIMIT),
            Some(HeapBlock::FIRST)
        );
        assert_eq!(
            next_start(HeapBlock::FIRST, 3, Some(block(9)), LIMIT),
            Some(HeapBlock::FIRST),
            "a short batch from block 0 does not end the pass: rows can move"
        );
    }

    #[test]
    fn a_full_batch_moves_to_its_last_block() {
        assert_eq!(
            next_start(block(7), LIMIT, Some(block(12)), LIMIT),
            Some(block(12))
        );
        assert_eq!(
            next_start(block(7), LIMIT, Some(block(7)), LIMIT),
            Some(block(7))
        );
    }

    #[test]
    fn a_full_batch_with_no_usable_last_block_starts_a_new_lap() {
        assert_eq!(
            next_start(block(7), LIMIT, None, LIMIT),
            Some(HeapBlock::FIRST)
        );
        assert_eq!(
            next_start(block(7), LIMIT, Some(block(6)), LIMIT),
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

    /// One batch over a model heap: `stale[b]` stale rows sit in block `b`. The
    /// scan starts at block `rotation` and wraps, as a synchronized sequential
    /// scan does; `rotation == 0` is block order, as a Tid Range Scan reads. It
    /// keeps blocks at or after `start` and selects at most `limit` rows.
    fn batch(
        stale: &mut [u64],
        start: HeapBlock,
        rotation: usize,
        limit: u64,
    ) -> (u64, Option<HeapBlock>) {
        let blocks = stale.len();
        let rotation = rotation % blocks;
        let mut deleted = 0;
        let mut last = None;
        for b in (rotation..blocks).chain(0..rotation) {
            let at = block(u32::try_from(b).expect("a small model heap"));
            if at < start || deleted == limit {
                continue;
            }
            let take = stale[b].min(limit - deleted);
            if take > 0 {
                stale[b] -= take;
                deleted += take;
                last = last.max(Some(at));
            }
        }
        (deleted, last)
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
            let bound = 2 * (total / limit) + 3;
            let mut start = HeapBlock::FIRST;
            let mut batches = 0;
            let mut removed = 0;
            let mut last_batch = None;
            loop {
                prop_assert!(batches < bound, "{batches} batches for {total} rows");
                let rotation = rotations[batches as usize % rotations.len()];
                let (deleted, last) = batch(&mut heap, start, rotation, limit);
                batches += 1;
                removed += deleted;
                last_batch = Some((start, deleted));
                match next_start(start, deleted, last, limit) {
                    Some(next) => start = next,
                    None => break,
                }
            }
            prop_assert_eq!(removed, total);
            prop_assert!(heap.iter().all(|&rows| rows == 0));
            prop_assert_eq!(last_batch, Some((HeapBlock::FIRST, 0)));
        }
    }
}
