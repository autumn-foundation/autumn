use vstd::prelude::*;

verus! {

// The devtools row join (invariant I4).
//
// The runtime is `Row::merge` and `RowTable::ingest` in
// `crates/autumn-devtools-core/src/join.rs`. The panel hears about one
// request from three sources in any order: the network log, the page probe,
// and the server. Each source fills one field of the request's row.
//
// A key is `(boot, request id)`; a field's payload is opaque (`u64`). The
// proofs show:
//
// - Merging two rows of one key takes each field from the side that has it,
//   and two rows of different keys (two requests, or one request id in two
//   server runs) never merge.
// - When the two sides fill disjoint fields, merge is commutative.
// - Merge is associative and idempotent.
// - Adding one source's fact to a row that lacks it gives the same row as
//   merging a one-fact row, so facts can arrive in any order.
//
// The proptests `i4_merge_laws` and `i4_arrival_order_does_not_matter`
// check the same rules on the runtime.

pub struct Key {
    pub boot: u64,
    pub id: u64,
}

pub struct Row {
    pub key: Key,
    pub browser: Option<u64>,
    pub swap: Option<u64>,
    pub server: Option<u64>,
}

pub open spec fn or(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    if a is Some {
        a
    } else {
        b
    }
}

/// `None` when the keys differ.
pub open spec fn merge(a: Row, b: Row) -> Option<Row> {
    if a.key == b.key {
        Some(
            Row {
                key: a.key,
                browser: or(a.browser, b.browser),
                swap: or(a.swap, b.swap),
                server: or(a.server, b.server),
            },
        )
    } else {
        None
    }
}

/// No field is filled on both sides.
pub open spec fn disjoint(a: Row, b: Row) -> bool {
    &&& !(a.browser is Some && b.browser is Some)
    &&& !(a.swap is Some && b.swap is Some)
    &&& !(a.server is Some && b.server is Some)
}

fn or_exec(a: Option<u64>, b: Option<u64>) -> (r: Option<u64>)
    ensures
        r == or(a, b),
{
    match a {
        Some(v) => Some(v),
        None => b,
    }
}

/// The runtime merge, proved equal to `merge`.
pub fn merge_exec(a: Row, b: Row) -> (r: Option<Row>)
    ensures
        r == merge(a, b),
{
    if a.key.boot == b.key.boot && a.key.id == b.key.id {
        Some(
            Row {
                key: a.key,
                browser: or_exec(a.browser, b.browser),
                swap: or_exec(a.swap, b.swap),
                server: or_exec(a.server, b.server),
            },
        )
    } else {
        None
    }
}

/// Rows of two keys never merge.
pub proof fn merge_needs_one_key(a: Row, b: Row)
    ensures
        a.key != b.key ==> merge(a, b) is None,
{
}

/// Disjoint rows merge the same either way round.
pub proof fn merge_comm(a: Row, b: Row)
    requires
        disjoint(a, b),
    ensures
        merge(a, b) == merge(b, a),
{
}

/// Grouping does not matter.
pub proof fn merge_assoc(a: Row, b: Row, c: Row)
    ensures
        (match merge(a, b) {
            Some(ab) => merge(ab, c),
            None => None,
        }) == (match merge(b, c) {
            Some(bc) => merge(a, bc),
            None => None,
        }),
{
}

/// A row merged with itself is itself.
pub proof fn merge_idem(a: Row)
    ensures
        merge(a, a) == Some(a),
{
}

/// Which field a fact fills.
pub enum Source {
    Browser,
    Swap,
    Server,
}

pub open spec fn has_fact(r: Row, s: Source) -> bool {
    match s {
        Source::Browser => r.browser is Some,
        Source::Swap => r.swap is Some,
        Source::Server => r.server is Some,
    }
}

/// A row holding one fact.
pub open spec fn single(key: Key, s: Source, v: u64) -> Row {
    Row {
        key,
        browser: if s is Browser {
            Some(v)
        } else {
            None
        },
        swap: if s is Swap {
            Some(v)
        } else {
            None
        },
        server: if s is Server {
            Some(v)
        } else {
            None
        },
    }
}

/// What `RowTable::ingest` does to an existing row: fill the field when it
/// is empty, drop the fact when it is not.
pub open spec fn ingest(r: Row, s: Source, v: u64) -> Row {
    if has_fact(r, s) {
        r
    } else {
        match s {
            Source::Browser => Row { browser: Some(v), ..r },
            Source::Swap => Row { swap: Some(v), ..r },
            Source::Server => Row { server: Some(v), ..r },
        }
    }
}

/// Ingesting into a row that lacks the source is merging a one-fact row,
/// and the two are disjoint, so by `merge_comm` and `merge_assoc` the order
/// of arrival never changes the row.
pub proof fn ingest_is_disjoint_merge(r: Row, s: Source, v: u64)
    requires
        !has_fact(r, s),
    ensures
        disjoint(r, single(r.key, s, v)),
        merge(r, single(r.key, s, v)) == Some(ingest(r, s, v)),
{
}

/// A second fact from the same source leaves the row as it was.
pub proof fn ingest_drops_a_duplicate(r: Row, s: Source, v: u64)
    requires
        has_fact(r, s),
    ensures
        ingest(r, s, v) == r,
{
}

/// Two facts from two sources commute.
pub proof fn ingest_commutes(r: Row, s1: Source, v1: u64, s2: Source, v2: u64)
    requires
        !has_fact(r, s1),
        !has_fact(r, s2),
        !(s1 == s2),
    ensures
        ingest(ingest(r, s1, v1), s2, v2) == ingest(ingest(r, s2, v2), s1, v1),
{
}

fn main() {
}

} // verus!
