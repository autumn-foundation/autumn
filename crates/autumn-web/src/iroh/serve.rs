//! Serve the app over the `[iroh]` endpoint, as HTTP/3.
//!
//! Browsers cannot dial iroh, so this does not replace the TCP or UDP
//! listeners. It is a second entry to the same service, for iroh peers:
//! other Autumn services, the `autumn` CLI, agents. The service is the one
//! the TCP listener serves, so its serve-boundary layers apply.
//!
//! Each request carries:
//!
//! - an [`IrohPeer`](crate::iroh::IrohPeer) extension: the endpoint id that
//!   the handshake proved;
//! - `ConnectInfo<SocketAddr>` with an address made from that id (see
//!   [`peer_socket_addr`](crate::iroh::peer_socket_addr)), so per-address
//!   rate limits and logs see each peer as its own client.
//!
//! Forwarded headers (`Forwarded`, `X-Forwarded-*`, `X-Real-IP`) are removed:
//! an iroh peer is never a trusted proxy.
//!
//! The endpoint accepts 0-RTT data, and iroh has no switch to refuse it. A
//! request runs only after the handshake ends, so a replayed early request
//! never runs (see [`IrohNode::register`](crate::iroh::IrohNode::register)).

use std::convert::Infallible;
use std::net::{Ipv6Addr, SocketAddr};
use std::time::Duration;

use axum::http::{Request, Response};
use bytes::Bytes;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use super::{EndpointId, IrohNode};
use crate::h3_server::{ConnSettings, DRAIN_LINGER};

/// The ALPN of the app over iroh: HTTP/3.
pub const APP_ALPN: &[u8] = b"h3";

/// The headers that a proxy sets about the client. An iroh peer is never a
/// proxy, so they are removed.
const FORWARDED_HEADERS: [&str; 7] = [
    "forwarded",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-proto",
    "x-forwarded-port",
    "x-real-ip",
    "x-forwarded-user",
];

/// The iroh peer of a request that came over the `[iroh]` endpoint.
///
/// As an extractor, it rejects a request that did not come over iroh with
/// `403`. So a handler that takes `IrohPeer` serves iroh peers only. Use
/// [`OptionalIrohPeer`] to serve both.
///
/// ```ignore
/// async fn whoami(IrohPeer { endpoint_id }: IrohPeer) -> String {
///     endpoint_id.to_string()
/// }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct IrohPeer {
    /// The peer's endpoint id. The TLS handshake proved that the peer holds
    /// its secret key.
    pub endpoint_id: EndpointId,
}

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for IrohPeer {
    type Rejection = crate::error::AutumnError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        parts.extensions.get::<Self>().copied().ok_or_else(|| {
            crate::error::AutumnError::forbidden_msg("this route serves iroh peers only")
        })
    }
}

/// The iroh peer of a request, when it came over the `[iroh]` endpoint.
/// Never rejects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OptionalIrohPeer(pub Option<IrohPeer>);

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for OptionalIrohPeer {
    type Rejection = Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        Ok(Self(parts.extensions.get::<IrohPeer>().copied()))
    }
}

/// The socket address that requests from `id` carry in `ConnectInfo`.
///
/// An IPv6 unique local address (`fd00::/8`) made from the first 15 bytes of
/// the endpoint id, port `0`. It is the same for each request of a peer, and
/// differs between peers. It routes nowhere.
#[must_use]
pub fn peer_socket_addr(id: &EndpointId) -> SocketAddr {
    let mut octets = [0xfd_u8; 16];
    for (to, from) in octets.iter_mut().skip(1).zip(id.as_bytes().iter()) {
        *to = *from;
    }
    SocketAddr::from((Ipv6Addr::from(octets), 0))
}

/// Stamps the iroh identity on each request.
#[derive(Clone)]
struct IrohStamp {
    peer: IrohPeer,
    addr: SocketAddr,
    /// This node's endpoint id, as a host.
    local: String,
}

impl crate::h3_server::Stamp for IrohStamp {
    fn stamp(&self, parts: &mut axum::http::request::Parts) {
        for name in FORWARDED_HEADERS {
            parts.headers.remove(name);
        }
        parts
            .extensions
            .insert(axum::extract::ConnectInfo(self.addr));
        parts.extensions.insert(self.peer);
        // The handshake proved that the peer dialed this node's key. A request
        // for that key as its host is for this node, whatever
        // `[security.trusted_hosts]` lists.
        let own = parts
            .uri
            .authority()
            .is_some_and(|authority| is_own_authority(authority.as_str(), &self.local));
        if own {
            parts
                .extensions
                .insert(crate::router::TransportVerifiedHost);
        }
    }

    fn peer(&self) -> String {
        self.peer.endpoint_id.fmt_short().to_string()
    }
}

/// Whether `authority` is `local`, with an optional numeric port. Userinfo
/// (`name@host`) does not match: code that reads `Host` would see the name.
fn is_own_authority(authority: &str, local: &str) -> bool {
    let name = authority
        .rsplit_once(':')
        .filter(|(_, port)| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
        .map_or(authority, |(name, _)| name);
    name.eq_ignore_ascii_case(local)
}

/// Serve `service` as HTTP/3 to iroh peers on `node`, until `shutdown`.
///
/// At most `max_connections` connections are served at once
/// (`[server.http] max_connections`); a connection over the limit is closed.
/// On shutdown, each connection sends GOAWAY and its in-flight requests get
/// `settings.drain_grace` to finish, as on the TLS listener.
///
/// The call itself registers the protocol, before the future is polled. The
/// endpoint already accepts connections, and it refuses a peer that arrives
/// while the protocol is not registered.
pub fn serve_app<S, B>(
    node: IrohNode,
    service: S,
    settings: ConnSettings,
    max_connections: Option<usize>,
    shutdown: CancellationToken,
) -> impl Future<Output = ()> + Send
where
    S: tower::Service<Request<axum::body::Body>, Response = Response<B>, Error = Infallible>
        + Clone
        + Send
        + 'static,
    S::Future: Send + 'static,
    B: http_body::Body<Data = Bytes> + Send + 'static,
    B::Error: Into<axum::BoxError>,
{
    let accepted = node.register(APP_ALPN);
    serve_accepted(node, accepted, service, settings, max_connections, shutdown)
}

/// The accept loop of [`serve_app`].
async fn serve_accepted<S, B>(
    node: IrohNode,
    mut accepted: tokio::sync::mpsc::Receiver<::iroh::endpoint::Connection>,
    service: S,
    settings: ConnSettings,
    max_connections: Option<usize>,
    shutdown: CancellationToken,
) where
    S: tower::Service<Request<axum::body::Body>, Response = Response<B>, Error = Infallible>
        + Clone
        + Send
        + 'static,
    S::Future: Send + 'static,
    B: http_body::Body<Data = Bytes> + Send + 'static,
    B::Error: Into<axum::BoxError>,
{
    let slots = max_connections.map(|max| std::sync::Arc::new(tokio::sync::Semaphore::new(max)));
    let mut connections = JoinSet::new();
    loop {
        let conn = tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            Some(_) = connections.join_next(), if !connections.is_empty() => continue,
            conn = accepted.recv() => match conn {
                Some(conn) => conn,
                None => break,
            },
        };
        let slot = match &slots {
            Some(slots) => {
                let Ok(slot) = std::sync::Arc::clone(slots).try_acquire_owned() else {
                    tracing::debug!(
                        peer = %conn.remote_id().fmt_short(),
                        "iroh app connection refused: max_connections reached"
                    );
                    conn.close(::iroh::endpoint::VarInt::from_u32(0), b"busy");
                    continue;
                };
                Some(slot)
            }
            None => None,
        };
        let peer = IrohPeer {
            endpoint_id: conn.remote_id(),
        };
        let stamp = IrohStamp {
            addr: peer_socket_addr(&peer.endpoint_id),
            peer,
            local: node.id().to_string(),
        };
        let closed = {
            let conn = conn.clone();
            async move {
                conn.closed().await;
            }
        };
        let serve = crate::h3_server::serve_h3(
            super::quic::Connection::new(conn),
            closed,
            stamp,
            service.clone(),
            shutdown.clone(),
            settings,
        );
        connections.spawn(async move {
            // Held for the life of the connection.
            let _slot = slot;
            serve.await;
        });
    }
    let all_drained = async { while connections.join_next().await.is_some() {} };
    if tokio::time::timeout(
        settings.drain_grace.saturating_add(DRAIN_LINGER),
        all_drained,
    )
    .await
    .is_err()
    {
        connections.abort_all();
    }
}

/// Start [`serve_app`] when `[iroh] serve_app` is on and the endpoint is up.
///
/// The app's HTTP limits apply. After `shutdown`, in-flight requests get
/// `drain_grace` to finish. Returns `None` when the app is not served.
pub fn spawn_app<S, B>(
    node: Option<&IrohNode>,
    config: &crate::config::IrohConfig,
    service: S,
    limits: &crate::http_server::HttpLimits,
    drain_grace: Duration,
    shutdown: CancellationToken,
) -> Option<tokio::task::JoinHandle<()>>
where
    S: tower::Service<Request<axum::body::Body>, Response = Response<B>, Error = Infallible>
        + Clone
        + Send
        + 'static,
    S::Future: Send + 'static,
    B: http_body::Body<Data = Bytes> + Send + 'static,
    B::Error: Into<axum::BoxError>,
{
    let node = node.filter(|_| config.serve_app)?;
    Some(tokio::spawn(serve_app(
        node.clone(),
        service,
        conn_settings(limits, drain_grace),
        limits.max_connections,
        shutdown,
    )))
}

/// The connection limits for the app over iroh, from `[server.http]`.
#[must_use]
pub fn conn_settings(
    limits: &crate::http_server::HttpLimits,
    drain_grace: Duration,
) -> ConnSettings {
    ConnSettings {
        keep_alive_timeout: limits.keep_alive_timeout,
        drain_grace,
        max_head_bytes: limits
            .max_header_bytes
            .map_or(crate::h3_server::DEFAULT_MAX_HEAD_BYTES, |v| {
                u64::try_from(v).unwrap_or(u64::MAX)
            }),
        head_timeout: limits
            .header_read_timeout
            .or(limits.keep_alive_timeout)
            .unwrap_or(crate::h3_server::DEFAULT_HEAD_TIMEOUT),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use bytes::Buf as _;

    const DEADLINE: Duration = Duration::from_secs(10);

    fn config(dir: &std::path::Path, name: &str) -> crate::config::IrohConfig {
        crate::config::IrohConfig {
            enabled: true,
            secret_key_path: dir.join(name),
            bind_addr: "127.0.0.1:0".to_owned(),
            ..crate::config::IrohConfig::default()
        }
    }

    fn parts(uri: &str) -> axum::http::request::Parts {
        Request::builder()
            .uri(uri)
            .body(())
            .expect("a request")
            .into_parts()
            .0
    }

    #[test]
    fn the_stamp_marks_only_the_nodes_own_authority() {
        let local: EndpointId = "af06a3e3291714e4f356c19c9b15cd1951ec6e6662aa77be07547f289383341d"
            .parse()
            .expect("an endpoint id");
        let peer = IrohPeer {
            endpoint_id: ::iroh::SecretKey::generate().public(),
        };
        let stamp = IrohStamp {
            peer,
            addr: peer_socket_addr(&peer.endpoint_id),
            local: local.to_string(),
        };
        let verified = |uri: &str| {
            let mut parts = parts(uri);
            crate::h3_server::Stamp::stamp(&stamp, &mut parts);
            parts
                .extensions
                .get::<crate::router::TransportVerifiedHost>()
                .is_some()
        };
        assert!(verified(&format!("https://{local}/x")));
        assert!(verified(&format!(
            "https://{}/x",
            local.to_string().to_uppercase()
        )));
        assert!(!verified("https://example.com/x"));
        assert!(!verified(&format!("https://{local}.example.com/x")));
        assert!(!verified(&format!("https://{}/x", peer.endpoint_id)));
        assert!(!verified("/x"));
        assert!(verified(&format!("https://{local}:443/x")));
        // Userinfo names another host for code that reads `Host`.
        assert!(!verified(&format!("https://acme.example.com@{local}/x")));
        assert!(!verified(&format!("https://{local}:x/x")));
    }

    fn settings() -> ConnSettings {
        conn_settings(
            &crate::http_server::HttpLimits::default(),
            Duration::from_secs(2),
        )
    }

    /// Echo what the request carries: the iroh peer, the connect info, and
    /// any forwarded header that got through.
    async fn whoami(
        OptionalIrohPeer(peer): OptionalIrohPeer,
        axum::extract::ConnectInfo(addr): axum::extract::ConnectInfo<SocketAddr>,
        headers: axum::http::HeaderMap,
    ) -> String {
        let forwarded = FORWARDED_HEADERS
            .iter()
            .any(|name| headers.contains_key(*name));
        format!(
            "{}|{addr}|{forwarded}",
            peer.map_or_else(|| "none".to_owned(), |p| p.endpoint_id.to_string())
        )
    }

    fn app() -> axum::Router {
        axum::Router::new().route("/whoami", axum::routing::get(whoami))
    }

    /// One GET over h3 on `conn`. Returns the status and the body.
    async fn get(
        conn: ::iroh::endpoint::Connection,
        path: &str,
    ) -> (axum::http::StatusCode, String) {
        let (mut driver, mut send) = h3::client::new(crate::iroh::quic::Connection::new(conn))
            .await
            .expect("h3 client");
        tokio::spawn(async move {
            let _ = std::future::poll_fn(|cx| driver.poll_close(cx)).await;
        });
        let request = axum::http::Request::get(format!("https://iroh{path}"))
            .header("x-forwarded-for", "203.0.113.9")
            .header("forwarded", "for=203.0.113.9")
            .body(())
            .expect("request");
        let mut stream = send.send_request(request).await.expect("sends");
        stream.finish().await.expect("finishes");
        let response = stream.recv_response().await.expect("a response");
        let mut body = Vec::new();
        while let Some(mut chunk) = stream.recv_data().await.expect("body") {
            body.extend_from_slice(&chunk.copy_to_bytes(chunk.remaining()));
        }
        (response.status(), String::from_utf8(body).expect("utf-8"))
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_iroh_peer_calls_the_app_and_the_app_knows_who_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let client = IrohNode::bind(&config(dir.path(), "client.key"))
            .await
            .unwrap();
        let server = IrohNode::bind(&crate::config::IrohConfig {
            allowed_peers: vec![client.id().to_string()],
            ..config(dir.path(), "server.key")
        })
        .await
        .unwrap();
        let shutdown = CancellationToken::new();
        tokio::spawn(server.clone().run(shutdown.clone()));
        let serving = tokio::spawn(serve_app(
            server.clone(),
            app().into_service(),
            settings(),
            None,
            shutdown.clone(),
        ));

        let conn = tokio::time::timeout(DEADLINE, client.connect(&server.dial_addr(), APP_ALPN))
            .await
            .expect("in time")
            .expect("connects");
        let (status, body) = tokio::time::timeout(DEADLINE, get(conn, "/whoami"))
            .await
            .expect("in time");
        assert_eq!(status, axum::http::StatusCode::OK);
        let expected = format!("{}|{}|false", client.id(), peer_socket_addr(&client.id()));
        assert_eq!(
            body, expected,
            "the proven id, its address, no forwarded header"
        );

        shutdown.cancel();
        tokio::time::timeout(DEADLINE, serving)
            .await
            .expect("the server drains in time")
            .expect("no panic");
        server.close().await;
        client.close().await;
    }

    /// Rate limits key on the endpoint id: each peer has its own bucket. The
    /// limiter trusts forwarded headers here, and the forwarded header that
    /// `get` sends is the same for both peers. The serve path removes it, so
    /// it cannot put both peers in one bucket.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rate_limits_key_on_the_endpoint_id() {
        let dir = tempfile::tempdir().unwrap();
        let first = IrohNode::bind(&config(dir.path(), "first.key"))
            .await
            .unwrap();
        let second = IrohNode::bind(&config(dir.path(), "second.key"))
            .await
            .unwrap();
        let server = IrohNode::bind(&crate::config::IrohConfig {
            allowed_peers: vec![first.id().to_string(), second.id().to_string()],
            ..config(dir.path(), "server.key")
        })
        .await
        .unwrap();
        let limit = crate::security::config::RateLimitConfig {
            enabled: true,
            requests_per_second: 0.01,
            burst: 1,
            trust_forwarded_headers: true,
            ..crate::security::config::RateLimitConfig::default()
        };
        let limited = app().layer(crate::security::rate_limit::RateLimitLayer::from_config(
            &limit,
        ));
        let shutdown = CancellationToken::new();
        tokio::spawn(server.clone().run(shutdown.clone()));
        let serving = tokio::spawn(serve_app(
            server.clone(),
            limited.into_service(),
            settings(),
            None,
            shutdown.clone(),
        ));
        let call = |client: &IrohNode| {
            let client = client.clone();
            let addr = server.dial_addr();
            async move {
                let conn = client.connect(&addr, APP_ALPN).await.expect("connects");
                tokio::time::timeout(DEADLINE, get(conn, "/whoami"))
                    .await
                    .expect("in time")
                    .0
            }
        };

        assert_eq!(call(&first).await, axum::http::StatusCode::OK);
        assert_eq!(
            call(&first).await,
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            "the first peer spent its bucket"
        );
        assert_eq!(
            call(&second).await,
            axum::http::StatusCode::OK,
            "the second peer has its own bucket"
        );

        shutdown.cancel();
        tokio::time::timeout(DEADLINE, serving)
            .await
            .expect("the server drains in time")
            .expect("no panic");
        server.close().await;
        first.close().await;
        second.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn spawn_app_serves_only_when_serve_app_is_on() {
        let dir = tempfile::tempdir().unwrap();
        let client = IrohNode::bind(&config(dir.path(), "client.key"))
            .await
            .unwrap();
        let server_config = config(dir.path(), "server.key");
        let server = IrohNode::bind(&server_config).await.unwrap();
        let limits = crate::http_server::HttpLimits::default();
        let grace = Duration::from_secs(2);
        let shutdown = CancellationToken::new();
        let on = crate::config::IrohConfig {
            serve_app: true,
            serve_app_to_any_peer: true,
            ..server_config.clone()
        };

        let off = spawn_app(
            Some(&server),
            &server_config,
            app().into_service(),
            &limits,
            grace,
            shutdown.clone(),
        );
        assert!(off.is_none(), "serve_app is off");
        let no_node = spawn_app(
            None,
            &on,
            app().into_service(),
            &limits,
            grace,
            shutdown.clone(),
        );
        assert!(no_node.is_none(), "no endpoint");

        tokio::spawn(server.clone().run(shutdown.clone()));
        let serving = spawn_app(
            Some(&server),
            &on,
            app().into_service(),
            &limits,
            grace,
            shutdown.clone(),
        )
        .expect("serve_app is on");
        let conn = tokio::time::timeout(DEADLINE, client.connect(&server.dial_addr(), APP_ALPN))
            .await
            .expect("in time")
            .expect("connects");
        let (status, _) = tokio::time::timeout(DEADLINE, get(conn, "/whoami"))
            .await
            .expect("in time");
        assert_eq!(status, axum::http::StatusCode::OK);

        shutdown.cancel();
        tokio::time::timeout(DEADLINE, serving)
            .await
            .expect("the server drains in time")
            .expect("no panic");
        server.close().await;
        client.close().await;
    }

    /// The endpoint accepts connections before the serving task first runs.
    /// It would refuse a peer that arrives in between.
    #[tokio::test]
    async fn the_app_protocol_is_registered_before_the_serving_task_runs() {
        let dir = tempfile::tempdir().unwrap();
        let config = crate::config::IrohConfig {
            serve_app: true,
            serve_app_to_any_peer: true,
            ..config(dir.path(), "server.key")
        };
        let server = IrohNode::bind(&config).await.unwrap();
        let shutdown = CancellationToken::new();
        let serving = spawn_app(
            Some(&server),
            &config,
            app().into_service(),
            &crate::http_server::HttpLimits::default(),
            Duration::from_secs(2),
            shutdown.clone(),
        )
        .expect("serve_app is on");
        // No await since the spawn: on this one-thread runtime the task has
        // not run yet.
        assert!(server.lock_handlers().contains_key(APP_ALPN));

        shutdown.cancel();
        tokio::time::timeout(DEADLINE, serving)
            .await
            .expect("the server drains in time")
            .expect("no panic");
        server.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_peer_not_on_the_allow_list_gets_no_response() {
        let dir = tempfile::tempdir().unwrap();
        let friend = IrohNode::bind(&config(dir.path(), "friend.key"))
            .await
            .unwrap();
        let stranger = IrohNode::bind(&config(dir.path(), "stranger.key"))
            .await
            .unwrap();
        let server = IrohNode::bind(&crate::config::IrohConfig {
            allowed_peers: vec![friend.id().to_string()],
            ..config(dir.path(), "server.key")
        })
        .await
        .unwrap();
        let shutdown = CancellationToken::new();
        tokio::spawn(server.clone().run(shutdown.clone()));
        tokio::spawn(serve_app(
            server.clone(),
            app().into_service(),
            settings(),
            None,
            shutdown.clone(),
        ));

        let refused = tokio::time::timeout(DEADLINE, async {
            let conn = stranger.connect(&server.dial_addr(), APP_ALPN).await?;
            conn.closed().await;
            Ok::<_, crate::iroh::IrohError>(())
        })
        .await;
        assert!(refused.is_ok(), "the stranger's connection is closed");

        shutdown.cancel();
        for node in [server, friend, stranger] {
            node.close().await;
        }
    }

    struct Served {
        server: IrohNode,
        client: IrohNode,
        shutdown: CancellationToken,
    }

    async fn serve_one_client(dir: &std::path::Path, max_connections: Option<usize>) -> Served {
        let client = IrohNode::bind(&config(dir, "client.key")).await.unwrap();
        let server = IrohNode::bind(&crate::config::IrohConfig {
            allowed_peers: vec![client.id().to_string()],
            ..config(dir, "server.key")
        })
        .await
        .unwrap();
        let shutdown = CancellationToken::new();
        tokio::spawn(server.clone().run(shutdown.clone()));
        tokio::spawn(serve_app(
            server.clone(),
            app().into_service(),
            settings(),
            max_connections,
            shutdown.clone(),
        ));
        Served {
            server,
            client,
            shutdown,
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_connection_over_max_connections_is_closed() {
        let dir = tempfile::tempdir().unwrap();
        let Served {
            server,
            client,
            shutdown,
        } = serve_one_client(dir.path(), Some(1)).await;

        // Held open with no h3 client: h3 closes a connection once its last
        // request handle drops, which would free the slot.
        let first = client.connect(&server.dial_addr(), APP_ALPN).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            first.close_reason().is_none(),
            "the first connection is served"
        );

        let second = client.connect(&server.dial_addr(), APP_ALPN).await.unwrap();
        assert!(
            tokio::time::timeout(DEADLINE, second.closed())
                .await
                .is_ok(),
            "the second connection is over the limit and is closed"
        );
        assert!(first.close_reason().is_none(), "the first stays open");
        shutdown.cancel();
        server.close().await;
        client.close().await;
    }

    #[test]
    fn peer_addresses_are_unique_local_and_stable() {
        let a = ::iroh::SecretKey::from_bytes(&[1; 32]).public();
        let b = ::iroh::SecretKey::from_bytes(&[2; 32]).public();
        let addr = peer_socket_addr(&a);
        assert_eq!(addr, peer_socket_addr(&a), "stable");
        assert_ne!(addr, peer_socket_addr(&b), "per peer");
        let std::net::IpAddr::V6(ip) = addr.ip() else {
            panic!("an IPv6 address")
        };
        assert_eq!(ip.octets()[0], 0xfd, "a unique local address");
        assert_eq!(addr.port(), 0);
    }

    #[tokio::test]
    async fn the_extractor_rejects_a_request_that_did_not_come_over_iroh() {
        let (mut parts, ()) = axum::http::Request::new(()).into_parts();
        let rejected =
            <IrohPeer as axum::extract::FromRequestParts<()>>::from_request_parts(&mut parts, &())
                .await;
        assert!(rejected.is_err());
        let optional =
            <OptionalIrohPeer as axum::extract::FromRequestParts<()>>::from_request_parts(
                &mut parts,
                &(),
            )
            .await;
        assert_eq!(optional, Ok(OptionalIrohPeer(None)));
    }
}
