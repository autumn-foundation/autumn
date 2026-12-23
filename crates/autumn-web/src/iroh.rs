//! One iroh endpoint per process.
//!
//! iroh gives the process a QUIC endpoint whose address is an ed25519 public
//! key (an [`EndpointId`](crate::iroh::EndpointId)). Peers dial the key. The
//! TLS handshake proves that the peer holds the key. With a relay, iroh also
//! goes through NAT.
//!
//! [`IrohNode`](crate::iroh::IrohNode) owns the endpoint and gives each
//! incoming connection to the handler for its ALPN. The cluster transport is
//! one handler. An ALPN that no handler registered fails the handshake.
//!
//! The default config talks to no third party: no relay and no address
//! lookup. Peers dial `<endpoint-id>@<ip:port>`. See `[iroh]` in the
//! configuration guide.
// autumn-panic-gate: request-path module — production code path must be panic-free.
// See CONTRIBUTING.md "Request-path panic gate". Justify exceptions with
// #[allow(clippy::<lint>, reason = "…")] at the narrowest scope.
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented,
        clippy::indexing_slicing,
        clippy::string_slice,
        clippy::arithmetic_side_effects,
    )
)]

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ::iroh::endpoint::{Connection, Incoming, VarInt, presets};
use ::iroh::{Endpoint, EndpointAddr, PublicKey, RelayMap, RelayMode, RelayUrl, SecretKey};
use tokio::sync::{Semaphore, mpsc};
use tokio_util::sync::CancellationToken;

use crate::config::{IrohAddressLookup, IrohConfig, IrohRelayMode, parse_iroh_peer};

#[cfg(feature = "http-client")]
mod client;
#[cfg(feature = "http-client")]
mod gateway;
mod quic;
mod serve;

#[cfg(feature = "http-client")]
pub(crate) use client::{IrohTarget, SendError, send as send_request};
#[cfg(feature = "http-client")]
pub use gateway::{
    DEFAULT_MAX_BODY_BYTES, DEFAULT_MAX_IN_FLIGHT, DEFAULT_MAX_RESPONSE_BYTES, DEFAULT_TIMEOUT,
    Gateway,
};
pub(crate) use serve::spawn_app;
pub use serve::{APP_ALPN, IrohPeer, OptionalIrohPeer, peer_socket_addr};

pub use ::iroh::EndpointId;

/// The ALPN of the cluster transport.
pub const CLUSTER_ALPN: &[u8] = b"autumn/cluster/1";

/// Time limit for one incoming handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum number of incoming handshakes in progress. More are refused.
const MAX_PENDING_HANDSHAKES: usize = 64;

/// Depth of each handler queue. A connection that finds the queue full is
/// closed.
const HANDLER_QUEUE: usize = 64;

/// The QUIC close code when this node refuses a connection.
pub(crate) const REFUSED: u32 = 1;

/// The first refusal on an ALPN logs a warning, then each one after this
/// many. A peer that dials in a loop cannot fill the log.
const REFUSALS_PER_WARNING: u64 = 100;

/// The name of the endpoint's metrics source.
const METRICS_SOURCE: &str = "iroh:endpoint";

/// A failure to set up or use the iroh endpoint.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum IrohError {
    /// The secret key file could not be read or written.
    #[error("iroh: secret key file {}: {source}", path.display())]
    KeyIo {
        /// The key file.
        path: PathBuf,
        /// The I/O error.
        source: std::io::Error,
    },
    /// The secret key file does not hold a key.
    #[error(
        "iroh: secret key file {} must hold 32 bytes (raw, or as 64 hex characters)",
        path.display()
    )]
    KeyLength {
        /// The key file.
        path: PathBuf,
    },
    /// Group or others can access the secret key file.
    #[error(
        "iroh: secret key file {} has mode {mode:o}; only its owner may access it (chmod \
         0600), or set [iroh] allow_readable_secret_key = true",
        path.display()
    )]
    KeyMode {
        /// The key file.
        path: PathBuf,
        /// The permission bits of the file.
        mode: u32,
    },
    /// A setting in `[iroh]` is not valid.
    #[error("iroh: {0}")]
    Config(String),
    /// The endpoint could not bind.
    #[error("iroh: could not bind the endpoint on {addr}: {reason}")]
    Bind {
        /// The bind address.
        addr: String,
        /// Why the bind failed.
        reason: String,
    },
    /// A peer address is not `<endpoint-id>` or `<endpoint-id>@<ip:port>`.
    #[error("iroh: {peer:?} is not a peer address: {reason}")]
    Peer {
        /// The peer address.
        peer: String,
        /// Why it is not valid.
        reason: String,
    },
    /// A connection to a peer failed.
    #[error("iroh: could not connect to {peer}: {reason}")]
    Connect {
        /// The peer address.
        peer: String,
        /// Why the connection failed.
        reason: String,
    },
}

/// Format a peer address: `<id>`, or `<id>@<ip:port>`.
#[must_use]
pub fn format_peer_addr(id: &str, direct: Option<SocketAddr>) -> String {
    direct.map_or_else(|| id.to_owned(), |addr| format!("{id}@{addr}"))
}

/// Parse a peer address into an [`EndpointAddr`].
///
/// # Errors
///
/// Returns [`IrohError::Peer`] when `peer` is not `<id>` or `<id>@<ip:port>`.
pub fn peer_endpoint_addr(peer: &str) -> Result<EndpointAddr, IrohError> {
    let invalid = |reason: String| IrohError::Peer {
        peer: peer.to_owned(),
        reason,
    };
    let (id, direct) = parse_iroh_peer(peer).map_err(invalid)?;
    let id = PublicKey::from_str(id).map_err(|err| invalid(err.to_string()))?;
    let addr = EndpointAddr::new(id);
    Ok(match direct {
        Some(direct) => addr.with_ip_addr(direct),
        None => addr,
    })
}

/// Load the endpoint's secret key, or create it on first boot.
///
/// A new file gets mode `0600`, in a directory with mode `0700`. The file
/// holds the key as 64 hex characters. A file with 32 raw bytes is read too.
/// On Unix, a file that group or others can read is refused.
///
/// # Errors
///
/// Returns an [`IrohError`] when the file cannot be read or written, does not
/// hold a key, or is readable by others.
pub fn load_or_create_secret_key(path: &Path) -> Result<SecretKey, IrohError> {
    load_or_create_secret_key_with(path, false)
}

/// [`load_or_create_secret_key`], with the `[iroh] allow_readable_secret_key`
/// opt-in. When `allow_readable` is true, a file that group or others can
/// access is used, and a warning is logged.
///
/// # Errors
///
/// As [`load_or_create_secret_key`].
pub fn load_or_create_secret_key_with(
    path: &Path,
    allow_readable: bool,
) -> Result<SecretKey, IrohError> {
    let io = |source| IrohError::KeyIo {
        path: path.to_owned(),
        source,
    };
    match std::fs::File::open(path) {
        Ok(mut file) => {
            // The mode and the bytes come from one open file, so a swap of
            // the path between the two reads cannot mix two files.
            match check_key_mode(path, &file.metadata().map_err(io)?) {
                Err(IrohError::KeyMode { mode, .. }) if allow_readable => tracing::warn!(
                    path = %path.display(),
                    mode = %format_args!("{mode:o}"),
                    "iroh: the secret key file is not owner-only; \
                     allow_readable_secret_key = true lets it through"
                ),
                checked => checked?,
            }
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(&mut file, &mut bytes).map_err(io)?;
            decode_secret_key(&bytes).ok_or_else(|| IrohError::KeyLength {
                path: path.to_owned(),
            })
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let key = SecretKey::generate();
            match write_new_key(path, &key) {
                Ok(()) => Ok(key),
                // Another process created the key first: use that one.
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    load_or_create_secret_key_with(path, allow_readable)
                }
                Err(err) => Err(io(err)),
            }
        }
        Err(err) => Err(io(err)),
    }
}

fn decode_secret_key(bytes: &[u8]) -> Option<SecretKey> {
    if let Ok(raw) = <[u8; 32]>::try_from(bytes) {
        return Some(SecretKey::from_bytes(&raw));
    }
    let text = std::str::from_utf8(bytes).ok()?.trim();
    let decoded = hex::decode(text).ok()?;
    let raw = <[u8; 32]>::try_from(decoded.as_slice()).ok()?;
    Some(SecretKey::from_bytes(&raw))
}

#[cfg(unix)]
fn check_key_mode(path: &Path, metadata: &std::fs::Metadata) -> Result<(), IrohError> {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = metadata.permissions().mode() & 0o777;
    #[allow(
        clippy::verbose_bit_mask,
        reason = "0o077 reads as the group and other bits"
    )]
    let owner_only = mode & 0o077 == 0;
    if owner_only {
        Ok(())
    } else {
        Err(IrohError::KeyMode {
            path: path.to_owned(),
            mode,
        })
    }
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps, reason = "same signature as the Unix check")]
const fn check_key_mode(_path: &Path, _metadata: &std::fs::Metadata) -> Result<(), IrohError> {
    Ok(())
}

fn write_new_key(path: &Path, key: &SecretKey) -> std::io::Result<()> {
    use std::io::Write as _;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        let mut dir = std::fs::DirBuilder::new();
        dir.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut dir, 0o700);
        dir.create(parent)?;
    }
    // Write a temporary file, then link it to `path`. A crash never leaves a
    // part key at `path`, and the link fails when `path` exists, so two
    // processes that start at once never share or replace a key.
    let mut temp_name = path.as_os_str().to_owned();
    temp_name.push(format!(".tmp-{}", key.public()));
    let temp = PathBuf::from(temp_name);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = (|| {
        let mut file = options.open(&temp)?;
        file.write_all(hex::encode(key.to_bytes()).as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        std::fs::hard_link(&temp, path)
    })();
    let _ = std::fs::remove_file(&temp);
    written
}

/// Decides if a peer may use an ALPN. The endpoint calls it after the
/// handshake, before a handler gets the connection.
pub type PeerFilter = Arc<dyn Fn(&EndpointId) -> bool + Send + Sync>;

/// The queue and the peer filter of one ALPN.
#[derive(Clone)]
struct Handler {
    queue: mpsc::Sender<Connection>,
    allow: Option<PeerFilter>,
    /// How to admit a refused peer. The refusal warning shows it.
    hint: &'static str,
    /// Connections closed because `allow` did not accept the peer.
    refused: Arc<AtomicU64>,
}

impl Handler {
    /// Count a refused peer. Log the first refusal, and each
    /// [`REFUSALS_PER_WARNING`]th after it.
    fn note_refused(&self, alpn: &[u8], peer: &EndpointId) {
        let before = self.refused.fetch_add(1, Ordering::Relaxed);
        if before.checked_rem(REFUSALS_PER_WARNING) == Some(0) {
            tracing::warn!(
                peer = %peer,
                alpn = %alpn.escape_ascii(),
                refused = before.saturating_add(1),
                hint = self.hint,
                "iroh: refused a peer that may not connect"
            );
        }
    }
}

struct Inner {
    endpoint: Endpoint,
    handlers: Mutex<BTreeMap<Vec<u8>, Handler>>,
    allowed_peers: BTreeSet<EndpointId>,
    /// Open h3 connections to the peers this node calls.
    #[cfg(feature = "http-client")]
    clients: client::Pool,
}

/// The process's iroh endpoint and its ALPN registry.
///
/// Cheap to clone. Call [`IrohNode::run`] once to accept connections.
#[derive(Clone)]
pub struct IrohNode {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for IrohNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IrohNode")
            .field("id", &self.id().to_string())
            .finish_non_exhaustive()
    }
}

impl IrohNode {
    /// Bind the endpoint from `[iroh]`.
    ///
    /// Loads or creates the secret key, then binds `bind_addr` with the
    /// relay and address-lookup modes of the config.
    ///
    /// # Errors
    ///
    /// Returns an [`IrohError`] when the key, a setting or the bind fails.
    pub async fn bind(config: &IrohConfig) -> Result<Self, IrohError> {
        Self::bind_with_provider(config, crate::tls_provider::provider()).await
    }

    /// Bind as [`Self::bind`] does, with `provider` for the QUIC handshake.
    async fn bind_with_provider(
        config: &IrohConfig,
        provider: Arc<rustls::crypto::CryptoProvider>,
    ) -> Result<Self, IrohError> {
        let secret = load_or_create_secret_key_with(
            &config.secret_key_path,
            config.allow_readable_secret_key,
        )?;
        let bind_addr: SocketAddr = config
            .bind_addr
            .parse()
            .map_err(|err| IrohError::Config(format!("bind_addr {:?}: {err}", config.bind_addr)))?;
        let allowed_peers = config
            .allowed_peers
            .iter()
            .map(|peer| {
                PublicKey::from_str(peer)
                    .map_err(|err| IrohError::Config(format!("allowed_peers {peer:?}: {err}")))
            })
            .collect::<Result<BTreeSet<_>, _>>()?;

        let bind_failed = |reason: String| IrohError::Bind {
            addr: config.bind_addr.clone(),
            reason,
        };
        // No TLS tickets: a connection that this node opens never resumes a
        // session, so it never sends 0-RTT data that a third party could
        // replay.
        let mut builder = Endpoint::builder(presets::Minimal)
            .max_tls_tickets(0)
            .crypto_provider(provider)
            .secret_key(secret)
            .relay_mode(relay_mode(config)?)
            .clear_ip_transports()
            .bind_addr(bind_addr)
            .map_err(|err| bind_failed(err.to_string()))?;
        if config.address_lookup == IrohAddressLookup::N0Dns {
            builder = builder
                .address_lookup(::iroh::address_lookup::PkarrPublisher::n0_dns())
                .address_lookup(::iroh::address_lookup::PkarrResolver::n0_dns())
                .address_lookup(::iroh::address_lookup::DnsAddressLookup::n0_dns());
        }
        let endpoint = builder
            .bind()
            .await
            .map_err(|err| bind_failed(err.to_string()))?;
        if bind_addr.ip().is_unspecified() {
            wait_for_interface_addrs(&endpoint).await;
        }
        Ok(Self {
            inner: Arc::new(Inner {
                endpoint,
                handlers: Mutex::new(BTreeMap::new()),
                allowed_peers,
                #[cfg(feature = "http-client")]
                clients: client::Pool::default(),
            }),
        })
    }

    /// This endpoint's id: its public key.
    #[must_use]
    pub fn id(&self) -> EndpointId {
        self.inner.endpoint.id()
    }

    /// The underlying endpoint.
    #[must_use]
    pub fn endpoint(&self) -> &Endpoint {
        &self.inner.endpoint
    }

    /// The `[iroh] allowed_peers` ids.
    #[must_use]
    pub fn allowed_peers(&self) -> &BTreeSet<EndpointId> {
        &self.inner.allowed_peers
    }

    /// A direct address of this endpoint that a peer can dial.
    ///
    /// The bound socket when it names an IP. When the bind is on the
    /// unspecified address, the first interface address iroh found. `None`
    /// when there is none.
    #[must_use]
    pub fn direct_addr(&self) -> Option<SocketAddr> {
        let bound = self.inner.endpoint.bound_sockets();
        if let Some(addr) = bound.iter().find(|addr| !addr.ip().is_unspecified()) {
            return Some(*addr);
        }
        let port = bound.first().map(SocketAddr::port)?;
        self.inner
            .endpoint
            .addr()
            .ip_addrs()
            .find(|addr| addr.port() == port)
            .copied()
    }

    /// This endpoint's peer address: `<id>@<direct address>`, or `<id>`.
    #[must_use]
    pub fn dial_addr(&self) -> String {
        format_peer_addr(&self.id().to_string(), self.direct_addr())
    }

    /// Accept connections for `alpn`.
    ///
    /// When `[iroh] allowed_peers` is set, only those peers get through.
    /// Else any peer does. Returns the queue of connections. A second call
    /// for the same ALPN replaces the first.
    ///
    /// The endpoint accepts 0-RTT data from a client that keeps TLS tickets:
    /// iroh has no switch to refuse it. Autumn clients keep none, so they
    /// never send it. The handler gets a connection only after the handshake
    /// ends. A replay of captured packets cannot end the handshake, so a
    /// replayed early request never reaches the handler.
    #[must_use]
    pub fn register(&self, alpn: &[u8]) -> mpsc::Receiver<Connection> {
        let allow = (!self.inner.allowed_peers.is_empty())
            .then(|| set_filter(self.inner.allowed_peers.clone()));
        self.add_handler(alpn, allow, "add the peer to [iroh] allowed_peers")
    }

    /// Accept connections for `alpn` only from the peers in `allow`.
    ///
    /// The handshake completes, then a peer not in `allow` is closed before
    /// the handler sees it.
    #[must_use]
    pub fn register_with_allow_list(
        &self,
        alpn: &[u8],
        allow: impl IntoIterator<Item = EndpointId>,
    ) -> mpsc::Receiver<Connection> {
        self.add_handler(
            alpn,
            Some(set_filter(allow.into_iter().collect())),
            "the allow-list of this protocol does not name the peer",
        )
    }

    /// Accept connections for `alpn` only from the peers that `allow`
    /// accepts. `allow` runs once per connection, after the handshake. It
    /// does not apply `[iroh] allowed_peers`: use [`register`](Self::register)
    /// for that.
    #[must_use]
    pub fn register_with_filter(
        &self,
        alpn: &[u8],
        allow: impl Fn(&EndpointId) -> bool + Send + Sync + 'static,
    ) -> mpsc::Receiver<Connection> {
        self.add_handler(
            alpn,
            Some(Arc::new(allow)),
            "the filter of this protocol does not accept the peer",
        )
    }

    /// [`register_with_filter`](Self::register_with_filter), with the `hint`
    /// that the refusal warning shows.
    #[cfg(feature = "cluster")]
    pub(crate) fn register_with_filter_and_hint(
        &self,
        alpn: &[u8],
        allow: impl Fn(&EndpointId) -> bool + Send + Sync + 'static,
        hint: &'static str,
    ) -> mpsc::Receiver<Connection> {
        self.add_handler(alpn, Some(Arc::new(allow)), hint)
    }

    fn add_handler(
        &self,
        alpn: &[u8],
        allow: Option<PeerFilter>,
        hint: &'static str,
    ) -> mpsc::Receiver<Connection> {
        let (queue, accepted) = mpsc::channel(HANDLER_QUEUE);
        let mut handlers = self.lock_handlers();
        // A counter never goes back, so a new handler keeps the old count.
        let refused = handlers
            .get(alpn)
            .map(|handler| Arc::clone(&handler.refused))
            .unwrap_or_default();
        handlers.insert(
            alpn.to_vec(),
            Handler {
                queue,
                allow,
                hint,
                refused,
            },
        );
        // Under the lock: two registrations at once must not install an older
        // list over a newer one.
        self.inner
            .endpoint
            .set_alpns(handlers.keys().cloned().collect());
        drop(handlers);
        accepted
    }

    fn lock_handlers(&self) -> std::sync::MutexGuard<'_, BTreeMap<Vec<u8>, Handler>> {
        self.inner
            .handlers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// How many connections each ALPN closed because the peer may not
    /// connect.
    fn refused_by_alpn(&self) -> Vec<(String, u64)> {
        self.lock_handlers()
            .iter()
            .map(|(alpn, handler)| {
                (
                    alpn.escape_ascii().to_string(),
                    handler.refused.load(Ordering::Relaxed),
                )
            })
            .collect()
    }

    /// How many connections `alpn` closed because the peer may not connect.
    #[cfg(test)]
    pub(crate) fn refused_peers(&self, alpn: &[u8]) -> u64 {
        self.lock_handlers()
            .get(alpn)
            .map_or(0, |handler| handler.refused.load(Ordering::Relaxed))
    }

    /// Connect to `peer` (`<id>` or `<id>@<ip:port>`) on `alpn`.
    ///
    /// The handshake proves that the remote end holds the key of `<id>`.
    ///
    /// # Errors
    ///
    /// Returns an [`IrohError`] when the address is not valid or the
    /// connection fails.
    pub async fn connect(&self, peer: &str, alpn: &[u8]) -> Result<Connection, IrohError> {
        let addr = peer_endpoint_addr(peer)?;
        self.inner
            .endpoint
            .connect(addr, alpn)
            .await
            .map_err(|err| IrohError::Connect {
                peer: peer.to_owned(),
                reason: err.to_string(),
            })
    }

    /// Connect to the peer with endpoint id `id` on `alpn`, trying each
    /// address in `direct`. iroh uses the addresses it already knows too.
    ///
    /// # Errors
    ///
    /// Returns an [`IrohError`] when `id` is not an endpoint id or the
    /// connection fails.
    pub async fn connect_direct(
        &self,
        id: &str,
        direct: impl IntoIterator<Item = SocketAddr>,
        alpn: &[u8],
    ) -> Result<Connection, IrohError> {
        let key = PublicKey::from_str(id).map_err(|err| IrohError::Peer {
            peer: id.to_owned(),
            reason: err.to_string(),
        })?;
        let addr = direct
            .into_iter()
            .fold(EndpointAddr::new(key), EndpointAddr::with_ip_addr);
        self.inner
            .endpoint
            .connect(addr, alpn)
            .await
            .map_err(|err| IrohError::Connect {
                peer: id.to_owned(),
                reason: err.to_string(),
            })
    }

    /// Accept connections and give each to the handler of its ALPN, until
    /// `shutdown` fires or the endpoint closes.
    pub async fn run(self, shutdown: CancellationToken) {
        let pending = Arc::new(Semaphore::new(MAX_PENDING_HANDSHAKES));
        loop {
            let incoming = tokio::select! {
                incoming = self.inner.endpoint.accept() => incoming,
                () = shutdown.cancelled() => return,
            };
            let Some(incoming) = incoming else { return };
            // Ask each client to prove its address first. A spoofed source
            // cannot answer, so it never holds a handshake slot. The QUIC
            // layer also sends a handshake failure only to a proved address.
            // A post-quantum key share puts the ClientHello in two packets,
            // so without the proof a refused ALPN gets no answer and the
            // client waits until its idle timeout.
            if !incoming.remote_addr_validated() {
                if let Err(err) = incoming.retry() {
                    err.into_incoming().refuse();
                }
                continue;
            }
            let Ok(permit) = Arc::clone(&pending).try_acquire_owned() else {
                tracing::debug!("iroh: too many handshakes in progress; refusing a connection");
                incoming.refuse();
                continue;
            };
            let node = self.clone();
            let shutdown = shutdown.child_token();
            tokio::spawn(async move {
                let _permit = permit;
                tokio::select! {
                    () = node.dispatch(incoming) => {}
                    () = shutdown.cancelled() => {}
                }
            });
        }
    }

    async fn dispatch(&self, incoming: Incoming) {
        let Ok(accepting) = incoming.accept() else {
            return;
        };
        // Wait for the full handshake. Do not use `into_0rtt` here: it gives
        // out early data, which a third party can replay.
        let conn = match tokio::time::timeout(HANDSHAKE_TIMEOUT, accepting).await {
            Ok(Ok(conn)) => conn,
            Ok(Err(err)) => {
                tracing::debug!(error = %err, "iroh: incoming handshake failed");
                return;
            }
            Err(_) => {
                tracing::debug!("iroh: incoming handshake timed out");
                return;
            }
        };
        let handler = self.lock_handlers().get(conn.alpn()).cloned();
        let Some(handler) = handler else {
            conn.close(VarInt::from_u32(REFUSED), b"unknown protocol");
            return;
        };
        let remote = conn.remote_id();
        if handler.allow.as_ref().is_some_and(|allow| !allow(&remote)) {
            // Before the close, so a peer that sees the close is counted.
            handler.note_refused(conn.alpn(), &remote);
            conn.close(VarInt::from_u32(REFUSED), b"not allowed");
            return;
        }
        if let Err(
            mpsc::error::TrySendError::Full(conn) | mpsc::error::TrySendError::Closed(conn),
        ) = handler.queue.try_send(conn)
        {
            conn.close(VarInt::from_u32(REFUSED), b"busy");
        }
    }

    /// Close the endpoint and every connection on it.
    pub async fn close(&self) {
        self.inner.endpoint.close().await;
    }
}

/// A filter that accepts the peers in `set`.
fn set_filter(set: BTreeSet<EndpointId>) -> PeerFilter {
    Arc::new(move |id| set.contains(id))
}

/// The `autumn_iroh_*` families on the actuator, per the table in
/// `docs/guide/iroh.md`.
struct IrohMetricsSource {
    node: IrohNode,
}

impl crate::actuator::MetricsSource for IrohMetricsSource {
    #[allow(
        clippy::cast_precision_loss,
        reason = "Prometheus values are f64 by definition; this counter would \
                  have to pass 2^53 refusals to lose a unit"
    )]
    fn collect(&self) -> Vec<crate::actuator::MetricFamily> {
        use crate::actuator::{MetricFamily, MetricKind, MetricSample};

        // The app registers its ALPNs, so the label is a closed set.
        vec![MetricFamily {
            name: "autumn_iroh_refused_peers_total".to_owned(),
            help: "Incoming iroh connections closed because the peer may not connect, \
                   by ALPN."
                .to_owned(),
            kind: MetricKind::Counter,
            samples: self
                .node
                .refused_by_alpn()
                .into_iter()
                .map(|(alpn, count)| MetricSample {
                    labels: vec![("alpn".to_owned(), alpn)],
                    value: count as f64,
                })
                .collect(),
        }]
    }
}

/// Time limit to close the endpoint at shutdown.
pub(crate) const CLOSE_BUDGET: Duration = Duration::from_secs(2);

/// Bind the `[iroh]` endpoint at boot, put it and its metrics source on
/// `state`, and accept connections until `shutdown` fires.
///
/// Returns `None` when `[iroh] enabled = false`. The endpoint id is public and
/// is logged. The secret key is never logged.
///
/// # Errors
///
/// Returns an [`IrohError`] when the endpoint cannot bind.
pub async fn start_from_config(
    state: &crate::state::AppState,
    config: &IrohConfig,
    shutdown: &CancellationToken,
) -> Result<Option<IrohNode>, IrohError> {
    if !config.enabled {
        return Ok(None);
    }
    let node = IrohNode::bind(config).await?;
    tracing::info!(
        endpoint_id = %node.id(),
        dial_addr = %node.dial_addr(),
        relay = ?config.relay,
        address_lookup = ?config.address_lookup,
        "iroh endpoint bound"
    );
    if let Err(error) = state.metrics_source_registry().register(
        METRICS_SOURCE,
        Arc::new(IrohMetricsSource { node: node.clone() }),
    ) {
        tracing::warn!("iroh: the endpoint's metrics are not published: {error}");
    }
    state.insert_extension(node.clone());
    tokio::spawn(node.clone().run(shutdown.clone()));
    Ok(Some(node))
}

/// Time limit to find the interface addresses after a wildcard bind.
const INTERFACE_ADDRS_BUDGET: Duration = Duration::from_secs(1);

/// Wait until iroh knows an interface address, or for
/// [`INTERFACE_ADDRS_BUDGET`]. A wildcard bind finds them after `bind`
/// returns, and the dial address that boot logs needs one.
async fn wait_for_interface_addrs(endpoint: &Endpoint) {
    let found = async {
        while endpoint.addr().ip_addrs().next().is_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let _ = tokio::time::timeout(INTERFACE_ADDRS_BUDGET, found).await;
}

fn relay_mode(config: &IrohConfig) -> Result<RelayMode, IrohError> {
    Ok(match config.relay {
        IrohRelayMode::Disabled => RelayMode::Disabled,
        IrohRelayMode::N0 => RelayMode::Default,
        IrohRelayMode::Custom => {
            let urls = config
                .relay_urls
                .iter()
                .map(|url| {
                    url.parse::<RelayUrl>()
                        .map_err(|err| IrohError::Config(format!("relay_urls {url:?}: {err}")))
                })
                .collect::<Result<Vec<_>, _>>()?;
            RelayMode::Custom(urls.into_iter().collect::<RelayMap>())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::time::Duration;

    const ALPN: &[u8] = b"autumn/test/1";
    const OTHER_ALPN: &[u8] = b"autumn/other/1";
    const DEADLINE: Duration = Duration::from_secs(10);

    fn config(dir: &std::path::Path, name: &str) -> crate::config::IrohConfig {
        crate::config::IrohConfig {
            enabled: true,
            secret_key_path: dir.join(name),
            bind_addr: "127.0.0.1:0".to_owned(),
            ..crate::config::IrohConfig::default()
        }
    }

    #[test]
    fn a_new_secret_key_file_is_owner_only_and_reused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keys").join("iroh.key");
        let first = load_or_create_secret_key(&path).expect("creates the key");
        let second = load_or_create_secret_key(&path).expect("reads the key");
        assert_eq!(first.public(), second.public(), "the identity is stable");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "only the owner can read the key");
        }
    }

    #[test]
    fn a_secret_key_file_of_the_wrong_length_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("iroh.key");
        std::fs::write(&path, b"short").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let err = load_or_create_secret_key(&path).expect_err("not a key");
        assert!(err.to_string().contains("32 bytes"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn a_secret_key_file_that_others_can_read_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("iroh.key");
        load_or_create_secret_key(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let err = load_or_create_secret_key(&path).expect_err("group and others can read it");
        assert!(err.to_string().contains("0600"), "{err}");
        assert!(
            err.to_string().contains("allow_readable_secret_key"),
            "{err}"
        );
        let key = load_or_create_secret_key_with(&path, true).expect("the opt-in lets it through");
        assert_eq!(
            key.public(),
            load_or_create_secret_key_with(&path, true)
                .unwrap()
                .public()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_nodes_connect_by_id_and_address_and_dispatch_by_alpn() {
        let dir = tempfile::tempdir().unwrap();
        let server = IrohNode::bind(&config(dir.path(), "server.key"))
            .await
            .unwrap();
        let client = IrohNode::bind(&config(dir.path(), "client.key"))
            .await
            .unwrap();
        let shutdown = tokio_util::sync::CancellationToken::new();
        let mut accepted = server.register(ALPN);
        tokio::spawn(server.clone().run(shutdown.clone()));

        let conn = tokio::time::timeout(DEADLINE, client.connect(&server.dial_addr(), ALPN))
            .await
            .expect("in time")
            .expect("connects by id@addr");
        let incoming = tokio::time::timeout(DEADLINE, accepted.recv())
            .await
            .expect("in time")
            .expect("the ALPN handler gets the connection");
        assert_eq!(incoming.remote_id(), client.id());
        assert_eq!(conn.remote_id(), server.id());
        shutdown.cancel();
        server.close().await;
        client.close().await;
    }

    /// The endpoint keeps no TLS session tickets. So a second dial to the
    /// same peer cannot send 0-RTT data, which a third party could replay.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_second_dial_cannot_send_early_data() {
        let dir = tempfile::tempdir().unwrap();
        let server = IrohNode::bind(&config(dir.path(), "server.key"))
            .await
            .unwrap();
        let client = IrohNode::bind(&config(dir.path(), "client.key"))
            .await
            .unwrap();
        let shutdown = tokio_util::sync::CancellationToken::new();
        let mut accepted = server.register(ALPN);
        tokio::spawn(server.clone().run(shutdown.clone()));

        let first = tokio::time::timeout(DEADLINE, client.connect(&server.dial_addr(), ALPN))
            .await
            .expect("in time")
            .expect("connects");
        let held = tokio::time::timeout(DEADLINE, accepted.recv())
            .await
            .expect("in time")
            .expect("accepted");
        // The server sends its session tickets after the handshake.
        tokio::time::sleep(Duration::from_millis(300)).await;
        first.close(VarInt::from_u32(0), b"done");
        drop(held);

        // The control: an endpoint that keeps tickets can send early data on
        // its second dial. So the test can see the difference.
        let control = client_with_tickets().await;
        let server_addr = peer_endpoint_addr(&server.dial_addr()).unwrap();
        let warm = control.connect(server_addr.clone(), ALPN).await.unwrap();
        let _warm_held = accepted.recv().await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        warm.close(VarInt::from_u32(0), b"done");
        let control_dial = control
            .connect_with_opts(server_addr, ALPN, ::iroh::endpoint::ConnectOptions::new())
            .await
            .expect("starts the handshake");
        assert!(
            control_dial.into_0rtt().is_ok(),
            "with tickets, the second dial can send early data"
        );
        control.close().await;

        let connecting = client
            .endpoint()
            .connect_with_opts(
                peer_endpoint_addr(&server.dial_addr()).unwrap(),
                ALPN,
                ::iroh::endpoint::ConnectOptions::new(),
            )
            .await
            .expect("starts the handshake");
        assert!(
            connecting.into_0rtt().is_err(),
            "no ticket, so no 0-RTT data on the second dial"
        );
        shutdown.cancel();
        server.close().await;
        client.close().await;
    }

    /// An endpoint that keeps TLS tickets, as another iroh client can.
    async fn client_with_tickets() -> Endpoint {
        Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0".parse::<SocketAddr>().unwrap())
            .unwrap()
            .bind()
            .await
            .unwrap()
    }

    /// The endpoint accepts early data from a client that keeps tickets. A
    /// handler gets the connection only after the client finishes the
    /// handshake. A replay of captured packets cannot do that, because it has
    /// no key of the session. So a replayed early request never runs.
    ///
    /// The client runs on its own runtime, which makes progress only in
    /// `block_on`. Between two calls it is silent, as a replay is.
    #[test]
    fn early_data_waits_for_the_end_of_the_handshake() {
        let server_rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let client_rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let server = server_rt
            .block_on(IrohNode::bind(&config(dir.path(), "server.key")))
            .unwrap();
        let mut accepted = server.register(ALPN);
        let server_addr = peer_endpoint_addr(&server.dial_addr()).unwrap();
        let next_incoming = || {
            server_rt.block_on(async {
                tokio::time::timeout(DEADLINE, server.endpoint().accept())
                    .await
                    .expect("in time")
                    .expect("the endpoint is open")
            })
        };

        // A client that keeps tickets, and one full handshake to get them.
        let client = client_rt.block_on(client_with_tickets());
        let warm_server = server.clone();
        let warm = server_rt.spawn(async move {
            let incoming = warm_server.endpoint().accept().await.unwrap();
            warm_server.dispatch(incoming).await;
        });
        client_rt.block_on(async {
            let conn = client.connect(server_addr.clone(), ALPN).await.unwrap();
            warm.await.unwrap();
            // The server sends its session tickets after the handshake.
            tokio::time::sleep(Duration::from_millis(300)).await;
            conn.close(VarInt::from_u32(0), b"done");
        });
        assert!(accepted.try_recv().is_ok(), "the full handshake");

        // Send a request as early data, then go silent.
        let early_request = || {
            client_rt.block_on(async {
                let connecting = client
                    .connect_with_opts(
                        server_addr.clone(),
                        ALPN,
                        ::iroh::endpoint::ConnectOptions::new(),
                    )
                    .await
                    .expect("starts the handshake");
                let Ok(early) = connecting.into_0rtt() else {
                    panic!("the client has a ticket");
                };
                let (mut send, recv) = early.open_bi().await.unwrap();
                send.write_all(b"once").await.unwrap();
                send.finish().unwrap();
                tokio::time::sleep(Duration::from_millis(300)).await;
                (early, send, recv)
            })
        };

        // The control: the server accepts the early data, and can read it
        // before the handshake ends. So the wait in `dispatch` is what
        // protects the handler.
        let control_request = early_request();
        let incoming = next_incoming();
        let body = server_rt.block_on(async {
            let control = incoming.accept().unwrap().into_0rtt();
            let body = tokio::time::timeout(DEADLINE, async {
                let (_send, mut recv) = control.accept_bi().await.unwrap();
                recv.read_to_end(16).await.unwrap()
            })
            .await
            .expect("the early data is there with no handshake");
            control.close(VarInt::from_u32(0), b"done");
            body
        });
        assert_eq!(body, b"once");
        drop(control_request);

        let request = early_request();
        let incoming = next_incoming();
        let node = server.clone();
        let dispatched = server_rt.spawn(async move { node.dispatch(incoming).await });
        let early = server_rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(1), accepted.recv()).await
        });
        assert!(
            early.is_err(),
            "a handler got early data before the handshake ended"
        );
        assert!(!dispatched.is_finished(), "still waits for the client");

        // The client continues and ends the handshake. The handler gets the
        // request.
        let conn = client_rt
            .block_on(async { tokio::time::timeout(DEADLINE, accepted.recv()).await })
            .expect("in time")
            .expect("the handshake ends");
        let body = client_rt.block_on(async {
            tokio::time::timeout(DEADLINE, async {
                let (_send, mut recv) = conn.accept_bi().await.unwrap();
                recv.read_to_end(16).await.unwrap()
            })
            .await
            .expect("in time")
        });
        assert_eq!(body, b"once");
        drop(request);
        client_rt.block_on(client.close());
        server_rt.block_on(server.close());
    }

    /// A log sink for one test.
    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Boot logs the endpoint id, at every level. It never logs the secret
    /// key, and `Debug` does not show it.
    #[tokio::test(flavor = "current_thread")]
    async fn boot_logs_the_endpoint_id_and_never_the_secret_key() {
        let sink = Sink::default();
        let writer = sink.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let _guard = tracing::dispatcher::set_default(&tracing::Dispatch::new(subscriber));

        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path(), "boot.key");
        let state = crate::state::AppState::for_test();
        let shutdown = CancellationToken::new();
        let node = start_from_config(&state, &config, &shutdown)
            .await
            .expect("binds")
            .expect("enabled");
        let key = std::fs::read_to_string(&config.secret_key_path).unwrap();
        let key = key.trim();
        assert_eq!(key.len(), 64, "the key file holds the key as hex");
        let debug = format!("{node:?}");
        shutdown.cancel();
        node.close().await;

        let logs = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        assert!(
            logs.contains(&node.id().to_string()),
            "the sink gets the boot log"
        );
        assert!(!logs.contains(key), "the logs never hold the secret key");
        assert!(!debug.contains(key), "Debug never shows the secret key");
    }

    /// Connect `client` to `server` on [`ALPN`]. Return whether it connected.
    async fn connects(server: &IrohNode, client: &IrohNode) -> bool {
        let shutdown = tokio_util::sync::CancellationToken::new();
        let _accepted = server.register(ALPN);
        tokio::spawn(server.clone().run(shutdown.clone()));
        let result =
            tokio::time::timeout(DEADLINE, client.connect(&server.dial_addr(), ALPN)).await;
        shutdown.cancel();
        matches!(result, Ok(Ok(_)))
    }

    fn provider_with(
        groups: Vec<&'static dyn rustls::crypto::SupportedKxGroup>,
    ) -> Arc<rustls::crypto::CryptoProvider> {
        Arc::new(rustls::crypto::CryptoProvider {
            kx_groups: groups,
            ..rustls::crypto::CryptoProvider::clone(&crate::tls_provider::provider())
        })
    }

    /// A peer that offers only ML-KEM-1024 (CNSA 2.0) connects. A node on a
    /// provider with no post-quantum group would refuse it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_endpoint_offers_post_quantum_key_exchange() {
        use rustls::crypto::aws_lc_rs::kx_group;
        let dir = tempfile::tempdir().unwrap();
        let server = IrohNode::bind(&config(dir.path(), "server.key"))
            .await
            .unwrap();
        let cnsa = IrohNode::bind_with_provider(
            &config(dir.path(), "cnsa.key"),
            provider_with(vec![kx_group::MLKEM1024]),
        )
        .await
        .unwrap();
        assert!(
            connects(&server, &cnsa).await,
            "an ML-KEM-1024 peer connects"
        );
        server.close().await;
        cnsa.close().await;
    }

    /// A peer with only classical groups still connects.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_classical_peer_still_connects() {
        use rustls::crypto::aws_lc_rs::kx_group;
        let dir = tempfile::tempdir().unwrap();
        let server = IrohNode::bind(&config(dir.path(), "server.key"))
            .await
            .unwrap();
        let classical = IrohNode::bind_with_provider(
            &config(dir.path(), "classical.key"),
            provider_with(vec![kx_group::X25519]),
        )
        .await
        .unwrap();
        assert!(
            connects(&server, &classical).await,
            "an X25519 peer connects"
        );
        server.close().await;
        classical.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unregistered_alpn_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let server = IrohNode::bind(&config(dir.path(), "server.key"))
            .await
            .unwrap();
        let client = IrohNode::bind(&config(dir.path(), "client.key"))
            .await
            .unwrap();
        let shutdown = tokio_util::sync::CancellationToken::new();
        let _accepted = server.register(ALPN);
        tokio::spawn(server.clone().run(shutdown.clone()));
        let result =
            tokio::time::timeout(DEADLINE, client.connect(&server.dial_addr(), OTHER_ALPN)).await;
        assert!(
            matches!(result, Ok(Err(_))),
            "a protocol nobody registered is refused at once, not left to time out: {result:?}"
        );
        shutdown.cancel();
        server.close().await;
        client.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_allow_list_turns_away_other_peers() {
        let dir = tempfile::tempdir().unwrap();
        let friend = IrohNode::bind(&config(dir.path(), "friend.key"))
            .await
            .unwrap();
        let stranger = IrohNode::bind(&config(dir.path(), "stranger.key"))
            .await
            .unwrap();
        let server = IrohNode::bind(&config(dir.path(), "server.key"))
            .await
            .unwrap();
        let shutdown = tokio_util::sync::CancellationToken::new();
        let mut accepted = server.register_with_allow_list(ALPN, [friend.id()]);
        tokio::spawn(server.clone().run(shutdown.clone()));

        let refused = tokio::time::timeout(DEADLINE, async {
            let conn = stranger.connect(&server.dial_addr(), ALPN).await?;
            conn.closed().await;
            Ok::<_, IrohError>(())
        })
        .await;
        assert!(refused.is_ok(), "the stranger's connection ends");
        assert!(
            tokio::time::timeout(Duration::from_millis(300), accepted.recv())
                .await
                .is_err(),
            "the handler never sees a peer that is not on the list"
        );

        let _conn = friend
            .connect(&server.dial_addr(), ALPN)
            .await
            .expect("the friend connects");
        let incoming = tokio::time::timeout(DEADLINE, accepted.recv())
            .await
            .expect("in time")
            .expect("the handler gets the friend");
        assert_eq!(incoming.remote_id(), friend.id());
        shutdown.cancel();
        for node in [server, friend, stranger] {
            node.close().await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_configured_allow_list_applies_to_every_registered_alpn() {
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
        let shutdown = tokio_util::sync::CancellationToken::new();
        let mut accepted = server.register(ALPN);
        tokio::spawn(server.clone().run(shutdown.clone()));

        if let Ok(conn) = stranger.connect(&server.dial_addr(), ALPN).await {
            let _ = tokio::time::timeout(DEADLINE, conn.closed()).await;
        }
        let _conn = friend.connect(&server.dial_addr(), ALPN).await.unwrap();
        let first = tokio::time::timeout(DEADLINE, accepted.recv())
            .await
            .expect("in time")
            .expect("a connection");
        assert_eq!(
            first.remote_id(),
            friend.id(),
            "only the friend gets through"
        );
        shutdown.cancel();
        for node in [server, friend, stranger] {
            node.close().await;
        }
    }

    /// The first refusal logs, and then each hundredth.
    #[test]
    fn a_flood_of_refusals_logs_one_warning_in_a_hundred() {
        let sink = Sink::default();
        let writer = sink.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let handler = Handler {
            queue: mpsc::channel(1).0,
            allow: None,
            hint: "test",
            refused: Arc::default(),
        };
        let peer = SecretKey::from_bytes(&[7; 32]).public();
        tracing::subscriber::with_default(subscriber, || {
            for _ in 0..201 {
                handler.note_refused(ALPN, &peer);
            }
        });
        assert_eq!(handler.refused.load(Ordering::Relaxed), 201);
        let logs = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        assert_eq!(logs.lines().count(), 3, "refusals 1, 101 and 201: {logs}");
        assert!(logs.contains("refused=101"), "{logs}");
    }

    /// The samples of the refusal counter on the actuator, as
    /// `(alpn, value)`.
    fn refusal_samples(state: &crate::state::AppState) -> Vec<(String, f64)> {
        state
            .metrics_source_registry()
            .collect_all()
            .into_iter()
            .flat_map(|(_, families)| families)
            .filter(|family| family.name == "autumn_iroh_refused_peers_total")
            .flat_map(|family| family.samples)
            .map(|sample| (sample.labels[0].1.clone(), sample.value))
            .collect()
    }

    /// A peer that is not on `[iroh] allowed_peers` moves the counter on the
    /// actuator, and the first refusal logs a warning that names the peer.
    #[tokio::test(flavor = "current_thread")]
    async fn a_peer_off_the_allow_list_is_counted_and_warned_about() {
        let sink = Sink::default();
        let writer = sink.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let _guard = tracing::dispatcher::set_default(&tracing::Dispatch::new(subscriber));

        let dir = tempfile::tempdir().unwrap();
        let friend = IrohNode::bind(&config(dir.path(), "friend.key"))
            .await
            .unwrap();
        let stranger = IrohNode::bind(&config(dir.path(), "stranger.key"))
            .await
            .unwrap();
        let state = crate::state::AppState::for_test();
        let shutdown = CancellationToken::new();
        let server = start_from_config(
            &state,
            &crate::config::IrohConfig {
                allowed_peers: vec![friend.id().to_string()],
                ..config(dir.path(), "server.key")
            },
            &shutdown,
        )
        .await
        .expect("binds")
        .expect("enabled");
        let _accepted = server.register(ALPN);
        assert_eq!(
            refusal_samples(&state),
            [("autumn/test/1".to_owned(), 0.0)],
            "the series exists before the first refusal"
        );

        for _ in 0..2 {
            let conn = stranger.connect(&server.dial_addr(), ALPN).await.unwrap();
            tokio::time::timeout(DEADLINE, conn.closed())
                .await
                .expect("the server closes the stranger");
        }
        let _conn = friend.connect(&server.dial_addr(), ALPN).await.unwrap();
        assert_eq!(
            refusal_samples(&state),
            [("autumn/test/1".to_owned(), 2.0)],
            "each refusal counts, and an admitted peer does not"
        );

        // A second registration replaces the handler. The counter goes on.
        let _accepted = server.register(ALPN);
        assert_eq!(refusal_samples(&state), [("autumn/test/1".to_owned(), 2.0)]);

        shutdown.cancel();
        for node in [server, friend, stranger.clone()] {
            node.close().await;
        }
        let logs = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        let warnings: Vec<_> = logs
            .lines()
            .filter(|line| line.contains("refused a peer"))
            .collect();
        assert_eq!(warnings.len(), 1, "the second refusal is quiet: {logs}");
        assert!(warnings[0].contains("WARN"), "{logs}");
        assert!(warnings[0].contains(&stranger.id().to_string()), "{logs}");
        assert!(warnings[0].contains("allowed_peers"), "{logs}");
    }

    #[test]
    fn a_new_key_file_is_written_whole_and_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("iroh.key");
        let key = load_or_create_secret_key(&path).unwrap();
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(
            names,
            vec![std::ffi::OsString::from("iroh.key")],
            "no temporary file stays"
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            text.trim(),
            hex::encode(key.to_bytes()),
            "the file holds the key as hex"
        );
        assert_eq!(
            write_new_key(&path, &SecretKey::generate())
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::AlreadyExists,
            "a second writer never replaces the key"
        );
        assert_eq!(
            load_or_create_secret_key(&path).unwrap().public(),
            key.public()
        );
    }

    #[test]
    fn a_dial_addr_names_the_id_and_a_bound_socket() {
        let id = "af06a3e3291714e4f356c19c9b15cd1951ec6e6662aa77be07547f289383341d";
        let addr: SocketAddr = "127.0.0.1:7947".parse().unwrap();
        assert_eq!(
            format_peer_addr(id, Some(addr)),
            format!("{id}@127.0.0.1:7947")
        );
        assert_eq!(format_peer_addr(id, None), id);
    }
}
