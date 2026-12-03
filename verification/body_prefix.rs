use vstd::prelude::*;

verus! {

// The bounded body read `collect_body_prefix` in
// `crates/autumn-web/src/security/body_prefix.rs`.
//
// A body is a sequence of chunks. A chunk is `Some(bytes)`, or `None` for a
// read error. The CSRF, submit-token and bot-protection layers scan the prefix
// for a token, then forward the replay to the handler. The proofs show that
// the prefix is the start of the body, and that the replay has the same bytes
// and the same error as the body. Thus the handler never gets an empty or a
// cut body in place of the real one.

pub type Chunks = Seq<Option<Seq<u8>>>;

/// The result of the read.
pub enum Collected {
    /// The body is in the limit.
    Full(Seq<u8>),
    /// The body is over the limit. `replay` is the stream the handler reads.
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

/// The chunks in front of the rest of the stream: the buffered bytes, if any,
/// then the full chunk that went over the limit.
pub open spec fn leading(buf: Seq<u8>, chunk: Seq<u8>) -> Chunks {
    if buf.len() == 0 {
        seq![Some(chunk)]
    } else {
        seq![Some(buf), Some(chunk)]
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
                        replay: leading(buf, chunk) + s.drop_first(),
                    }
                } else {
                    collect(buf + chunk, s.drop_first(), limit)
                }
            }
        }
    }
}

/// Chunks that do not fail can go in front of a stream.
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
pub proof fn lemma_leading(buf: Seq<u8>, chunk: Seq<u8>)
    ensures
        !fails(leading(buf, chunk)),
        bytes(leading(buf, chunk)) == buf + chunk,
{
    let one: Chunks = seq![Some(chunk)];
    let two: Chunks = seq![Some(buf), Some(chunk)];
    let none: Chunks = Seq::empty();
    assert(one.drop_first() =~= none);
    assert(two.drop_first() =~= one);
    assert(bytes(none) == Seq::<u8>::empty());
    assert(!fails(none));
    assert(bytes(one) == chunk + bytes(none));
    assert(bytes(one) =~= chunk);
    assert(!fails(one));
    assert(bytes(two) == buf + bytes(one));
    assert(!fails(two));
    if buf.len() == 0 {
        assert(leading(buf, chunk) == one);
        assert(buf + chunk =~= chunk);
    } else {
        assert(leading(buf, chunk) == two);
    }
}

/// The read is sound for each buffer in the limit.
pub proof fn collect_is_sound(buf: Seq<u8>, s: Chunks, limit: nat)
    requires
        buf.len() <= limit,
    ensures
        match collect(buf, s, limit) {
            Collected::Full(b) => !fails(s) && b == buf + bytes(s) && b.len() <= limit,
            Collected::Oversized { prefix, replay } => bytes(replay) == buf + bytes(s)
                && fails(replay) == fails(s) && prefix.len() == limit && prefix
                == (buf + bytes(s)).subrange(0, limit as int),
            Collected::Errored => fails(s) && (buf + bytes(s)).len() <= limit,
        },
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
                    lemma_leading(buf, chunk);
                    lemma_bytes_append(leading(buf, chunk), rest);
                    let prefix = buf + chunk.subrange(0, remaining);
                    assert(prefix.len() == limit);
                    assert(prefix =~= (buf + bytes(s)).subrange(0, limit as int));
                } else {
                    collect_is_sound(buf + chunk, rest, limit);
                }
            },
        }
    }
}

/// `collect_body_prefix` starts with an empty buffer.
///
/// - `Full`: the stream does not fail, and the bytes are the body.
/// - `Oversized`: the prefix is the first `limit` bytes of the body. The
///   replay has the same bytes and the same error as the body.
/// - `Errored`: the stream fails before the limit.
pub proof fn collect_body_prefix_is_sound(s: Chunks, limit: nat)
    ensures
        match collect(Seq::empty(), s, limit) {
            Collected::Full(b) => !fails(s) && b == bytes(s) && b.len() <= limit,
            Collected::Oversized { prefix, replay } => bytes(replay) == bytes(s)
                && fails(replay) == fails(s) && prefix == bytes(s).subrange(0, limit as int),
            Collected::Errored => fails(s) && bytes(s).len() <= limit,
        },
{
    collect_is_sound(Seq::empty(), s, limit);
    assert(Seq::<u8>::empty() + bytes(s) =~= bytes(s));
}

fn main() {}

} // verus!
