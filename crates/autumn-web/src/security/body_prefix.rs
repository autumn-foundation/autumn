//! Bounded body read.
//!
//! [`collect_body_prefix`] reads a body up to a limit and keeps the full body.
//! The CSRF and submit-token layers use it to find a form token, and the
//! submit-token layer also uses it to cache a response. The bot-protection
//! layer uses it to read a form that is not larger than its limit. Bytes after
//! the limit are not buffered.
//!
//! `verification/body_prefix.rs` models [`collect_body_prefix`] in Verus.

use axum::body::{Body, Bytes};
use futures::StreamExt as _;

/// A body read up to a limit.
pub enum CollectedBody {
    /// The body is not larger than the limit. The bytes are both the prefix
    /// and the body.
    Full(Bytes),
    /// The body is larger than the limit. `prefix` is the first `limit`
    /// bytes. `body` gives the full body: the prefix, then the remaining
    /// bytes, which are not buffered.
    Oversized { prefix: Bytes, body: Body },
    /// The stream failed before the end and before the limit. The bytes read
    /// are dropped. Do not forward the body: the reader would get only a part
    /// of it.
    Errored(axum::Error),
}

impl CollectedBody {
    /// The prefix to scan, and the full body for the reader.
    ///
    /// # Errors
    ///
    /// Returns the read error of [`CollectedBody::Errored`].
    pub fn into_prefix_and_body(self) -> Result<(Bytes, Body), axum::Error> {
        match self {
            Self::Full(bytes) => Ok((bytes.clone(), Body::from(bytes))),
            Self::Oversized { prefix, body } => Ok((prefix, body)),
            Self::Errored(err) => Err(err),
        }
    }
}

/// The bytes read so far.
///
/// The first chunk is kept as it is, and copied only when a second one must
/// join it. So a body that comes in one chunk is not copied. A body that a
/// previous layer read is such a body.
#[derive(Default)]
struct Prefix {
    first: Bytes,
    /// Empty until a second chunk arrives. Then it holds all the bytes, and
    /// `first` is empty.
    joined: Vec<u8>,
}

impl Prefix {
    const fn len(&self) -> usize {
        self.first.len() + self.joined.len()
    }

    fn push(&mut self, chunk: Bytes) {
        if chunk.is_empty() {
            return;
        }
        if self.len() == 0 {
            self.first = chunk;
            return;
        }
        if !self.first.is_empty() {
            self.joined
                .extend_from_slice(&std::mem::take(&mut self.first));
        }
        self.joined.extend_from_slice(&chunk);
    }

    fn into_bytes(self) -> Bytes {
        if self.joined.is_empty() {
            self.first
        } else {
            Bytes::from(self.joined)
        }
    }
}

/// Read `body` up to `limit` bytes. A larger body is not an error: see
/// [`CollectedBody::Oversized`].
pub async fn collect_body_prefix(body: Body, limit: usize) -> CollectedBody {
    let mut read = Prefix::default();
    let mut stream = body.into_data_stream();
    loop {
        match stream.next().await {
            None => break,
            Some(Err(err)) => return CollectedBody::Errored(err),
            Some(Ok(mut chunk)) => {
                let remaining = limit.saturating_sub(read.len());
                if chunk.len() > remaining {
                    // Also take prefix bytes from this chunk. Then the scan finds a token at the
                    // start when the first chunk alone is larger than the limit. The reader gets
                    // the prefix, then the tail of this chunk, then the rest of the stream. No
                    // byte is copied twice.
                    read.push(chunk.split_to(remaining));
                    let prefix = read.into_bytes();
                    let mut leading = Vec::with_capacity(2);
                    if !prefix.is_empty() {
                        leading.push(Ok::<Bytes, axum::Error>(prefix.clone()));
                    }
                    leading.push(Ok(chunk));
                    let body = Body::from_stream(futures::stream::iter(leading).chain(stream));
                    return CollectedBody::Oversized { prefix, body };
                }
                read.push(chunk);
            }
        }
    }
    CollectedBody::Full(read.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn chunked(chunks: &[&'static [u8]]) -> Body {
        let chunks: Vec<Result<Bytes, std::io::Error>> = chunks
            .iter()
            .map(|chunk| Ok(Bytes::from_static(chunk)))
            .collect();
        Body::from_stream(futures::stream::iter(chunks))
    }

    async fn read_all(body: Body) -> Result<Bytes, axum::Error> {
        axum::body::to_bytes(body, usize::MAX).await
    }

    #[tokio::test]
    async fn body_in_the_limit_is_full() {
        for (name, limit) in [("under", 9), ("equal", 6)] {
            let collected = collect_body_prefix(chunked(&[b"abc", b"def"]), limit).await;
            assert!(
                matches!(&collected, CollectedBody::Full(b) if b == "abcdef"),
                "{name}"
            );
        }
    }

    /// The submit-token guard reads the body that the CSRF guard rebuilt: the
    /// prefix as one chunk, then the rest. It must not copy the prefix again.
    #[tokio::test]
    async fn a_body_in_one_chunk_is_not_copied() {
        let chunk = Bytes::from(vec![7_u8; 64]);

        let collected = collect_body_prefix(Body::from(chunk.clone()), 64).await;
        assert!(matches!(&collected, CollectedBody::Full(b) if b.as_ptr() == chunk.as_ptr()));

        let parts = vec![Ok::<_, std::io::Error>(chunk.clone()), Ok(chunk.clone())];
        let body = Body::from_stream(futures::stream::iter(parts));
        let collected = collect_body_prefix(body, 64).await;
        assert!(matches!(
            &collected,
            CollectedBody::Oversized { prefix, .. } if prefix.as_ptr() == chunk.as_ptr()
        ));
    }

    #[tokio::test]
    async fn empty_body_is_full_at_limit_zero() {
        let collected = collect_body_prefix(Body::empty(), 0).await;
        assert!(matches!(&collected, CollectedBody::Full(b) if b.is_empty()));
    }

    #[tokio::test]
    async fn oversized_body_keeps_every_byte() {
        let cases: [(&str, &[&'static [u8]], usize, &str); 4] = [
            ("one large chunk", &[b"abcdefgh"], 3, "abc"),
            ("crossing chunk", &[b"ab", b"cdef", b"gh"], 3, "abc"),
            ("limit at a chunk edge", &[b"ab", b"cd", b"ef"], 2, "ab"),
            ("limit zero", &[b"ab"], 0, ""),
        ];
        for (name, chunks, limit, expected_prefix) in cases {
            let full: Vec<u8> = chunks.concat();
            let CollectedBody::Oversized { prefix, body } =
                collect_body_prefix(chunked(chunks), limit).await
            else {
                panic!("{name}: expected Oversized");
            };
            assert_eq!(prefix, expected_prefix, "{name}");
            assert_eq!(read_all(body).await.unwrap(), full, "{name}");
        }
    }

    #[tokio::test]
    async fn error_before_the_limit_drops_the_body() {
        let chunks: Vec<Result<Bytes, std::io::Error>> = vec![
            Ok(Bytes::from_static(b"ab")),
            Err(std::io::Error::other("reset")),
        ];
        let body = Body::from_stream(futures::stream::iter(chunks));

        let collected = collect_body_prefix(body, 8).await;

        assert!(matches!(collected, CollectedBody::Errored(_)));
        assert!(collected.into_prefix_and_body().is_err());
    }

    #[tokio::test]
    async fn error_after_the_limit_reaches_the_reader() {
        let chunks: Vec<Result<Bytes, std::io::Error>> = vec![
            Ok(Bytes::from_static(b"abcd")),
            Err(std::io::Error::other("reset")),
        ];
        let body = Body::from_stream(futures::stream::iter(chunks));

        let (prefix, body) = collect_body_prefix(body, 2)
            .await
            .into_prefix_and_body()
            .unwrap();

        assert_eq!(prefix, "ab");
        assert!(read_all(body).await.is_err(), "the handler sees the error");
    }

    #[tokio::test]
    async fn full_body_gives_the_same_bytes_twice() {
        let (prefix, body) = collect_body_prefix(chunked(&[b"a=1"]), 8)
            .await
            .into_prefix_and_body()
            .unwrap();
        assert_eq!(prefix, "a=1");
        assert_eq!(read_all(body).await.unwrap(), "a=1");
    }

    /// The bytes a reader gets from `body` before an error, and whether an
    /// error came.
    async fn drain(body: Body) -> (Vec<u8>, bool) {
        let mut stream = body.into_data_stream();
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(chunk) => bytes.extend_from_slice(&chunk),
                Err(_) => return (bytes, true),
            }
        }
        (bytes, false)
    }

    proptest! {
        /// A chunk is `None` for a read error. The prefix is the first
        /// `limit` bytes. The reader gets the same bytes and the same error
        /// as the body. An error before the limit gives `Errored`.
        #[test]
        fn prefix_starts_the_body_and_reader_gets_the_body(
            chunks in prop::collection::vec(
                prop::option::weighted(0.9, prop::collection::vec(any::<u8>(), 0..16)),
                0..8,
            ),
            limit in 0_usize..64,
        ) {
            let error_at = chunks.iter().position(Option::is_none);
            let sent: Vec<u8> = chunks[..error_at.unwrap_or(chunks.len())]
                .iter()
                .flatten()
                .flatten()
                .copied()
                .collect();
            let body = Body::from_stream(futures::stream::iter(chunks.into_iter().map(|chunk| {
                chunk
                    .map(Bytes::from)
                    .ok_or_else(|| std::io::Error::other("reset"))
            })));
            let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
            let collected = runtime.block_on(collect_body_prefix(body, limit));

            match collected {
                CollectedBody::Full(bytes) => {
                    prop_assert!(error_at.is_none());
                    prop_assert!(sent.len() <= limit);
                    prop_assert_eq!(&bytes[..], &sent[..]);
                }
                CollectedBody::Oversized { prefix, body } => {
                    prop_assert!(sent.len() > limit);
                    prop_assert_eq!(&prefix[..], &sent[..limit]);
                    let (read, failed) = runtime.block_on(drain(body));
                    prop_assert_eq!(&read[..], &sent[..]);
                    prop_assert_eq!(failed, error_at.is_some());
                }
                CollectedBody::Errored(_) => {
                    prop_assert!(error_at.is_some());
                    prop_assert!(sent.len() <= limit);
                }
            }
        }
    }
}
