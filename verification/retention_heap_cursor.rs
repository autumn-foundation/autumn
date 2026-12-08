use vstd::prelude::*;

verus! {

// The start block of each heap-order retention batch (issue #3889).
//
// `next_start` is a copy of `next_start` in
// `crates/autumn-web/src/data_retention/heap_cursor.rs`, with the fields of its
// `BatchResult` as arguments. Change the two together. A batch selects at most
// `limit` stale rows at or after its start block, and deletes some of them.
// `selected` and `deleted` count those rows. `last` is the highest block it
// selected. The SQL filter `ctid >= start` makes `last` at least `start` when
// the batch selected a row. The runtime also starts a new lap when `last` is
// unknown or before `start`; that fallback is not modelled here.

/// The start block of the next batch, or `None` when the pass is complete.
pub open spec fn next(start: nat, selected: nat, deleted: nat, last: nat, limit: nat) -> Option<nat> {
    if deleted == 0 && start == 0 {
        None
    } else if selected < limit {
        Some(0)
    } else {
        Some(last)
    }
}

/// What the SQL of one batch guarantees.
pub open spec fn batch_ok(start: nat, selected: nat, deleted: nat, last: nat, limit: nat) -> bool {
    &&& 0 < limit
    &&& selected <= limit
    &&& deleted <= selected
    &&& 0 < selected ==> start <= last
}

/// The runtime rule, with the types of the runtime.
pub fn next_start(start: u32, selected: u64, deleted: u64, last: u32, limit: u64) -> (r: Option<u32>)
    requires
        batch_ok(start as nat, selected as nat, deleted as nat, last as nat, limit as nat),
    ensures
        r is None <==> next(start as nat, selected as nat, deleted as nat, last as nat, limit as nat) is None,
        r matches Some(b) ==> next(start as nat, selected as nat, deleted as nat, last as nat, limit as nat)
            == Some(b as nat),
{
    if deleted == 0 && start == 0 {
        None
    } else if selected < limit {
        Some(0)
    } else {
        Some(last)
    }
}

/// The pass ends only after a batch from block 0 deletes nothing. A batch from
/// block 0 reads the full table, so this is the stop rule of a sweep with no
/// start block.
pub proof fn lemma_done_only_after_an_empty_batch_from_block_0(
    start: nat,
    selected: nat,
    deleted: nat,
    last: nat,
    limit: nat,
)
    requires
        next(start, selected, deleted, last, limit) is None,
    ensures
        start == 0,
        deleted == 0,
{
}

/// In a lap the start block never goes back. It moves only after a full select.
/// A new lap starts at block 0.
pub proof fn lemma_start_moves_forward_or_restarts(
    start: nat,
    selected: nat,
    deleted: nat,
    last: nat,
    limit: nat,
)
    requires
        batch_ok(start, selected, deleted, last, limit),
    ensures
        next(start, selected, deleted, last, limit) matches Some(b) ==> (b == 0 || (start <= b
            && selected == limit)),
{
}

/// An empty batch starts a new lap at block 0, and an empty batch from block 0
/// ends the pass. So two empty batches in a row end the pass.
pub proof fn lemma_two_empty_batches_end_the_pass(start: nat, last: nat, limit: nat)
    requires
        0 < limit,
    ensures
        next(start, 0, 0, last, limit) is None || next(start, 0, 0, last, limit) == Some(0nat),
        next(0, 0, 0, last, limit) is None,
{
}

/// A short select read every stale row that it could see at or after its start
/// block. The next batch starts at block 0, so the next lap reads a row that a
/// wrapped scan or a concurrent update put before the start block.
pub proof fn lemma_short_batch_starts_a_new_lap(
    start: nat,
    selected: nat,
    deleted: nat,
    last: nat,
    limit: nat,
)
    requires
        0 < limit,
        selected < limit,
        !(deleted == 0 && start == 0),
    ensures
        next(start, selected, deleted, last, limit) == Some(0nat),
{
}

fn main() {}

} // verus!
