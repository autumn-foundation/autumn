use vstd::prelude::*;

verus! {

// The replica key template of a fleet database.
//
// The runtime is `ReplicaKeyTemplate` in
// `crates/autumn-web/src/fleet_layout/replica_key.rs`.
// A template renders the root of one database as `<p>/<id><suf>`. `<p>` is
// the literal part before the placeholder, with `{base}` filled in. `<id>` is
// the tenant id or the five-digit slot. `<suf>` is empty, or literal segments
// that each start with `/`. Every key of the database is under `<root>/`.
//
// Here a key is a sequence of bytes. The proofs show:
//
// - Two different ids never share a key: the root of one id is never under
//   the root of another (`roots_of_two_ids_never_meet`).
// - A key gives back at most one id (`a_key_names_one_id`).
// - Every key of every database is under `<p>/`, so one listing of `<p>/`
//   finds all of them (`every_key_is_under_the_listing`).
// - When two fleets list prefixes where neither starts with the other, no
//   key is under both (`two_disjoint_listings_never_meet`).
//
// The proofs do not cover the parse rules or `check_base`. The unit tests
// in the runtime module cover them.
//
// The unit tests `replica_key_roots_are_disjoint`,
// `replica_key_member_round_trips` and `overlapping_replica_keys_are_refused`
// check the same rules on the runtime.

/// The byte `/`.
pub open spec fn slash() -> u8 {
    47u8
}

/// No byte is `/`.
pub open spec fn no_slash(s: Seq<u8>) -> bool {
    forall|i: int| 0 <= i < s.len() ==> #[trigger] s[i] != slash()
}

/// `s` starts with `p`.
pub open spec fn starts_with(s: Seq<u8>, p: Seq<u8>) -> bool {
    p.len() <= s.len() && s.subrange(0, p.len() as int) == p
}

/// `p/`.
pub open spec fn dir(p: Seq<u8>) -> Seq<u8> {
    p.push(slash())
}

/// `p/<name>`.
pub open spec fn child(p: Seq<u8>, name: Seq<u8>) -> Seq<u8> {
    dir(p) + name
}

/// The part of `key` after `p/`.
pub open spec fn rest(key: Seq<u8>, p: Seq<u8>) -> Seq<u8> {
    key.subrange(p.len() as int + 1, key.len() as int)
}

/// A suffix is empty, or it starts with `/`.
pub open spec fn valid_suffix(suf: Seq<u8>) -> bool {
    suf.len() == 0 || suf[0] == slash()
}

/// The root of the database `id`: `<p>/<id><suf>`.
pub open spec fn root(p: Seq<u8>, id: Seq<u8>, suf: Seq<u8>) -> Seq<u8> {
    child(p, id) + suf
}

/// `key` is a key of the database `id`.
pub open spec fn key_of(key: Seq<u8>, p: Seq<u8>, id: Seq<u8>, suf: Seq<u8>) -> bool {
    starts_with(key, dir(root(p, id, suf)))
}

/// When `s` starts with `p`, a byte of `p` is the byte of `s`.
proof fn starts_with_index(s: Seq<u8>, p: Seq<u8>, i: int)
    requires
        starts_with(s, p),
        0 <= i < p.len(),
    ensures
        s[i] == p[i],
{
    assert(s.subrange(0, p.len() as int)[i] == s[i]);
}

/// The bytes of `p/<x>/`: `p`, then `/`, then `x`, then `/`.
proof fn bytes_of_a_child_dir(p: Seq<u8>, x: Seq<u8>, i: int)
    requires
        0 <= i < x.len() + 1,
    ensures
        dir(child(p, x)).len() == p.len() + 1 + x.len() + 1,
        dir(child(p, x))[p.len() + 1 + i] == dir(x)[i],
        dir(child(p, x))[p.len() as int] == slash(),
{
    let dp = dir(p);
    let c = dp + x;
    assert(dp.len() == p.len() + 1);
    assert(dp[p.len() as int] == slash());
    assert(c.len() == p.len() + 1 + x.len());
    assert(c[p.len() as int] == dp[p.len() as int]);
    assert(dir(c)[p.len() as int] == c[p.len() as int]);
    if i < x.len() {
        assert(c[p.len() + 1 + i] == x[i]);
        assert(dir(c)[p.len() + 1 + i] == c[p.len() + 1 + i]);
        assert(dir(x)[i] == x[i]);
    } else {
        assert(dir(c)[p.len() + 1 + i] == slash());
        assert(dir(x)[i] == slash());
    }
}

/// A key under `p/<x>/` is under `p/`, and its rest starts with `x/`.
proof fn the_rest_starts_with_the_name(p: Seq<u8>, x: Seq<u8>, key: Seq<u8>)
    requires
        starts_with(key, dir(child(p, x))),
    ensures
        starts_with(key, dir(p)),
        starts_with(rest(key, p), dir(x)),
{
    let d = dir(child(p, x));
    let n = p.len() + 1;
    bytes_of_a_child_dir(p, x, 0);
    assert(d.len() == n + x.len() + 1);
    assert(dir(p).len() == p.len() + 1);
    assert(key.len() >= d.len());
    assert forall|i: int| 0 <= i < dir(p).len() implies key.subrange(
        0,
        dir(p).len() as int,
    )[i] == dir(p)[i] by {
        starts_with_index(key, d, i);
        if i < p.len() {
            assert(d[i] == child(p, x)[i]);
            assert(child(p, x)[i] == dir(p)[i]);
        } else {
            assert(d[i] == slash());
        }
    }
    assert(key.subrange(0, dir(p).len() as int) =~= dir(p));
    let r = rest(key, p);
    assert(r.len() == key.len() - n);
    assert(dir(x).len() == x.len() + 1);
    assert forall|i: int| 0 <= i < dir(x).len() implies r.subrange(
        0,
        dir(x).len() as int,
    )[i] == dir(x)[i] by {
        bytes_of_a_child_dir(p, x, i);
        starts_with_index(key, d, n + i);
        assert(r[i] == key[n + i]);
    }
    assert(r.subrange(0, dir(x).len() as int) =~= dir(x));
}

/// When `s` starts with `a/` and with `b/`, and neither name holds `/`, the
/// names are equal.
proof fn one_first_segment(s: Seq<u8>, a: Seq<u8>, b: Seq<u8>)
    requires
        no_slash(a),
        no_slash(b),
        starts_with(s, dir(a)),
        starts_with(s, dir(b)),
    ensures
        a == b,
{
    if a.len() < b.len() {
        starts_with_index(s, dir(a), a.len() as int);
        starts_with_index(s, dir(b), a.len() as int);
        assert(dir(a)[a.len() as int] == slash());
        assert(dir(b)[a.len() as int] == b[a.len() as int]);
        assert(b[a.len() as int] != slash());
        assert(false);
    } else if b.len() < a.len() {
        starts_with_index(s, dir(a), b.len() as int);
        starts_with_index(s, dir(b), b.len() as int);
        assert(dir(b)[b.len() as int] == slash());
        assert(dir(a)[b.len() as int] == a[b.len() as int]);
        assert(a[b.len() as int] != slash());
        assert(false);
    }
    assert(a.len() == b.len());
    assert forall|i: int| 0 <= i < a.len() implies a[i] == b[i] by {
        starts_with_index(s, dir(a), i);
        starts_with_index(s, dir(b), i);
        assert(dir(a)[i] == a[i]);
        assert(dir(b)[i] == b[i]);
    }
    assert(a =~= b);
}

/// A key of the database `id` is under `<p>/<id>/`, also with a suffix.
proof fn a_key_is_under_the_id(p: Seq<u8>, id: Seq<u8>, suf: Seq<u8>, key: Seq<u8>)
    requires
        valid_suffix(suf),
        key_of(key, p, id, suf),
    ensures
        starts_with(key, dir(child(p, id))),
{
    let c = child(p, id);
    let d = dir(root(p, id, suf));
    assert(d.len() == c.len() + suf.len() + 1);
    assert(dir(c).len() == c.len() + 1);
    assert forall|i: int| 0 <= i < dir(c).len() implies key.subrange(
        0,
        dir(c).len() as int,
    )[i] == dir(c)[i] by {
        starts_with_index(key, d, i);
        if i < c.len() {
            assert(d[i] == root(p, id, suf)[i]);
            assert(root(p, id, suf)[i] == c[i]);
            assert(dir(c)[i] == c[i]);
        } else if suf.len() == 0 {
            assert(root(p, id, suf) =~= c);
            assert(d[i] == slash());
            assert(dir(c)[i] == slash());
        } else {
            assert(d[i] == root(p, id, suf)[i]);
            assert(root(p, id, suf)[i] == suf[0]);
            assert(dir(c)[i] == slash());
        }
    }
    assert(key.subrange(0, dir(c).len() as int) =~= dir(c));
}

/// The root of one id is never under the root of another: two ids never
/// share a key.
pub proof fn roots_of_two_ids_never_meet(
    p: Seq<u8>,
    a: Seq<u8>,
    b: Seq<u8>,
    suf: Seq<u8>,
    key: Seq<u8>,
)
    requires
        no_slash(a),
        no_slash(b),
        a != b,
        valid_suffix(suf),
        key_of(key, p, a, suf),
    ensures
        !key_of(key, p, b, suf),
{
    a_key_is_under_the_id(p, a, suf, key);
    the_rest_starts_with_the_name(p, a, key);
    if key_of(key, p, b, suf) {
        a_key_is_under_the_id(p, b, suf, key);
        the_rest_starts_with_the_name(p, b, key);
        one_first_segment(rest(key, p), a, b);
    }
}

/// A key gives back at most one id.
pub proof fn a_key_names_one_id(p: Seq<u8>, a: Seq<u8>, b: Seq<u8>, suf: Seq<u8>, key: Seq<u8>)
    requires
        no_slash(a),
        no_slash(b),
        valid_suffix(suf),
        key_of(key, p, a, suf),
        key_of(key, p, b, suf),
    ensures
        a == b,
{
    if a != b {
        roots_of_two_ids_never_meet(p, a, b, suf, key);
    }
}

/// Every key of every database is under `<p>/`: one listing finds it.
pub proof fn every_key_is_under_the_listing(p: Seq<u8>, id: Seq<u8>, suf: Seq<u8>, key: Seq<u8>)
    requires
        valid_suffix(suf),
        key_of(key, p, id, suf),
    ensures
        starts_with(key, dir(p)),
{
    a_key_is_under_the_id(p, id, suf, key);
    the_rest_starts_with_the_name(p, id, key);
}

/// When a key starts with `a` and with `b`, the shorter one starts the
/// longer one.
proof fn two_prefixes_of_one_key(key: Seq<u8>, a: Seq<u8>, b: Seq<u8>)
    requires
        starts_with(key, a),
        starts_with(key, b),
        a.len() <= b.len(),
    ensures
        starts_with(b, a),
{
    assert forall|i: int| 0 <= i < a.len() implies b.subrange(0, a.len() as int)[i] == a[i] by {
        starts_with_index(key, a, i);
        starts_with_index(key, b, i);
    }
    assert(b.subrange(0, a.len() as int) =~= a);
}

/// When neither listing starts with the other, no key is under both. The
/// install check refuses two fleets whose listings overlap.
pub proof fn two_disjoint_listings_never_meet(x: Seq<u8>, y: Seq<u8>, key: Seq<u8>)
    requires
        !starts_with(x, y),
        !starts_with(y, x),
        starts_with(key, x),
    ensures
        !starts_with(key, y),
{
    if starts_with(key, y) {
        if x.len() <= y.len() {
            two_prefixes_of_one_key(key, x, y);
        } else {
            two_prefixes_of_one_key(key, y, x);
        }
    }
}

fn main() {
}

} // verus!
