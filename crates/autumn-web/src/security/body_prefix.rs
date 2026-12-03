//! Bounded body read for the layers that look for a form token.
//!
//! The CSRF, submit-token and bot-protection layers read a token from a form
//! body before the handler runs. They read at most a fixed number of bytes
//! (the prefix) and give the handler the full body, with the same bytes. The
//! part after the prefix is not buffered, so a large upload does not stay in
//! memory.
//!
//! `verification/body_prefix.rs` models [`collect_body_prefix`] in Verus.

use axum::body::{Body, Bytes};
use futures::StreamExt as _;

/// A body read up to a limit.
pub(crate) enum CollectedBody {
    /// The full body is in the limit. The bytes are the prefix and the body.
    Full(Bytes),
    /// The body is larger than the limit. `prefix` is the first `limit`
    /// bytes. `body` gives the full body: the buffered bytes, the full chunk
    /// that went over the limit, then the remaining stream.
    Oversized { prefix: Bytes, body: Body },
    /// The stream failed before the end and before the limit. The bytes read
    /// are dropped. Do not forward the request: the handler would get only a
    /// part of the body.
    Errored(axum::Error),
}

impl CollectedBody {
    /// The prefix to scan, and the full body for the handler.
    ///
    /// # Errors
    ///
    /// Returns the read error of [`CollectedBody::Errored`].
    pub(crate) fn into_prefix_and_body(self) -> Result<(Bytes, Body), axum::Error> {
        match self {
            Self::Full(bytes) => Ok((bytes.clone(), Body::from(bytes))),
            Self::Oversized { prefix, body } => Ok((prefix, body)),
            Self::Errored(err) => Err(err),
        }
    }
}

/// Read `body` up to `limit` bytes. A larger body is not an error: see
/// [`CollectedBody::Oversized`].
pub(crate) async fn collect_body_prefix(body: Body, limit: usize) -> CollectedBody {
    let mut buf = Vec::<u8>::new();
    let mut stream = body.into_data_stream();
    loop {
        match stream.next().await {
            None => break,
            Some(Err(err)) => return CollectedBody::Errored(err),
            Some(Ok(chunk)) => {
                let remaining = limit.saturating_sub(buf.len());
                if chunk.len() > remaining {
                    // Fill the prefix from this chunk too. Thus a token at the start is found
                    // when the first chunk alone is larger than the limit.
                    let mut prefix = buf.clone();
                    prefix.extend_from_slice(&chunk[..remaining]);
                    let mut leading = Vec::with_capacity(2);
                    if !buf.is_empty() {
                        leading.push(Ok::<Bytes, axum::Error>(Bytes::from(buf)));
                    }
                    leading.push(Ok(chunk));
                    let body = Body::from_stream(futures::stream::iter(leading).chain(stream));
                    return CollectedBody::Oversized {
                        prefix: Bytes::from(prefix),
                        body,
                    };
                }
                buf.extend_from_slice(&chunk);
            }
        }
    }
    CollectedBody::Full(Bytes::from(buf))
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

    proptest! {
        /// The prefix is the first `min(limit, len)` bytes. The body is the
        /// input, byte for byte.
        #[test]
        fn prefix_starts_the_body_and_body_is_unchanged(
            chunks in prop::collection::vec(prop::collection::vec(any::<u8>(), 0..16), 0..8),
            limit in 0_usize..64,
        ) {
            let full: Vec<u8> = chunks.concat();
            let body = Body::from_stream(futures::stream::iter(
                chunks
                    .into_iter()
                    .map(|chunk| Ok::<Bytes, std::io::Error>(Bytes::from(chunk))),
            ));
            let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
            let (prefix, rebuilt) = runtime.block_on(async {
                let (prefix, body) = collect_body_prefix(body, limit)
                    .await
                    .into_prefix_and_body()
                    .unwrap();
                (prefix, read_all(body).await.unwrap())
            });
            prop_assert_eq!(&prefix[..], &full[..full.len().min(limit)]);
            prop_assert_eq!(&rebuilt[..], &full[..]);
        }
    }
}
