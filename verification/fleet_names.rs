use vstd::prelude::*;

verus! {

// The names of the fleets of one app (issue #3826).
//
// The runtime is `FleetName`, `replica_base` and `qualify_tombstone_key` in
// `crates/autumn-web/src/fleet_layout.rs`. The fleet of `[database.fleet]` is the default
// fleet: it ships under `<root>/fleet/`, as before. A fleet with the name
// `n` ships under `<root>/fleets/<n>/fleet/`. A name and a key name hold no
// `/`. The default fleet keeps a tombstone under its key name `k`. The fleet
// `n` keeps it under `n/k`.
//
// Here a key is a sequence of bytes. The proofs show:
//
// - No replica key is under the prefix of the default fleet and under the
//   prefix of a named fleet.
// - No replica key is under the prefixes of two fleets with different
//   names.
// - Two fleets never write the same tombstone key: the qualified key gives
//   back the fleet and the key name.
//
// The unit tests `fleet_names_follow_the_rule`,
// `named_fleets_ship_under_their_own_prefix` and
// `tombstone_keys_of_two_fleets_never_meet` check the same rules on the
// runtime.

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

/// `fleet`.
pub open spec fn fleet_segment() -> Seq<u8> {
    seq![102u8, 108u8, 101u8, 101u8, 116u8]
}

/// `fleets`.
pub open spec fn fleets_segment() -> Seq<u8> {
    seq![102u8, 108u8, 101u8, 101u8, 116u8, 115u8]
}

/// `replica_base`: the root of the default fleet is the replication root.
/// The root of the fleet `n` is `<root>/fleets/<n>`.
pub open spec fn base(root: Seq<u8>, name: Option<Seq<u8>>) -> Seq<u8> {
    match name {
        None => root,
        Some(n) => child(child(root, fleets_segment()), n),
    }
}

/// The prefix of every replica key of a fleet: `<base>/fleet/`.
pub open spec fn prefix(root: Seq<u8>, name: Option<Seq<u8>>) -> Seq<u8> {
    dir(child(base(root, name), fleet_segment()))
}

/// `qualify_tombstone_key`.
pub open spec fn qualify(name: Option<Seq<u8>>, key: Seq<u8>) -> Seq<u8> {
    match name {
        None => key,
        Some(n) => child(n, key),
    }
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

/// A key under `p/<x>/` is under `p/<x>`'s own `dir`: the same statement
/// one level up. A key under `p/<x>/<y>/` is under `p/<x>/`.
proof fn under_the_parent(p: Seq<u8>, x: Seq<u8>, y: Seq<u8>, key: Seq<u8>)
    requires
        starts_with(key, dir(child(child(p, x), y))),
    ensures
        starts_with(key, dir(child(p, x))),
{
    the_rest_starts_with_the_name(child(p, x), y, key);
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

proof fn the_segments_hold_no_slash()
    ensures
        no_slash(fleet_segment()),
        no_slash(fleets_segment()),
        fleet_segment() != fleets_segment(),
{
    assert(fleet_segment().len() != fleets_segment().len());
}

/// A key under the prefix of a named fleet is under `<root>/fleets/`.
proof fn a_named_key_is_under_fleets(root: Seq<u8>, n: Seq<u8>, key: Seq<u8>)
    requires
        starts_with(key, prefix(root, Some(n))),
    ensures
        starts_with(key, dir(child(child(root, fleets_segment()), n))),
        starts_with(key, dir(child(root, fleets_segment()))),
{
    let b = child(child(root, fleets_segment()), n);
    the_rest_starts_with_the_name(b, fleet_segment(), key);
    under_the_parent(root, fleets_segment(), n, key);
}

/// No key is under the prefix of the default fleet and under the prefix of
/// a named fleet.
pub proof fn the_default_fleet_and_a_named_fleet_never_meet(
    root: Seq<u8>,
    n: Seq<u8>,
    key: Seq<u8>,
)
    requires
        starts_with(key, prefix(root, Some(n))),
    ensures
        !starts_with(key, prefix(root, None)),
{
    a_named_key_is_under_fleets(root, n, key);
    the_rest_starts_with_the_name(root, fleets_segment(), key);
    the_segments_hold_no_slash();
    if starts_with(key, prefix(root, None)) {
        the_rest_starts_with_the_name(root, fleet_segment(), key);
        one_first_segment(rest(key, root), fleet_segment(), fleets_segment());
    }
}

/// No key is under the prefixes of two fleets with different names.
pub proof fn two_named_fleets_never_meet(root: Seq<u8>, n: Seq<u8>, m: Seq<u8>, key: Seq<u8>)
    requires
        no_slash(n),
        no_slash(m),
        n != m,
        starts_with(key, prefix(root, Some(n))),
    ensures
        !starts_with(key, prefix(root, Some(m))),
{
    a_named_key_is_under_fleets(root, n, key);
    let f = child(root, fleets_segment());
    the_rest_starts_with_the_name(f, n, key);
    if starts_with(key, prefix(root, Some(m))) {
        a_named_key_is_under_fleets(root, m, key);
        the_rest_starts_with_the_name(f, m, key);
        one_first_segment(rest(key, f), n, m);
    }
}

/// `n/k` holds a `/` at the length of `n`.
proof fn a_qualified_key_has_a_slash(n: Seq<u8>, k: Seq<u8>)
    ensures
        child(n, k).len() == n.len() + 1 + k.len(),
        child(n, k)[n.len() as int] == slash(),
        starts_with(child(n, k), dir(n)),
        child(n, k).subrange(n.len() as int + 1, child(n, k).len() as int) == k,
{
    let c = child(n, k);
    assert(dir(n)[n.len() as int] == slash());
    assert(c[n.len() as int] == dir(n)[n.len() as int]);
    assert(c.subrange(0, dir(n).len() as int) =~= dir(n));
    assert(c.subrange(n.len() as int + 1, c.len() as int) =~= k);
}

/// Two fleets never write one tombstone key. The qualified key gives back
/// the fleet and the key name.
pub proof fn qualified_tombstone_keys_are_unique(
    a: Option<Seq<u8>>,
    ka: Seq<u8>,
    b: Option<Seq<u8>>,
    kb: Seq<u8>,
)
    requires
        no_slash(ka),
        no_slash(kb),
        a.is_some() ==> no_slash(a.unwrap()),
        b.is_some() ==> no_slash(b.unwrap()),
        qualify(a, ka) == qualify(b, kb),
    ensures
        a == b,
        ka == kb,
{
    match (a, b) {
        (None, None) => {},
        (None, Some(m)) => {
            a_qualified_key_has_a_slash(m, kb);
            assert(ka[m.len() as int] == slash());
        },
        (Some(n), None) => {
            a_qualified_key_has_a_slash(n, ka);
            assert(kb[n.len() as int] == slash());
        },
        (Some(n), Some(m)) => {
            a_qualified_key_has_a_slash(n, ka);
            a_qualified_key_has_a_slash(m, kb);
            one_first_segment(child(n, ka), n, m);
        },
    }
}

fn main() {
}

} // verus!
