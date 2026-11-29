//! The HTTP/3 server core: one QUIC connection's requests, with byte and
//! time limits, and its drain at shutdown.
//!
//! Two transports use it. The `[server.tls]` listener serves h3 over quinn
//! (`crate::http3`). The `[iroh]` endpoint serves h3 over iroh
//! (`crate::iroh::serve`). Each transport does its own handshake, then gives
//! the connection to [`serve_h3`] with a [`Stamp`] that adds its connect info
//! to each request.
//!
//! Adapted from `axum-h3` 0.0.6 (MIT license; its notice is in
//! `crate::http3`).

mod limited;

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use axum::http::{HeaderValue, Request, Response, StatusCode, header};
use bytes::{Buf as _, Bytes};
use h3::quic;
use http_body_util::BodyExt as _;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

pub use limited::LimitedConnection;

/// After the last response of a drained connection, wait this long for the
/// client to close. A server close drops stream data that is not sent yet.
/// The wait stays inside the drain grace.
pub const DRAIN_LINGER: Duration = Duration::from_secs(2);

/// Request-head time limit when `[server.http]` sets none. Without a limit,
/// a stream that never sends its head would hold the drain open.
pub const DEFAULT_HEAD_TIMEOUT: Duration = Duration::from_secs(30);

/// Request-head size limit when `[server.http]` sets none.
pub const DEFAULT_MAX_HEAD_BYTES: u64 = 64 * 1024;

/// Request streams on one connection that may fail before their head is
/// parsed. `h3` keeps the ID of each such stream until the connection
/// closes, so the connection closes when there are more.
const MAX_HEAD_FAILURES: usize = 32;

/// Headers that HTTP/3 forbids (RFC 9114, section 4.2).
const CONNECTION_HEADERS: [header::HeaderName; 5] = [
    header::CONNECTION,
    header::TRANSFER_ENCODING,
    header::UPGRADE,
    header::HeaderName::from_static("keep-alive"),
    header::HeaderName::from_static("proxy-connection"),
];

/// The limits of one connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnSettings {
    /// Close a connection with no request in flight after this long.
    pub keep_alive_timeout: Option<Duration>,
    /// After shutdown starts, the time in-flight requests get to finish.
    pub drain_grace: Duration,
    /// The largest frame, other than DATA, that a request stream may declare.
    pub max_head_bytes: u64,
    /// The time a request stream gets to send its head.
    pub head_timeout: Duration,
}

/// What a transport adds to each request: its connect info.
pub trait Stamp: Clone + Send + Sync + 'static {
    /// Add this connection's extensions to a request.
    fn stamp(&self, parts: &mut axum::http::request::Parts);

    /// The peer, for logs.
    fn peer(&self) -> String;
}

/// What the connection loop does next.
enum Next<R> {
    Drain,
    Request(R),
    Reaped(Option<RequestOutcome>),
    /// The client closed, or the connection failed.
    Closed,
    /// No request for `keep_alive_timeout`.
    Idle,
    /// The drain grace ended with requests still in flight.
    GraceOver,
}

/// Resolve at `deadline`, or never when there is none.
async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

#[allow(
    clippy::too_many_lines,
    reason = "one connection's life: requests, idle close and drain share its state"
)]
#[allow(
    clippy::future_not_send,
    reason = "Send for each transport's connection type; both spawn it on a JoinSet"
)]
pub async fn serve_h3<C, S, B, T, F>(
    conn: C,
    closed: F,
    stamp: T,
    service: S,
    shutdown: CancellationToken,
    settings: ConnSettings,
) where
    C: quic::Connection<Bytes> + Send + 'static,
    LimitedConnection<C>: quic::Connection<Bytes> + Send + 'static,
    <LimitedConnection<C> as quic::OpenStreams<Bytes>>::BidiStream:
        quic::BidiStream<Bytes> + Send + 'static,
    <<LimitedConnection<C> as quic::OpenStreams<Bytes>>::BidiStream as quic::BidiStream<
        Bytes,
    >>::SendStream: quic::SendStream<Bytes> + Send + 'static,
    <<LimitedConnection<C> as quic::OpenStreams<Bytes>>::BidiStream as quic::BidiStream<
        Bytes,
    >>::RecvStream: quic::RecvStream + Send + 'static,
    S: tower::Service<Request<axum::body::Body>, Response = Response<B>, Error = Infallible>
        + Clone
        + Send
        + 'static,
    S::Future: Send + 'static,
    B: http_body::Body<Data = Bytes> + Send + 'static,
    B::Error: Into<axum::BoxError>,
    T: Stamp,
    F: Future<Output = ()> + Send,
{
    let peer = stamp.peer();
    let max_head = settings.max_head_bytes;
    let mut builder = h3::server::builder();
    // Off on purpose: extended CONNECT would let a browser try WebSockets over
    // h3, which the app does not serve.
    builder
        .max_field_section_size(max_head)
        .enable_extended_connect(false)
        .enable_webtransport(false)
        .enable_datagram(false);
    let mut h3_conn: h3::server::Connection<LimitedConnection<C>, Bytes> =
        match builder.build(LimitedConnection::new(conn, max_head)).await {
            Ok(h3_conn) => h3_conn,
            Err(e) => {
                tracing::debug!(peer = %peer, error = %e, "HTTP/3 connection setup failed");
                return;
            }
        };

    let mut requests = JoinSet::new();
    let mut head_failures = 0usize;
    let mut idle_deadline = settings.keep_alive_timeout.map(|t| Instant::now() + t);
    let mut drain_deadline: Option<Instant> = None;
    let finished_cleanly = loop {
        if drain_deadline.is_some() && requests.is_empty() {
            break true;
        }
        let idle = if requests.is_empty() && drain_deadline.is_none() {
            idle_deadline
        } else {
            None
        };
        let next = tokio::select! {
            biased;
            () = shutdown.cancelled(), if drain_deadline.is_none() => Next::Drain,
            () = sleep_until(drain_deadline), if drain_deadline.is_some() => Next::GraceOver,
            Some(joined) = requests.join_next(), if !requests.is_empty() => {
                Next::Reaped(joined.ok())
            }
            () = sleep_until(idle), if idle.is_some() => Next::Idle,
            accepted = h3_conn.accept() => match accepted {
                Ok(Some(resolver)) => Next::Request(resolver),
                Ok(None) => Next::Closed,
                Err(e) => {
                    if !e.is_h3_no_error() {
                        tracing::debug!(peer = %peer, error = %e, "HTTP/3 connection ended");
                    }
                    Next::Closed
                }
            },
        };
        match next {
            Next::Drain => {
                drain_deadline = Some(Instant::now() + settings.drain_grace);
                // GOAWAY: the client opens no new requests here.
                if let Err(e) = h3_conn.shutdown(0).await {
                    tracing::debug!(peer = %peer, error = %e, "HTTP/3 GOAWAY failed");
                    break false;
                }
            }
            Next::Request(resolver) => {
                requests.spawn(serve_request(
                    resolver,
                    service.clone(),
                    stamp.clone(),
                    settings.head_timeout,
                ));
            }
            Next::Reaped(outcome) => {
                if outcome == Some(RequestOutcome::HeadFailed) {
                    head_failures += 1;
                    if head_failures > MAX_HEAD_FAILURES {
                        tracing::debug!(
                            peer = %peer,
                            "HTTP/3 connection closed: too many request heads failed"
                        );
                        break false;
                    }
                }
                if requests.is_empty() {
                    idle_deadline = settings.keep_alive_timeout.map(|t| Instant::now() + t);
                }
            }
            Next::Idle => {
                tracing::debug!(peer = %peer, "HTTP/3 connection idle; closing");
                break false;
            }
            Next::GraceOver => {
                tracing::debug!(
                    peer = %peer,
                    in_flight = requests.len(),
                    "HTTP/3 drain grace ended; closing with requests in flight"
                );
                break false;
            }
            Next::Closed => break false,
        }
    };
    requests.abort_all();
    while requests.join_next().await.is_some() {}
    if finished_cleanly && let Some(deadline) = drain_deadline {
        let linger = deadline
            .saturating_duration_since(Instant::now())
            .min(DRAIN_LINGER);
        let _ = tokio::time::timeout(linger, closed).await;
    }
}

/// Whether the request has a header that HTTP/3 forbids.
fn has_connection_header(headers: &axum::http::HeaderMap) -> bool {
    CONNECTION_HEADERS
        .iter()
        .any(|name| headers.contains_key(name))
        || headers
            .get_all(header::TE)
            .iter()
            .any(|value| !value.as_bytes().eq_ignore_ascii_case(b"trailers"))
}

/// Remove the headers that HTTP/3 forbids, and the headers that a
/// `Connection` header names, from a response.
fn strip_connection_headers(headers: &mut axum::http::HeaderMap) {
    let named: Vec<header::HeaderName> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|name| header::HeaderName::from_bytes(name.trim().as_bytes()).ok())
        .collect();
    for name in named.iter().chain(CONNECTION_HEADERS.iter()) {
        headers.remove(name);
    }
}

/// How one request stream ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestOutcome {
    /// The head was parsed. The stream got a response, or a reset.
    Served,
    /// The stream failed, or ran out of time, before its head was parsed.
    HeadFailed,
}

async fn serve_request<C, S, B, T>(
    resolver: h3::server::RequestResolver<LimitedConnection<C>, Bytes>,
    service: S,
    stamp: T,
    head_timeout: Duration,
) -> RequestOutcome
where
    C: quic::Connection<Bytes> + Send + 'static,
    LimitedConnection<C>: quic::Connection<Bytes> + Send + 'static,
    <LimitedConnection<C> as quic::OpenStreams<Bytes>>::BidiStream:
        quic::BidiStream<Bytes> + Send + 'static,
    <<LimitedConnection<C> as quic::OpenStreams<Bytes>>::BidiStream as quic::BidiStream<
        Bytes,
    >>::SendStream: quic::SendStream<Bytes> + Send + 'static,
    <<LimitedConnection<C> as quic::OpenStreams<Bytes>>::BidiStream as quic::BidiStream<
        Bytes,
    >>::RecvStream: quic::RecvStream + Send + 'static,
    T: Stamp,
    S: tower::Service<Request<axum::body::Body>, Response = Response<B>, Error = Infallible>
        + Send
        + 'static,
    S::Future: Send + 'static,
    B: http_body::Body<Data = Bytes> + Send + 'static,
    B::Error: Into<axum::BoxError>,
{
    let (request, stream) =
        match tokio::time::timeout(head_timeout, resolver.resolve_request()).await {
            Ok(Ok(head)) => head,
            Ok(Err(e)) => {
                tracing::debug!(peer = %stamp.peer(), error = %e, "HTTP/3 request head rejected");
                return RequestOutcome::HeadFailed;
            }
            Err(_) => {
                tracing::debug!(peer = %stamp.peer(), "HTTP/3 request head timed out");
                return RequestOutcome::HeadFailed;
            }
        };
    let (mut send, recv) = stream.split();
    let (mut parts, ()) = request.into_parts();
    if has_connection_header(&parts.headers) {
        let mut rejected = Response::new(());
        *rejected.status_mut() = StatusCode::BAD_REQUEST;
        if send.send_response(rejected).await.is_ok() {
            let _ = send.finish().await;
        }
        return RequestOutcome::Served;
    }
    add_host_from_authority(&mut parts);
    stamp.stamp(&mut parts);
    let request = Request::from_parts(parts, axum::body::Body::new(RecvBody::new(recv)));

    let Ok(response) = tower::ServiceExt::oneshot(service, request).await;
    let (mut head, body) = response.into_parts();
    strip_connection_headers(&mut head.headers);
    if send
        .send_response(Response::from_parts(head, ()))
        .await
        .is_err()
    {
        return RequestOutcome::Served;
    }
    let mut body = axum::body::Body::new(body);
    while let Some(frame) = body.frame().await {
        let frame = match frame {
            Ok(frame) => frame,
            Err(e) => {
                tracing::debug!(error = %e, "HTTP/3 response body failed");
                send.stop_stream(h3::error::Code::H3_INTERNAL_ERROR);
                return RequestOutcome::Served;
            }
        };
        let written = match frame.into_data() {
            Ok(data) if data.is_empty() => Ok(()),
            Ok(data) => send.send_data(data).await,
            Err(frame) => match frame.into_trailers() {
                Ok(trailers) => send.send_trailers(trailers).await,
                Err(_) => Ok(()),
            },
        };
        if written.is_err() {
            return RequestOutcome::Served;
        }
    }
    let _ = send.finish().await;
    RequestOutcome::Served
}

/// Give the request a `Host` header from `:authority` when it has none.
/// Origin checks and tenant routing read `Host`.
fn add_host_from_authority(parts: &mut axum::http::request::Parts) {
    if parts.headers.contains_key(header::HOST) {
        return;
    }
    if let Some(authority) = parts.uri.authority()
        && let Ok(value) = HeaderValue::from_str(authority.as_str())
    {
        parts.headers.insert(header::HOST, value);
    }
}

/// The request body, read from the h3 receive stream.
struct RecvBody<R> {
    stream: h3::server::RequestStream<R, Bytes>,
    state: RecvState,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RecvState {
    Data,
    Trailers,
    Done,
}

impl<R> RecvBody<R> {
    const fn new(stream: h3::server::RequestStream<R, Bytes>) -> Self {
        Self {
            stream,
            state: RecvState::Data,
        }
    }
}

impl<R: quic::RecvStream> http_body::Body for RecvBody<R> {
    type Data = Bytes;
    type Error = h3::error::StreamError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        let this = self.get_mut();
        if this.state == RecvState::Data {
            match ready!(this.stream.poll_recv_data(cx)) {
                Ok(Some(mut chunk)) => {
                    let len = chunk.remaining();
                    return Poll::Ready(Some(Ok(http_body::Frame::data(chunk.copy_to_bytes(len)))));
                }
                Ok(None) => this.state = RecvState::Trailers,
                Err(e) => {
                    this.state = RecvState::Done;
                    return Poll::Ready(Some(Err(e)));
                }
            }
        }
        if this.state == RecvState::Trailers {
            let trailers = ready!(this.stream.poll_recv_trailers(cx));
            this.state = RecvState::Done;
            return Poll::Ready(match trailers {
                Ok(Some(trailers)) => Some(Ok(http_body::Frame::trailers(trailers))),
                Ok(None) => None,
                Err(e) => Some(Err(e)),
            });
        }
        Poll::Ready(None)
    }

    fn is_end_stream(&self) -> bool {
        self.state == RecvState::Done
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_comes_from_the_authority_when_absent() {
        let (mut parts, ()) = Request::get("https://example.com:8443/x")
            .body(())
            .unwrap()
            .into_parts();
        add_host_from_authority(&mut parts);
        assert_eq!(parts.headers[header::HOST], "example.com:8443");
    }
    #[test]
    fn an_existing_host_header_is_kept() {
        let (mut parts, ()) = Request::get("https://example.com/x")
            .header(header::HOST, "other.example")
            .body(())
            .unwrap()
            .into_parts();
        add_host_from_authority(&mut parts);
        assert_eq!(parts.headers[header::HOST], "other.example");
    }
    #[test]
    fn connection_specific_request_headers_are_detected() {
        let mut headers = axum::http::HeaderMap::new();
        assert!(!has_connection_header(&headers));
        headers.insert(header::TE, HeaderValue::from_static("trailers"));
        assert!(!has_connection_header(&headers), "TE: trailers is allowed");
        headers.insert(header::TE, HeaderValue::from_static("gzip"));
        assert!(has_connection_header(&headers));
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(header::CONNECTION, HeaderValue::from_static("close"));
        assert!(has_connection_header(&headers));
    }
    #[test]
    fn response_connection_headers_and_the_headers_they_name_are_removed() {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(header::CONNECTION, HeaderValue::from_static("close, x-hop"));
        headers.insert("x-hop", HeaderValue::from_static("1"));
        headers.insert("keep-alive", HeaderValue::from_static("timeout=5"));
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
        strip_connection_headers(&mut headers);
        assert_eq!(headers.len(), 1, "{headers:?}");
        assert!(headers.contains_key(header::CONTENT_TYPE));
    }
}
