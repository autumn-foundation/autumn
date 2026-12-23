//! Send HTTP requests to iroh peers, as HTTP/3 on ALPN `h3`.
//!
//! [`crate::http_client::Client`] uses this for `iroh://` URLs. One h3
//! connection per peer is kept open and shared by all requests to it. A
//! connection that fails or closes leaves the pool, and the next request
//! dials again. A connection on which the peer acknowledges nothing for
//! [`SILENCE_LIMIT`] after a request is closed: the peer is gone.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::str::FromStr as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::http::{Request, Response};
use bytes::{Buf as _, Bytes};
use h3::error::{Code, StreamError};
use tokio::sync::watch;
use tokio::time::Instant;

use super::{APP_ALPN, EndpointId, IrohNode};

type Quic = crate::h3_server::LimitedConnection<super::quic::Connection>;
type Opener = <Quic as h3::quic::Connection<Bytes>>::OpenStreams;
type Sender = h3::client::SendRequest<Opener, Bytes>;
type Stream =
    h3::client::RequestStream<<Opener as h3::quic::OpenStreams<Bytes>>::BidiStream, Bytes>;

/// The most connections a node keeps open to the peers it calls. A call to
/// another peer still works: its connection closes after the call.
const MAX_POOLED: usize = 256;

/// How long a peer may acknowledge nothing after a request is sent to it. A
/// live peer acknowledges within a round trip, also when its answer is slow.
/// A peer that stops without a QUIC close never does, and the QUIC idle
/// timeout would keep its connection for 30 s.
const SILENCE_LIMIT: Duration = Duration::from_secs(5);

/// The peer an `iroh://` URL names.
///
/// `iroh://<endpoint-id>/path` dials by id: iroh finds the peer through a
/// relay or address lookup. `iroh://<endpoint-id>@<ip:port>/path` also
/// gives an address to dial.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrohTarget {
    /// The peer's endpoint id. The handshake proves the peer holds its key.
    pub id: EndpointId,
    /// An address to dial, from the URL.
    pub direct: Option<SocketAddr>,
}

impl IrohTarget {
    /// Read the peer from an `iroh://` URL.
    ///
    /// # Errors
    ///
    /// Returns a message when the scheme is not `iroh`, the endpoint id is
    /// not valid, or the address is not `<ip>:<port>`. The message does not
    /// hold the URL's path or query.
    pub fn from_url(url: &url::Url) -> Result<Self, String> {
        if url.scheme() != "iroh" {
            return Err(format!("the scheme {} is not iroh", url.scheme()));
        }
        if url.password().is_some() {
            return Err("an iroh URL has no password".to_owned());
        }
        let host = url
            .host_str()
            .ok_or_else(|| "an iroh URL needs an endpoint id".to_owned())?;
        let (id, direct) = if url.username().is_empty() {
            if url.port().is_some() {
                return Err("a port needs an address: iroh://<endpoint-id>@<ip:port>".to_owned());
            }
            (host, None)
        } else {
            let ip = IpAddr::from_str(host.trim_start_matches('[').trim_end_matches(']'))
                .map_err(|_| format!("the address {host} after @ is not an IP address"))?;
            let port = url
                .port()
                .ok_or_else(|| format!("the address {host} after @ needs a port"))?;
            (url.username(), Some(SocketAddr::new(ip, port)))
        };
        let id =
            EndpointId::from_str(id).map_err(|err| format!("{id} is not an endpoint id: {err}"))?;
        Ok(Self { id, direct })
    }
}

/// Why a request to an iroh peer failed.
#[derive(Debug)]
pub enum SendError {
    /// No byte of the request reached the peer. A retry is safe.
    NotSent(String),
    /// The request may have reached the peer.
    Sent(String),
    /// The peer proved another endpoint id. A retry gives the same result.
    WrongPeer(String),
}

/// A request that waits for the peer's first acknowledgement.
#[derive(Clone, Copy)]
struct Unproved {
    /// The acknowledgements received before the request was sent.
    acks: u64,
    sent_at: Instant,
}

/// The acknowledgements received on `conn`. Only authenticated packets
/// count: a restarted peer on the same port answers with packets that do not
/// belong to this connection.
fn acks(conn: &::iroh::endpoint::Connection) -> u64 {
    let received = conn.stats().frame_rx;
    received.acks.saturating_add(received.path_acks)
}

/// Sends requests on one connection, and tells the connection's task about
/// each one.
#[derive(Clone)]
struct PeerSender {
    h3: Sender,
    conn: ::iroh::endpoint::Connection,
    unproved: Arc<watch::Sender<Option<Unproved>>>,
}

impl PeerSender {
    async fn send_request(&mut self, head: Request<()>) -> Result<Stream, StreamError> {
        let acks = acks(&self.conn);
        let stream = self.h3.send_request(head).await?;
        let sent_at = Instant::now();
        // Keep the oldest request that the same acknowledgement would prove,
        // so a steady flow of requests does not postpone the limit.
        self.unproved.send_if_modified(|unproved| {
            let newer = unproved.is_none_or(|kept| acks > kept.acks);
            if newer {
                *unproved = Some(Unproved { acks, sent_at });
            }
            newer
        });
        Ok(stream)
    }
}

/// Completes when the peer acknowledged nothing for [`SILENCE_LIMIT`] after
/// a request.
async fn silent(
    conn: &::iroh::endpoint::Connection,
    mut unproved: watch::Receiver<Option<Unproved>>,
) {
    while unproved.changed().await.is_ok() {
        let Some(request) = *unproved.borrow_and_update() else {
            continue;
        };
        tokio::time::sleep(SILENCE_LIMIT.saturating_sub(request.sent_at.elapsed())).await;
        if acks(conn) == request.acks {
            return;
        }
    }
    // The last sender is gone: h3 closes the connection.
    std::future::pending::<()>().await;
}

/// The open h3 connections of a node, one per peer.
#[derive(Default)]
pub(super) struct Pool {
    senders: Mutex<HashMap<EndpointId, (u64, PeerSender)>>,
    next: AtomicU64,
}

impl Pool {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<EndpointId, (u64, PeerSender)>> {
        self.senders.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn get(&self, id: &EndpointId) -> Option<(u64, PeerSender)> {
        self.lock().get(id).cloned()
    }

    /// Keep `sender` for `id`, unless a connection to `id` is already kept
    /// or the pool is full. Returns the generation and the sender to use,
    /// and whether `sender` was kept.
    fn insert(&self, id: EndpointId, sender: PeerSender) -> (u64, PeerSender, bool) {
        let mut senders = self.lock();
        if let Some((generation, kept)) = senders.get(&id) {
            return (*generation, kept.clone(), false);
        }
        let generation = self.next.fetch_add(1, Ordering::Relaxed);
        let kept = senders.len() < MAX_POOLED;
        if kept {
            senders.insert(id, (generation, sender.clone()));
        }
        drop(senders);
        (generation, sender, kept)
    }

    /// Remove the connection to `id`, if it is still `generation`.
    fn evict(&self, id: &EndpointId, generation: u64) {
        let mut senders = self.lock();
        if senders.get(id).is_some_and(|(kept, _)| *kept == generation) {
            senders.remove(id);
        }
    }

    /// The number of open connections.
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.lock().len()
    }
}

/// Send `request` to `target` and read the response.
///
/// `request` carries an absolute URI: h3 sends its authority. A request on
/// a kept connection that fails before it is sent is sent once more on a
/// new connection: the old one closed. With `discard_body`, the response
/// body is not read. A response body over `max_body` bytes fails the call.
///
/// # Errors
///
/// Returns a [`SendError`] that tells whether the request may have reached
/// the peer. A connection that failed before the send leaves the pool.
pub async fn send(
    node: &IrohNode,
    target: &IrohTarget,
    request: Request<Bytes>,
    discard_body: bool,
    max_body: Option<usize>,
) -> Result<Response<Bytes>, SendError> {
    let (head, body) = request.into_parts();
    let stream = open_stream(node, target, &head).await?;
    // The connection stays in the pool: a stream error leaves it usable. A
    // closed or silent one leaves through the task that drives it.
    let failed = |step: &str, err: &StreamError| SendError::Sent(format!("{step} failed: {err}"));
    // Upload the body while the response comes in. A server can answer
    // before it reads the body (401, 413) and stop the upload: its answer is
    // the result, not the failed upload. A server can also stream its answer
    // from the body, so the upload goes on until the whole response is read.
    let (upload_half, mut stream) = stream.split();
    let mut upload_half = ResetOnDrop {
        stream: upload_half,
        done: false,
    };
    let mut uploading = true;
    let mut upload_error = None;
    let (response, collected) = {
        let upload = async {
            if !body.is_empty() {
                upload_half.stream.send_data(body).await?;
            }
            upload_half.stream.finish().await
        };
        tokio::pin!(upload);
        let response = {
            let response = stream.recv_response();
            tokio::pin!(response);
            loop {
                tokio::select! {
                    biased;
                    received = &mut response => {
                        break received.map_err(|err| {
                            upload_error.as_ref().map_or_else(
                                || failed("reading the response", &err),
                                |sending| failed("sending the body", sending),
                            )
                        })?;
                    }
                    sent = &mut upload, if uploading => {
                        uploading = false;
                        upload_error = sent.err();
                    }
                }
            }
        };
        let mut collected = Vec::new();
        if discard_body {
            stream.stop_sending(Code::H3_REQUEST_CANCELLED);
        } else {
            loop {
                tokio::select! {
                    biased;
                    chunk = stream.recv_data() => {
                        match chunk.map_err(|err| failed("reading the response body", &err))? {
                            Some(mut chunk) => {
                                let size = collected.len().saturating_add(chunk.remaining());
                                if let Some(max) = max_body
                                    && size > max
                                {
                                    stream.stop_sending(Code::H3_REQUEST_CANCELLED);
                                    return Err(SendError::Sent(format!(
                                        "the response body is over {max} bytes"
                                    )));
                                }
                                collected
                                    .extend_from_slice(&chunk.copy_to_bytes(chunk.remaining()));
                            }
                            None => break,
                        }
                    }
                    // The answer is on its way: a failed upload no longer matters.
                    _ = &mut upload, if uploading => uploading = false,
                }
            }
        }
        (response, collected)
    };
    // The whole response is in: the peer does not want the rest of the body.
    if uploading {
        upload_half.stream.stop_stream(Code::H3_REQUEST_CANCELLED);
    }
    upload_half.done = true;
    let (parts, ()) = response.into_parts();
    Ok(Response::from_parts(parts, Bytes::from(collected)))
}

/// The upload half of a request. Dropped before the upload ends (a
/// cancelled call, an early error), it resets the stream. A plain drop would
/// send FIN after a part of a DATA frame, and the peer would close the
/// connection that other requests share.
struct ResetOnDrop<S: h3::quic::SendStream<Bytes>> {
    stream: h3::client::RequestStream<S, Bytes>,
    done: bool,
}

impl<S: h3::quic::SendStream<Bytes>> Drop for ResetOnDrop<S> {
    fn drop(&mut self) {
        if !self.done {
            self.stream.stop_stream(Code::H3_REQUEST_CANCELLED);
        }
    }
}

/// The head of a request, without its body, for one send.
fn request_head(parts: &axum::http::request::Parts) -> Request<()> {
    let mut head = Request::new(());
    *head.method_mut() = parts.method.clone();
    *head.uri_mut() = parts.uri.clone();
    *head.version_mut() = parts.version;
    *head.headers_mut() = parts.headers.clone();
    head
}

/// Opens a request stream to `target` and sends the request head. It uses
/// the pooled connection, and dials again once if that connection is gone.
async fn open_stream(
    node: &IrohNode,
    target: &IrohTarget,
    head: &axum::http::request::Parts,
) -> Result<Stream, SendError> {
    let pool = &node.inner.clients;
    let (mut generation, mut sender, pooled) =
        if let Some((generation, sender)) = pool.get(&target.id) {
            (generation, sender, true)
        } else {
            let (generation, sender) = dial(node, target).await?;
            (generation, sender, false)
        };
    match sender.send_request(request_head(head)).await {
        Ok(stream) => Ok(stream),
        // The head is over the peer's limit. Nothing was sent, and the
        // connection is still good.
        Err(StreamError::HeaderTooBig {
            actual_size,
            max_size,
            ..
        }) => Err(SendError::NotSent(format!(
            "the request head is {actual_size} bytes; the peer accepts {max_size}"
        ))),
        Err(_) if pooled => {
            pool.evict(&target.id, generation);
            (generation, sender) = dial(node, target).await?;
            sender
                .send_request(request_head(head))
                .await
                .map_err(|err| {
                    pool.evict(&target.id, generation);
                    SendError::NotSent(format!("sending the request failed: {err}"))
                })
        }
        Err(err) => {
            pool.evict(&target.id, generation);
            Err(SendError::NotSent(format!(
                "sending the request failed: {err}"
            )))
        }
    }
}

/// Open a connection to `target` and keep it, if the pool has room.
async fn dial(node: &IrohNode, target: &IrohTarget) -> Result<(u64, PeerSender), SendError> {
    let id = target.id.to_string();
    let conn = node
        .connect_direct(&id, target.direct, APP_ALPN)
        .await
        .map_err(|err| SendError::NotSent(err.to_string()))?;
    if conn.remote_id() != target.id {
        conn.close(0u32.into(), b"not the requested peer");
        return Err(SendError::WrongPeer(format!(
            "the peer proved {}, not {id}",
            conn.remote_id()
        )));
    }
    // The server's limits, the other way round: the peer cannot make this
    // node buffer a frame larger than a request head.
    let limit = crate::h3_server::DEFAULT_MAX_HEAD_BYTES;
    let quic =
        crate::h3_server::LimitedConnection::new(super::quic::Connection::new(conn.clone()), limit);
    let (mut driver, h3) = h3::client::builder()
        .max_field_section_size(limit)
        .build(quic)
        .await
        .map_err(|err| SendError::NotSent(format!("HTTP/3 with {id} failed: {err}")))?;
    let (unproved, requests) = watch::channel(None);
    let sender = PeerSender {
        h3,
        conn: conn.clone(),
        unproved: Arc::new(unproved),
    };
    let (generation, sender, kept) = node.inner.clients.insert(target.id, sender);
    // Drive the connection until it closes or the peer is silent, then take
    // it out of the pool. A silent connection is closed too: iroh sends a new
    // dial only to the address of an open connection, and the peer can be
    // back at another one. Its requests fail as sent.
    // A connection that was not kept closes when its last request ends.
    // The task does not keep the node alive.
    let node = Arc::downgrade(&node.inner);
    let peer = target.id;
    tokio::spawn(async move {
        let gone = tokio::select! {
            _ = std::future::poll_fn(|cx| driver.poll_close(cx)) => false,
            () = silent(&conn, requests) => true,
        };
        if kept && let Some(inner) = node.upgrade() {
            inner.clients.evict(&peer, generation);
        }
        if gone {
            tracing::debug!(peer = %peer, "iroh: the peer acknowledges nothing; closing");
            conn.close(0u32.into(), b"the peer is silent");
        }
    });
    Ok((generation, sender))
}

#[cfg(test)]
mod tests {
    use super::*;

    use tokio_util::sync::CancellationToken;

    use crate::config::IrohConfig;
    use crate::http_client::{Client, ClientError};

    const DEADLINE: Duration = Duration::from_secs(20);

    fn config(dir: &std::path::Path, name: &str) -> IrohConfig {
        IrohConfig {
            enabled: true,
            secret_key_path: dir.join(name),
            bind_addr: "127.0.0.1:0".to_owned(),
            ..IrohConfig::default()
        }
    }

    /// Echo the method, the body and the `x-test` header.
    async fn echo(
        method: axum::http::Method,
        headers: axum::http::HeaderMap,
        body: String,
    ) -> String {
        let header = headers
            .get("x-test")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("-")
            .to_owned();
        format!("{method} {body} {header}")
    }

    /// A served app and a client node that may call it.
    struct Peers {
        server: IrohNode,
        client: IrohNode,
        shutdown: CancellationToken,
        dir: tempfile::TempDir,
    }

    impl Peers {
        async fn new() -> Self {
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
            let app = axum::Router::new()
                .route(
                    "/",
                    axum::routing::get(
                        |axum::extract::RawQuery(query): axum::extract::RawQuery| async move {
                            query.unwrap_or_default()
                        },
                    ),
                )
                .route(
                    "/count",
                    axum::routing::get(|| async { axum::Json(serde_json::json!({ "n": 3 })) }),
                )
                .route("/echo", axum::routing::any(echo))
                .route(
                    "/stream-echo",
                    axum::routing::post(|body: axum::body::Body| async move {
                        axum::http::Response::new(body)
                    }),
                )
                .route(
                    "/reject",
                    axum::routing::post(|| async { axum::http::StatusCode::PAYLOAD_TOO_LARGE }),
                )
                .route(
                    "/signature",
                    axum::routing::get(|headers: axum::http::HeaderMap| async move {
                        let header = |name: &str| {
                            headers
                                .get(name)
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or_default()
                                .to_owned()
                        };
                        format!("{}\n{}", header("signature-input"), header("signature"))
                    }),
                )
                .route(
                    "/status/{code}",
                    axum::routing::get(
                        |axum::extract::Path(code): axum::extract::Path<u16>| async move {
                            axum::http::StatusCode::from_u16(code).unwrap()
                        },
                    ),
                );
            super::super::spawn_app(
                Some(&server),
                &server_config,
                app.into_service(),
                &crate::http_server::HttpLimits::default(),
                Duration::from_secs(2),
                shutdown.clone(),
            )
            .expect("serve_app is on");
            Self {
                server,
                client,
                shutdown,
                dir,
            }
        }

        /// The server's `iroh://<id>@<addr>` base URL.
        fn base(&self) -> String {
            format!(
                "iroh://{}@{}",
                self.server.id(),
                self.server.direct_addr().expect("bound")
            )
        }

        async fn close(self) {
            self.shutdown.cancel();
            self.server.close().await;
            self.client.close().await;
        }
    }

    fn url(text: &str) -> url::Url {
        url::Url::parse(text).unwrap()
    }

    const ID: &str = "af06a3e3291714e4f356c19c9b15cd1951ec6e6662aa77be07547f289383341d";

    #[test]
    fn a_target_is_an_endpoint_id_and_an_optional_address() {
        let id = EndpointId::from_str(ID).unwrap();
        assert_eq!(
            IrohTarget::from_url(&url(&format!("iroh://{ID}/x"))),
            Ok(IrohTarget { id, direct: None })
        );
        assert_eq!(
            IrohTarget::from_url(&url(&format!("iroh://{ID}@127.0.0.1:7947/x"))),
            Ok(IrohTarget {
                id,
                direct: Some("127.0.0.1:7947".parse().unwrap())
            })
        );
        assert_eq!(
            IrohTarget::from_url(&url(&format!("iroh://{ID}@[::1]:7947"))),
            Ok(IrohTarget {
                id,
                direct: Some("[::1]:7947".parse().unwrap())
            })
        );
        for bad in [
            format!("https://{ID}/x"),
            "iroh://not-a-key/x".to_owned(),
            format!("iroh://{ID}@example.com:7947/x"),
            format!("iroh://{ID}@127.0.0.1/x"),
            format!("iroh://{ID}:7947/x"),
            format!("iroh://{ID}:secret@127.0.0.1:7947/x"),
        ] {
            assert!(IrohTarget::from_url(&url(&bad)).is_err(), "{bad}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_client_calls_an_iroh_peer_and_reuses_the_connection() {
        let peers = Peers::new().await;
        let client = Client::new()
            .with_iroh(peers.client.clone())
            .with_base_url(peers.base());

        let response = tokio::time::timeout(
            DEADLINE,
            client
                .post("/echo")
                .header("x-test", "yes")
                .text_body("hello")
                .send(),
        )
        .await
        .expect("in time")
        .expect("sent");
        assert_eq!(response.status(), 200);
        assert_eq!(response.text(), "POST hello yes");

        let response = tokio::time::timeout(DEADLINE, client.get("/status/404").send())
            .await
            .expect("in time")
            .expect("sent");
        assert_eq!(response.status(), 404);
        assert_eq!(peers.client.inner.clients.len(), 1, "one connection");
        peers.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_named_client_resolves_an_iroh_base_url() {
        let peers = Peers::new().await;
        let config = crate::config::HttpClientConfig {
            base_urls: [("orders".to_owned(), peers.base())].into(),
            ..crate::config::HttpClientConfig::default()
        };
        let client = Client::from_config(&config)
            .with_iroh(peers.client.clone())
            .named("orders");
        let response = tokio::time::timeout(DEADLINE, client.get("/echo").send())
            .await
            .expect("in time")
            .expect("sent");
        assert_eq!(response.text(), "GET  -");
        peers.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn from_state_uses_the_apps_endpoint() {
        let peers = Peers::new().await;
        let state = crate::AppState::for_test();
        state.insert_extension(peers.client.clone());
        let response = tokio::time::timeout(
            DEADLINE,
            Client::from_state(&state)
                .with_base_url(peers.base())
                .get("/echo")
                .send(),
        )
        .await
        .expect("in time")
        .expect("sent");
        assert_eq!(response.status(), 200);
        peers.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn another_key_at_the_address_is_refused() {
        let peers = Peers::new().await;
        let dir = tempfile::tempdir().unwrap();
        let stranger = IrohNode::bind(&config(dir.path(), "stranger.key"))
            .await
            .unwrap();
        let wrong = format!(
            "iroh://{}@{}/echo",
            stranger.id(),
            peers.server.direct_addr().unwrap()
        );
        let client = Client::new()
            .with_iroh(peers.client.clone())
            .allow_any_iroh_peer();
        let error = tokio::time::timeout(DEADLINE, client.get(wrong).no_retry().send())
            .await
            .expect("in time")
            .expect_err("the server does not hold that key");
        assert!(matches!(error, ClientError::Iroh(_)), "{error}");
        stranger.close().await;
        peers.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_peer_the_app_did_not_name_is_refused_unless_the_client_allows_any() {
        let peers = Peers::new().await;
        let url = format!("{}/echo", peers.base());
        let client = Client::new().with_iroh(peers.client.clone());
        let error = client.get(&url).send().await.expect_err("not named");
        assert!(
            matches!(&error, ClientError::Iroh(message) if message.contains("allow_any_iroh_peer")),
            "{error}"
        );
        assert_eq!(peers.client.inner.clients.len(), 0, "nothing was dialed");

        let response =
            tokio::time::timeout(DEADLINE, client.allow_any_iroh_peer().get(&url).send())
                .await
                .expect("in time")
                .expect("sent");
        assert_eq!(response.status(), 200);
        peers.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_host_header_a_query_and_a_discarded_body_keep_the_connection() {
        let peers = Peers::new().await;
        let client = Client::new()
            .with_iroh(peers.client.clone())
            .with_base_url(peers.base());

        let response = tokio::time::timeout(
            DEADLINE,
            client.get("/echo").header("host", "orders.internal").send(),
        )
        .await
        .expect("in time")
        .expect("a Host header is dropped, not sent");
        assert_eq!(response.status(), 200);

        let response = tokio::time::timeout(
            DEADLINE,
            client.get(format!("{}?a=1&b=2", peers.base())).send(),
        )
        .await
        .expect("in time")
        .expect("sent");
        assert_eq!(response.text(), "a=1&b=2", "an empty path keeps its query");

        let response = tokio::time::timeout(
            DEADLINE,
            client.get("/count").discard_response_body().send(),
        )
        .await
        .expect("in time")
        .expect("sent");
        assert_eq!(response.status(), 200);
        assert!(response.bytes().is_empty(), "the body is not read");

        let response = tokio::time::timeout(DEADLINE, client.get("/count").send())
            .await
            .expect("in time")
            .expect("sent");
        assert_eq!(response.text(), r#"{"n":3}"#);
        assert_eq!(
            peers.client.inner.clients.len(),
            1,
            "one connection for all"
        );
        peers.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_peer_that_restarts_is_dialed_again() {
        let peers = Peers::new().await;
        let client = Client::new()
            .with_iroh(peers.client.clone())
            .allow_any_iroh_peer();
        let first = tokio::time::timeout(
            DEADLINE,
            client.get(format!("{}/echo", peers.base())).send(),
        )
        .await
        .expect("in time")
        .expect("sent");
        assert_eq!(first.status(), 200);

        // The same key on a new port: the kept connection is dead.
        peers.shutdown.cancel();
        peers.server.close().await;
        let server_config = IrohConfig {
            serve_app: true,
            allowed_peers: vec![peers.client.id().to_string()],
            ..config(peers.dir.path(), "server.key")
        };
        let server = IrohNode::bind(&server_config).await.unwrap();
        assert_eq!(server.id(), peers.server.id());
        let shutdown = CancellationToken::new();
        tokio::spawn(server.clone().run(shutdown.clone()));
        let app = axum::Router::new().route("/echo", axum::routing::any(echo));
        super::super::spawn_app(
            Some(&server),
            &server_config,
            app.into_service(),
            &crate::http_server::HttpLimits::default(),
            Duration::from_secs(2),
            shutdown.clone(),
        )
        .expect("serve_app is on");
        let base = format!("iroh://{}@{}", server.id(), server.direct_addr().unwrap());
        let again = tokio::time::timeout(DEADLINE, client.get(format!("{base}/echo")).send())
            .await
            .expect("in time")
            .expect("dialed again");
        assert_eq!(again.status(), 200);
        shutdown.cancel();
        server.close().await;
        peers.client.close().await;
    }

    /// A served app on a runtime of its own. Dropping the runtime stops the
    /// node as a killed process does: no peer gets a QUIC close.
    fn serve_on_own_runtime(config: IrohConfig) -> (tokio::runtime::Runtime, IrohNode) {
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .unwrap();
            let node = runtime.block_on(async {
                let node = IrohNode::bind(&config).await.unwrap();
                let shutdown = CancellationToken::new();
                tokio::spawn(node.clone().run(shutdown.clone()));
                let app = axum::Router::new()
                    .route("/echo", axum::routing::any(echo))
                    .route(
                        "/slow",
                        axum::routing::get(|| async {
                            tokio::time::sleep(SILENCE_LIMIT + Duration::from_secs(2)).await;
                            "slow"
                        }),
                    );
                super::super::spawn_app(
                    Some(&node),
                    &config,
                    app.into_service(),
                    &crate::http_server::HttpLimits::default(),
                    Duration::from_secs(2),
                    shutdown,
                )
                .expect("serve_app is on");
                node
            });
            (runtime, node)
        })
        .join()
        .unwrap()
    }

    fn base_of(node: &IrohNode) -> String {
        format!("iroh://{}@{}", node.id(), node.direct_addr().unwrap())
    }

    /// Kill a peer, start it again with the same key, and call it.
    async fn call_a_killed_and_restarted_peer(same_port: bool) {
        let dir = tempfile::tempdir().unwrap();
        let client_node = IrohNode::bind(&config(dir.path(), "client.key"))
            .await
            .unwrap();
        let mut server_config = IrohConfig {
            serve_app: true,
            allowed_peers: vec![client_node.id().to_string()],
            ..config(dir.path(), "server.key")
        };
        let (runtime, server) = serve_on_own_runtime(server_config.clone());
        let client = Client::new()
            .with_iroh(client_node.clone())
            .allow_any_iroh_peer();
        let first = client
            .get(format!("{}/echo", base_of(&server)))
            .send()
            .await
            .expect("sent");
        assert_eq!(first.status(), 200);

        if same_port {
            server_config.bind_addr = server.direct_addr().unwrap().to_string();
        }
        let id = server.id();
        drop(server);
        runtime.shutdown_background();
        // The old runtime frees the port when its tasks are gone.
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(client_node.inner.clients.len(), 1, "no close arrived");

        let (runtime, server) = serve_on_own_runtime(server_config);
        assert_eq!(server.id(), id);
        let start = std::time::Instant::now();
        let again = client
            .get(format!("{}/echo", base_of(&server)))
            .send()
            .await
            .expect("dialed again");
        assert_eq!(again.status(), 200);
        let took = start.elapsed();
        assert!(took < SILENCE_LIMIT * 2, "the call took {took:?}");
        drop(server);
        runtime.shutdown_background();
        client_node.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_peer_killed_and_restarted_on_its_port_is_dialed_again() {
        call_a_killed_and_restarted_peer(true).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_peer_killed_and_restarted_on_a_new_port_is_dialed_again() {
        call_a_killed_and_restarted_peer(false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_post_to_a_killed_peer_fails_and_leaves_the_pool() {
        let dir = tempfile::tempdir().unwrap();
        let client_node = IrohNode::bind(&config(dir.path(), "client.key"))
            .await
            .unwrap();
        let (runtime, server) = serve_on_own_runtime(IrohConfig {
            serve_app: true,
            allowed_peers: vec![client_node.id().to_string()],
            ..config(dir.path(), "server.key")
        });
        let client = Client::new()
            .with_iroh(client_node.clone())
            .with_base_url(base_of(&server));
        client.get("/echo").send().await.expect("sent");
        drop(server);
        runtime.shutdown_background();
        tokio::time::sleep(Duration::from_millis(500)).await;

        // The peer may have run the POST, so it is not sent again.
        let error = tokio::time::timeout(
            SILENCE_LIMIT * 2,
            client.post("/echo").text_body("once").send(),
        )
        .await
        .expect("in time")
        .expect_err("the peer is gone");
        assert!(matches!(error, ClientError::Iroh(_)), "{error}");
        assert_eq!(client_node.inner.clients.len(), 0, "the next call dials");
        client_node.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_slow_answer_does_not_close_the_connection() {
        let dir = tempfile::tempdir().unwrap();
        let client_node = IrohNode::bind(&config(dir.path(), "client.key"))
            .await
            .unwrap();
        let (runtime, server) = serve_on_own_runtime(IrohConfig {
            serve_app: true,
            allowed_peers: vec![client_node.id().to_string()],
            ..config(dir.path(), "server.key")
        });
        let client = Client::new()
            .with_iroh(client_node.clone())
            .with_base_url(base_of(&server));
        client.get("/echo").send().await.expect("sent");
        let generation = client_node.inner.clients.get(&server.id()).unwrap().0;
        let slow = client.get("/slow").no_retry().send().await.expect("sent");
        assert_eq!(slow.text(), "slow");
        let after = client_node.inner.clients.get(&server.id()).unwrap().0;
        assert_eq!(after, generation, "the same connection");
        drop(server);
        runtime.shutdown_background();
        client_node.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_web_bot_auth_signature_covers_the_authority_that_is_sent() {
        use base64::Engine as _;

        let peers = Peers::new().await;
        let seed = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([7u8; 32]);
        let key = crate::aeo::web_bot_auth::WebBotAuthKey::from_seed_b64(&seed).unwrap();
        let signer = crate::aeo::web_bot_auth::WebBotAuthSigner::new(key, "https://bot.example");
        let client = Client::new()
            .with_iroh(peers.client.clone())
            .with_base_url(peers.base());
        let response = tokio::time::timeout(
            DEADLINE,
            client.get("/signature").sign_web_bot_auth(&signer).send(),
        )
        .await
        .expect("in time")
        .expect("sent");
        let text = response.text();
        let (input, signature) = text.split_once('\n').expect("two headers");
        let created: u64 = input
            .split(";created=")
            .nth(1)
            .and_then(|rest| rest.split(';').next())
            .and_then(|n| n.parse().ok())
            .expect("a created time");
        // h3 sends the endpoint id as the authority, so the signature covers it.
        let expected = signer.sign(&peers.server.id().to_string(), created);
        assert_eq!(signature, expected.signature);
        assert_eq!(input, expected.signature_input);
        peers.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_early_response_ends_a_large_upload() {
        let peers = Peers::new().await;
        let client = Client::new()
            .with_iroh(peers.client.clone())
            .with_base_url(peers.base());
        // More than the stream's flow-control window: the upload cannot finish
        // while the server reads nothing.
        let response = tokio::time::timeout(
            DEADLINE,
            client
                .post("/reject")
                .bytes_body(vec![0u8; 16 << 20])
                .no_retry()
                .send(),
        )
        .await
        .expect("in time")
        .expect("the server's answer, not a send error");
        assert_eq!(response.status(), 413);
        peers.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_streamed_answer_gets_the_whole_upload() {
        let peers = Peers::new().await;
        let client = Client::new()
            .with_iroh(peers.client.clone())
            .with_base_url(peers.base());
        // The handler answers at once and streams the request body back, so
        // the upload must go on after the response head arrives.
        let body: Vec<u8> = (0..16u32 << 20).map(|i| (i % 251) as u8).collect();
        let response = tokio::time::timeout(
            DEADLINE,
            client
                .post("/stream-echo")
                .bytes_body(body.clone())
                .no_retry()
                .send(),
        )
        .await
        .expect("in time")
        .expect("sent");
        assert_eq!(response.status(), 200);
        assert!(response.bytes() == body, "the whole body comes back");
        peers.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_wire_call_goes_over_iroh() {
        #[derive(serde::Deserialize)]
        struct Count {
            n: u32,
        }
        impl crate::wire::WireShape for Count {
            const TYPE_NAME: &'static str = "Count";
            const SERIALIZED: &'static [crate::wire::WireField] = &[];
            const DESERIALIZED: &'static [crate::wire::WireField] = &[];
        }
        struct GetCount;
        impl crate::wire::Endpoint for GetCount {
            type Request = crate::wire::NoBody;
            type Response = Count;
            const SERVICE: &'static str = "orders";
            const NAME: &'static str = "get_count";
            const METHOD: &'static str = "GET";
            const PATH: &'static str = "/count";
            const HAS_BODY: bool = false;
        }

        let peers = Peers::new().await;
        let config = crate::config::HttpClientConfig {
            base_urls: [("orders".to_owned(), peers.base())].into(),
            ..crate::config::HttpClientConfig::default()
        };
        let http = Client::from_config(&config).with_iroh(peers.client.clone());
        let count = tokio::time::timeout(
            DEADLINE,
            crate::wire::call::<GetCount>(&http, &peers.base(), "/count", &crate::wire::NoBody),
        )
        .await
        .expect("in time")
        .expect("called");
        assert_eq!(count.n, 3);
        peers.close().await;
    }

    #[tokio::test]
    async fn a_client_without_an_endpoint_says_how_to_get_one() {
        let error = Client::new()
            .get(format!("iroh://{ID}/x"))
            .send()
            .await
            .expect_err("no endpoint");
        assert!(
            matches!(&error, ClientError::Iroh(message) if message.contains("from_state")),
            "{error}"
        );
    }

    #[tokio::test]
    async fn pin_to_and_redirect_following_do_not_apply_to_iroh() {
        let client = Client::new();
        let url = format!("iroh://{ID}/x");
        let pinned = client
            .get(&url)
            .pin_to("127.0.0.1:1".parse().unwrap())
            .send()
            .await;
        assert!(matches!(pinned, Err(ClientError::Iroh(_))), "{pinned:?}");
        let following = client.get(&url).follow_redirects(3, |_| true).send().await;
        assert!(
            matches!(following, Err(ClientError::Iroh(_))),
            "{following:?}"
        );
    }
}
