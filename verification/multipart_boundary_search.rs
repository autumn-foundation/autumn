use vstd::prelude::*;

verus! {

// The boundary search `find_bytes` in
// `crates/autumn-web/src/security/multipart_scan.rs`.
//
// The search does not test each position: it moves the window by a distance
// that it reads from the last byte of the window. The proofs show that no
// position it jumps over is a match, so the result is the first match, and
// `None` means that there is no match. A wrong jump could hide the CSRF field
// or the submit token of a form.

pub open spec fn matches_at(hay: Seq<u8>, needle: Seq<u8>, at: int) -> bool {
    &&& 0 <= at
    &&& at + needle.len() <= hay.len()
    &&& hay.subrange(at, at + needle.len()) == needle
}

/// The table entry of `byte` after the loop handled the first `count` bytes of
/// the needle: the distance from the last place of `byte` in them to the end
/// of the needle, or the full length.
pub open spec fn distance(needle: Seq<u8>, byte: u8, count: nat) -> int
    decreases count,
{
    if count == 0 {
        needle.len() as int
    } else if needle[count - 1] == byte {
        needle.len() - count
    } else {
        distance(needle, byte, (count - 1) as nat)
    }
}

/// The move for a window that ends in `byte`. The table holds all bytes of the
/// needle but the last one, and an entry is not larger than 255.
pub open spec fn shift(needle: Seq<u8>, byte: u8) -> int {
    let full = distance(needle, byte, (needle.len() - 1) as nat);
    if full > 255 {
        255
    } else if full < 1 {
        1
    } else {
        full
    }
}

/// The search loop from position `at`. It ends: each move is 1 to 255, so the
/// measure goes down and does not go below zero.
pub open spec fn search(hay: Seq<u8>, needle: Seq<u8>, at: int) -> Option<int>
    decreases hay.len() + 255 - at,
{
    if at < 0 || at + needle.len() > hay.len() || needle.len() == 0 {
        None
    } else if matches_at(hay, needle, at) {
        Some(at)
    } else {
        search(hay, needle, at + shift(needle, hay[at + needle.len() - 1]))
    }
}

/// A distance is at least 1, and `byte` is not in the part of the needle after
/// the place it was measured from.
pub proof fn lemma_distance(needle: Seq<u8>, byte: u8, count: nat)
    requires
        count < needle.len(),
    ensures
        1 <= distance(needle, byte, count) <= needle.len(),
        forall|i: int|
            needle.len() - 1 - distance(needle, byte, count) < i < count ==> #[trigger] needle[i]
                != byte,
    decreases count,
{
    if count > 0 && needle[count - 1] != byte {
        lemma_distance(needle, byte, (count - 1) as nat);
    }
}

/// A move jumps over no match.
pub proof fn lemma_shift_skips_no_match(hay: Seq<u8>, needle: Seq<u8>, at: int)
    requires
        needle.len() > 0,
        0 <= at,
        at + needle.len() <= hay.len(),
    ensures
        forall|p: int|
            at < p < at + shift(needle, hay[at + needle.len() - 1]) ==> !#[trigger] matches_at(
                hay,
                needle,
                p,
            ),
{
    let byte = hay[at + needle.len() - 1];
    lemma_distance(needle, byte, (needle.len() - 1) as nat);
    assert forall|p: int| at < p < at + shift(needle, byte) implies !#[trigger] matches_at(
        hay,
        needle,
        p,
    ) by {
        if matches_at(hay, needle, p) {
            // The place in the needle that would lie on `byte`.
            let i = needle.len() - 1 - (p - at);
            assert(hay.subrange(p, p + needle.len())[i] == hay[p + i]);
            assert(needle[i] == byte);
        }
    }
}

/// The search from `at` gives the first match, when no match is before `at`.
pub proof fn search_is_sound(hay: Seq<u8>, needle: Seq<u8>, at: int)
    requires
        needle.len() > 0,
        0 <= at,
        forall|p: int| p < at ==> !#[trigger] matches_at(hay, needle, p),
    ensures
        (match search(hay, needle, at) {
            Some(found) => matches_at(hay, needle, found) && forall|p: int|
                p < found ==> !#[trigger] matches_at(hay, needle, p),
            None => forall|p: int| !#[trigger] matches_at(hay, needle, p),
        }),
    decreases hay.len() + 255 - at,
{
    if at + needle.len() <= hay.len() && !matches_at(hay, needle, at) {
        lemma_shift_skips_no_match(hay, needle, at);
        search_is_sound(hay, needle, at + shift(needle, hay[at + needle.len() - 1]));
    }
}

/// The main result. `find_bytes` starts at position 0.
pub proof fn find_bytes_is_sound(hay: Seq<u8>, needle: Seq<u8>)
    requires
        needle.len() > 0,
    ensures
        (match search(hay, needle, 0) {
            Some(found) => matches_at(hay, needle, found) && forall|p: int|
                p < found ==> !#[trigger] matches_at(hay, needle, p),
            None => forall|p: int| !#[trigger] matches_at(hay, needle, p),
        }),
{
    search_is_sound(hay, needle, 0);
}

fn main() {}

} // verus!
