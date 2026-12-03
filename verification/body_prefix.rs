use vstd::prelude::*;

verus! {

// The bounded body read `collect_body_prefix` in
// `crates/autumn-web/src/security/body_prefix.rs`.
//
// A body is a sequence of chunks. A chunk is `Some(bytes)`, or `None` for a
// read error. The proofs show that the prefix is the start of the body. They
// also show that the replay has the same bytes as the body, and fails only
// when the body fails. So the reader never gets an empty or a partial body in
// place of the real one.

pub type Chunks = Seq<Option<Seq<u8>>>;

/// The result of the read.
pub enum Collected {
    /// The body is not larger than the limit.
    Full(Seq<u8>),
    /// The body is larger than the limit. `replay` is the stream the reader
    /// gets.
    Oversized { prefix: Seq<u8>, replay: Chunks },
    /// The stream failed before the limit.
    Errored,
}

/// The bytes before the first error.
pub open spec fn bytes(s: Chunks) -> Seq<u8>
    decreases s.len(),
{
    if s.len() == 0 {
        Seq::empty()
    } else {
        match s[0] {
            Some(c) => c + bytes(s.drop_first()),
            None => Seq::empty(),
        }
    }
}

/// Whether the stream fails.
pub open spec fn fails(s: Chunks) -> bool
    decreases s.len(),
{
    if s.len() == 0 {
        false
    } else {
        match s[0] {
            Some(_) => fails(s.drop_first()),
            None => true,
        }
    }
}

/// The chunks in front of the rest of the stream: the prefix, if it is not
/// empty, then the tail of the chunk that went over the limit.
pub open spec fn leading(buf: Seq<u8>, chunk: Seq<u8>, remaining: int) -> Chunks {
    let prefix = buf + chunk.subrange(0, remaining);
    let tail = chunk.subrange(remaining, chunk.len() as int);
    if prefix.len() == 0 {
        seq![Some(tail)]
    } else {
        seq![Some(prefix), Some(tail)]
    }
}

/// The read loop, after it buffered `buf`.
pub open spec fn collect(buf: Seq<u8>, s: Chunks, limit: nat) -> Collected
    decreases s.len(),
{
    if s.len() == 0 {
        Collected::Full(buf)
    } else {
        match s[0] {
            None => Collected::Errored,
            Some(chunk) => {
                // `limit.saturating_sub(buf.len())`.
                let remaining: int = if buf.len() <= limit {
                    limit - buf.len()
                } else {
                    0
                };
                if chunk.len() > remaining {
                    Collected::Oversized {
                        prefix: buf + chunk.subrange(0, remaining),
                        replay: leading(buf, chunk, remaining) + s.drop_first(),
                    }
                } else {
                    collect(buf + chunk, s.drop_first(), limit)
                }
            }
        }
    }
}

/// When `a` does not fail, `a + b` has the bytes of `a`, then the bytes of
/// `b`. It fails only when `b` fails.
pub proof fn lemma_bytes_append(a: Chunks, b: Chunks)
    requires
        !fails(a),
    ensures
        bytes(a + b) == bytes(a) + bytes(b),
        fails(a + b) == fails(b),
    decreases a.len(),
{
    if a.len() == 0 {
        assert(a + b =~= b);
        assert(bytes(a) + bytes(b) =~= bytes(b));
    } else {
        let rest = a.drop_first();
        assert((a + b)[0] == a[0]);
        assert((a + b).drop_first() =~= rest + b);
        lemma_bytes_append(rest, b);
        match a[0] {
            Some(c) => {
                assert(c + (bytes(rest) + bytes(b)) =~= (c + bytes(rest)) + bytes(b));
            },
            None => {},
        }
    }
}

/// The leading chunks do not fail, and hold `buf + chunk`.
pub proof fn lemma_leading(buf: Seq<u8>, chunk: Seq<u8>, remaining: int)
    requires
        0 <= remaining < chunk.len(),
    ensures
        !fails(leading(buf, chunk, remaining)),
        bytes(leading(buf, chunk, remaining)) == buf + chunk,
{
    let prefix = buf + chunk.subrange(0, remaining);
    let tail = chunk.subrange(remaining, chunk.len() as int);
    assert(chunk.subrange(0, remaining) + tail =~= chunk);
    assert(prefix + tail =~= buf + chunk);

    let one: Chunks = seq![Some(tail)];
    let two: Chunks = seq![Some(prefix), Some(tail)];
    let none: Chunks = Seq::empty();
    assert(one.drop_first() =~= none);
    assert(two.drop_first() =~= one);
    assert(bytes(none) == Seq::<u8>::empty());
    assert(!fails(none));
    assert(bytes(one) == tail + bytes(none));
    assert(bytes(one) =~= tail);
    assert(!fails(one));
    assert(bytes(two) == prefix + bytes(one));
    assert(!fails(two));
    if prefix.len() == 0 {
        assert(leading(buf, chunk, remaining) == one);
        assert(prefix + tail =~= tail);
    } else {
        assert(leading(buf, chunk, remaining) == two);
    }
}

/// The read is sound for each buffer that is not larger than the limit.
pub proof fn collect_is_sound(buf: Seq<u8>, s: Chunks, limit: nat)
    requires
        buf.len() <= limit,
    ensures
        (match collect(buf, s, limit) {
            Collected::Full(b) => !fails(s) && b == buf + bytes(s) && b.len() <= limit,
            Collected::Oversized { prefix, replay } => bytes(replay) == buf + bytes(s)
                && fails(replay) == fails(s) && prefix.len() == limit && prefix
                == (buf + bytes(s)).subrange(0, limit as int),
            Collected::Errored => fails(s) && (buf + bytes(s)).len() <= limit,
        }),
    decreases s.len(),
{
    if s.len() == 0 {
        assert(buf + bytes(s) =~= buf);
    } else {
        let rest = s.drop_first();
        match s[0] {
            None => {
                assert(buf + bytes(s) =~= buf);
            },
            Some(chunk) => {
                let remaining: int = limit - buf.len();
                assert(bytes(s) == chunk + bytes(rest));
                assert(fails(s) == fails(rest));
                assert(buf + bytes(s) =~= (buf + chunk) + bytes(rest));
                if chunk.len() > remaining {
                    lemma_leading(buf, chunk, remaining);
                    lemma_bytes_append(leading(buf, chunk, remaining), rest);
                    let prefix = buf + chunk.subrange(0, remaining);
                    assert(prefix.len() == limit);
                    assert((buf + bytes(s)).len() > limit);
                    assert forall|i: int| 0 <= i < limit implies prefix[i] == (buf + bytes(
                        s,
                    ))[i] by {
                        assert((buf + bytes(s))[i] == ((buf + chunk) + bytes(rest))[i]);
                    }
                    assert(prefix =~= (buf + bytes(s)).subrange(0, limit as int));
                } else {
                    collect_is_sound(buf + chunk, rest, limit);
                }
            },
        }
    }
}

/// The main result. `collect_body_prefix` starts with an empty buffer.
///
/// - `Full`: the stream does not fail, and the bytes are the body.
/// - `Oversized`: the prefix is the first `limit` bytes of the body. The
///   replay has the same bytes as the body, and fails only when the body
///   fails.
/// - `Errored`: the stream fails before the limit.
pub proof fn collect_body_prefix_is_sound(s: Chunks, limit: nat)
    ensures
        (match collect(Seq::empty(), s, limit) {
            Collected::Full(b) => !fails(s) && b == bytes(s) && b.len() <= limit,
            Collected::Oversized { prefix, replay } => bytes(replay) == bytes(s)
                && fails(replay) == fails(s) && prefix == bytes(s).subrange(0, limit as int),
            Collected::Errored => fails(s) && bytes(s).len() <= limit,
        }),
{
    collect_is_sound(Seq::empty(), s, limit);
    assert(Seq::<u8>::empty() + bytes(s) =~= bytes(s));
}

fn main() {}

} // verus!
