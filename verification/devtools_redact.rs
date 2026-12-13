use vstd::prelude::*;

verus! {

// Devtools redaction (invariant I3).
//
// The runtime is `redact_pairs` in
// `crates/autumn-devtools-core/src/redact.rs`. Before a request record leaves
// the dev server, the value of every pair whose key the app's
// `ParameterFilter` matches becomes `[FILTERED]`.
//
// Keys and values are opaque here: a key is a `u64` id, the filter is the
// list of filtered key ids, and `FILTERED` is one distinguished value. The
// proofs show:
//
// - The output has the same length and the same keys, in the same order.
// - Every value under a filtered key is `FILTERED`.
// - Every value under another key is unchanged.
// - Redacting the output again changes nothing.
//
// The proptests `i3_redact_pairs` and `i3_redact_query` check the same rules
// on the runtime.

pub const FILTERED: u64 = 0;

pub struct Pair {
    pub key: u64,
    pub value: u64,
}

pub open spec fn is_filtered(filter: Seq<u64>, key: u64) -> bool {
    filter.contains(key)
}

/// What one pair becomes.
pub open spec fn redact_one(filter: Seq<u64>, p: Pair) -> Pair {
    Pair {
        key: p.key,
        value: if is_filtered(filter, p.key) {
            FILTERED
        } else {
            p.value
        },
    }
}

/// What the runtime returns.
pub open spec fn redact(filter: Seq<u64>, pairs: Seq<Pair>) -> Seq<Pair> {
    pairs.map_values(|p: Pair| redact_one(filter, p))
}

/// The key list holds `key`.
fn contains(filter: &Vec<u64>, key: u64) -> (found: bool)
    ensures
        found == is_filtered(filter@, key),
{
    let mut i: usize = 0;
    while i < filter.len()
        invariant
            0 <= i <= filter.len(),
            forall|j: int| 0 <= j < i ==> filter@[j] != key,
        decreases filter.len() - i,
    {
        if filter[i] == key {
            assert(filter@[i as int] == key);
            return true;
        }
        i += 1;
    }
    assert(!filter@.contains(key));
    false
}

/// The runtime loop, proved equal to `redact`.
pub fn redact_pairs(filter: &Vec<u64>, pairs: &Vec<Pair>) -> (out: Vec<Pair>)
    ensures
        out@ == redact(filter@, pairs@),
{
    let mut out: Vec<Pair> = Vec::new();
    let mut i: usize = 0;
    while i < pairs.len()
        invariant
            0 <= i <= pairs.len(),
            out@.len() == i,
            forall|j: int| 0 <= j < i ==> #[trigger] out@[j] == redact_one(filter@, pairs@[j]),
        decreases pairs.len() - i,
    {
        let key = pairs[i].key;
        let value = if contains(filter, key) {
            FILTERED
        } else {
            pairs[i].value
        };
        out.push(Pair { key, value });
        i += 1;
    }
    assert(out@ =~= redact(filter@, pairs@));
    out
}

/// Same length, same keys in the same order; filtered values are `FILTERED`
/// and the rest are unchanged.
pub proof fn redact_keeps_keys_and_scrubs(filter: Seq<u64>, pairs: Seq<Pair>)
    ensures
        redact(filter, pairs).len() == pairs.len(),
        forall|i: int|
            0 <= i < pairs.len() ==> (#[trigger] redact(filter, pairs)[i]).key == pairs[i].key,
        forall|i: int|
            0 <= i < pairs.len() && is_filtered(filter, pairs[i].key) ==> (
            #[trigger] redact(filter, pairs)[i]).value == FILTERED,
        forall|i: int|
            0 <= i < pairs.len() && !is_filtered(filter, pairs[i].key) ==> (
            #[trigger] redact(filter, pairs)[i]).value == pairs[i].value,
{
}

/// Redacting twice is redacting once.
pub proof fn redact_is_idempotent(filter: Seq<u64>, pairs: Seq<Pair>)
    ensures
        redact(filter, redact(filter, pairs)) == redact(filter, pairs),
{
    let once = redact(filter, pairs);
    let twice = redact(filter, once);
    assert(twice.len() == once.len());
    assert forall|i: int| 0 <= i < once.len() implies #[trigger] twice[i] == once[i] by {
        assert(once[i] == redact_one(filter, pairs[i]));
        assert(twice[i] == redact_one(filter, once[i]));
    }
    assert(twice =~= once);
}

fn main() {
}

} // verus!
