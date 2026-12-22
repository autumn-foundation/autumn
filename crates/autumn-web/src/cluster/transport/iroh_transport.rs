//! The cluster transport over the `[iroh]` endpoint.
//!
//! A peer address is `<endpoint-id>` or `<endpoint-id>@<ip:port>`. Each frame
//! goes on its own QUIC uni stream. The frames, the HMAC envelope, the
//! drop-on-full queues and the farewell lane are the same as on TCP.
//!
//! One connection to a peer carries frames in both directions. When a peer
//! dials this node, this node also writes to the peer on that connection. A
//! node that can dial out but cannot be dialed (behind NAT) still gets every
//! push back, so the cluster does not become one-way.
//!
//! The frame source is the peer's endpoint id, which the TLS handshake
//! proves. [`PeerTransport::verify_sender`] refuses a frame when the record
//! that the sender gives for itself names a different endpoint id.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::SocketAddr;
use std::str::FromStr as _;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use ::iroh::endpoint::{Connection, ReadToEndError, VarInt};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{
    DEFAULT_INBOUND_IDLE_TIMEOUT, DIAL_TIMEOUT, FAREWELL_LANE_CAPACITY, InFlightFrame,
    IncomingFrames, MAX_INBOUND_CONNECTIONS, MAX_UNAUTHENTICATED_FRAMES, PEER_QUEUE_CAPACITY,
    PeerAddr, PeerLanes, PeerTransport, RECONNECT_BACKOFF_MAX, RECONNECT_BACKOFF_MIN, TransportIo,
    WRITE_TIMEOUT, WriterLanes, claim_inbound_slot, retire_writers,
};
use crate::cluster::wire::{LENGTH_PREFIX_BYTES, MAX_FRAME_BYTES};
use crate::config::parse_iroh_peer;
use crate::entropy::Entropy;
use crate::iroh::{CLUSTER_ALPN, EndpointId, IrohNode};

/// The largest uni stream accepted: one frame and its length prefix.
const MAX_STREAM_BYTES: usize = MAX_FRAME_BYTES.saturating_add(LENGTH_PREFIX_BYTES);

/// The QUIC close code when this node closes a cluster connection.
const CLOSED_BY_CLUSTER: u32 = 2;

/// One connection that the writers use, and the count of frames written
/// on it.
#[derive(Clone)]
struct Tracked {
    conn: Connection,
    /// Frames this node wrote on `conn`. The reader of `conn` reads it, so a
    /// connection that only carries this node's frames is not idle.
    writes: Arc<AtomicU64>,
}

/// The connection that the writers use for each peer endpoint id.
///
/// The writers look here before they dial, so a connection that a peer
/// opened also carries this node's frames to that peer. The newest
/// connection wins: after a peer restarts, its new connection replaces the
/// old one.
#[derive(Default)]
struct Connections {
    by_peer: Mutex<HashMap<String, Tracked>>,
}

impl Connections {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Tracked>> {
        self.by_peer.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The connection to `peer`, when it is still open.
    fn get(&self, peer: &str) -> Option<Tracked> {
        let mut by_peer = self.lock();
        if by_peer
            .get(peer)
            .is_some_and(|tracked| tracked.conn.close_reason().is_some())
        {
            by_peer.remove(peer);
        }
        by_peer.get(peer).cloned()
    }

    /// Make `conn` the connection for `peer`. Returns its write count.
    fn insert(&self, peer: &str, conn: Connection) -> Arc<AtomicU64> {
        let writes = Arc::new(AtomicU64::new(0));
        self.lock().insert(
            peer.to_owned(),
            Tracked {
                conn,
                writes: Arc::clone(&writes),
            },
        );
        writes
    }

    /// Forget `conn` when it is still the connection for `peer`.
    fn forget(&self, peer: &str, conn: &Connection) {
        let mut by_peer = self.lock();
        if by_peer
            .get(peer)
            .is_some_and(|known| known.conn.stable_id() == conn.stable_id())
        {
            by_peer.remove(peer);
        }
    }
}

/// The direct addresses known for each peer endpoint id: from the seeds
/// and from the member records. A dial tries all of them.
type Hints = Arc<Mutex<HashMap<String, BTreeSet<SocketAddr>>>>;

/// The endpoint ids that may connect: the seeds and the members in the view.
type Known = Arc<RwLock<BTreeSet<EndpointId>>>;

/// One peer's unauthenticated-frame count, and the token that closes every
/// connection from that peer.
struct Strikes {
    count: u32,
    close: CancellationToken,
    connections: usize,
}

/// The unauthenticated-frame budget, per peer endpoint id.
#[derive(Default)]
struct Budget {
    by_peer: Mutex<BTreeMap<String, Strikes>>,
}

impl Budget {
    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Strikes>> {
        self.by_peer.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Count one connection from `peer` until the guard drops. Returns the
    /// token that closes it.
    fn register(self: &Arc<Self>, peer: &str) -> (CancellationToken, BudgetGuard) {
        let mut by_peer = self.lock();
        let strikes = by_peer.entry(peer.to_owned()).or_insert_with(|| Strikes {
            count: 0,
            close: CancellationToken::new(),
            connections: 0,
        });
        // A peer that spent its budget starts again on a new connection, as on
        // TCP.
        if strikes.close.is_cancelled() {
            strikes.count = 0;
            strikes.close = CancellationToken::new();
        }
        strikes.connections = strikes.connections.saturating_add(1);
        let close = strikes.close.clone();
        drop(by_peer);
        (
            close,
            BudgetGuard {
                budget: Arc::clone(self),
                peer: peer.to_owned(),
            },
        )
    }

    fn note_unauthenticated(&self, peer: &str) {
        let mut by_peer = self.lock();
        let Some(strikes) = by_peer.get_mut(peer) else {
            return;
        };
        strikes.count = strikes.count.saturating_add(1);
        if strikes.count < MAX_UNAUTHENTICATED_FRAMES {
            return;
        }
        strikes.close.cancel();
        drop(by_peer);
        tracing::warn!(
            peer = %peer,
            budget = MAX_UNAUTHENTICATED_FRAMES,
            "cluster: iroh peer spent its unauthenticated-frame budget without \
             proving the shared secret; closing its connections"
        );
    }
}

/// Removes a peer's budget entry when its last connection ends.
struct BudgetGuard {
    budget: Arc<Budget>,
    peer: String,
}

impl Drop for BudgetGuard {
    fn drop(&mut self) {
        let mut by_peer = self.budget.lock();
        if let Some(strikes) = by_peer.get_mut(&self.peer) {
            strikes.connections = strikes.connections.saturating_sub(1);
            if strikes.connections == 0 {
                by_peer.remove(&self.peer);
            }
        }
    }
}

/// What a connection reader needs, shared by every connection.
#[derive(Clone)]
struct Readers {
    inbound: mpsc::Sender<(PeerAddr, Vec<u8>)>,
    connections: Arc<Connections>,
    budget: Arc<Budget>,
    framing_rejections: Arc<AtomicU64>,
    idle_timeout: Duration,
    shutdown: CancellationToken,
}

/// The cluster transport over the `[iroh]` endpoint.
pub struct IrohPeerTransport {
    node: IrohNode,
    own_id: String,
    advertise: Option<SocketAddr>,
    accepted: Mutex<Option<mpsc::Receiver<Connection>>>,
    incoming: Mutex<Option<IncomingFrames>>,
    inbound_tx: mpsc::Sender<(PeerAddr, Vec<u8>)>,
    peers: Mutex<BTreeMap<PeerAddr, PeerLanes>>,
    io: Mutex<Option<TransportIo>>,
    readers: Mutex<Option<Readers>>,
    connections: Arc<Connections>,
    hints: Hints,
    known: Known,
    /// Connections refused because the peer is not known.
    #[cfg(test)]
    refused: Arc<AtomicU64>,
    /// Accept any peer. Set by [`accept_any_peer`](Self::accept_any_peer).
    any_peer: Arc<AtomicBool>,
    budget: Arc<Budget>,
    live_inbound: Arc<AtomicUsize>,
    framing_rejections: Arc<AtomicU64>,
    dropped: Arc<AtomicU64>,
    in_flight: Arc<AtomicUsize>,
    idle_timeout: Duration,
}

impl std::fmt::Debug for IrohPeerTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IrohPeerTransport")
            .field("id", &self.own_id)
            .finish_non_exhaustive()
    }
}

impl IrohPeerTransport {
    /// Register the cluster ALPN on `node`.
    ///
    /// When `[iroh] allowed_peers` is set, only those ids can connect. If it
    /// is not set, only the known peers can connect: the seeds and the
    /// members that the node has learned.
    /// [`accept_any_peer`](Self::accept_any_peer) removes that limit.
    /// `advertise` is the direct `ip:port` that peers dial; when `None`, the
    /// node advertises its own direct address.
    pub fn new(node: IrohNode, advertise: Option<SocketAddr>) -> Self {
        let known = Known::default();
        let refused = Arc::new(AtomicU64::new(0));
        let any_peer = Arc::new(AtomicBool::new(false));
        let accepted = if node.allowed_peers().is_empty() {
            let filter = Arc::clone(&known);
            let count = Arc::clone(&refused);
            let any = Arc::clone(&any_peer);
            node.register_with_filter(CLUSTER_ALPN, move |id| {
                let admitted = any.load(Ordering::Relaxed)
                    || filter
                        .read()
                        .unwrap_or_else(PoisonError::into_inner)
                        .contains(id);
                if !admitted {
                    note_refused(&count, id);
                }
                admitted
            })
        } else {
            node.register(CLUSTER_ALPN)
        };
        let (inbound_tx, incoming) = mpsc::channel(PEER_QUEUE_CAPACITY);
        Self {
            own_id: node.id().to_string(),
            node,
            advertise,
            accepted: Mutex::new(Some(accepted)),
            incoming: Mutex::new(Some(incoming)),
            inbound_tx,
            peers: Mutex::new(BTreeMap::new()),
            io: Mutex::new(None),
            readers: Mutex::new(None),
            connections: Arc::new(Connections::default()),
            hints: Hints::default(),
            known,
            #[cfg(test)]
            refused,
            any_peer,
            budget: Arc::new(Budget::default()),
            live_inbound: Arc::new(AtomicUsize::new(0)),
            framing_rejections: Arc::new(AtomicU64::new(0)),
            dropped: Arc::new(AtomicU64::new(0)),
            in_flight: Arc::new(AtomicUsize::new(0)),
            idle_timeout: DEFAULT_INBOUND_IDLE_TIMEOUT,
        }
    }

    /// Accept a connection from any endpoint id, not only from the known
    /// peers. The MAC check on each frame still applies. When
    /// `[iroh] allowed_peers` is set, it still applies.
    #[must_use]
    pub fn accept_any_peer(self) -> Self {
        self.any_peer.store(true, Ordering::Relaxed);
        self
    }

    /// How many connections this node closed because it did not know the
    /// peer.
    #[cfg(test)]
    fn refused_peers(&self) -> u64 {
        self.refused.load(Ordering::Relaxed)
    }

    /// Set how long a connection may go without a frame from the peer
    /// before it is closed.
    #[must_use]
    pub const fn with_inbound_idle_timeout(mut self, idle_timeout: Duration) -> Self {
        self.idle_timeout = idle_timeout;
        self
    }

    fn lock_peers(&self) -> std::sync::MutexGuard<'_, BTreeMap<PeerAddr, PeerLanes>> {
        self.peers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_io(&self) -> std::sync::MutexGuard<'_, Option<TransportIo>> {
        self.io.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn readers(&self) -> Option<Readers> {
        self.readers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn writer_for(&self, to: &str) -> Option<PeerLanes> {
        let mut peers = self.lock_peers();
        if peers.get(to).is_some_and(|lanes| lanes.pushes.is_closed()) {
            peers.remove(to);
        }
        if let Some(existing) = peers.get(to) {
            return Some(existing.clone());
        }
        let (runtime, shutdown, entropy) = self.lock_io().as_ref().map(|io| {
            (
                io.runtime.clone(),
                io.writers.child_token(),
                Arc::clone(&io.entropy),
            )
        })?;
        let readers = self.readers()?;
        let (pushes, queue) = mpsc::channel(PEER_QUEUE_CAPACITY);
        let (farewell, departure) = mpsc::channel(FAREWELL_LANE_CAPACITY);
        runtime.spawn(iroh_writer(
            Writer {
                to: to.to_owned(),
                node: self.node.clone(),
                hints: Arc::clone(&self.hints),
                readers,
                shutdown,
                entropy,
                in_flight: Arc::clone(&self.in_flight),
            },
            WriterLanes {
                queue,
                departure,
                dropped: Arc::clone(&self.dropped),
            },
        ));
        let lanes = PeerLanes { pushes, farewell };
        peers.insert(to.to_owned(), lanes.clone());
        drop(peers);
        Some(lanes)
    }

    /// The endpoint id of a peer address, or `None` when it is not one.
    fn peer_id(addr: &str) -> Option<&str> {
        parse_iroh_peer(addr.trim()).ok().map(|(id, _)| id)
    }
}

impl PeerTransport for IrohPeerTransport {
    fn send(&self, to: &str, frame: Vec<u8>) {
        let Some(lanes) = self.writer_for(to) else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        };
        if lanes.pushes.try_send(frame).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn send_farewell(&self, to: &str, frame: Vec<u8>) -> bool {
        let Some(lanes) = self.writer_for(to) else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return false;
        };
        if lanes.farewell.try_send(frame).is_ok() {
            return true;
        }
        self.dropped.fetch_add(1, Ordering::Relaxed);
        false
    }

    fn take_incoming(&self) -> Option<IncomingFrames> {
        self.incoming
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    fn local_addr(&self) -> SocketAddr {
        self.node
            .direct_addr()
            .or_else(|| self.node.endpoint().bound_sockets().first().copied())
            .unwrap_or_else(|| SocketAddr::from(([0, 0, 0, 0], 0)))
    }

    fn advertise_addr(&self, configured: Option<&str>) -> String {
        let direct = self
            .advertise
            .or_else(|| configured.map(str::trim).and_then(|addr| addr.parse().ok()));
        let wildcard = self
            .node
            .endpoint()
            .bound_sockets()
            .iter()
            .all(|addr| addr.ip().is_unspecified());
        let direct = direct.or_else(|| {
            let found = self.node.direct_addr();
            if wildcard {
                // One of several interfaces, and it may not be the one peers
                // can route to (a VPN or a container bridge).
                tracing::warn!(
                    advertised = ?found,
                    "cluster: the iroh endpoint binds every interface, so the advertised \
                     address is a guess; set cluster.advertise_addr"
                );
            }
            found
        });
        crate::iroh::format_peer_addr(&self.own_id, direct)
    }

    fn dial_targets(&self, targets: BTreeSet<String>) -> BTreeSet<String> {
        // One target per endpoint id, never this node. Every direct address
        // for the id becomes a dial hint, so a stale seed address cannot hide
        // the address that the peer advertises now.
        let mut hints: HashMap<String, BTreeSet<SocketAddr>> = HashMap::new();
        for target in targets {
            let Ok((id, direct)) = parse_iroh_peer(target.trim()) else {
                tracing::debug!(peer = %target, "cluster: not an iroh peer address; skipping");
                continue;
            };
            if id == self.own_id {
                continue;
            }
            let addrs = hints.entry(id.to_owned()).or_default();
            addrs.extend(direct);
        }
        let ids: BTreeSet<String> = hints.keys().cloned().collect();
        *self.hints.lock().unwrap_or_else(PoisonError::into_inner) = hints;
        // The targets are the seeds and the members in the view: the peers
        // that may connect.
        *self.known.write().unwrap_or_else(PoisonError::into_inner) = ids
            .iter()
            .filter_map(|id| EndpointId::from_str(id).ok())
            .collect();
        ids
    }

    fn verify_sender(&self, from: &str, advertised: Option<&str>) -> bool {
        // No record: a push that leaves out its sender's record, or a Leave
        // from a sender this node never met. Neither names an identity.
        advertised.is_some_and(|addr| Self::peer_id(addr) == Some(from))
    }

    fn start(&self, shutdown: &CancellationToken, entropy: &Arc<dyn Entropy>) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            tracing::warn!(
                "cluster: the iroh transport was started outside a Tokio runtime; \
                 no cluster I/O will run"
            );
            return;
        };
        let writers = CancellationToken::new();
        {
            let mut io = self.lock_io();
            if io.is_some() {
                return;
            }
            *io = Some(TransportIo {
                runtime: runtime.clone(),
                writers: writers.clone(),
                entropy: Arc::clone(entropy),
            });
        }
        let readers = Readers {
            inbound: self.inbound_tx.clone(),
            connections: Arc::clone(&self.connections),
            budget: Arc::clone(&self.budget),
            framing_rejections: Arc::clone(&self.framing_rejections),
            idle_timeout: self.idle_timeout,
            // The writers' token: a connection that carries the farewell must
            // outlive the app's token as long as the writers do.
            shutdown: writers.clone(),
        };
        *self.readers.lock().unwrap_or_else(PoisonError::into_inner) = Some(readers.clone());
        runtime.spawn(retire_writers(shutdown.clone(), writers));
        let accepted = self
            .accepted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(accepted) = accepted {
            runtime.spawn(accept_loop(
                accepted,
                readers,
                Arc::clone(&self.live_inbound),
                shutdown.child_token(),
            ));
        }
    }

    fn pending_frames(&self) -> usize {
        let queued: usize = self.lock_peers().values().map(PeerLanes::queued).sum();
        queued.saturating_add(self.in_flight.load(Ordering::Relaxed))
    }

    fn dropped_frames(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    fn framing_rejections(&self) -> u64 {
        self.framing_rejections.load(Ordering::Relaxed)
    }

    fn note_unauthenticated_frame(&self, from: &str) {
        self.budget.note_unauthenticated(from);
    }

    fn retain_peers(&self, live: &BTreeSet<String>) {
        self.lock_peers().retain(|addr, _| live.contains(addr));
    }
}

/// Whether the peer closed `conn` because it refused this node.
fn refused_by_peer(conn: &Connection) -> bool {
    matches!(
        conn.close_reason(),
        Some(::iroh::endpoint::ConnectionError::ApplicationClosed(close))
            if close.error_code == VarInt::from_u32(crate::iroh::REFUSED)
    )
}

/// Count a refused peer. Log the first refusal and each 100th after it.
fn note_refused(count: &AtomicU64, id: &EndpointId) {
    let before = count.fetch_add(1, Ordering::Relaxed);
    if before.checked_rem(100) == Some(0) {
        tracing::warn!(
            peer = %id,
            refused = before.saturating_add(1),
            "cluster: refused an iroh peer that this node does not know; add it to \
             seed_peers, or set [cluster] accept_any_iroh_peer = true"
        );
    }
}

/// Take connections from the endpoint and read frames off each.
async fn accept_loop(
    mut accepted: mpsc::Receiver<Connection>,
    readers: Readers,
    live: Arc<AtomicUsize>,
    shutdown: CancellationToken,
) {
    loop {
        let conn = tokio::select! {
            conn = accepted.recv() => conn,
            () = shutdown.cancelled() => return,
        };
        let Some(conn) = conn else { return };
        let Some(slot) = claim_inbound_slot(&live) else {
            tracing::warn!(
                cap = MAX_INBOUND_CONNECTIONS,
                "cluster: inbound connection cap reached; closing the new iroh connection"
            );
            conn.close(VarInt::from_u32(CLOSED_BY_CLUSTER), b"busy");
            continue;
        };
        let peer = conn.remote_id().to_string();
        let writes = readers.connections.insert(&peer, conn.clone());
        tokio::spawn(read_frames(conn, peer, writes, readers.clone(), Some(slot)));
    }
}

/// Read one frame per uni stream off `conn`, and hand each up as from `peer`.
///
/// Ends when the connection closes, when no frame went either way for the
/// idle timeout, when a stream is larger than a frame, or when the peer
/// spends its unauthenticated-frame budget.
async fn read_frames(
    conn: Connection,
    peer: String,
    writes: Arc<AtomicU64>,
    readers: Readers,
    slot: Option<super::InboundSlot>,
) {
    let _slot = slot;
    let (close, _budget) = readers.budget.register(&peer);
    let mut written = writes.load(Ordering::Relaxed);
    loop {
        let stream = tokio::select! {
            stream = tokio::time::timeout(readers.idle_timeout, conn.accept_uni()) => stream,
            () = close.cancelled() => break,
            () = readers.shutdown.cancelled() => break,
        };
        let mut stream = match stream {
            Ok(Ok(stream)) => stream,
            Ok(Err(_)) => break,
            Err(_elapsed) => {
                // Not idle while this node writes on it: a connection can carry
                // frames one way only.
                let now = writes.load(Ordering::Relaxed);
                if now != written {
                    written = now;
                    continue;
                }
                tracing::debug!(peer = %peer, "cluster: iroh connection idle; closing it");
                break;
            }
        };
        let read = tokio::select! {
            read = tokio::time::timeout(readers.idle_timeout, stream.read_to_end(MAX_STREAM_BYTES)) => read,
            () = close.cancelled() => break,
            () = readers.shutdown.cancelled() => break,
        };
        let frame = match read {
            Ok(Ok(frame)) => frame,
            Ok(Err(ReadToEndError::TooLong)) => {
                readers.framing_rejections.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(peer = %peer, "cluster: iroh stream larger than a frame; closing");
                break;
            }
            // A reset stream drops one frame. It counts against the peer's
            // budget: else a stream opened and reset before each idle deadline
            // holds the connection open with no frame to judge.
            Ok(Err(_)) => {
                readers.budget.note_unauthenticated(&peer);
                continue;
            }
            Err(_elapsed) => break,
        };
        let handed_up = tokio::select! {
            sent = readers.inbound.send((peer.clone(), frame)) => sent,
            () = close.cancelled() => break,
            () = readers.shutdown.cancelled() => break,
        };
        if handed_up.is_err() {
            // The receive loop is gone, but the writers may still send the
            // farewell on this connection. Keep it open until they stop.
            tokio::select! {
                () = close.cancelled() => {}
                () = readers.shutdown.cancelled() => {}
            }
            break;
        }
    }
    readers.connections.forget(&peer, &conn);
    // A local close replaces the peer's close reason. The writer reads that
    // reason to see a refusal, so close only a connection that is open.
    if conn.close_reason().is_none() {
        conn.close(VarInt::from_u32(CLOSED_BY_CLUSTER), b"closed");
    }
}

/// What one peer's writer task owns.
struct Writer {
    to: PeerAddr,
    node: IrohNode,
    hints: Hints,
    readers: Readers,
    shutdown: CancellationToken,
    entropy: Arc<dyn Entropy>,
    in_flight: Arc<AtomicUsize>,
}

impl Writer {
    /// A connection to the peer: one that is open (in either direction), or a
    /// new one. A new connection also gets a reader.
    async fn connection(&self, peer: &str) -> Option<Tracked> {
        if let Some(tracked) = self.readers.connections.get(peer) {
            return Some(tracked);
        }
        let direct: Vec<SocketAddr> = self
            .hints
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(peer)
            .map(|addrs| addrs.iter().copied().collect())
            .unwrap_or_default();
        let dial = self.node.connect_direct(peer, direct, CLUSTER_ALPN);
        let dialled = tokio::select! {
            result = tokio::time::timeout(DIAL_TIMEOUT, dial) => result,
            () = self.shutdown.cancelled() => return None,
        };
        match dialled {
            Ok(Ok(conn)) => {
                let writes = self.readers.connections.insert(peer, conn.clone());
                tokio::spawn(read_frames(
                    conn.clone(),
                    peer.to_owned(),
                    Arc::clone(&writes),
                    self.readers.clone(),
                    None,
                ));
                Some(Tracked { conn, writes })
            }
            Ok(Err(err)) => {
                tracing::debug!(peer = %self.to, error = %err, "cluster: iroh dial failed");
                None
            }
            Err(_) => None,
        }
    }

    /// Write `frame` on its own uni stream, and wait until the peer has it.
    ///
    /// The wait keeps [`PeerTransport::pending_frames`] true: a frame in this
    /// node's QUIC buffer is not delivered, and closing the endpoint drops it.
    async fn write(&self, conn: &Connection, frame: &[u8]) -> bool {
        let written = async {
            let mut stream = conn.open_uni().await.ok()?;
            stream.write_all(frame).await.ok()?;
            stream.finish().ok()?;
            // `None`: the peer has every byte. `Some`: it stopped the stream.
            matches!(stream.stopped().await, Ok(None)).then_some(())
        };
        tokio::select! {
            result = tokio::time::timeout(WRITE_TIMEOUT, written) => matches!(result, Ok(Some(()))),
            () = self.shutdown.cancelled() => false,
        }
    }
}

/// Own one peer's frames: the farewell lane first, then the queue.
///
/// The same order and the same drop rules as the TCP writer: a frame that
/// cannot be written is dropped, and the next push carries the document
/// again.
async fn iroh_writer(writer: Writer, mut lanes: WriterLanes) {
    let Some(peer) = IrohPeerTransport::peer_id(&writer.to).map(ToOwned::to_owned) else {
        tracing::debug!(peer = %writer.to, "cluster: not an iroh peer address; no writer");
        return;
    };
    let mut backoff = RECONNECT_BACKOFF_MIN;
    // The connection of the last write. A refusal can arrive after the peer
    // has the bytes, so it is read here, on the next frame.
    let mut last: Option<Connection> = None;
    loop {
        let queued = tokio::select! {
            biased;
            Some(frame) = lanes.departure.recv() => Some(frame),
            frame = lanes.queue.recv() => frame,
            () = writer.shutdown.cancelled() => None,
        };
        let Some(mut frame) = queued else { return };
        let held = InFlightFrame::claim(&writer.in_flight, &lanes.dropped);

        if let Some(previous) = last.take() {
            if refused_by_peer(&previous) {
                // The peer does not know this node. Wait before the next
                // dial, as after a failed dial.
                tokio::select! {
                    () = tokio::time::sleep(crate::cluster::jittered(backoff, writer.entropy.as_ref())) => {}
                    () = writer.shutdown.cancelled() => return,
                }
                backoff = backoff.saturating_mul(2).min(RECONNECT_BACKOFF_MAX);
                // Each push carries the whole document, so the frames queued
                // during the wait are old. Send only the newest. A backlog
                // would go out before the next refusal arrives, and reset
                // the wait.
                while let Ok(newer) = lanes.queue.try_recv() {
                    frame = newer;
                    lanes.dropped.fetch_add(1, Ordering::Relaxed);
                }
            } else if previous.stats().frame_rx.stream > 0 {
                // The peer sent frames on the connection, so it admitted this
                // node. A write alone does not show that: the peer can
                // acknowledge the bytes and then refuse.
                backoff = RECONNECT_BACKOFF_MIN;
            }
        }

        let Some(tracked) = writer.connection(&peer).await else {
            if writer.shutdown.is_cancelled() {
                return;
            }
            // Released before the wait, so the drop is counted when it happens.
            drop(held);
            tokio::select! {
                () = tokio::time::sleep(crate::cluster::jittered(backoff, writer.entropy.as_ref())) => {}
                () = writer.shutdown.cancelled() => return,
            }
            backoff = backoff.saturating_mul(2).min(RECONNECT_BACKOFF_MAX);
            continue;
        };
        if writer.write(&tracked.conn, &frame).await {
            tracked.writes.fetch_add(1, Ordering::Relaxed);
            held.delivered();
        } else {
            writer.readers.connections.forget(&peer, &tracked.conn);
        }
        last = Some(tracked.conn);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::cluster::ClusterHandle;
    use crate::cluster::membership::{ClusterState, MemberRecord};
    use crate::cluster::node::{ClusterNode, ClusterRuntimeConfig};
    use crate::cluster::wire::{self, ClusterMessage, RejectReason};
    use crate::entropy::SeededEntropy;

    const SECRET: &[u8] = b"a-shared-cluster-secret-value-32";
    const OTHER_SECRET: &[u8] = b"a-different-cluster-secret-value";
    const PUSH: Duration = Duration::from_millis(50);
    const SUSPICION: Duration = Duration::from_secs(1);
    const DEADLINE: Duration = Duration::from_secs(15);
    /// TEST-NET-1: an address that nobody can dial.
    const UNREACHABLE: &str = "192.0.2.1:9";

    async fn iroh_node(dir: &std::path::Path, name: &str) -> IrohNode {
        IrohNode::bind(&crate::config::IrohConfig {
            enabled: true,
            secret_key_path: dir.join(name),
            bind_addr: "127.0.0.1:0".to_owned(),
            ..crate::config::IrohConfig::default()
        })
        .await
        .expect("binds on loopback")
    }

    struct Started {
        handle: ClusterHandle,
        node: IrohNode,
        token: CancellationToken,
        refused: Arc<AtomicU64>,
    }

    impl Started {
        /// How many connections this node refused as unknown.
        fn refused(&self) -> u64 {
            self.refused.load(Ordering::Relaxed)
        }
    }

    fn start(
        node: IrohNode,
        id: &str,
        secret: &[u8],
        seeds: Vec<String>,
        advertise: Option<SocketAddr>,
    ) -> Started {
        start_with(node, id, secret, seeds, advertise, false)
    }

    /// Start a node that accepts a connection from any endpoint id.
    fn start_open(node: IrohNode, id: &str, secret: &[u8], seeds: Vec<String>) -> Started {
        start_with(node, id, secret, seeds, None, true)
    }

    fn start_with(
        node: IrohNode,
        id: &str,
        secret: &[u8],
        seeds: Vec<String>,
        advertise: Option<SocketAddr>,
        any_peer: bool,
    ) -> Started {
        let token = CancellationToken::new();
        let transport = IrohPeerTransport::new(node.clone(), advertise);
        let transport = if any_peer {
            transport.accept_any_peer()
        } else {
            transport
        };
        let refused = Arc::clone(&transport.refused);
        tokio::spawn(node.clone().run(token.child_token()));
        let handle = ClusterNode::start(
            ClusterRuntimeConfig {
                cluster_name: "autumn".to_owned(),
                secret: secret.to_vec(),
                node_id: Some(id.to_owned()),
                advertise_addr: None,
                seed_peers: seeds,
                push_interval: PUSH,
                suspicion_timeout: SUSPICION,
            },
            Arc::new(SeededEntropy::new(7)),
            Arc::new(crate::time::SystemClock),
            token.clone(),
            Arc::new(transport),
        )
        .expect("the node starts");
        Started {
            handle,
            node,
            token,
            refused,
        }
    }

    fn view(handle: &ClusterHandle) -> Vec<String> {
        let mut ids: Vec<String> = handle.members().into_iter().map(|m| m.id).collect();
        ids.sort();
        ids
    }

    async fn wait_for(mut done: impl FnMut() -> bool) -> bool {
        let poll = async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(DEADLINE, poll).await.is_ok()
    }

    async fn stop(nodes: Vec<Started>) {
        for started in nodes {
            started.token.cancel();
            started.node.close().await;
        }
    }

    fn rejected(handle: &ClusterHandle, reason: RejectReason) -> u64 {
        handle
            .inner
            .metrics
            .rejections_by_reason()
            .into_iter()
            .find(|(label, _)| *label == reason.label())
            .map_or(0, |(_, count)| count)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_nodes_converge_over_iroh() {
        let dir = tempfile::tempdir().unwrap();
        let a_node = iroh_node(dir.path(), "a").await;
        let b_node = iroh_node(dir.path(), "b").await;
        let a_seed = a_node.dial_addr();
        let b_seed = b_node.dial_addr();
        let a = start(a_node, "node-a", SECRET, vec![b_seed], None);
        let b = start(b_node, "node-b", SECRET, vec![a_seed], None);

        let both = ["node-a".to_owned(), "node-b".to_owned()];
        assert!(
            wait_for(|| view(&a.handle) == both && view(&b.handle) == both).await,
            "both views hold both nodes: a={:?} b={:?}",
            view(&a.handle),
            view(&b.handle)
        );
        let b_record = a
            .handle
            .members()
            .into_iter()
            .find(|m| m.id == "node-b")
            .expect("a knows b");
        assert!(
            b_record.addr.starts_with(&b.node.id().to_string()),
            "a node advertises <endpoint-id>@<addr>: {}",
            b_record.addr
        );
        stop(vec![a, b]).await;
    }

    /// The one-way cluster: `b` advertises an address that nobody can dial,
    /// as a node behind NAT does. `a` must still reach `b`, on the
    /// connection that `b` opened.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_node_that_cannot_be_dialed_still_hears_back() {
        let dir = tempfile::tempdir().unwrap();
        let b_node = iroh_node(dir.path(), "b").await;
        // `a` cannot dial `b`, so it names `b` by id only: that admits `b`.
        let a = start(
            iroh_node(dir.path(), "a").await,
            "node-a",
            SECRET,
            vec![b_node.id().to_string()],
            None,
        );
        let seed = a.node.dial_addr();
        let b = start(
            b_node,
            "node-b",
            SECRET,
            vec![seed],
            Some(UNREACHABLE.parse().unwrap()),
        );

        let both = ["node-a".to_owned(), "node-b".to_owned()];
        assert!(
            wait_for(|| view(&a.handle) == both && view(&b.handle) == both).await,
            "the node behind NAT sees the whole cluster: a={:?} b={:?}",
            view(&a.handle),
            view(&b.handle)
        );
        let advertised = a
            .handle
            .members()
            .into_iter()
            .find(|m| m.id == "node-b")
            .map(|m| m.addr)
            .unwrap_or_default();
        assert!(advertised.ends_with(UNREACHABLE), "{advertised}");
        stop(vec![a, b]).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_node_with_the_wrong_secret_never_joins() {
        let dir = tempfile::tempdir().unwrap();
        let a = start_open(iroh_node(dir.path(), "a").await, "node-a", SECRET, vec![]);
        let seed = a.node.dial_addr();
        let intruder = start(
            iroh_node(dir.path(), "x").await,
            "node-x",
            OTHER_SECRET,
            vec![seed],
            None,
        );
        assert!(
            wait_for(|| rejected(&a.handle, RejectReason::Mac) > 0).await,
            "the intruder's frames arrive and fail the MAC"
        );
        assert_eq!(view(&a.handle), ["node-a".to_owned()]);
        stop(vec![a, intruder]).await;
    }

    /// A holder of the secret signs a frame as `node-b`, with `node-b`'s own
    /// record, from its own key. The record names `b`'s endpoint id, the
    /// connection proves another id, so the frame is refused.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_frame_whose_sender_names_another_endpoint_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let a = start_open(iroh_node(dir.path(), "a").await, "node-a", SECRET, vec![]);
        let b = iroh_node(dir.path(), "b").await;
        let x = iroh_node(dir.path(), "x").await;

        let mut forged = ClusterState::default();
        forged
            .members
            .insert("node-b".to_owned(), MemberRecord::alive(b.dial_addr(), 1));
        let envelope = wire::sign_envelope(
            SECRET,
            "autumn",
            "node-b",
            1,
            1,
            &ClusterMessage::StatePush { state: forged },
        )
        .expect("signs");
        let frame = wire::encode_frame(&envelope).expect("frames");

        let conn = x
            .connect(&a.node.dial_addr(), CLUSTER_ALPN)
            .await
            .expect("x connects");
        let mut stream = conn.open_uni().await.expect("opens a stream");
        stream.write_all(&frame).await.expect("writes");
        stream.finish().expect("finishes");

        assert!(
            wait_for(|| rejected(&a.handle, RejectReason::Sender) > 0).await,
            "the frame is refused as a sender mismatch"
        );
        assert_eq!(view(&a.handle), ["node-a".to_owned()], "b never joins");
        stop(vec![a]).await;
        b.close().await;
        x.close().await;
    }

    /// The reason a refused connection gives.
    async fn close_reason(conn: &Connection) -> Option<Vec<u8>> {
        match tokio::time::timeout(DEADLINE, conn.closed()).await {
            Ok(::iroh::endpoint::ConnectionError::ApplicationClosed(close)) => {
                Some(close.reason.to_vec())
            }
            _ => None,
        }
    }

    /// A peer that this node does not know is closed at accept, before it
    /// sends a frame. It holds the right secret, but no seed or member names
    /// its endpoint id.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unknown_peer_is_refused_at_accept() {
        let dir = tempfile::tempdir().unwrap();
        let a = start(
            iroh_node(dir.path(), "a").await,
            "node-a",
            SECRET,
            vec![],
            None,
        );
        let x = iroh_node(dir.path(), "x").await;
        let conn = x
            .connect(&a.node.dial_addr(), CLUSTER_ALPN)
            .await
            .expect("the handshake completes");
        assert_eq!(
            close_reason(&conn).await.as_deref(),
            Some(&b"not allowed"[..]),
            "the node closes an unknown peer"
        );

        let refused_before = a.refused();
        let joiner = start(x, "node-x", SECRET, vec![a.node.dial_addr()], None);
        assert!(
            wait_for(|| a.refused() > refused_before).await,
            "x dials a and a refuses it"
        );
        assert_eq!(view(&a.handle), ["node-a".to_owned()], "x never joins");
        stop(vec![a, joiner]).await;
    }

    /// `refused_peers` counts each connection that the transport closes as
    /// unknown.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn refused_peers_counts_unknown_connections() {
        let dir = tempfile::tempdir().unwrap();
        let node = iroh_node(dir.path(), "a").await;
        let token = CancellationToken::new();
        let transport = IrohPeerTransport::new(node.clone(), None);
        tokio::spawn(node.clone().run(token.child_token()));
        assert_eq!(transport.refused_peers(), 0);

        let x = iroh_node(dir.path(), "x").await;
        for _ in 0..2 {
            let conn = x
                .connect(&node.dial_addr(), CLUSTER_ALPN)
                .await
                .expect("the handshake completes");
            assert_eq!(
                close_reason(&conn).await.as_deref(),
                Some(&b"not allowed"[..])
            );
        }
        assert_eq!(transport.refused_peers(), 2);
        token.cancel();
    }

    /// `a` names `b` and `c`. `b` and `c` name only `a`. `c` learns `b`
    /// from `a`'s gossip, so `c` admits `b` when `b` dials it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_member_learned_from_gossip_is_admitted() {
        let dir = tempfile::tempdir().unwrap();
        let a_node = iroh_node(dir.path(), "a").await;
        let b_node = iroh_node(dir.path(), "b").await;
        let c_node = iroh_node(dir.path(), "c").await;
        let (a_seed, b_seed, c_seed) = (a_node.dial_addr(), b_node.dial_addr(), c_node.dial_addr());
        let b_id = b_node.id();
        let a = start(a_node, "node-a", SECRET, vec![b_seed, c_seed], None);
        let b = start(b_node, "node-b", SECRET, vec![a_seed.clone()], None);
        let c = start(c_node, "node-c", SECRET, vec![a_seed], None);

        let all = [
            "node-a".to_owned(),
            "node-b".to_owned(),
            "node-c".to_owned(),
        ];
        assert!(
            wait_for(|| view(&a.handle) == all && view(&b.handle) == all && view(&c.handle) == all)
                .await,
            "every view holds every node"
        );
        let conn = b
            .node
            .connect(&c.node.dial_addr(), CLUSTER_ALPN)
            .await
            .expect("b reaches c");
        assert!(
            tokio::time::timeout(PUSH * 10, conn.closed())
                .await
                .is_err(),
            "c keeps the connection from {b_id}"
        );
        stop(vec![a, b, c]).await;
    }

    /// With `accept_any_peer`, a node admits a joiner that it does not know.
    /// The MAC still decides.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn accept_any_peer_lets_an_unknown_node_join() {
        let dir = tempfile::tempdir().unwrap();
        let a = start_open(iroh_node(dir.path(), "a").await, "node-a", SECRET, vec![]);
        let b = start(
            iroh_node(dir.path(), "b").await,
            "node-b",
            SECRET,
            vec![a.node.dial_addr()],
            None,
        );
        let both = ["node-a".to_owned(), "node-b".to_owned()];
        assert!(
            wait_for(|| view(&a.handle) == both && view(&b.handle) == both).await,
            "b joins a: a={:?} b={:?}",
            view(&a.handle),
            view(&b.handle)
        );
        stop(vec![a, b]).await;
    }

    /// With `[iroh] allowed_peers`, the cluster admits only that list, as
    /// every other protocol on the endpoint does.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn allowed_peers_replace_the_derived_list() {
        let dir = tempfile::tempdir().unwrap();
        let listed = iroh_node(dir.path(), "listed").await;
        let seed = iroh_node(dir.path(), "seed").await;
        let a_node = IrohNode::bind(&crate::config::IrohConfig {
            enabled: true,
            secret_key_path: dir.path().join("a"),
            bind_addr: "127.0.0.1:0".to_owned(),
            allowed_peers: vec![listed.id().to_string()],
            ..crate::config::IrohConfig::default()
        })
        .await
        .expect("binds");
        let a = start(a_node, "node-a", SECRET, vec![seed.dial_addr()], None);

        let refused = seed
            .connect(&a.node.dial_addr(), CLUSTER_ALPN)
            .await
            .expect("the handshake completes");
        assert_eq!(
            close_reason(&refused).await.as_deref(),
            Some(&b"not allowed"[..]),
            "a seed that is not on allowed_peers is refused"
        );
        let kept = listed
            .connect(&a.node.dial_addr(), CLUSTER_ALPN)
            .await
            .expect("the handshake completes");
        assert!(
            tokio::time::timeout(PUSH * 10, kept.closed())
                .await
                .is_err(),
            "a listed peer is kept"
        );
        stop(vec![a]).await;
        listed.close().await;
        seed.close().await;
    }

    /// `accept_any_peer` after `start` keeps the accept loop: the node still
    /// reads frames from a new peer.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn accept_any_peer_after_start_keeps_the_accept_loop() {
        let dir = tempfile::tempdir().unwrap();
        let a = iroh_node(dir.path(), "a").await;
        let x = iroh_node(dir.path(), "x").await;
        let token = CancellationToken::new();
        tokio::spawn(a.clone().run(token.child_token()));
        let transport = IrohPeerTransport::new(a.clone(), None);
        let mut incoming = transport.take_incoming().expect("the frame queue");
        let entropy: Arc<dyn Entropy> = Arc::new(SeededEntropy::new(7));
        PeerTransport::start(&transport, &token, &entropy);
        let _transport = transport.accept_any_peer();

        let conn = x
            .connect(&a.dial_addr(), CLUSTER_ALPN)
            .await
            .expect("the handshake completes");
        let envelope = wire::sign_envelope(
            SECRET,
            "autumn",
            "node-x",
            1,
            1,
            &ClusterMessage::StatePush {
                state: ClusterState::default(),
            },
        )
        .expect("signs");
        let frame = wire::encode_frame(&envelope).expect("frames");
        let mut stream = conn.open_uni().await.expect("opens a stream");
        stream.write_all(&frame).await.expect("writes");
        stream.finish().expect("finishes");
        let received = tokio::time::timeout(DEADLINE, incoming.recv()).await;
        assert!(
            matches!(received, Ok(Some(_))),
            "the frame reaches the cluster"
        );
        token.cancel();
        a.close().await;
        x.close().await;
    }

    /// A frame that the writer drops is counted: after a failed dial, and for
    /// an address that is not an iroh peer (#4069).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn frames_the_writer_drops_are_counted() {
        let dir = tempfile::tempdir().unwrap();
        let peer = iroh_node(dir.path(), "peer").await;
        let undialable = format!("{}@{UNREACHABLE}", peer.id());
        let node = iroh_node(dir.path(), "a").await;
        let transport = IrohPeerTransport::new(node.clone(), None);
        let token = CancellationToken::new();
        let entropy: Arc<dyn Entropy> = Arc::new(crate::entropy::SeededEntropy::new(7));
        transport.start(&token, &entropy);

        transport.send("not-an-iroh-peer", vec![0_u8; 8]);
        assert!(
            wait_for(|| transport.dropped_frames() == 1).await,
            "no writer runs for this address: {}",
            transport.dropped_frames()
        );
        transport.send(&undialable, vec![0_u8; 8]);
        assert!(
            wait_for(|| transport.dropped_frames() == 2).await,
            "the dial failed: {}",
            transport.dropped_frames()
        );
        token.cancel();
        node.close().await;
        peer.close().await;
    }

    /// A node that a peer refuses waits longer between dials. Without the
    /// wait, it dials on each push round (every 50 ms here).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_refused_dialer_backs_off() {
        let dir = tempfile::tempdir().unwrap();
        let a = start(
            iroh_node(dir.path(), "a").await,
            "node-a",
            SECRET,
            vec![],
            None,
        );
        let b = start(
            iroh_node(dir.path(), "b").await,
            "node-b",
            SECRET,
            vec![a.node.dial_addr()],
            None,
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
        let refused = a.refused();
        assert!(refused >= 1, "b dials a");
        assert!(
            refused <= 10,
            "b waits between dials: {refused} refusals in 2 s"
        );
        stop(vec![a, b]).await;
    }

    /// A node that stops sends its farewell over iroh. The peer marks it as
    /// left before the suspicion timeout.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_departing_node_says_farewell_over_iroh() {
        let dir = tempfile::tempdir().unwrap();
        let a_node = iroh_node(dir.path(), "a").await;
        let b_node = iroh_node(dir.path(), "b").await;
        let (a_seed, b_seed) = (a_node.dial_addr(), b_node.dial_addr());
        let a = start(a_node, "node-a", SECRET, vec![b_seed], None);
        let b = start(b_node, "node-b", SECRET, vec![a_seed], None);
        let both = ["node-a".to_owned(), "node-b".to_owned()];
        assert!(wait_for(|| view(&a.handle) == both && view(&b.handle) == both).await);

        b.token.cancel();
        let left = || {
            a.handle
                .inner
                .lock_state()
                .members
                .get("node-b")
                .is_some_and(|record| {
                    record.status == crate::cluster::membership::MemberStatus::Left
                })
        };
        let poll = async {
            while !left() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        assert!(
            tokio::time::timeout(SUSPICION, poll).await.is_ok(),
            "a gets the farewell of b before the suspicion timeout"
        );
        b.node.close().await;
        stop(vec![a]).await;
    }

    fn iroh_cluster_config() -> crate::config::ClusterConfig {
        crate::config::ClusterConfig {
            enabled: true,
            secret: Some(secrecy::SecretString::from(
                String::from_utf8_lossy(SECRET).into_owned(),
            )),
            transport: crate::config::ClusterTransport::Iroh,
            ..crate::config::ClusterConfig::default()
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_installer_runs_the_cluster_on_the_boot_endpoint() {
        let dir = tempfile::tempdir().unwrap();
        let token = CancellationToken::new();

        let state = crate::state::AppState::for_test();
        let err = crate::cluster::install_from_config(&state, &iroh_cluster_config(), &token)
            .expect_err("no endpoint on the state");
        assert!(err.to_string().contains("[iroh] enabled = true"), "{err}");

        let state = crate::state::AppState::for_test();
        let node = crate::iroh::start_from_config(
            &state,
            &crate::config::IrohConfig {
                enabled: true,
                secret_key_path: dir.path().join("boot.key"),
                bind_addr: "127.0.0.1:0".to_owned(),
                ..crate::config::IrohConfig::default()
            },
            &token,
        )
        .await
        .expect("binds")
        .expect("enabled");
        crate::cluster::install_from_config(&state, &iroh_cluster_config(), &token)
            .expect("installs on the boot endpoint");
        let handle = state
            .extension::<ClusterHandle>()
            .expect("a cluster handle");
        let own = handle.members().into_iter().next().expect("this node");
        assert!(
            own.addr.starts_with(&node.id().to_string()),
            "the node advertises its endpoint id: {}",
            own.addr
        );
        token.cancel();
        node.close().await;
    }

    /// `[cluster] accept_any_iroh_peer` reaches the transport that boot
    /// installs. Without it, the same peer is refused.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_installer_applies_accept_any_iroh_peer() {
        let dir = tempfile::tempdir().unwrap();
        let x = iroh_node(dir.path(), "x").await;
        for any in [false, true] {
            let token = CancellationToken::new();
            let state = crate::state::AppState::for_test();
            let node = crate::iroh::start_from_config(
                &state,
                &crate::config::IrohConfig {
                    enabled: true,
                    secret_key_path: dir.path().join(format!("boot-{any}.key")),
                    bind_addr: "127.0.0.1:0".to_owned(),
                    ..crate::config::IrohConfig::default()
                },
                &token,
            )
            .await
            .expect("binds")
            .expect("enabled");
            let config = crate::config::ClusterConfig {
                accept_any_iroh_peer: any,
                ..iroh_cluster_config()
            };
            crate::cluster::install_from_config(&state, &config, &token).expect("installs");
            let conn = x
                .connect(&node.dial_addr(), CLUSTER_ALPN)
                .await
                .expect("the handshake completes");
            if any {
                assert!(
                    tokio::time::timeout(PUSH * 10, conn.closed())
                        .await
                        .is_err(),
                    "accept_any_iroh_peer = true keeps the connection"
                );
            } else {
                assert_eq!(
                    close_reason(&conn).await.as_deref(),
                    Some(&b"not allowed"[..]),
                    "accept_any_iroh_peer = false refuses an unknown peer"
                );
            }
            token.cancel();
            node.close().await;
        }
        x.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn start_from_config_binds_nothing_when_iroh_is_off() {
        let state = crate::state::AppState::for_test();
        let token = CancellationToken::new();
        let node =
            crate::iroh::start_from_config(&state, &crate::config::IrohConfig::default(), &token)
                .await
                .expect("no error");
        assert!(node.is_none());
        assert!(state.extension::<IrohNode>().is_none());
    }

    /// A peer without the secret opens and resets streams, so no frame ever
    /// reaches the verifier. The resets spend its budget, and the connection
    /// closes; else it could hold an inbound slot for as long as it liked.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reset_streams_spend_the_budget_and_close_the_connection() {
        let dir = tempfile::tempdir().unwrap();
        let a = start_open(iroh_node(dir.path(), "a").await, "node-a", SECRET, vec![]);
        let x = iroh_node(dir.path(), "x").await;
        let conn = x
            .connect(&a.node.dial_addr(), CLUSTER_ALPN)
            .await
            .expect("x connects");
        // Keep resetting, faster than the idle deadline. Only the budget can
        // close the connection before that deadline.
        let budget = DEFAULT_INBOUND_IDLE_TIMEOUT / 2;
        let attack = async {
            while conn.close_reason().is_none() {
                if let Ok(mut stream) = conn.open_uni().await {
                    let _ = stream.write_all(b"\0\0").await;
                    let _ = stream.reset(VarInt::from_u32(0));
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        assert!(
            tokio::time::timeout(budget, attack).await.is_ok(),
            "the node closes a connection that only resets streams, before the idle deadline"
        );
        stop(vec![a]).await;
        x.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dial_targets_keep_one_address_per_id_and_never_this_node() {
        let dir = tempfile::tempdir().unwrap();
        let node = iroh_node(dir.path(), "a").await;
        let own = node.id().to_string();
        let transport = IrohPeerTransport::new(node.clone(), None);
        let peer = "af06a3e3291714e4f356c19c9b15cd1951ec6e6662aa77be07547f289383341d";
        let targets: BTreeSet<String> = [
            peer.to_owned(),
            format!("{peer}@10.0.0.2:7947"),
            own.clone(),
            format!("{own}@127.0.0.1:1"),
            "10.0.0.9:7946".to_owned(),
        ]
        .into_iter()
        .collect();
        let kept: Vec<String> = transport.dial_targets(targets).into_iter().collect();
        assert_eq!(
            kept,
            vec![peer.to_owned()],
            "one target per id, never this node"
        );

        // Every direct address of the id is a dial hint, so a stale seed
        // address cannot hide the one the peer advertises now.
        let fresh = [
            format!("{peer}@10.0.0.1:7947"),
            format!("{peer}@10.0.0.2:7947"),
        ];
        transport.dial_targets(fresh.into_iter().collect());
        let hints = transport.hints.lock().unwrap().get(peer).cloned().unwrap();
        assert_eq!(
            hints.into_iter().collect::<Vec<_>>(),
            vec![
                "10.0.0.1:7947".parse::<SocketAddr>().unwrap(),
                "10.0.0.2:7947".parse().unwrap()
            ]
        );

        assert!(transport.verify_sender(peer, Some(&format!("{peer}@10.0.0.2:7947"))));
        assert!(transport.verify_sender(peer, Some(peer)));
        assert!(
            !transport.verify_sender(peer, None),
            "no record names an identity"
        );
        assert!(!transport.verify_sender(peer, Some(&own)));
        assert!(!transport.verify_sender(peer, Some("10.0.0.9:7946")));

        let advertised = transport.advertise_addr(None);
        assert!(
            advertised.starts_with(&format!("{own}@127.0.0.1:")),
            "{advertised}"
        );
        assert_eq!(
            transport.advertise_addr(Some("203.0.113.5:7947")),
            format!("{own}@203.0.113.5:7947")
        );
        node.close().await;
    }
}
