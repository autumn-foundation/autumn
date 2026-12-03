//! A local HTTP entry to one iroh peer.
//!
//! [`Gateway`] listens on a TCP socket and sends each HTTP request to one
//! peer, as HTTP/3 on ALPN `h3` through an [`IrohNode`]. Tools that speak
//! only plain HTTP (a browser, `curl`, an MCP client, `autumn monitor`) can
//! then reach an app that serves iroh peers (`[iroh] serve_app`). The peer
//! sees the gateway node's endpoint id as the caller.
//!
//! The gateway sends every request to the one peer it was made for. It
//! never picks a peer from the request.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{
    HeaderMap, HeaderName, Method, Request, Response, StatusCode, Uri, Version, header,
};

use super::{EndpointId, IrohError, IrohNode, IrohTarget, SendError, send_request};

/// The largest request body the gateway reads, in bytes.
pub const DEFAULT_MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

/// The time limit for one request, from the send to the last response byte.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

/// The headers that apply to one connection only.
const CONNECTION_HEADERS: [&str; 7] = [
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "transfer-encoding",
];

/// A local HTTP/1.1 entry to one iroh peer.
///
/// ```no_run
/// # async fn demo(node: autumn_web::iroh::IrohNode) -> Result<(), Box<dyn std::error::Error>> {
/// use autumn_web::iroh::Gateway;
///
/// let gateway = Gateway::new(node, "iroh://af06a3e3291714e4f356c19c9b15cd1951ec6e6662aa77be07547f289383341d@10.0.0.5:7947")?;
/// let listener = tokio::net::TcpListener::bind("127.0.0.1:7070").await?;
/// gateway.serve(listener, async { let _ = tokio::signal::ctrl_c().await; }).await?;
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct Gateway {
    node: IrohNode,
    target: IrohTarget,
    max_body_bytes: usize,
    timeout: Duration,
}

impl std::fmt::Debug for Gateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gateway")
            .field("peer", &self.target.id.to_string())
            .field("direct", &self.target.direct)
            .field("max_body_bytes", &self.max_body_bytes)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl Gateway {
    /// Make a gateway to `peer`, through `node`.
    ///
    /// `peer` is `<endpoint-id>`, `<endpoint-id>@<ip:port>`, or the same as
    /// an `iroh://` URL. The URL has no path, query or fragment.
    ///
    /// # Errors
    ///
    /// Returns [`IrohError::Peer`] when `peer` is not one of these forms.
    pub fn new(node: IrohNode, peer: &str) -> Result<Self, IrohError> {
        Ok(Self {
            node,
            target: parse_peer(peer)?,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            timeout: DEFAULT_TIMEOUT,
        })
    }

    /// Set the largest request body to read. A larger body gets `413`.
    #[must_use]
    pub const fn max_body_bytes(mut self, bytes: usize) -> Self {
        self.max_body_bytes = bytes;
        self
    }

    /// Set the time limit for one request. A request over it gets `504`.
    #[must_use]
    pub const fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The endpoint id of the peer.
    #[must_use]
    pub const fn peer(&self) -> EndpointId {
        self.target.id
    }

    /// Serve HTTP/1.1 on `listener` until `shutdown` completes. Then wait
    /// for the requests in progress.
    ///
    /// # Errors
    ///
    /// Returns the I/O error that stopped the listener.
    pub async fn serve(
        self,
        listener: tokio::net::TcpListener,
        shutdown: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> std::io::Result<()> {
        let app = axum::Router::new()
            .fallback(forward)
            .with_state(Arc::new(self));
        axum::serve(listener, app)
            .with_graceful_shutdown(shutdown)
            .await
    }
}

/// Read a peer: `<id>`, `<id>@<ip:port>`, or an `iroh://` URL of these.
fn parse_peer(peer: &str) -> Result<IrohTarget, IrohError> {
    let refuse = |reason: String| IrohError::Peer {
        peer: peer.to_owned(),
        reason,
    };
    let is_url = peer
        .get(..7)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("iroh://"));
    if !is_url {
        let (id, direct) = crate::config::parse_iroh_peer(peer).map_err(refuse)?;
        let id = id
            .parse::<EndpointId>()
            .map_err(|err| refuse(err.to_string()))?;
        return Ok(IrohTarget { id, direct });
    }
    let url = url::Url::parse(peer).map_err(|err| refuse(err.to_string()))?;
    if !matches!(url.path(), "" | "/") || url.query().is_some() || url.fragment().is_some() {
        return Err(refuse(
            "a gateway URL names a peer only: it has no path, query or fragment".to_owned(),
        ));
    }
    IrohTarget::from_url(&url).map_err(refuse)
}

/// Send one request to the peer and give back its response.
async fn forward(State(gateway): State<Arc<Gateway>>, request: Request<Body>) -> Response<Body> {
    let (mut parts, body) = request.into_parts();
    let limit = u64::try_from(gateway.max_body_bytes).unwrap_or(u64::MAX);
    let declared = parts
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    if declared.is_some_and(|length| length > limit) {
        return plain(
            StatusCode::PAYLOAD_TOO_LARGE,
            "the request body is too large",
        );
    }
    let Ok(body) = axum::body::to_bytes(body, gateway.max_body_bytes).await else {
        return plain(
            StatusCode::PAYLOAD_TOO_LARGE,
            "the request body is too large",
        );
    };
    // h3 sends the authority from the URI: the endpoint id names the peer.
    let path = parts.uri.path_and_query().map_or("/", |path| path.as_str());
    let Ok(uri) = Uri::try_from(format!("https://{}{path}", gateway.target.id)) else {
        return plain(StatusCode::BAD_REQUEST, "the request target is not valid");
    };
    parts.uri = uri;
    strip_connection_headers(&mut parts.headers);
    // A `Host` that is not the authority makes h3 close the connection.
    parts.headers.remove(header::HOST);
    let is_head = parts.method == Method::HEAD;
    let sent = tokio::time::timeout(
        gateway.timeout,
        send_request(
            &gateway.node,
            &gateway.target,
            Request::from_parts(parts, body),
            false,
        ),
    )
    .await;
    match sent {
        Err(_) => plain(
            StatusCode::GATEWAY_TIMEOUT,
            "the peer did not answer in time",
        ),
        Ok(Err(
            SendError::NotSent(message) | SendError::Sent(message) | SendError::WrongPeer(message),
        )) => {
            tracing::debug!(peer = %gateway.target.id, error = %message, "iroh gateway: request failed");
            plain(StatusCode::BAD_GATEWAY, &message)
        }
        Ok(Ok(response)) => {
            let (mut parts, body) = response.into_parts();
            // The answer is HTTP/3. hyper writes HTTP/1.1 only.
            parts.version = Version::HTTP_11;
            strip_connection_headers(&mut parts.headers);
            // The body is whole: hyper sets its length. A `HEAD` answer keeps
            // the length of the body it did not send.
            if !is_head {
                parts.headers.remove(header::CONTENT_LENGTH);
            }
            Response::from_parts(parts, Body::from(body))
        }
    }
}

/// Remove the headers that apply to one connection only, and the headers
/// that `Connection` names. HTTP/3 refuses them, and a refused request
/// closes the connection that other requests share.
fn strip_connection_headers(headers: &mut HeaderMap) {
    let named: Vec<HeaderName> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|name| HeaderName::from_bytes(name.trim().as_bytes()).ok())
        .collect();
    for name in named {
        headers.remove(name);
    }
    for name in CONNECTION_HEADERS {
        headers.remove(name);
    }
    headers.remove(header::UPGRADE);
}

/// A plain-text response.
fn plain(status: StatusCode, message: &str) -> Response<Body> {
    let mut response = Response::new(Body::from(format!("iroh gateway: {message}\n")));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::net::SocketAddr;

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio_util::sync::CancellationToken;

    use crate::config::IrohConfig;
    use crate::iroh::IrohPeer;

    const DEADLINE: Duration = Duration::from_secs(20);
    const ID: &str = "af06a3e3291714e4f356c19c9b15cd1951ec6e6662aa77be07547f289383341d";

    fn config(dir: &std::path::Path, name: &str) -> IrohConfig {
        IrohConfig {
            enabled: true,
            secret_key_path: dir.join(name),
            bind_addr: "127.0.0.1:0".to_owned(),
            ..IrohConfig::default()
        }
    }

    /// The routes the gateway tests call.
    fn test_app() -> axum::Router {
        axum::Router::new()
            .route(
                "/echo",
                axum::routing::any(
                    |method: Method,
                     axum::extract::RawQuery(query): axum::extract::RawQuery,
                     headers: HeaderMap,
                     body: String| async move {
                        let header = |name: &str| {
                            headers
                                .get(name)
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or("-")
                                .to_owned()
                        };
                        format!(
                            "{method} {} {body} {} {}",
                            query.unwrap_or_default(),
                            header("x-test"),
                            header("x-drop"),
                        )
                    },
                ),
            )
            .route(
                "/whoami",
                axum::routing::get(|IrohPeer { endpoint_id, .. }: IrohPeer| async move {
                    endpoint_id.to_string()
                }),
            )
            .route(
                "/slow",
                axum::routing::get(|| async {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    "late"
                }),
            )
            .route(
                "/status/{code}",
                axum::routing::get(
                    |axum::extract::Path(code): axum::extract::Path<u16>| async move {
                        StatusCode::from_u16(code).unwrap()
                    },
                ),
            )
    }

    /// A served app, a gateway node that may call it, and a gateway on
    /// loopback.
    struct Rig {
        server: IrohNode,
        client: IrohNode,
        shutdown: CancellationToken,
        local: SocketAddr,
        _dir: tempfile::TempDir,
    }

    impl Rig {
        async fn new(tune: impl FnOnce(Gateway) -> Gateway) -> Self {
            Self::serving(test_app(), tune).await
        }

        async fn serving(app: axum::Router, tune: impl FnOnce(Gateway) -> Gateway) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let client = IrohNode::bind(&config(dir.path(), "client.key"))
                .await
                .unwrap();
            let server_config = IrohConfig {
                serve_app: true,
                allowed_peers: vec![client.id().to_string()],
                ..config(dir.path(), "server.key")
            };
            let server = IrohNode::bind(&server_config).await.unwrap();
            let shutdown = CancellationToken::new();
            tokio::spawn(server.clone().run(shutdown.clone()));
            super::super::spawn_app(
                Some(&server),
                &server_config,
                app.into_service(),
                &crate::http_server::HttpLimits::default(),
                Duration::from_secs(2),
                shutdown.clone(),
            )
            .expect("serve_app is on");
            let peer = format!("{}@{}", server.id(), server.direct_addr().expect("bound"));
            let gateway = tune(Gateway::new(client.clone(), &peer).expect("a peer address"));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let local = listener.local_addr().unwrap();
            tokio::spawn(gateway.serve(listener, shutdown.clone().cancelled_owned()));
            Self {
                server,
                client,
                shutdown,
                local,
                _dir: dir,
            }
        }

        fn url(&self, path: &str) -> String {
            format!("http://{}{path}", self.local)
        }

        async fn close(self) {
            self.shutdown.cancel();
            self.server.close().await;
            self.client.close().await;
        }
    }

    fn http() -> reqwest::Client {
        reqwest::Client::builder().no_proxy().build().unwrap()
    }

    /// Send `raw` on a new TCP connection and read the whole answer.
    async fn raw(local: SocketAddr, raw: &str) -> String {
        let mut stream = tokio::net::TcpStream::connect(local).await.unwrap();
        stream.write_all(raw.as_bytes()).await.unwrap();
        let mut out = Vec::new();
        tokio::time::timeout(DEADLINE, stream.read_to_end(&mut out))
            .await
            .expect("in time")
            .unwrap();
        String::from_utf8_lossy(&out).into_owned()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_local_client_reaches_the_peer_through_the_gateway() {
        let rig = Rig::new(|g| g).await;
        let client = http();

        let response = tokio::time::timeout(
            DEADLINE,
            client
                .post(rig.url("/echo?page=2"))
                .header("x-test", "yes")
                .body("hello")
                .send(),
        )
        .await
        .expect("in time")
        .expect("sent");
        assert_eq!(response.status(), 200);
        assert_eq!(response.text().await.unwrap(), "POST page=2 hello yes -");

        let response = tokio::time::timeout(DEADLINE, client.get(rig.url("/status/404")).send())
            .await
            .expect("in time")
            .expect("sent");
        assert_eq!(response.status(), 404);
        rig.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_app_router_with_trusted_hosts_serves_iroh_requests() {
        let mut cfg = crate::config::AutumnConfig::default();
        cfg.security.trusted_hosts.hosts = vec!["example.com".into()];
        let app = crate::router::build_router(vec![], &cfg, crate::state::AppState::for_test());
        let rig = Rig::serving(app, |g| g).await;
        // The router answers 404 for an unknown path: the trusted-host
        // check let the request through.
        let response = tokio::time::timeout(DEADLINE, http().get(rig.url("/nope")).send())
            .await
            .expect("in time")
            .expect("sent");
        assert_eq!(response.status(), 404);
        rig.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_peer_sees_the_gateway_node_as_the_caller() {
        let rig = Rig::new(|g| g).await;
        let response = tokio::time::timeout(DEADLINE, http().get(rig.url("/whoami")).send())
            .await
            .expect("in time")
            .expect("sent");
        assert_eq!(response.text().await.unwrap(), rig.client.id().to_string());
        rig.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn connection_headers_are_removed_and_the_connection_stays_usable() {
        let rig = Rig::new(|g| g).await;
        let answer = raw(
            rig.local,
            "GET /echo HTTP/1.1\r\nHost: localhost\r\nConnection: close, x-drop\r\n\
             x-drop: 1\r\nKeep-Alive: timeout=5\r\nTE: trailers\r\nx-test: kept\r\n\r\n",
        )
        .await;
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert!(answer.ends_with("GET   kept -"), "{answer}");

        // The shared h3 connection is still open.
        let response = tokio::time::timeout(DEADLINE, http().get(rig.url("/echo")).send())
            .await
            .expect("in time")
            .expect("sent");
        assert_eq!(response.status(), 200);
        rig.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_body_over_the_limit_gets_413() {
        let rig = Rig::new(|g| g.max_body_bytes(8)).await;
        let response = tokio::time::timeout(
            DEADLINE,
            http()
                .post(rig.url("/echo"))
                .body("more than eight bytes")
                .send(),
        )
        .await
        .expect("in time")
        .expect("sent");
        assert_eq!(response.status(), 413);
        rig.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_slow_peer_gets_504() {
        let rig = Rig::new(|g| g.timeout(Duration::from_millis(300))).await;
        let response = tokio::time::timeout(DEADLINE, http().get(rig.url("/slow")).send())
            .await
            .expect("in time")
            .expect("sent");
        assert_eq!(response.status(), 504);
        rig.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn another_key_at_the_address_gets_502() {
        let rig = Rig::new(|g| g).await;
        // The address of the real server, with a key it does not hold.
        let wrong = format!("{ID}@{}", rig.server.direct_addr().expect("bound"));
        let gateway = Gateway::new(rig.client.clone(), &wrong)
            .expect("a peer address")
            .timeout(Duration::from_secs(10));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = listener.local_addr().unwrap();
        tokio::spawn(gateway.serve(listener, rig.shutdown.clone().cancelled_owned()));

        let response =
            tokio::time::timeout(DEADLINE, http().get(format!("http://{local}/echo")).send())
                .await
                .expect("in time")
                .expect("sent");
        assert_eq!(response.status(), 502);
        assert!(response.text().await.unwrap().starts_with("iroh gateway: "));
        rig.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_gateway_stops_at_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        let node = IrohNode::bind(&config(dir.path(), "client.key"))
            .await
            .unwrap();
        let gateway = Gateway::new(node.clone(), ID).expect("an endpoint id");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let shutdown = CancellationToken::new();
        let serving = tokio::spawn(gateway.serve(listener, shutdown.clone().cancelled_owned()));
        shutdown.cancel();
        tokio::time::timeout(DEADLINE, serving)
            .await
            .expect("stops in time")
            .expect("no panic")
            .expect("no I/O error");
        node.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_peer_is_an_id_an_id_with_an_address_or_an_iroh_url() {
        let dir = tempfile::tempdir().unwrap();
        let node = IrohNode::bind(&config(dir.path(), "client.key"))
            .await
            .unwrap();
        for good in [
            ID.to_owned(),
            format!("{ID}@127.0.0.1:7947"),
            format!("iroh://{ID}"),
            format!("iroh://{ID}/"),
            format!("iroh://{ID}@127.0.0.1:7947"),
            format!("iroh://{ID}@[::1]:7947/"),
        ] {
            let gateway =
                Gateway::new(node.clone(), &good).unwrap_or_else(|e| panic!("{good}: {e}"));
            assert_eq!(gateway.peer().to_string(), ID, "{good}");
        }
        for bad in [
            String::new(),
            "not-a-key".to_owned(),
            format!("https://{ID}"),
            format!("iroh://{ID}/actuator"),
            format!("iroh://{ID}?x=1"),
            format!("iroh://{ID}#top"),
            format!("{ID}@example.com:7947"),
        ] {
            assert!(
                matches!(
                    Gateway::new(node.clone(), &bad),
                    Err(IrohError::Peer { .. })
                ),
                "{bad}"
            );
        }
        node.close().await;
    }
}
