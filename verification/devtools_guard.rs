use vstd::prelude::*;

verus! {

// The devtools localhost guard (invariant I5).
//
// The runtime is `check` in `crates/autumn-devtools-core/src/guard.rs`. It is
// the only barrier between another website and the SQL, query strings and
// stacks the dev server records. A request may read the protocol exactly
// when:
//
// 1. its host name (the `Host` header without its port, lower-cased) is
//    `localhost`, `127.0.0.1`, `[::1]`, a `*.localhost` or `*.test` name, or
//    a name the app allowed;
// 2. it carries the marker header `X-Autumn-Devtools: 1`; and
// 3. its `Origin` is absent, the server's own origin, or an allowed browser
//    extension.
//
// Parsing the header strings is tested in the runtime crate. Here the host
// name is a byte sequence and the other two rules arrive as their parsed
// outcome. The proofs show:
//
// - `has_label_suffix_exec` decides `has_label_suffix`: the name ends in
//   `.{suffix}` with a non-empty last label before it.
// - `check` accepts exactly when `allowed` holds, and its refusal names the
//   first rule that failed.
// - A rebinding name such as `localhost.evil.example` is not a local name.

pub open spec fn dot() -> u8 {
    46u8
}

pub open spec fn localhost() -> Seq<u8> {
    seq![108u8, 111u8, 99u8, 97u8, 108u8, 104u8, 111u8, 115u8, 116u8]
}

pub open spec fn test_tld() -> Seq<u8> {
    seq![116u8, 101u8, 115u8, 116u8]
}

/// `127.0.0.1`
pub open spec fn loopback_v4() -> Seq<u8> {
    seq![49u8, 50u8, 55u8, 46u8, 48u8, 46u8, 48u8, 46u8, 49u8]
}

/// `[::1]`
pub open spec fn loopback_v6() -> Seq<u8> {
    seq![91u8, 58u8, 58u8, 49u8, 93u8]
}

/// `name` is `{label}.{suffix}` where `label` is not empty and does not end
/// in a dot.
pub open spec fn has_label_suffix(name: Seq<u8>, suffix: Seq<u8>) -> bool {
    let n = name.len();
    let k = suffix.len();
    &&& n >= k + 2
    &&& name.subrange(n - k, n as int) == suffix
    &&& name[n - k - 1] == dot()
    &&& name[n - k - 2] != dot()
}

/// The names allowed with no configuration.
pub open spec fn is_default_local(name: Seq<u8>) -> bool {
    ||| name == localhost()
    ||| name == loopback_v4()
    ||| name == loopback_v6()
    ||| has_label_suffix(name, localhost())
    ||| has_label_suffix(name, test_tld())
}

/// The `Origin` header, after parsing.
pub enum Origin {
    Absent,
    SameOrigin,
    /// A `chrome-extension://{id}` origin. `allowed` is whether the id is on
    /// `[dev] devtools_extension_ids`, or that list is empty.
    Extension { allowed: bool },
    /// Any other site, `null`, or a malformed origin.
    Other,
}

pub open spec fn origin_ok(o: Origin) -> bool {
    match o {
        Origin::Absent => true,
        Origin::SameOrigin => true,
        Origin::Extension { allowed } => allowed,
        Origin::Other => false,
    }
}

/// The rule I5 states.
pub open spec fn allowed(name: Seq<u8>, extra_host: bool, marker: bool, origin: Origin) -> bool {
    &&& (is_default_local(name) || extra_host)
    &&& marker
    &&& origin_ok(origin)
}

pub enum Denial {
    Host,
    Marker,
    Origin,
}

fn bytes_eq(a: &Vec<u8>, b: &Vec<u8>) -> (r: bool)
    ensures
        r == (a@ == b@),
{
    if a.len() != b.len() {
        return false;
    }
    let mut i: usize = 0;
    while i < a.len()
        invariant
            a.len() == b.len(),
            0 <= i <= a.len(),
            forall|j: int| 0 <= j < i ==> a@[j] == b@[j],
        decreases a.len() - i,
    {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    assert(a@ =~= b@);
    true
}

/// Decides `has_label_suffix`.
pub fn has_label_suffix_exec(name: &Vec<u8>, suffix: &Vec<u8>) -> (r: bool)
    ensures
        r == has_label_suffix(name@, suffix@),
{
    let n = name.len();
    let k = suffix.len();
    if k > n || n - k < 2 {
        return false;
    }
    let start = n - k;
    let mut i: usize = 0;
    while i < k
        invariant
            n == name.len(),
            k == suffix.len(),
            start == n - k,
            start >= 2,
            0 <= i <= k,
            forall|j: int| 0 <= j < i ==> name@[start + j] == suffix@[j],
        decreases k - i,
    {
        if name[start + i] != suffix[i] {
            assert(name@.subrange(start as int, n as int)[i as int] != suffix@[i as int]);
            return false;
        }
        i += 1;
    }
    assert(name@.subrange(start as int, n as int) =~= suffix@);
    name[start - 1] == 46u8 && name[start - 2] != 46u8
}

pub fn is_default_local_exec(name: &Vec<u8>) -> (r: bool)
    ensures
        r == is_default_local(name@),
{
    let lh: Vec<u8> = vec![108u8, 111u8, 99u8, 97u8, 108u8, 104u8, 111u8, 115u8, 116u8];
    let test: Vec<u8> = vec![116u8, 101u8, 115u8, 116u8];
    let v4: Vec<u8> = vec![49u8, 50u8, 55u8, 46u8, 48u8, 46u8, 48u8, 46u8, 49u8];
    let v6: Vec<u8> = vec![91u8, 58u8, 58u8, 49u8, 93u8];
    assert(lh@ =~= localhost());
    assert(test@ =~= test_tld());
    assert(v4@ =~= loopback_v4());
    assert(v6@ =~= loopback_v6());
    bytes_eq(name, &lh) || bytes_eq(name, &v4) || bytes_eq(name, &v6)
        || has_label_suffix_exec(name, &lh) || has_label_suffix_exec(name, &test)
}

/// The runtime decision: host, then marker, then origin.
pub fn check(name: &Vec<u8>, extra_host: bool, marker: bool, origin: Origin) -> (r: Result<
    (),
    Denial,
>)
    ensures
        r is Ok <==> allowed(name@, extra_host, marker, origin),
        r == Err::<(), Denial>(Denial::Host) <==> !(is_default_local(name@) || extra_host),
        r == Err::<(), Denial>(Denial::Marker) <==> (is_default_local(name@) || extra_host)
            && !marker,
{
    if !(is_default_local_exec(name) || extra_host) {
        return Err(Denial::Host);
    }
    if !marker {
        return Err(Denial::Marker);
    }
    match origin {
        Origin::Absent => Ok(()),
        Origin::SameOrigin => Ok(()),
        Origin::Extension { allowed } => if allowed {
            Ok(())
        } else {
            Err(Denial::Origin)
        },
        Origin::Other => Err(Denial::Origin),
    }
}

/// A name whose last byte is not `t` (the last byte of both `localhost` and
/// `test`) and that is not a loopback literal is not a local name. That covers
/// rebinding names such as `localhost.evil.example`.
pub proof fn a_name_not_ending_in_t_is_not_local(name: Seq<u8>)
    requires
        name.len() > 0,
        name[name.len() - 1] != 116u8,
        name != loopback_v4(),
        name != loopback_v6(),
    ensures
        !is_default_local(name),
{
    if name == localhost() {
        assert(name[name.len() - 1] == 116u8);
    }
    if has_label_suffix(name, localhost()) {
        let n = name.len();
        assert(name.subrange(n - 9, n as int)[8] == localhost()[8]);
    }
    if has_label_suffix(name, test_tld()) {
        let n = name.len();
        assert(name.subrange(n - 4, n as int)[3] == test_tld()[3]);
    }
}

fn main() {
}

} // verus!
