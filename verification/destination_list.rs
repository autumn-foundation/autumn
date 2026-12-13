use vstd::prelude::*;

verus! {

// The prune rule of `FileDestination::list` in
// `crates/autumn-web/src/replication/destination.rs` (issue #3918).
//
// The walk starts at the root. It goes into a directory only when
// `may_hold(dir, prefix)` is true. The proofs show that the rule never
// skips a directory that holds a key with the prefix. So the walk lists the
// same keys as a walk of the full tree, filtered by the prefix.
//
// A key is a sequence of characters. `dir` is the key of a directory, with
// no `/` at the end. A key in that directory, at any depth, is `dir/rest`.

/// `a` is a prefix of `b`. This is `str::starts_with`, with the
/// arguments in the other order.
pub open spec fn is_prefix(a: Seq<char>, b: Seq<char>) -> bool {
    a.len() <= b.len() && b.subrange(0, a.len() as int) =~= a
}

/// The key of `dir`, then `/`.
pub open spec fn dir_mark(dir: Seq<char>) -> Seq<char> {
    dir.push('/')
}

/// `may_hold` in the walk: `dir/` starts with `prefix`, or `prefix` starts
/// with `dir/`.
pub open spec fn may_hold(dir: Seq<char>, prefix: Seq<char>) -> bool {
    is_prefix(prefix, dir_mark(dir)) || is_prefix(dir_mark(dir), prefix)
}

/// Two prefixes of one sequence: one is a prefix of the other.
pub proof fn lemma_prefixes_nest(a: Seq<char>, b: Seq<char>, k: Seq<char>)
    requires
        is_prefix(a, k),
        is_prefix(b, k),
    ensures
        is_prefix(a, b) || is_prefix(b, a),
{
    if a.len() <= b.len() {
        assert(b.subrange(0, a.len() as int) =~= k.subrange(0, a.len() as int));
    } else {
        assert(a.subrange(0, b.len() as int) =~= k.subrange(0, b.len() as int));
    }
}

/// `dir/` is a prefix of each key in `dir`.
pub proof fn lemma_dir_mark_is_prefix(dir: Seq<char>, rest: Seq<char>)
    ensures
        is_prefix(dir_mark(dir), dir_mark(dir) + rest),
{
    let key = dir_mark(dir) + rest;
    assert(key.subrange(0, dir_mark(dir).len() as int) =~= dir_mark(dir));
}

/// The main result. If a key in `dir` starts with the prefix, the walk goes
/// into `dir`. This holds at each depth: a key in a subdirectory of `dir` is
/// also a key in `dir`.
pub proof fn lemma_prune_keeps_every_match(dir: Seq<char>, rest: Seq<char>, prefix: Seq<char>)
    requires
        is_prefix(prefix, dir_mark(dir) + rest),
    ensures
        may_hold(dir, prefix),
{
    lemma_dir_mark_is_prefix(dir, rest);
    lemma_prefixes_nest(prefix, dir_mark(dir), dir_mark(dir) + rest);
}

/// The same result, the other way: when the walk skips `dir`, no key in
/// `dir` has the prefix.
pub proof fn lemma_skipped_dir_holds_no_match(dir: Seq<char>, rest: Seq<char>, prefix: Seq<char>)
    requires
        !may_hold(dir, prefix),
    ensures
        !is_prefix(prefix, dir_mark(dir) + rest),
{
    if is_prefix(prefix, dir_mark(dir) + rest) {
        lemma_prune_keeps_every_match(dir, rest, prefix);
    }
}

/// The walk skips a sibling. With the prefix `a/`, the walk does not go
/// into `b`.
pub proof fn lemma_sibling_is_skipped()
    ensures
        !may_hold(seq!['b'], seq!['a', '/']),
{
    let dir = seq!['b'];
    let prefix = seq!['a', '/'];
    assert(dir_mark(dir) =~= seq!['b', '/']);
    assert(dir_mark(dir).subrange(0, 2)[0] == 'b');
    assert(prefix.subrange(0, 2)[0] == 'a');
}

fn main() {}

} // verus!
