//! The `h3::quic` traits on iroh connections, so `h3` can run over iroh.
//!
//! Adapted from `iroh-h3` 0.4.0 (MIT license; its notice is at the end of
//! this file), which is derived from `h3-quinn`. Changes:
//!
//! - No panics: a stream of streams that ends gives an error, an error code
//!   too large for a QUIC varint becomes the largest one, and `stop_sending`
//!   during a read waits until the read returns the stream.
//! - The stream id is read once, when the stream is wrapped.
//! - No datagrams and no unframed sends: the app serves neither.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use ::iroh::endpoint::{
    AcceptBi, AcceptUni, ConnectionError, OpenBi, OpenUni, ReadError, VarInt, WriteError,
};
use bytes::{Buf, Bytes};
use futures::stream::{self, Stream, StreamExt as _};
use h3::error::Code;
use h3::quic::{self, ConnectionErrorIncoming, StreamErrorIncoming, StreamId, WriteBuf};
use tokio_util::sync::ReusableBoxFuture;

type BoxStreamSync<'a, T> = Pin<Box<dyn Stream<Item = T> + Sync + Send + 'a>>;

type Accepted<F> = BoxStreamSync<'static, <F as Future>::Output>;

/// An iroh connection, as an `h3::quic` connection.
pub struct Connection {
    conn: ::iroh::endpoint::Connection,
    incoming_bi: Accepted<AcceptBi<'static>>,
    incoming_uni: Accepted<AcceptUni<'static>>,
    opener: OpenStreams,
}

impl Connection {
    /// Wrap `conn`.
    pub fn new(conn: ::iroh::endpoint::Connection) -> Self {
        Self {
            incoming_bi: Box::pin(stream::unfold(conn.clone(), |conn| async {
                Some((conn.accept_bi().await, conn))
            })),
            incoming_uni: Box::pin(stream::unfold(conn.clone(), |conn| async {
                Some((conn.accept_uni().await, conn))
            })),
            opener: OpenStreams::new(conn.clone()),
            conn,
        }
    }
}

/// The error for a stream of streams that ended. It cannot end: each one
/// loops for as long as the connection lives.
fn ended() -> ConnectionErrorIncoming {
    ConnectionErrorIncoming::InternalError("the iroh stream source ended".to_owned())
}

/// A code from `h3` as a QUIC varint. `h3` codes fit; a code that does not
/// becomes the largest varint.
fn varint(code: u64) -> VarInt {
    VarInt::from_u64(code).unwrap_or(VarInt::MAX)
}

/// A QUIC stream id as an `h3` stream id.
#[allow(
    clippy::expect_used,
    reason = "a QUIC stream id is a varint, below 2^62, which is the whole range of StreamId"
)]
fn stream_id(id: ::iroh::endpoint::StreamId) -> StreamId {
    let num: u64 = id.into();
    num.try_into()
        .expect("a QUIC stream id fits an h3 stream id")
}

impl<B: Buf> quic::Connection<B> for Connection {
    type RecvStream = RecvStream;
    type OpenStreams = OpenStreams;

    fn poll_accept_bidi(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::BidiStream, ConnectionErrorIncoming>> {
        let Some(accepted) = ready!(self.incoming_bi.poll_next_unpin(cx)) else {
            return Poll::Ready(Err(ended()));
        };
        let (send, recv) = accepted.map_err(convert_connection_error)?;
        Poll::Ready(Ok(BidiStream {
            send: SendStream::new(send),
            recv: RecvStream::new(recv),
        }))
    }

    fn poll_accept_recv(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::RecvStream, ConnectionErrorIncoming>> {
        let Some(accepted) = ready!(self.incoming_uni.poll_next_unpin(cx)) else {
            return Poll::Ready(Err(ended()));
        };
        let recv = accepted.map_err(convert_connection_error)?;
        Poll::Ready(Ok(RecvStream::new(recv)))
    }

    fn opener(&self) -> Self::OpenStreams {
        OpenStreams::new(self.conn.clone())
    }
}

impl<B: Buf> quic::OpenStreams<B> for Connection {
    type SendStream = SendStream<B>;
    type BidiStream = BidiStream<B>;

    fn poll_open_bidi(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::BidiStream, StreamErrorIncoming>> {
        quic::OpenStreams::<B>::poll_open_bidi(&mut self.opener, cx)
    }

    fn poll_open_send(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::SendStream, StreamErrorIncoming>> {
        quic::OpenStreams::<B>::poll_open_send(&mut self.opener, cx)
    }

    fn close(&mut self, code: Code, reason: &[u8]) {
        self.conn.close(varint(code.value()), reason);
    }
}

fn convert_connection_error(e: ConnectionError) -> ConnectionErrorIncoming {
    match e {
        ConnectionError::ApplicationClosed(close) => ConnectionErrorIncoming::ApplicationClose {
            error_code: close.error_code.into(),
        },
        ConnectionError::TimedOut => ConnectionErrorIncoming::Timeout,
        error => ConnectionErrorIncoming::Undefined(Arc::new(error)),
    }
}

/// Opens streams on an iroh connection.
pub struct OpenStreams {
    conn: ::iroh::endpoint::Connection,
    opening_bi: Option<Accepted<OpenBi<'static>>>,
    opening_uni: Option<Accepted<OpenUni<'static>>>,
}

impl OpenStreams {
    const fn new(conn: ::iroh::endpoint::Connection) -> Self {
        Self {
            conn,
            opening_bi: None,
            opening_uni: None,
        }
    }
}

impl Clone for OpenStreams {
    fn clone(&self) -> Self {
        Self::new(self.conn.clone())
    }
}

impl<B: Buf> quic::OpenStreams<B> for OpenStreams {
    type SendStream = SendStream<B>;
    type BidiStream = BidiStream<B>;

    fn poll_open_bidi(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::BidiStream, StreamErrorIncoming>> {
        let conn = &self.conn;
        let opening = self.opening_bi.get_or_insert_with(|| {
            Box::pin(stream::unfold(conn.clone(), |conn| async {
                Some((conn.open_bi().await, conn))
            }))
        });
        let Some(opened) = ready!(opening.poll_next_unpin(cx)) else {
            return Poll::Ready(Err(StreamErrorIncoming::ConnectionErrorIncoming {
                connection_error: ended(),
            }));
        };
        let (send, recv) = opened.map_err(|e| StreamErrorIncoming::ConnectionErrorIncoming {
            connection_error: convert_connection_error(e),
        })?;
        Poll::Ready(Ok(BidiStream {
            send: SendStream::new(send),
            recv: RecvStream::new(recv),
        }))
    }

    fn poll_open_send(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::SendStream, StreamErrorIncoming>> {
        let conn = &self.conn;
        let opening = self.opening_uni.get_or_insert_with(|| {
            Box::pin(stream::unfold(conn.clone(), |conn| async {
                Some((conn.open_uni().await, conn))
            }))
        });
        let Some(opened) = ready!(opening.poll_next_unpin(cx)) else {
            return Poll::Ready(Err(StreamErrorIncoming::ConnectionErrorIncoming {
                connection_error: ended(),
            }));
        };
        let send = opened.map_err(|e| StreamErrorIncoming::ConnectionErrorIncoming {
            connection_error: convert_connection_error(e),
        })?;
        Poll::Ready(Ok(SendStream::new(send)))
    }

    fn close(&mut self, code: Code, reason: &[u8]) {
        self.conn.close(varint(code.value()), reason);
    }
}

/// A bidirectional stream: a send half and a receive half.
pub struct BidiStream<B: Buf> {
    send: SendStream<B>,
    recv: RecvStream,
}

impl<B: Buf> quic::BidiStream<B> for BidiStream<B> {
    type SendStream = SendStream<B>;
    type RecvStream = RecvStream;

    fn split(self) -> (Self::SendStream, Self::RecvStream) {
        (self.send, self.recv)
    }
}

impl<B: Buf> quic::RecvStream for BidiStream<B> {
    type Buf = Bytes;

    fn poll_data(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Option<Self::Buf>, StreamErrorIncoming>> {
        self.recv.poll_data(cx)
    }

    fn stop_sending(&mut self, error_code: u64) {
        self.recv.stop_sending(error_code);
    }

    fn recv_id(&self) -> StreamId {
        self.recv.recv_id()
    }
}

impl<B: Buf> quic::SendStream<B> for BidiStream<B> {
    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        self.send.poll_ready(cx)
    }

    fn poll_finish(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        self.send.poll_finish(cx)
    }

    fn reset(&mut self, reset_code: u64) {
        self.send.reset(reset_code);
    }

    fn send_data<D: Into<WriteBuf<B>>>(&mut self, data: D) -> Result<(), StreamErrorIncoming> {
        self.send.send_data(data)
    }

    fn send_id(&self) -> StreamId {
        self.send.send_id()
    }
}

type ReadChunk = ReusableBoxFuture<
    'static,
    (
        ::iroh::endpoint::RecvStream,
        Result<Option<Bytes>, ReadError>,
    ),
>;

/// The receive half of a stream.
pub struct RecvStream {
    /// `None` while a read owns the stream.
    stream: Option<::iroh::endpoint::RecvStream>,
    read: ReadChunk,
    id: StreamId,
    /// A `stop_sending` that came during a read, for when the read returns.
    stop: Option<u64>,
}

impl RecvStream {
    fn new(stream: ::iroh::endpoint::RecvStream) -> Self {
        Self {
            id: stream_id(stream.id()),
            stream: Some(stream),
            read: ReusableBoxFuture::new(std::future::pending()),
            stop: None,
        }
    }

    fn stop(stream: &mut ::iroh::endpoint::RecvStream, code: u64) {
        let _ = stream.stop(varint(code));
    }
}

impl quic::RecvStream for RecvStream {
    type Buf = Bytes;

    fn poll_data(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Option<Self::Buf>, StreamErrorIncoming>> {
        if let Some(mut stream) = self.stream.take() {
            self.read.set(async move {
                let chunk = stream.read_chunk(usize::MAX).await;
                (stream, chunk)
            });
        }
        let (mut stream, chunk) = ready!(self.read.poll(cx));
        if let Some(code) = self.stop.take() {
            Self::stop(&mut stream, code);
        }
        self.stream = Some(stream);
        Poll::Ready(chunk.map_err(convert_read_error))
    }

    fn stop_sending(&mut self, error_code: u64) {
        match self.stream.as_mut() {
            Some(stream) => Self::stop(stream, error_code),
            None => self.stop = Some(error_code),
        }
    }

    fn recv_id(&self) -> StreamId {
        self.id
    }
}

fn convert_read_error(error: ReadError) -> StreamErrorIncoming {
    match error {
        ReadError::Reset(code) => StreamErrorIncoming::StreamTerminated {
            error_code: code.into_inner(),
        },
        ReadError::ConnectionLost(e) => StreamErrorIncoming::ConnectionErrorIncoming {
            connection_error: convert_connection_error(e),
        },
        error => StreamErrorIncoming::Unknown(Box::new(error)),
    }
}

fn convert_write_error(error: WriteError) -> StreamErrorIncoming {
    match error {
        WriteError::Stopped(code) => StreamErrorIncoming::StreamTerminated {
            error_code: code.into_inner(),
        },
        WriteError::ConnectionLost(e) => StreamErrorIncoming::ConnectionErrorIncoming {
            connection_error: convert_connection_error(e),
        },
        error => StreamErrorIncoming::Unknown(Box::new(error)),
    }
}

/// The send half of a stream.
pub struct SendStream<B: Buf> {
    stream: ::iroh::endpoint::SendStream,
    id: StreamId,
    writing: Option<WriteBuf<B>>,
}

impl<B: Buf> SendStream<B> {
    fn new(stream: ::iroh::endpoint::SendStream) -> Self {
        Self {
            id: stream_id(stream.id()),
            stream,
            writing: None,
        }
    }
}

impl<B: Buf> quic::SendStream<B> for SendStream<B> {
    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        if let Some(data) = self.writing.as_mut() {
            while data.has_remaining() {
                let written = ready!(Pin::new(&mut self.stream).poll_write(cx, data.chunk()))
                    .map_err(convert_write_error)?;
                data.advance(written);
            }
        }
        self.writing = None;
        Poll::Ready(Ok(()))
    }

    fn poll_finish(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        Poll::Ready(
            self.stream
                .finish()
                .map_err(|e| StreamErrorIncoming::Unknown(Box::new(e))),
        )
    }

    fn reset(&mut self, reset_code: u64) {
        let _ = self.stream.reset(varint(reset_code));
    }

    fn send_data<D: Into<WriteBuf<B>>>(&mut self, data: D) -> Result<(), StreamErrorIncoming> {
        if self.writing.is_some() {
            return Err(StreamErrorIncoming::ConnectionErrorIncoming {
                connection_error: ConnectionErrorIncoming::InternalError(
                    "send_data before the last write finished".to_owned(),
                ),
            });
        }
        self.writing = Some(data.into());
        Ok(())
    }

    fn send_id(&self) -> StreamId {
        self.id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::future::poll_fn;
    use std::time::Duration;

    use ::iroh::endpoint::ApplicationClose;
    use h3::quic::{RecvStream as _, SendStream as _};
    use tokio_util::sync::CancellationToken;

    use crate::config::IrohConfig;
    use crate::iroh::IrohNode;

    const ALPN: &[u8] = b"autumn-test/quic";
    const DEADLINE: Duration = Duration::from_secs(10);

    /// Two nodes and one connection between them. `raw` is the near end
    /// unwrapped: it writes the data the far end reads through the shim.
    struct Pair {
        raw: ::iroh::endpoint::Connection,
        near: Connection,
        far: Connection,
        nodes: [IrohNode; 2],
        shutdown: CancellationToken,
        _dir: tempfile::TempDir,
    }

    impl Pair {
        async fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let config = |name: &str| IrohConfig {
                enabled: true,
                secret_key_path: dir.path().join(name),
                bind_addr: "127.0.0.1:0".to_owned(),
                ..IrohConfig::default()
            };
            let client = IrohNode::bind(&config("client.key")).await.unwrap();
            let server = IrohNode::bind(&config("server.key")).await.unwrap();
            let mut accepted = server.register(ALPN);
            let shutdown = CancellationToken::new();
            tokio::spawn(server.clone().run(shutdown.clone()));
            let raw = within(client.connect(&server.dial_addr(), ALPN))
                .await
                .unwrap();
            let far = within(accepted.recv()).await.unwrap();
            Self {
                near: Connection::new(raw.clone()),
                raw,
                far: Connection::new(far),
                nodes: [client, server],
                shutdown,
                _dir: dir,
            }
        }

        async fn close(self) {
            self.shutdown.cancel();
            for node in &self.nodes {
                node.close().await;
            }
        }
    }

    async fn within<F: Future>(future: F) -> F::Output {
        tokio::time::timeout(DEADLINE, future)
            .await
            .expect("in time")
    }

    async fn accept_bidi(conn: &mut Connection) -> BidiStream<Bytes> {
        within(poll_fn(|cx| {
            quic::Connection::<Bytes>::poll_accept_bidi(conn, cx)
        }))
        .await
        .unwrap()
    }

    async fn read<R: quic::RecvStream<Buf = Bytes>>(
        stream: &mut R,
    ) -> Result<Option<Bytes>, StreamErrorIncoming> {
        within(poll_fn(|cx| stream.poll_data(cx))).await
    }

    /// Read to the end of the stream.
    async fn read_all<R: quic::RecvStream<Buf = Bytes>>(stream: &mut R) -> Vec<u8> {
        let mut out = Vec::new();
        while let Some(chunk) = read(stream).await.unwrap() {
            out.extend_from_slice(&chunk);
        }
        out
    }

    /// Write until the peer's stop reaches this end. Returns its code.
    async fn stopped_with(stream: &mut ::iroh::endpoint::SendStream) -> VarInt {
        within(async {
            loop {
                if let Err(WriteError::Stopped(code)) = stream.write_all(&[0; 1024]).await {
                    return code;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_far_end_reads_what_the_near_end_wrote_on_each_kind_of_stream() {
        let mut pair = Pair::new().await;

        let (mut send, _recv) = pair.raw.open_bi().await.unwrap();
        send.write_all(b"ping").await.unwrap();
        send.finish().unwrap();
        let mut far = accept_bidi(&mut pair.far).await;
        assert_eq!(read_all(&mut far).await, b"ping");
        assert_eq!(far.recv_id(), stream_id(send.id()));
        assert_eq!(far.send_id(), stream_id(send.id()));
        assert_eq!(read(&mut far).await.unwrap(), None, "the end stays the end");

        let mut uni = pair.raw.open_uni().await.unwrap();
        uni.write_all(b"one way").await.unwrap();
        uni.finish().unwrap();
        let mut far_uni = within(poll_fn(|cx| {
            quic::Connection::<Bytes>::poll_accept_recv(&mut pair.far, cx)
        }))
        .await
        .unwrap();
        assert_eq!(read_all(&mut far_uni).await, b"one way");
        assert_eq!(far_uni.recv_id(), stream_id(uni.id()));
        pair.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_near_end_opens_finishes_and_resets_streams() {
        let mut pair = Pair::new().await;

        // A reset stream reaches the peer, which reads the reset code.
        let mut near = within(poll_fn(|cx| {
            quic::OpenStreams::<Bytes>::poll_open_bidi(&mut pair.near, cx)
        }))
        .await
        .unwrap();
        within(poll_fn(|cx| near.poll_ready(cx))).await.unwrap();
        near.reset(7);
        let mut far = accept_bidi(&mut pair.far).await;
        assert_eq!(far.recv_id(), near.send_id());
        assert!(matches!(
            read(&mut far).await,
            Err(StreamErrorIncoming::StreamTerminated { error_code: 7 })
        ));

        // A stream finishes once.
        let mut near = within(poll_fn(|cx| {
            quic::OpenStreams::<Bytes>::poll_open_send(&mut pair.near, cx)
        }))
        .await
        .unwrap();
        within(poll_fn(|cx| near.poll_finish(cx))).await.unwrap();
        assert!(matches!(
            within(poll_fn(|cx| near.poll_finish(cx))).await,
            Err(StreamErrorIncoming::Unknown(_))
        ));
        pair.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stop_sending_reaches_the_writer_with_its_code() {
        let mut pair = Pair::new().await;

        // No read in flight: the stop goes out at once.
        let (mut send, _recv) = pair.raw.open_bi().await.unwrap();
        send.write_all(b"a").await.unwrap();
        let mut far = accept_bidi(&mut pair.far).await;
        far.stop_sending(5);
        assert_eq!(stopped_with(&mut send).await, VarInt::from_u32(5));

        // A read waits: the stop goes out when the read returns.
        let (mut send, _recv) = pair.raw.open_bi().await.unwrap();
        send.write_all(b"a").await.unwrap();
        let mut far = accept_bidi(&mut pair.far).await;
        assert_eq!(read(&mut far).await.unwrap().as_deref(), Some(&b"a"[..]));
        let waker = futures::task::noop_waker();
        assert!(
            far.poll_data(&mut Context::from_waker(&waker)).is_pending(),
            "no more data yet"
        );
        far.stop_sending(9);
        send.write_all(b"b").await.unwrap();
        let _ = read(&mut far).await;
        assert_eq!(stopped_with(&mut send).await, VarInt::from_u32(9));
        pair.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_close_reaches_the_peer_with_its_code() {
        let mut pair = Pair::new().await;
        let mut streams = quic::Connection::<Bytes>::opener(&pair.near);
        quic::OpenStreams::<Bytes>::close(&mut pair.near, Code::H3_NO_ERROR, b"bye");

        let accepted = within(poll_fn(|cx| {
            quic::Connection::<Bytes>::poll_accept_bidi(&mut pair.far, cx)
        }))
        .await;
        assert!(matches!(
            accepted,
            Err(ConnectionErrorIncoming::ApplicationClose { error_code: 0x100 })
        ));
        let accepted = within(poll_fn(|cx| {
            quic::Connection::<Bytes>::poll_accept_recv(&mut pair.far, cx)
        }))
        .await;
        assert!(matches!(
            accepted,
            Err(ConnectionErrorIncoming::ApplicationClose { error_code: 0x100 })
        ));

        // The closed end can open nothing.
        let bidi = within(poll_fn(|cx| {
            quic::OpenStreams::<Bytes>::poll_open_bidi(&mut streams, cx)
        }))
        .await;
        assert!(matches!(
            bidi,
            Err(StreamErrorIncoming::ConnectionErrorIncoming {
                connection_error: ConnectionErrorIncoming::Undefined(_)
            })
        ));
        let uni = within(poll_fn(|cx| {
            quic::OpenStreams::<Bytes>::poll_open_send(&mut streams, cx)
        }))
        .await;
        assert!(uni.is_err());
        quic::OpenStreams::<Bytes>::close(&mut streams.clone(), Code::H3_NO_ERROR, b"");
        pair.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_limited_connection_opens_and_closes_through_the_shim() {
        let mut pair = Pair::new().await;
        let mut near =
            crate::h3_server::LimitedConnection::new(Connection::new(pair.raw.clone()), 1024);

        let mut bidi = within(poll_fn(|cx| {
            quic::OpenStreams::<Bytes>::poll_open_bidi(&mut near, cx)
        }))
        .await
        .unwrap();
        within(poll_fn(|cx| bidi.poll_ready(cx))).await.unwrap();
        bidi.reset(3);
        let mut far = accept_bidi(&mut pair.far).await;
        assert!(matches!(
            read(&mut far).await,
            Err(StreamErrorIncoming::StreamTerminated { error_code: 3 })
        ));

        let mut uni = within(poll_fn(|cx| {
            quic::OpenStreams::<Bytes>::poll_open_send(&mut near, cx)
        }))
        .await
        .unwrap();
        within(poll_fn(|cx| uni.poll_finish(cx))).await.unwrap();

        let mut opener = quic::Connection::<Bytes>::opener(&near);
        let mut bidi = within(poll_fn(|cx| {
            quic::OpenStreams::<Bytes>::poll_open_bidi(&mut opener, cx)
        }))
        .await
        .unwrap();
        bidi.reset(4);
        let mut far = accept_bidi(&mut pair.far).await;
        assert!(matches!(
            read(&mut far).await,
            Err(StreamErrorIncoming::StreamTerminated { error_code: 4 })
        ));
        let mut uni = within(poll_fn(|cx| {
            quic::OpenStreams::<Bytes>::poll_open_send(&mut opener, cx)
        }))
        .await
        .unwrap();
        within(poll_fn(|cx| uni.poll_finish(cx))).await.unwrap();

        quic::OpenStreams::<Bytes>::close(&mut opener, Code::H3_NO_ERROR, b"bye");
        let accepted = within(poll_fn(|cx| {
            quic::Connection::<Bytes>::poll_accept_bidi(&mut pair.far, cx)
        }))
        .await;
        assert!(matches!(
            accepted,
            Err(ConnectionErrorIncoming::ApplicationClose { error_code: 0x100 })
        ));
        quic::OpenStreams::<Bytes>::close(&mut near, Code::H3_NO_ERROR, b"");
        pair.close().await;
    }

    #[test]
    fn a_code_too_large_for_a_varint_becomes_the_largest() {
        assert_eq!(varint(7), VarInt::from_u32(7));
        assert_eq!(varint(u64::MAX), VarInt::MAX);
    }

    #[test]
    fn connection_errors_map_to_h3_errors() {
        let closed = ConnectionError::ApplicationClosed(ApplicationClose {
            error_code: VarInt::from_u32(0x101),
            reason: Bytes::new(),
        });
        assert!(matches!(
            convert_connection_error(closed),
            ConnectionErrorIncoming::ApplicationClose { error_code: 0x101 }
        ));
        assert!(matches!(
            convert_connection_error(ConnectionError::TimedOut),
            ConnectionErrorIncoming::Timeout
        ));
        assert!(matches!(
            convert_connection_error(ConnectionError::LocallyClosed),
            ConnectionErrorIncoming::Undefined(_)
        ));
        assert!(matches!(ended(), ConnectionErrorIncoming::InternalError(_)));
    }

    #[test]
    fn stream_errors_map_to_h3_errors() {
        assert!(matches!(
            convert_read_error(ReadError::Reset(VarInt::from_u32(3))),
            StreamErrorIncoming::StreamTerminated { error_code: 3 }
        ));
        assert!(matches!(
            convert_read_error(ReadError::ConnectionLost(ConnectionError::TimedOut)),
            StreamErrorIncoming::ConnectionErrorIncoming {
                connection_error: ConnectionErrorIncoming::Timeout
            }
        ));
        assert!(matches!(
            convert_read_error(ReadError::ClosedStream),
            StreamErrorIncoming::Unknown(_)
        ));
        assert!(matches!(
            convert_write_error(WriteError::Stopped(VarInt::from_u32(4))),
            StreamErrorIncoming::StreamTerminated { error_code: 4 }
        ));
        assert!(matches!(
            convert_write_error(WriteError::ConnectionLost(ConnectionError::TimedOut)),
            StreamErrorIncoming::ConnectionErrorIncoming {
                connection_error: ConnectionErrorIncoming::Timeout
            }
        ));
        assert!(matches!(
            convert_write_error(WriteError::ClosedStream),
            StreamErrorIncoming::Unknown(_)
        ));
    }
}

// The notice of `iroh-h3` 0.4.0, whose code this file adapts:
//
// MIT License
//
// Copyright (c) Le-Maz (the iroh-h3 authors, https://github.com/Le-Maz/iroh-h3)
// Portions copyright (c) the h3 authors (https://github.com/hyperium/h3)
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in
// all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.
