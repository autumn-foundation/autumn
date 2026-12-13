//! HTTP/3 over QUIC, beside the `[server.tls]` listener.
//!
//! (`lib.rs` puts an outer doc comment on `pub mod http3`. It merges with this
//! block, so the links below are fully qualified.)
//!
//! [`Http3Listener`](crate::http3::Http3Listener) binds a UDP `quinn` endpoint
//! and serves a [`tower::Service`] over `h3`. The app serves the same service
//! as the TCP listener, so `TrustedProxiesLayer` and `MethodOverrideLayer`
//! apply over h3 too. [`AltSvcLayer`](crate::http3::AltSvcLayer) adds the
//! `Alt-Svc` header to TCP responses, so browsers know to try h3.
//!
//! Adapted from `axum-h3` 0.0.6 (MIT license; its notice is at the end of
//! this file). Changes:
//!
//! - Generic over a `tower::Service`, not an `axum::Router`.
//! - Each request carries `ConnectInfo<TlsConnectInfo>`, then
//!   [`ClientIdentityLayer`](crate::tls::client_auth::ClientIdentityLayer)
//!   stamps `ConnectInfo<SocketAddr>`. Without the peer address,
//!   trusted-proxy resolution would trust every peer.
//! - A request without `Host` gets one from `:authority`.
//! - A request with a connection-specific header gets `400`, and these
//!   headers are removed from responses (RFC 9114, section 4.2).
//! - Limits: the size of each frame other than DATA (head, trailers), the
//!   time to receive the head, idle connections, open
//!   connections, handshakes in progress (with a QUIC Retry under load).
//! - Shutdown sends GOAWAY, lets in-flight requests finish within the drain
//!   grace (the app sets `server.shutdown_timeout_secs`), then closes.
//!
//! Extended CONNECT, WebTransport, QUIC datagrams and 0-RTT stay off.
//! WebSockets therefore stay on HTTP/1.1 and HTTP/2.

use std::convert::Infallible;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::http::{HeaderValue, Request, Response, header};
use bytes::Bytes;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::config::Http3Config;
use crate::h3_server::{ConnSettings, DEFAULT_HEAD_TIMEOUT, DEFAULT_MAX_HEAD_BYTES, DRAIN_LINGER};
use crate::http_server::HttpLimits;
use crate::tls::TlsConnectInfo;

/// After all connections end, wait this long for the endpoint to go idle.
const ENDPOINT_IDLE_GRACE: Duration = Duration::from_secs(2);

/// Default handshake limit, the `[server.tls]` default.
const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Time a connection gets to finish its requests after shutdown starts, when
/// the caller sets none. The app sets `server.shutdown_timeout_secs`.
const DEFAULT_DRAIN_GRACE: Duration = Duration::from_secs(30);

/// Handshakes in progress above which an unvalidated client gets a Retry.
/// A Retry proves the client owns its address before the server signs.
const RETRY_ABOVE_HANDSHAKES: usize = 64;

/// Handshakes in progress above which new connections are refused.
const MAX_HANDSHAKES: usize = 256;

/// Resolved settings for [`Http3Listener`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Http3Settings {
    /// Close a connection after this much QUIC idle time.
    pub max_idle_timeout: Duration,
    /// Requests in flight on one connection.
    pub max_concurrent_bidi_streams: u32,
    /// Largest request head, in bytes. `None`: 64 KiB.
    pub max_field_section_size: Option<u64>,
    /// Open QUIC connections. `None`: no limit. The TCP listener has its own
    /// limit of the same size.
    pub max_connections: Option<usize>,
    /// Time limit for the QUIC handshake.
    pub handshake_timeout: Duration,
    /// Time limit to receive a request head. `None`: 30 seconds.
    pub head_timeout: Option<Duration>,
    /// Close a connection with no request in flight for this long. `None`:
    /// only the QUIC idle timeout applies.
    pub keep_alive_timeout: Option<Duration>,
    /// Time a connection gets to finish its requests after shutdown starts.
    pub drain_grace: Duration,
}

impl Default for Http3Settings {
    fn default() -> Self {
        Self::from_config(&Http3Config::default(), &HttpLimits::default())
    }
}

impl Http3Settings {
    /// Settings from `[server.http3]` and the `[server.http]` limits.
    #[must_use]
    pub fn from_config(config: &Http3Config, limits: &HttpLimits) -> Self {
        Self {
            max_idle_timeout: Duration::from_secs(config.max_idle_timeout_secs.max(1)),
            max_concurrent_bidi_streams: config.max_concurrent_bidi_streams.max(1),
            max_field_section_size: limits.max_header_bytes.map(|v| v as u64),
            max_connections: limits.max_connections,
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            head_timeout: limits.header_read_timeout.or(limits.keep_alive_timeout),
            keep_alive_timeout: limits.keep_alive_timeout,
            drain_grace: DEFAULT_DRAIN_GRACE,
        }
    }

    /// Set the handshake time limit. `0` becomes one second.
    #[must_use]
    pub fn with_handshake_timeout(mut self, timeout: Duration) -> Self {
        self.handshake_timeout = timeout.max(Duration::from_secs(1));
        self
    }

    /// Set the time that in-flight requests get after shutdown starts. `0`
    /// becomes one second.
    #[must_use]
    pub fn with_drain_grace(mut self, grace: Duration) -> Self {
        self.drain_grace = grace.max(Duration::from_secs(1));
        self
    }

    pub(crate) fn max_head_bytes(&self) -> u64 {
        self.max_field_section_size
            .unwrap_or(DEFAULT_MAX_HEAD_BYTES)
    }

    pub(crate) fn head_deadline(&self) -> Duration {
        self.head_timeout.unwrap_or(DEFAULT_HEAD_TIMEOUT)
    }

    /// The limits of one connection, for the shared h3 core.
    pub(crate) fn conn_settings(&self) -> ConnSettings {
        ConnSettings {
            keep_alive_timeout: self.keep_alive_timeout,
            drain_grace: self.drain_grace,
            max_head_bytes: self.max_head_bytes(),
            head_timeout: self.head_deadline(),
        }
    }
}

/// The HTTP/3 listener could not start.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Http3Error {
    /// The rustls config has no cipher suite that QUIC can use.
    #[error("the TLS config cannot serve QUIC: {0}")]
    Crypto(#[from] quinn::crypto::rustls::NoInitialCipherSuite),
    /// The idle timeout is too large for QUIC.
    #[error("[server.http3] max_idle_timeout_secs is too large: {0}")]
    IdleTimeout(#[from] quinn::VarIntBoundsExceeded),
    /// The UDP socket could not bind.
    #[error("failed to bind the HTTP/3 UDP socket on {addr}: {source}")]
    Bind {
        /// The address.
        addr: SocketAddr,
        /// The cause.
        source: io::Error,
    },
}

/// What the accept loop does with a new connection attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Admission {
    Accept,
    Retry,
    Refuse,
}

/// One connection attempt, as the accept loop sees it.
#[derive(Debug, Clone, Copy)]
struct Attempt {
    /// The client's address is already validated.
    validated: bool,
    /// The attempt can still take a Retry.
    may_retry: bool,
    /// The handshakes in progress.
    handshaking: usize,
}

/// Decide for one connection attempt, from the handshakes in progress.
const fn admission(attempt: Attempt) -> Admission {
    let Attempt {
        validated,
        may_retry,
        handshaking,
    } = attempt;
    if handshaking >= MAX_HANDSHAKES {
        Admission::Refuse
    } else if !validated && may_retry && handshaking >= RETRY_ABOVE_HANDSHAKES {
        Admission::Retry
    } else {
        Admission::Accept
    }
}

/// Counts one handshake in progress until it drops.
struct Handshaking(Arc<AtomicUsize>);

impl Handshaking {
    fn start(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::AcqRel);
        Self(Arc::clone(count))
    }
}

impl Drop for Handshaking {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A bound HTTP/3 (QUIC) endpoint. Serve it with [`serve`](Self::serve).
#[derive(Debug)]
pub struct Http3Listener {
    endpoint: quinn::Endpoint,
    settings: Http3Settings,
}

impl Http3Listener {
    /// Bind a UDP endpoint on `addr` that serves `tls`.
    ///
    /// Build `tls` with
    /// [`ServerTlsParts::quic_config`](crate::tls::ServerTlsParts::quic_config),
    /// so that QUIC shares the TCP listener's certificate.
    ///
    /// # Errors
    ///
    /// Returns [`Http3Error`] when the TLS config cannot serve QUIC, the idle
    /// timeout is out of range, or the socket cannot bind.
    pub fn bind(
        addr: SocketAddr,
        tls: Arc<rustls::ServerConfig>,
        settings: Http3Settings,
    ) -> Result<Self, Http3Error> {
        let crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls)?;
        let mut server = quinn::ServerConfig::with_crypto(Arc::new(crypto));
        let mut transport = quinn::TransportConfig::default();
        transport
            .max_concurrent_bidi_streams(settings.max_concurrent_bidi_streams.into())
            .max_idle_timeout(Some(quinn::IdleTimeout::try_from(
                settings.max_idle_timeout,
            )?))
            // No QUIC datagrams.
            .datagram_receive_buffer_size(None);
        server.transport_config(Arc::new(transport));
        let endpoint = quinn::Endpoint::server(server, addr)
            .map_err(|source| Http3Error::Bind { addr, source })?;
        Ok(Self { endpoint, settings })
    }

    /// The settings this listener serves with.
    #[must_use]
    pub const fn settings(&self) -> &Http3Settings {
        &self.settings
    }

    /// The bound UDP address.
    ///
    /// # Errors
    ///
    /// Returns the socket error.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.endpoint.local_addr()
    }

    /// Serve `service` until `shutdown` is cancelled.
    ///
    /// On cancel: stop accepting, send GOAWAY on each connection, let
    /// in-flight requests finish within the drain grace, then close the
    /// endpoint.
    ///
    /// # Errors
    ///
    /// None at this time. The `io::Result` matches the TCP serve loop.
    pub async fn serve<S, B>(self, service: S, shutdown: CancellationToken) -> io::Result<()>
    where
        S: tower::Service<Request<axum::body::Body>, Response = Response<B>, Error = Infallible>
            + Clone
            + Send
            + 'static,
        S::Future: Send + 'static,
        B: http_body::Body<Data = Bytes> + Send + 'static,
        B::Error: Into<axum::BoxError>,
    {
        let Self { endpoint, settings } = self;
        // Stamps `ConnectInfo<SocketAddr>` from the `TlsConnectInfo` set below.
        let service = tower::Layer::layer(&crate::tls::client_auth::ClientIdentityLayer, service);
        let slots = settings
            .max_connections
            .map(|max| Arc::new(Semaphore::new(max)));
        let handshaking = Arc::new(AtomicUsize::new(0));
        let mut connections = JoinSet::new();
        loop {
            let incoming = tokio::select! {
                biased;
                () = shutdown.cancelled() => break,
                Some(_) = connections.join_next(), if !connections.is_empty() => continue,
                incoming = endpoint.accept() => if let Some(incoming) = incoming {
                    incoming
                } else {
                    tracing::warn!("the HTTP/3 endpoint stopped; HTTP/3 is no longer served");
                    break;
                },
            };
            match admission(Attempt {
                validated: incoming.remote_address_validated(),
                may_retry: incoming.may_retry(),
                handshaking: handshaking.load(Ordering::Acquire),
            }) {
                Admission::Accept => {}
                Admission::Retry => {
                    if let Err(e) = incoming.retry() {
                        e.into_incoming().ignore();
                    }
                    continue;
                }
                Admission::Refuse => {
                    tracing::debug!(
                        peer = %incoming.remote_address(),
                        "HTTP/3 connection refused: too many handshakes in progress"
                    );
                    incoming.refuse();
                    continue;
                }
            }
            let slot = match &slots {
                Some(slots) => {
                    if let Ok(slot) = Arc::clone(slots).try_acquire_owned() {
                        Some(slot)
                    } else {
                        tracing::debug!(
                            peer = %incoming.remote_address(),
                            "HTTP/3 connection refused: max_connections reached"
                        );
                        incoming.refuse();
                        continue;
                    }
                }
                None => None,
            };
            connections.spawn(serve_connection(
                incoming,
                Handshaking::start(&handshaking),
                service.clone(),
                shutdown.clone(),
                settings.clone(),
                slot,
            ));
        }
        // Refuse new connections. Established ones drain below, each within
        // its own grace. The timeout is a second guard.
        endpoint.set_server_config(None);
        let all_drained = async { while connections.join_next().await.is_some() {} };
        if tokio::time::timeout(settings.drain_grace + DRAIN_LINGER, all_drained)
            .await
            .is_err()
        {
            connections.abort_all();
        }
        endpoint.close(0u32.into(), b"server shutdown");
        let _ = tokio::time::timeout(ENDPOINT_IDLE_GRACE, endpoint.wait_idle()).await;
        Ok(())
    }
}

/// Complete one QUIC handshake, then serve h3 on the connection.
async fn serve_connection<S, B>(
    incoming: quinn::Incoming,
    handshaking: Handshaking,
    service: S,
    shutdown: CancellationToken,
    settings: Http3Settings,
    _slot: Option<OwnedSemaphorePermit>,
) where
    S: tower::Service<Request<axum::body::Body>, Response = Response<B>, Error = Infallible>
        + Clone
        + Send
        + 'static,
    S::Future: Send + 'static,
    B: http_body::Body<Data = Bytes> + Send + 'static,
    B::Error: Into<axum::BoxError>,
{
    let peer = incoming.remote_address();
    let conn = match tokio::time::timeout(settings.handshake_timeout, incoming).await {
        Ok(Ok(conn)) => conn,
        Ok(Err(e)) => {
            tracing::debug!(peer = %peer, error = %e, "HTTP/3 handshake failed");
            return;
        }
        Err(_) => {
            tracing::debug!(peer = %peer, "HTTP/3 handshake timed out");
            return;
        }
    };
    drop(handshaking);
    let chain = conn.peer_identity().and_then(|any| {
        any.downcast::<Vec<rustls_pki_types::CertificateDer<'static>>>()
            .ok()
    });
    let info = TlsConnectInfo::from_peer_chain(peer, chain.as_deref().map(Vec::as_slice));

    let closed = {
        let conn = conn.clone();
        async move {
            conn.closed().await;
        }
    };
    crate::h3_server::serve_h3(
        h3_quinn::Connection::new(conn),
        closed,
        TlsStamp(info),
        service,
        shutdown,
        settings.conn_settings(),
    )
    .await;
}

/// Stamps `ConnectInfo<TlsConnectInfo>` on each request.
/// [`ClientIdentityLayer`](crate::tls::client_auth::ClientIdentityLayer)
/// turns it into `ConnectInfo<SocketAddr>`.
#[derive(Clone)]
struct TlsStamp(TlsConnectInfo);

impl crate::h3_server::Stamp for TlsStamp {
    fn stamp(&self, parts: &mut axum::http::request::Parts) {
        parts
            .extensions
            .insert(axum::extract::ConnectInfo(self.0.clone()));
    }

    fn peer(&self) -> String {
        self.0.peer.to_string()
    }
}

/// Adds `Alt-Svc` to each response that has none, so clients learn that h3
/// is available. A header that the app sets stays as it is.
#[derive(Debug, Clone)]
pub struct AltSvcLayer {
    value: HeaderValue,
}

impl AltSvcLayer {
    /// A layer that sends `value`, for example `h3=":443"; ma=86400`.
    #[must_use]
    pub const fn new(value: HeaderValue) -> Self {
        Self { value }
    }

    /// The layer for `config`, advertising h3 on `udp_port`.
    ///
    /// # Errors
    ///
    /// None in practice: the value is ASCII digits and punctuation.
    pub fn for_port(
        config: &Http3Config,
        udp_port: u16,
    ) -> Result<Self, axum::http::header::InvalidHeaderValue> {
        HeaderValue::from_str(&config.alt_svc_value(udp_port)).map(Self::new)
    }
}

impl<S> tower::Layer<S> for AltSvcLayer {
    type Service = AltSvc<S>;

    fn layer(&self, inner: S) -> Self::Service {
        AltSvc {
            inner,
            value: self.value.clone(),
        }
    }
}

/// The [`AltSvcLayer`] service.
#[derive(Debug, Clone)]
pub struct AltSvc<S> {
    inner: S,
    value: HeaderValue,
}

impl<S, Req, B> tower::Service<Req> for AltSvc<S>
where
    S: tower::Service<Req, Response = Response<B>>,
    S::Future: Send + 'static,
{
    type Response = Response<B>;
    type Error = S::Error;
    type Future =
        Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send + 'static>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Req) -> Self::Future {
        let future = self.inner.call(req);
        let value = self.value.clone();
        Box::pin(async move {
            let mut response = future.await?;
            response
                .headers_mut()
                .entry(header::ALT_SVC)
                .or_insert(value);
            Ok(response)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admission_retries_unvalidated_clients_only_under_load() {
        assert_eq!(
            admission(Attempt {
                validated: false,
                may_retry: true,
                handshaking: 0
            }),
            Admission::Accept
        );
        assert_eq!(
            admission(Attempt {
                validated: false,
                may_retry: true,
                handshaking: RETRY_ABOVE_HANDSHAKES
            }),
            Admission::Retry
        );
        assert_eq!(
            admission(Attempt {
                validated: true,
                may_retry: true,
                handshaking: RETRY_ABOVE_HANDSHAKES
            }),
            Admission::Accept,
            "a validated client skips the Retry"
        );
        assert_eq!(
            admission(Attempt {
                validated: false,
                may_retry: false,
                handshaking: RETRY_ABOVE_HANDSHAKES
            }),
            Admission::Accept,
            "a client that cannot take a Retry is not sent one"
        );
        assert_eq!(
            admission(Attempt {
                validated: true,
                may_retry: true,
                handshaking: MAX_HANDSHAKES
            }),
            Admission::Refuse
        );
    }

    #[test]
    fn handshake_counter_drops_back() {
        let count = Arc::new(AtomicUsize::new(0));
        let guard = Handshaking::start(&count);
        assert_eq!(count.load(Ordering::Acquire), 1);
        drop(guard);
        assert_eq!(count.load(Ordering::Acquire), 0);
    }

    #[test]
    fn settings_fall_back_to_safe_head_limits() {
        let settings = Http3Settings::default();
        assert_eq!(settings.max_head_bytes(), DEFAULT_MAX_HEAD_BYTES);
        assert_eq!(settings.head_deadline(), DEFAULT_HEAD_TIMEOUT);
        let limits = HttpLimits {
            keep_alive_timeout: Some(Duration::from_secs(7)),
            ..HttpLimits::default()
        };
        let settings = Http3Settings::from_config(&Http3Config::default(), &limits);
        assert_eq!(settings.head_deadline(), Duration::from_secs(7));
        assert_eq!(settings.keep_alive_timeout, Some(Duration::from_secs(7)));
    }

    #[test]
    fn default_settings_match_the_config_defaults() {
        let settings = Http3Settings::default();
        assert_eq!(settings.max_idle_timeout, Duration::from_secs(30));
        assert_eq!(settings.max_concurrent_bidi_streams, 100);
        assert_eq!(settings.max_field_section_size, None);
        assert_eq!(settings.max_connections, None);
        assert_eq!(settings.handshake_timeout, DEFAULT_HANDSHAKE_TIMEOUT);
    }

    #[test]
    fn a_zero_handshake_timeout_becomes_one_second() {
        let settings = Http3Settings::default().with_handshake_timeout(Duration::ZERO);
        assert_eq!(settings.handshake_timeout, Duration::from_secs(1));
    }

    #[test]
    fn alt_svc_layer_for_port_uses_the_config_value() {
        let config = Http3Config {
            enabled: true,
            ..Http3Config::default()
        };
        let layer = AltSvcLayer::for_port(&config, 8443).unwrap();
        assert_eq!(layer.value, "h3=\":8443\"; ma=86400");
    }

    #[tokio::test]
    async fn bind_rejects_a_tls_config_with_no_quic_initial_suite() {
        // QUIC protects its first packets with TLS13_AES_128_GCM_SHA256.
        let provider = Arc::new(rustls::crypto::CryptoProvider {
            cipher_suites: vec![rustls::crypto::aws_lc_rs::cipher_suite::TLS13_AES_256_GCM_SHA384],
            ..rustls::crypto::CryptoProvider::clone(&crate::tls_provider::provider())
        });
        let key = crate::tls::certified_key_from_pem(
            include_bytes!("../tests/fixtures/tls/localhost.cert.pem"),
            include_bytes!("../tests/fixtures/tls/localhost.key.pem"),
            &crate::tls::crypto_provider(),
        )
        .unwrap();
        let tls = crate::tls::build_quic_server_config(
            provider,
            Arc::new(crate::tls::ReloadableCertResolver::new(key)),
            None,
        )
        .expect("rustls accepts a TLS 1.3 suite");
        let err = Http3Listener::bind(
            "127.0.0.1:0".parse().unwrap(),
            tls,
            Http3Settings::default(),
        )
        .expect_err("no QUIC initial suite");
        assert!(matches!(err, Http3Error::Crypto(_)), "{err}");
    }
}

// The adapter in this file is adapted from axum-h3 0.0.6:
//
// MIT License
//
// Copyright (c) youyuanwu (the axum-h3 authors)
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
