use vstd::prelude::*;

verus! {

// The start block of each heap-order retention batch (issue #3889).
//
// `next_start` models `next_start` in
// `crates/autumn-web/src/data_retention/heap_cursor.rs`. A batch selects at most
// `limit` stale rows at or after its start block, and deletes them. `deleted` is
// the count it deleted. `last` is the highest block it selected. The SQL filter
// `ctid >= start` makes `last` at least `start` when the batch selected a row.

/// The start block of the next batch, or `None` when the pass is complete.
pub open spec fn next(start: nat, deleted: nat, last: nat, limit: nat) -> Option<nat> {
    if deleted == 0 && start == 0 {
        None
    } else if deleted < limit {
        Some(0)
    } else {
        Some(last)
    }
}

/// The runtime rule, with the types of the runtime.
pub fn next_start(start: u32, deleted: u64, last: u32, limit: u64) -> (r: Option<u32>)
    requires
        0 < limit,
        deleted <= limit,
        0 < deleted ==> start <= last,
    ensures
        r is None <==> next(start as nat, deleted as nat, last as nat, limit as nat) is None,
        r matches Some(b) ==> next(start as nat, deleted as nat, last as nat, limit as nat)
            == Some(b as nat),
{
    if deleted == 0 && start == 0 {
        None
    } else if deleted < limit {
        Some(0)
    } else {
        Some(last)
    }
}

/// The pass ends only after a batch from block 0 deletes nothing. That batch
/// reads the full table, so this is the stop rule of a sweep with no start block.
pub proof fn lemma_done_only_after_an_empty_full_batch(
    start: nat,
    deleted: nat,
    last: nat,
    limit: nat,
)
    requires
        next(start, deleted, last, limit) is None,
    ensures
        start == 0,
        deleted == 0,
{
}

/// In a lap the start block never goes back. A new lap starts at block 0.
pub proof fn lemma_start_moves_forward_or_restarts(
    start: nat,
    deleted: nat,
    last: nat,
    limit: nat,
)
    requires
        0 < limit,
        deleted <= limit,
        0 < deleted ==> start <= last,
    ensures
        next(start, deleted, last, limit) matches Some(b) ==> (b == 0 || (start <= b
            && deleted == limit)),
{
}

/// An empty batch starts a new lap at block 0, and an empty batch from block 0
/// ends the pass. So two empty batches in a row end the pass, and a pass has at
/// most one more empty batch than batches that deleted rows.
pub proof fn lemma_two_empty_batches_end_the_pass(start: nat, last: nat, limit: nat)
    requires
        0 < limit,
    ensures
        next(start, 0, last, limit) is None || next(start, 0, last, limit) == Some(0nat),
        next(0, 0, last, limit) is None,
{
}

/// A short batch selected every stale row it could see at or after its start
/// block. The next batch starts at block 0, so a row that a wrapped scan or a
/// concurrent update put before the start block is read by the next lap.
pub proof fn lemma_short_batch_starts_a_new_lap(start: nat, deleted: nat, last: nat, limit: nat)
    requires
        0 < limit,
        deleted < limit,
        !(deleted == 0 && start == 0),
    ensures
        next(start, deleted, last, limit) == Some(0nat),
{
}

fn main() {}

} // verus!
