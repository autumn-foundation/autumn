use vstd::prelude::*;

verus! {

// The devtools record buffer (invariants I1 and I6).
//
// The runtime is `RingBuffer` in `crates/autumn-devtools-core/src/ring.rs`.
// The dev server pushes one record per request; the panel resumes its event
// stream from the last sequence number it saw. Only the sequence numbers
// matter to these rules, so the model keeps those and drops the payload.
//
// The proofs show:
//
// - I1: the buffer holds at most `cap` numbers; a push gets the next number,
//   strictly above every number held; a full buffer drops only its oldest
//   number; and the held numbers are one contiguous run that ends just below
//   `next_seq`.
// - I6: resuming after a cursor returns exactly the held numbers above it,
//   from one start index on, and a gap that names exactly the numbers above
//   the cursor that are no longer held.
//
// The proptests `i1_bounded_increasing_oldest_evicted` and
// `i6_resume_never_skips_silently` check the same rules on the runtime.

pub struct Ring {
    pub cap: usize,
    pub seqs: Vec<u64>,
    pub next_seq: u64,
}

impl Ring {
    /// The held numbers are `next_seq - len .. next_seq`, in order.
    pub open spec fn inv(&self) -> bool {
        &&& self.cap > 0
        &&& self.seqs@.len() <= self.cap
        &&& self.next_seq >= 1
        &&& self.seqs@.len() < self.next_seq
        &&& forall|i: int|
            0 <= i < self.seqs@.len() ==> #[trigger] self.seqs@[i] == self.next_seq
                - self.seqs@.len() + i
    }

    /// I1's ordering facts follow from the contiguous run.
    pub proof fn inv_orders(&self)
        requires
            self.inv(),
        ensures
            forall|i: int, j: int|
                0 <= i < j < self.seqs@.len() ==> self.seqs@[i] < self.seqs@[j],
            forall|i: int| 0 <= i < self.seqs@.len() ==> #[trigger] self.seqs@[i] < self.next_seq,
            forall|i: int| 0 <= i < self.seqs@.len() ==> #[trigger] self.seqs@[i] >= 1,
    {
        assert forall|i: int, j: int| 0 <= i < j < self.seqs@.len() implies self.seqs@[i]
            < self.seqs@[j] by {
            assert(self.seqs@[i] == self.next_seq - self.seqs@.len() + i);
            assert(self.seqs@[j] == self.next_seq - self.seqs@.len() + j);
        }
        assert forall|i: int| 0 <= i < self.seqs@.len() implies #[trigger] self.seqs@[i]
            < self.next_seq by {
            assert(self.seqs@[i] == self.next_seq - self.seqs@.len() + i);
        }
        assert forall|i: int| 0 <= i < self.seqs@.len() implies #[trigger] self.seqs@[i]
            >= 1 by {
            assert(self.seqs@[i] == self.next_seq - self.seqs@.len() + i);
        }
    }

    /// An empty buffer of capacity `cap`; the first push gets 1.
    pub fn new(cap: usize) -> (r: Ring)
        requires
            cap > 0,
        ensures
            r.inv(),
            r.seqs@.len() == 0,
            r.next_seq == 1,
            r.cap == cap,
    {
        Ring { cap, seqs: Vec::new(), next_seq: 1 }
    }

    /// I1 for one push. Takes the buffer by value and returns it with the
    /// number it handed out.
    pub fn push(self) -> (out: (Ring, u64))
        requires
            self.inv(),
            self.next_seq < u64::MAX,
        ensures
            out.0.inv(),
            out.0.cap == self.cap,
            out.1 == self.next_seq,
            out.0.next_seq == out.1 + 1,
            out.0.seqs@.last() == out.1,
            out.0.seqs@.len() as int == if self.seqs@.len() < self.cap {
                self.seqs@.len() + 1int
            } else {
                self.cap as int
            },
            // Only the oldest is evicted: the survivors are a suffix of the
            // old numbers, followed by the new one.
            out.0.seqs@ == (if self.seqs@.len() < self.cap {
                self.seqs@
            } else {
                self.seqs@.subrange(1, self.seqs@.len() as int)
            }).push(out.1),
    {
        let seq = self.next_seq;
        let cap = self.cap;
        let ghost before = self.seqs@;
        let mut seqs = self.seqs;
        if seqs.len() >= cap {
            seqs.remove(0);
            assert(seqs@ =~= before.subrange(1, before.len() as int));
        }
        let ghost kept = seqs@;
        seqs.push(seq);
        assert(seqs@ =~= kept.push(seq));
        let r = Ring { cap, seqs, next_seq: seq + 1 };
        assert forall|i: int| 0 <= i < r.seqs@.len() implies #[trigger] r.seqs@[i]
            == r.next_seq - r.seqs@.len() + i by {
            if i < r.seqs@.len() - 1 {
                if before.len() < cap {
                    assert(r.seqs@[i] == before[i]);
                } else {
                    assert(r.seqs@[i] == before[i + 1]);
                }
            }
        }
        (r, seq)
    }

    /// I6: where a client resuming after `after` starts, and what it lost.
    ///
    /// Returns `(start, gap)`. The client is sent `seqs[start..]`. When `gap`
    /// is true it is also told that `after + 1 ..= seqs[0] - 1` were evicted.
    pub fn since(&self, after: u64) -> (r: (usize, bool))
        requires
            self.inv(),
            after < self.next_seq,
        ensures
            r.0 <= self.seqs@.len(),
            // Everything from `start` on is above the cursor ...
            forall|i: int| r.0 <= i < self.seqs@.len() ==> #[trigger] self.seqs@[i] > after,
            // ... and everything before it is not.
            forall|i: int| 0 <= i < r.0 ==> #[trigger] self.seqs@[i] <= after,
            // The gap is reported exactly when a number above the cursor is
            // no longer held.
            self.seqs@.len() > 0 ==> (r.1 <==> after + 1 < self.seqs@[0]),
            self.seqs@.len() == 0 ==> !r.1,
    {
        proof {
            self.inv_orders();
        }
        let len = self.seqs.len();
        if len == 0 {
            return (0, false);
        }
        let oldest = self.seqs[0];
        assert(oldest == self.next_seq - len);
        if after < oldest {
            let gap = after + 1 < oldest;
            assert forall|i: int| 0 <= i < self.seqs@.len() implies #[trigger] self.seqs@[i]
                > after by {
                assert(self.seqs@[i] == self.next_seq - self.seqs@.len() + i);
            }
            (0, gap)
        } else {
            // `oldest <= after < next_seq`: the cursor is held, at `after - oldest`.
            let start = (after - oldest + 1) as usize;
            assert forall|i: int| start <= i < self.seqs@.len() implies #[trigger] self.seqs@[i]
                > after by {
                assert(self.seqs@[i] == self.next_seq - self.seqs@.len() + i);
            }
            assert forall|i: int| 0 <= i < start implies #[trigger] self.seqs@[i] <= after by {
                assert(self.seqs@[i] == self.next_seq - self.seqs@.len() + i);
            }
            (start, false)
        }
    }
}

fn main() {
}

} // verus!
