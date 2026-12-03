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
use http_body_util::BodyExt as _;
use tokio::sync::Semaphore;

use super::{EndpointId, IrohError, IrohNode, IrohTarget, SendError, send_request};

/// The largest request body the gateway reads, in bytes.
pub const DEFAULT_MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

/// The largest response body the gateway reads, in bytes.
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;

/// The most requests in progress at once.
pub const DEFAULT_MAX_IN_FLIGHT: usize = 64;

/// The time limit for one request: for the body read, and from the send to
/// the last response byte.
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
/// Each request goes to the peer as this node. So the gateway refuses
/// browser requests from other sites: a `Host` that is not `localhost` or an
/// IP address (DNS rebinding), an `Origin` of another site, and a
/// `Sec-Fetch-Site` of `cross-site` or `same-site`.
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
    max_response_bytes: usize,
    max_in_flight: usize,
    timeout: Duration,
    any_host: bool,
}

impl std::fmt::Debug for Gateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gateway")
            .field("peer", &self.target.id.to_string())
            .field("direct", &self.target.direct)
            .field("max_body_bytes", &self.max_body_bytes)
            .field("max_response_bytes", &self.max_response_bytes)
            .field("max_in_flight", &self.max_in_flight)
            .field("timeout", &self.timeout)
            .field("any_host", &self.any_host)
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
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            max_in_flight: DEFAULT_MAX_IN_FLIGHT,
            timeout: DEFAULT_TIMEOUT,
            any_host: false,
        })
    }

    /// Set the largest request body to read. A larger body gets `413`.
    /// Default: [`DEFAULT_MAX_BODY_BYTES`].
    #[must_use]
    pub const fn max_body_bytes(mut self, bytes: usize) -> Self {
        self.max_body_bytes = bytes;
        self
    }

    /// Set the largest response body to read. A larger body gets `502`.
    /// Default: [`DEFAULT_MAX_RESPONSE_BYTES`].
    #[must_use]
    pub const fn max_response_bytes(mut self, bytes: usize) -> Self {
        self.max_response_bytes = bytes;
        self
    }

    /// Set the most requests in progress at once. More get `503`.
    /// Default: [`DEFAULT_MAX_IN_FLIGHT`].
    #[must_use]
    pub const fn max_in_flight(mut self, requests: usize) -> Self {
        self.max_in_flight = requests;
        self
    }

    /// Set the time limit for one request. A body read over it gets `408`.
    /// A response over it gets `504`. Default: [`DEFAULT_TIMEOUT`].
    #[must_use]
    pub const fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Accept any `Host`. By default the gateway accepts only `localhost`
    /// and IP addresses, so a web page that points its own name at this
    /// machine (DNS rebinding) cannot call the peer.
    #[must_use]
    pub const fn allow_any_host(mut self) -> Self {
        self.any_host = true;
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
        let shared = Arc::new(Shared {
            in_flight: Semaphore::new(self.max_in_flight),
            gateway: self,
        });
        let app = axum::Router::new().fallback(forward).with_state(shared);
        axum::serve(listener, app)
            .with_graceful_shutdown(shutdown)
            .await
    }
}

/// The state of a running gateway.
struct Shared {
    gateway: Gateway,
    in_flight: Semaphore,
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

/// Why a browser request from another site is refused, or `None`.
fn cross_site(headers: &HeaderMap, any_host: bool) -> Option<&'static str> {
    let text = |name: HeaderName| {
        headers
            .get(name)
            .map(|value| value.to_str().unwrap_or_default())
    };
    let host = text(header::HOST);
    if !any_host
        && let Some(host) = host
        && !is_local_host(host)
    {
        return Some("the Host must be localhost or an IP address");
    }
    if let Some(origin) = text(header::ORIGIN) {
        let same = host.is_some_and(|host| {
            origin
                .strip_prefix("http://")
                .is_some_and(|rest| rest.eq_ignore_ascii_case(host))
        });
        if !same {
            return Some("a request from another origin is refused");
        }
    }
    if let Some(site) = text(HeaderName::from_static("sec-fetch-site"))
        && !matches!(site, "same-origin" | "none")
    {
        return Some("a request from another site is refused");
    }
    None
}

/// Whether `host` (with an optional port) is `localhost` or an IP address.
/// A web page cannot give either as its own name.
fn is_local_host(host: &str) -> bool {
    let Some(name) = crate::router::extract_host_without_port(host) else {
        return false;
    };
    let name = name.trim_start_matches('[').trim_end_matches(']');
    name.eq_ignore_ascii_case("localhost") || name.parse::<std::net::IpAddr>().is_ok()
}

/// Send one request to the peer and give back its response.
async fn forward(State(shared): State<Arc<Shared>>, request: Request<Body>) -> Response<Body> {
    let gateway = &shared.gateway;
    let (mut parts, body) = request.into_parts();
    if let Some(reason) = cross_site(&parts.headers, gateway.any_host) {
        return plain(StatusCode::FORBIDDEN, reason);
    }
    let Ok(_permit) = shared.in_flight.try_acquire() else {
        return plain(
            StatusCode::SERVICE_UNAVAILABLE,
            "too many requests in progress",
        );
    };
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
    let read = http_body_util::Limited::new(body, gateway.max_body_bytes).collect();
    let body = match tokio::time::timeout(gateway.timeout, read).await {
        Ok(Ok(collected)) => collected.to_bytes(),
        Ok(Err(err)) if err.is::<http_body_util::LengthLimitError>() => {
            return plain(
                StatusCode::PAYLOAD_TOO_LARGE,
                "the request body is too large",
            );
        }
        Ok(Err(_)) => return plain(StatusCode::BAD_REQUEST, "the request body is not valid"),
        Err(_) => {
            return plain(
                StatusCode::REQUEST_TIMEOUT,
                "the request body did not arrive in time",
            );
        }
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
    // The gateway checked that `Origin` is its own address. The peer would
    // compare it with the endpoint id and refuse it.
    parts.headers.remove(header::ORIGIN);
    let is_head = parts.method == Method::HEAD;
    let sent = tokio::time::timeout(
        gateway.timeout,
        send_request(
            &gateway.node,
            &gateway.target,
            Request::from_parts(parts, body),
            false,
            Some(gateway.max_response_bytes),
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
                "/origin",
                axum::routing::any(|headers: HeaderMap| async move {
                    headers
                        .get(header::ORIGIN)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("-")
                        .to_owned()
                }),
            )
            .route(
                "/whoami",
                axum::routing::get(|IrohPeer { endpoint_id, .. }: IrohPeer| async move {
                    endpoint_id.to_string()
                }),
            )
            .route(
                "/wait",
                axum::routing::get(|| async {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    "done"
                }),
            )
            .route(
                "/slow-read",
                axum::routing::post(|body: Body| async move {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    let read = axum::body::to_bytes(body, usize::MAX).await;
                    format!("{}", read.is_ok())
                }),
            )
            .route("/big", axum::routing::get(|| async { "x".repeat(1000) }))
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

    #[cfg(feature = "mcp")]
    #[crate::get("/ping")]
    #[api_doc(mcp, summary = "Ping")]
    async fn ping() -> crate::extract::Json<String> {
        crate::extract::Json("pong".to_owned())
    }

    #[cfg(feature = "mcp")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_mcp_tool_call_runs_on_an_app_with_trusted_hosts() {
        let mut cfg = crate::config::AutumnConfig::default();
        cfg.security.trusted_hosts.hosts = vec!["example.com".into()];
        let app = crate::test::TestApp::new()
            .routes(crate::routes![ping])
            .config(cfg)
            .mount_mcp("/mcp")
            .build()
            .into_router();
        let rig = Rig::serving(app, |g| g).await;
        let call = |method: &str, params: serde_json::Value| {
            http()
                .post(rig.url("/mcp"))
                .header("accept", "application/json, text/event-stream")
                .json(&serde_json::json!({
                    "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
                }))
                .send()
        };
        let listed = tokio::time::timeout(DEADLINE, call("tools/list", serde_json::json!({})))
            .await
            .expect("in time")
            .expect("sent");
        assert_eq!(listed.status(), 200);
        let tools: serde_json::Value = listed.json().await.expect("json");
        let name = tools["result"]["tools"][0]["name"]
            .as_str()
            .unwrap_or_else(|| panic!("a tool: {tools}"))
            .to_owned();
        let called = tokio::time::timeout(
            DEADLINE,
            call(
                "tools/call",
                serde_json::json!({"name": name, "arguments": {}}),
            ),
        )
        .await
        .expect("in time")
        .expect("sent");
        assert_eq!(called.status(), 200);
        let result: serde_json::Value = called.json().await.expect("json");
        assert_eq!(result["result"]["isError"], false, "{result}");
        assert!(result.to_string().contains("pong"), "{result}");
        rig.close().await;
    }

    /// The status line of a raw `GET /echo` with `headers`.
    async fn status_with(local: SocketAddr, headers: &str) -> String {
        let answer = raw(
            local,
            &format!("GET /echo HTTP/1.1\r\nConnection: close\r\n{headers}\r\n"),
        )
        .await;
        answer.lines().next().unwrap_or_default().to_owned()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_browser_request_from_another_site_is_refused() {
        let rig = Rig::new(|g| g).await;
        let port = rig.local.port();
        let host = format!("Host: 127.0.0.1:{port}\r\n");
        for (headers, status) in [
            (host.clone(), "200"),
            (format!("Host: localhost:{port}\r\n"), "200"),
            (format!("Host: [::1]:{port}\r\n"), "200"),
            (format!("{host}Origin: http://127.0.0.1:{port}\r\n"), "200"),
            (format!("{host}Sec-Fetch-Site: same-origin\r\n"), "200"),
            (format!("{host}Sec-Fetch-Site: none\r\n"), "200"),
            // DNS rebinding: a page on evil.example resolves its name here.
            (format!("Host: evil.example:{port}\r\n"), "403"),
            (format!("{host}Origin: http://evil.example\r\n"), "403"),
            (format!("{host}Origin: http://127.0.0.1:3000\r\n"), "403"),
            (format!("{host}Origin: null\r\n"), "403"),
            (format!("{host}Sec-Fetch-Site: cross-site\r\n"), "403"),
            (format!("{host}Sec-Fetch-Site: same-site\r\n"), "403"),
        ] {
            let line = status_with(rig.local, &headers).await;
            assert!(line.contains(status), "{headers:?}: {line}");
        }
        rig.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn allow_any_host_accepts_a_host_name() {
        let rig = Rig::new(Gateway::allow_any_host).await;
        let line = status_with(rig.local, "Host: gateway.internal\r\n").await;
        assert!(line.contains("200"), "{line}");
        rig.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_response_over_the_limit_gets_502() {
        let rig = Rig::new(|g| g.max_response_bytes(100)).await;
        let response = tokio::time::timeout(DEADLINE, http().get(rig.url("/big")).send())
            .await
            .expect("in time")
            .expect("sent");
        assert_eq!(response.status(), 502);
        let small = tokio::time::timeout(DEADLINE, http().get(rig.url("/echo")).send())
            .await
            .expect("in time")
            .expect("sent");
        assert_eq!(small.status(), 200);
        rig.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn requests_over_the_in_flight_limit_get_503() {
        let rig = Rig::new(|g| g.max_in_flight(1)).await;
        let slow = tokio::spawn(http().get(rig.url("/slow")).send());
        tokio::time::sleep(Duration::from_millis(500)).await;
        let response = tokio::time::timeout(DEADLINE, http().get(rig.url("/echo")).send())
            .await
            .expect("in time")
            .expect("sent");
        assert_eq!(response.status(), 503);
        slow.abort();
        rig.close().await;
    }

    /// Serve `gateway` on a new loopback port. Returns its address.
    async fn spawn_gateway(gateway: Gateway, shutdown: &CancellationToken) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = listener.local_addr().unwrap();
        tokio::spawn(gateway.serve(listener, shutdown.clone().cancelled_owned()));
        local
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_timed_out_upload_leaves_the_shared_connection_open() {
        let rig = Rig::new(|g| g).await;
        let peer = format!(
            "{}@{}",
            rig.server.id(),
            rig.server.direct_addr().expect("bound")
        );
        let hasty = Gateway::new(rig.client.clone(), &peer)
            .expect("a peer address")
            .timeout(Duration::from_millis(300));
        let hasty = spawn_gateway(hasty, &rig.shutdown).await;

        // A request on the shared connection that is still in progress when
        // the upload below is cut off.
        let waiting = tokio::spawn(http().get(rig.url("/wait")).send());
        tokio::time::sleep(Duration::from_millis(200)).await;
        let cut = tokio::time::timeout(
            DEADLINE,
            http()
                .post(format!("http://{hasty}/slow-read"))
                .body(vec![b'x'; 8 * 1024 * 1024])
                .send(),
        )
        .await
        .expect("in time")
        .expect("sent");
        assert_eq!(cut.status(), 504);

        let waited = tokio::time::timeout(DEADLINE, waiting)
            .await
            .expect("in time")
            .expect("no panic")
            .expect("sent");
        assert_eq!(waited.status(), 200);
        assert_eq!(waited.text().await.unwrap(), "done");
        rig.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_oversized_head_gets_502_and_keeps_the_connection() {
        let rig = Rig::new(|g| g).await;
        let first = tokio::time::timeout(DEADLINE, http().get(rig.url("/echo")).send())
            .await
            .expect("in time")
            .expect("sent");
        assert_eq!(first.status(), 200);
        assert_eq!(rig.client.inner.clients.len(), 1);

        let big = tokio::time::timeout(
            DEADLINE,
            http()
                .get(rig.url("/echo"))
                .header("x-big", "x".repeat(100 * 1024))
                .send(),
        )
        .await
        .expect("in time")
        .expect("sent");
        assert_eq!(big.status(), 502);
        assert_eq!(rig.client.inner.clients.len(), 1, "the connection stays");
        rig.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_chunked_body_over_the_limit_gets_413_and_a_broken_one_400() {
        let rig = Rig::new(|g| g.max_body_bytes(8)).await;
        let head = "POST /echo HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\
                    Transfer-Encoding: chunked\r\n\r\n";
        let over = raw(
            rig.local,
            &format!("{head}20\r\n{}\r\n0\r\n\r\n", "x".repeat(32)),
        )
        .await;
        assert!(over.starts_with("HTTP/1.1 413"), "{over}");
        let broken = raw(rig.local, &format!("{head}zz\r\nxx\r\n0\r\n\r\n")).await;
        assert!(broken.starts_with("HTTP/1.1 400"), "{broken}");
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
    async fn a_same_origin_request_reaches_the_peer_without_its_origin() {
        // The peer compares `Origin` with its own authority, the endpoint id.
        // The gateway checked the origin, so it does not send it on.
        let rig = Rig::new(|g| g).await;
        let host = rig.local.to_string();
        let answer = raw(
            rig.local,
            &format!(
                "POST /origin HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{host}\r\n\
                 Sec-Fetch-Site: same-origin\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert!(answer.ends_with("\r\n\r\n-"), "{answer}");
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
