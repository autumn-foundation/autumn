//! HTTP serve loop with connection limits (issue #3065).
//!
//! [`serve`] replaces `axum::serve`. axum gives no access to the hyper
//! builder. Thus axum cannot set a header-read timeout, a header size limit
//! or an HTTP/2 stream limit. This loop applies [`HttpLimits`] from
//! `[server.http]`. With default limits it behaves like `axum::serve`.
//!
//! # Timers
//!
//! Each connection is in one of three phases:
//!
//! - **Head**: the connection opened and no request arrived yet.
//!   `header_read_timeout` applies (if it is not set, `keep_alive_timeout`).
//! - **Busy**: at least one request is in flight. No timer applies. The
//!   request timeout layer limits handlers.
//! - **Idle**: no request in flight. `keep_alive_timeout` applies.
//!
//! In every phase, an open head also starts `header_read_timeout`, and
//! suspends the idle timer. The timer starts at the first byte of the head.
//! More bytes do not restart it, so a slowloris client cannot keep the
//! connection open. To find heads, the read path scans the client bytes:
//!
//! - HTTP/1: a small framer skips bodies (`Content-Length`, chunked). A head
//!   runs from its first byte to its blank line, also when it is pipelined
//!   behind another request. CRLF between messages does not open a head.
//! - HTTP/2: a head is a header block (`HEADERS` and `CONTINUATION` frames,
//!   up to the payload of the `END_HEADERS` frame). Control frames (for
//!   example `PING`) do not open one.
//!
//! The timers also run during a graceful drain.
//!
//! The connection task sleeps until the deadline it last armed, and a phase
//! change wakes it only when the new deadline is earlier. A later deadline
//! needs no wake: the armed timer fires first, and the task then arms the
//! later one. So a request on a keep-alive connection registers no timer and
//! wakes no task.
//!
//! # Drain of a fresh connection
//!
//! A connection that has received no request is not closed at the drain signal. Its
//! request can be in flight, and a close would reset it. The server waits up
//! to `FRESH_CONN_GRACE` (2 s) for the first request, or until the head timer
//! ends. Then it starts the drain. Setup of an accepted connection (the
//! make-service) gets the same grace after a shutdown, so a stuck one cannot
//! hang the drain.

use std::convert::Infallible;
use std::fmt::Debug;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use axum::serve::Listener;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::{Builder, UpgradeableConnection};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{Notify, Semaphore, watch};
use tokio::time::Instant;

use crate::config::HttpServerConfig;

/// Resolved `[server.http]` limits. `0` in the config means "off".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HttpLimits {
    /// Maximum time to receive a full request head.
    pub header_read_timeout: Option<Duration>,
    /// Maximum idle time with no request in flight.
    pub keep_alive_timeout: Option<Duration>,
    /// Maximum request head size, in bytes. A value below
    /// [`HttpServerConfig::MIN_HEADER_BYTES`] is raised to it.
    pub max_header_bytes: Option<usize>,
    /// Maximum concurrent HTTP/2 streams per connection.
    pub http2_max_concurrent_streams: Option<u32>,
    /// Maximum open connections.
    pub max_connections: Option<usize>,
}

impl From<&HttpServerConfig> for HttpLimits {
    fn from(config: &HttpServerConfig) -> Self {
        let ms = |value: Option<u64>| value.filter(|v| *v > 0).map(Duration::from_millis);
        Self {
            header_read_timeout: ms(config.header_read_timeout_ms),
            keep_alive_timeout: ms(config.keep_alive_timeout_ms),
            // hyper panics below the minimum. `validate` rejects it; clamp
            // for a config that skipped `validate`.
            max_header_bytes: config
                .max_header_bytes
                .filter(|v| *v > 0)
                .map(|v| v.max(HttpServerConfig::MIN_HEADER_BYTES)),
            http2_max_concurrent_streams: config.http2_max_concurrent_streams,
            // `validate` rejects a value above the semaphore limit; clamp
            // for a config that skipped `validate`.
            max_connections: config
                .max_connections
                .filter(|v| *v > 0)
                .map(|v| v.min(HttpServerConfig::MAX_CONNECTIONS)),
        }
    }
}

impl HttpLimits {
    const fn has_timers(&self) -> bool {
        self.header_read_timeout.is_some() || self.keep_alive_timeout.is_some()
    }

    fn builder(&self) -> Builder<TokioExecutor> {
        let mut builder = Builder::new(TokioExecutor::new());
        // CONNECT protocol for HTTP/2 WebSockets, as `axum::serve` sets it.
        builder.http2().enable_connect_protocol();
        if let Some(bytes) = self.max_header_bytes {
            // hyper panics below the minimum. The config path clamps already;
            // a value built by hand skipped that.
            let bytes = bytes.max(HttpServerConfig::MIN_HEADER_BYTES);
            builder.http1().max_buf_size(bytes);
            builder
                .http2()
                .max_header_list_size(u32::try_from(bytes).unwrap_or(u32::MAX));
        }
        if let Some(streams) = self.http2_max_concurrent_streams {
            builder.http2().max_concurrent_streams(streams);
        }
        builder
    }
}

/// One accepted connection, given to the make-service.
///
/// The same role as `axum::serve::IncomingStream`, which has no public
/// constructor.
pub struct IncomingStream<'a, L: Listener> {
    io: &'a L::Io,
    remote_addr: L::Addr,
}

impl<L: Listener> IncomingStream<'_, L> {
    /// The accepted IO.
    #[must_use]
    pub const fn io(&self) -> &L::Io {
        self.io
    }

    /// The peer address.
    #[must_use]
    pub const fn remote_addr(&self) -> &L::Addr {
        &self.remote_addr
    }
}

/// Serve `make_service` on `listener` until `signal` resolves, then drain.
///
/// After `signal`, the loop stops accepting, asks every connection to shut
/// down gracefully, and returns when all connections have closed.
///
/// With `max_connections` set and a `tls::TlsListener` (the `tls` feature),
/// a connection counts from TCP accept, so the cap also covers TLS
/// handshakes in flight.
///
/// # Errors
///
/// Never returns an error today. The `io::Result` matches `axum::serve`.
pub async fn serve<L, M, S, F>(
    mut listener: L,
    make_service: M,
    limits: HttpLimits,
    signal: F,
) -> io::Result<()>
where
    L: Listener,
    L::Addr: Debug,
    M: for<'a> tower::Service<IncomingStream<'a, L>, Error = Infallible, Response = S>
        + Send
        + 'static,
    for<'a> <M as tower::Service<IncomingStream<'a, L>>>::Future: Send,
    S: tower::Service<
            axum::extract::Request,
            Response = axum::response::Response,
            Error = Infallible,
        > + Clone
        + Send
        + 'static,
    S::Future: Send,
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let handoff = tls_handoff(&mut listener, &limits);
    serve_with_handoff(listener, make_service, limits, handoff, signal).await
}

/// A `tls::TlsListener` takes the `max_connections` slots before TCP
/// accept, as `App::run` sets it up, so a connection counts during its
/// handshake too. Other listeners leave the slots to the serve loop.
#[cfg(feature = "tls")]
fn tls_handoff<L: Listener>(listener: &mut L, limits: &HttpLimits) -> Option<SlotHandoff> {
    let max = limits.max_connections?;
    (listener as &mut dyn std::any::Any)
        .downcast_mut::<crate::tls::TlsListener>()?
        .limit_connections(max)
}

#[cfg(not(feature = "tls"))]
const fn tls_handoff<L>(_listener: &mut L, _limits: &HttpLimits) -> Option<SlotHandoff> {
    None
}

/// Where a listener that accepts in the background (TLS) puts the
/// `max_connections` slot of the stream it returns. The listener takes the
/// slot before TCP accept, so the serve loop does not take one.
pub(crate) type SlotHandoff = Arc<Mutex<Option<Slot>>>;

/// A held `max_connections` slot. Dropping it frees the slot. The permit
/// type is hidden, so a type that holds a slot is not a "significant drop"
/// type for clippy in user code (for example `TlsListener`).
pub(crate) type Slot = Box<dyn Send + Sync>;

impl HttpLimits {
    /// The `max_connections` slots, unless the listener takes them.
    fn slots(&self, listener_takes_slots: bool) -> Option<Arc<Semaphore>> {
        self.max_connections
            .filter(|_| !listener_takes_slots)
            .map(|n| Arc::new(Semaphore::new(n.min(Semaphore::MAX_PERMITS))))
    }
}

/// Wait for a free connection slot. `None` when `closed` resolves first.
async fn wait_for_slot(
    permits: Option<&Arc<Semaphore>>,
    closed: impl std::future::Future<Output = ()>,
) -> Option<Option<Slot>> {
    let Some(permits) = permits else {
        return Some(None);
    };
    tokio::select! {
        permit = Arc::clone(permits).acquire_owned() => {
            Some(permit.ok().map(|permit| Box::new(permit) as Slot))
        }
        () = closed => None,
    }
}

/// How a step of setting up a connection ended.
enum Step<T> {
    Done(T),
    TimedOut,
}

/// Run `step`, unless `deadline` passes first. A shutdown does not stop it:
/// the connection is accepted, so its request must be served. But after a
/// shutdown, `step` gets only `FRESH_CONN_GRACE` more, so a stuck one cannot
/// hang the drain.
async fn race_step<T>(
    step: impl std::future::Future<Output = T>,
    deadline: Option<Instant>,
    shutdown: &watch::Sender<()>,
) -> Step<T> {
    tokio::select! {
        value = step => Step::Done(value),
        () = sleep_until(deadline) => Step::TimedOut,
        () = async {
            shutdown.closed().await;
            tokio::time::sleep(FRESH_CONN_GRACE).await;
        } => Step::TimedOut,
    }
}

/// The slot the listener put in `handoff` for the stream it returned.
fn take_handoff(handoff: Option<&SlotHandoff>) -> Option<Slot> {
    handoff?
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
}

/// [`serve`], with the connection slots taken by the listener when
/// `handoff` is set.
pub(crate) async fn serve_with_handoff<L, M, S, F>(
    mut listener: L,
    mut make_service: M,
    limits: HttpLimits,
    handoff: Option<SlotHandoff>,
    signal: F,
) -> io::Result<()>
where
    L: Listener,
    L::Addr: Debug,
    M: for<'a> tower::Service<IncomingStream<'a, L>, Error = Infallible, Response = S>
        + Send
        + 'static,
    for<'a> <M as tower::Service<IncomingStream<'a, L>>>::Future: Send,
    S: tower::Service<
            axum::extract::Request,
            Response = axum::response::Response,
            Error = Infallible,
        > + Clone
        + Send
        + 'static,
    S::Future: Send,
    F: std::future::Future<Output = ()> + Send + 'static,
{
    use tower::ServiceExt as _;

    let permits = limits.slots(handoff.is_some());
    let builder = limits.builder();
    let (signal_tx, signal_rx) = watch::channel(());
    tokio::spawn(async move {
        signal.await;
        drop(signal_rx);
    });
    let (close_tx, close_rx) = watch::channel(());

    loop {
        // At the cap, wait for a free slot before `accept`. The kernel queues
        // new connections meanwhile.
        #[allow(
            clippy::significant_drop_tightening,
            reason = "the slot must live as long as the connection"
        )]
        let Some(permit) = wait_for_slot(permits.as_ref(), signal_tx.closed()).await else {
            break;
        };
        // `biased`: after a shutdown, never accept another connection.
        let (io, remote_addr) = tokio::select! {
            biased;
            () = signal_tx.closed() => break,
            conn = listener.accept() => conn,
        };
        let permit = permit.or_else(|| take_handoff(handoff.as_ref()));

        // The head timer runs from accept, so a make-service that is slow to
        // get ready cannot hold the connection (and its slot) past it.
        let timers = limits
            .has_timers()
            .then(|| Arc::new(ConnTimers::new(&limits)));
        let head = timers.as_ref().and_then(|t| t.deadline(None));
        let Step::Done(_) = race_step(make_service.ready(), head, &signal_tx).await else {
            continue;
        };
        let call = make_service.call(IncomingStream {
            io: &io,
            remote_addr,
        });
        let Step::Done(service) = race_step(call, head, &signal_tx).await else {
            continue;
        };
        let service = service.unwrap_or_else(|err| match err {});
        let first_request = Arc::new(FirstRequest::default());
        let service = Tracked {
            inner: service,
            timers: timers.clone(),
            first_request: Arc::clone(&first_request),
        };
        let service = service.map_request(|req: axum::http::Request<hyper::body::Incoming>| {
            req.map(axum::body::Body::new)
        });
        let hyper_service = hyper_util::service::TowerToHyperService::new(service);
        let io = TokioIo::new(ConnIo {
            inner: io,
            timers: timers.clone(),
            _permit: permit,
        });

        let builder = builder.clone();
        let signal_tx = signal_tx.clone();
        let close_rx = close_rx.clone();
        #[allow(
            clippy::significant_drop_tightening,
            reason = "the connection must live until the task ends"
        )]
        let connection = async move {
            let _close_timers = CloseOnDrop(timers.clone());
            let conn = builder.serve_connection_with_upgrades(io, hyper_service);
            let conn = std::pin::pin!(conn);
            let state = ConnState {
                timers,
                first_request,
            };
            drive_connection(
                conn,
                UpgradeableConnection::graceful_shutdown,
                &signal_tx,
                &state,
            )
            .await;
            drop(close_rx);
        };
        tokio::spawn(connection);
    }

    drop(close_rx);
    drop(listener);
    close_tx.closed().await;
    Ok(())
}

/// What the connection task knows about its connection.
struct ConnState {
    timers: Option<Arc<ConnTimers>>,
    first_request: Arc<FirstRequest>,
}

/// Run one connection until it closes. After the server signal, `drain` asks
/// hyper to shut the connection down gracefully (`graceful_shutdown`).
async fn drive_connection<C: std::future::Future>(
    mut conn: Pin<&mut C>,
    drain: impl Fn(Pin<&mut C>),
    signal_tx: &watch::Sender<()>,
    state: &ConnState,
) {
    let ConnState {
        timers,
        first_request,
    } = state;
    let signal = std::pin::pin!(signal_tx.closed());
    let mut signal_closed = WakeGated::new(signal);
    // Set by a graceful shutdown. Until then hyper can finish its
    // GOAWAY sequence and flush the last response bytes.
    let mut grace_until: Option<Instant> = None;
    // Set when the signal finds a connection with no request. Its
    // request can be in flight. Hyper must not close it as idle.
    let mut fresh_until: Option<Instant> = None;
    loop {
        let shutting_down = grace_until.is_some();
        let waiting_fresh = fresh_until.is_some();
        let deadline = timers.as_ref().and_then(|t| t.arm(grace_until));
        // `biased`: read bytes already in the socket before a shutdown acts.
        tokio::select! {
            biased;
            _ = conn.as_mut() => break,
            () = &mut signal_closed, if !shutting_down && !waiting_fresh => {
                if first_request.is_seen() {
                    grace_until = Some(Instant::now() + SHUTDOWN_GRACE);
                    drain(conn.as_mut());
                } else {
                    // The head timer bounds the wait, as it bounds every head.
                    let until = Instant::now() + FRESH_CONN_GRACE;
                    let timer = timers.as_ref().and_then(|t| t.deadline(None));
                    fresh_until = Some(timer.map_or(until, |timer| timer.min(until)));
                }
            }
            // The first request came, or the wait ended: drain now.
            () = fresh_wait(first_request, fresh_until), if waiting_fresh && !shutting_down => {
                // No request in time: close. Else a partial head
                // could hold the drain when no timer is set.
                if !first_request.is_seen() {
                    break;
                }
                fresh_until = None;
                grace_until = Some(Instant::now() + SHUTDOWN_GRACE);
                drain(conn.as_mut());
            }
            // The timers also run during a drain, so a slow client
            // cannot hold the drain open.
            () = sleep_until(deadline), if deadline.is_some() => {
                match timers.as_ref().and_then(|t| t.expired(grace_until)) {
                    // A slow head: close now. No response is lost.
                    Some(Expiry::Head) => break,
                    // Still open after the grace period: close now.
                    Some(Expiry::Idle) if shutting_down => break,
                    Some(Expiry::Idle) => {
                        grace_until = Some(Instant::now() + SHUTDOWN_GRACE);
                        drain(conn.as_mut());
                    }
                    None => {}
                }
            }
            () = changed(timers.as_deref()) => {}
        }
    }
}

/// A future that is polled only after its own waker fired.
///
/// A connection task wakes for each request. Each wake polls every branch of
/// its `select!`, and a poll of `watch::Sender::closed` locks a mutex that all
/// connections of the server share. Here the task reads a flag of its own
/// instead, and reaches that mutex only when the signal comes.
struct WakeGated<F> {
    inner: F,
    gate: Arc<Gate>,
    /// Wakes `gate`. The inner future keeps a clone of it.
    waker: Waker,
}

/// Remembers that the inner future was woken, and wakes the task.
struct Gate {
    fired: AtomicBool,
    task: futures::task::AtomicWaker,
}

impl Wake for Gate {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.fired.store(true, Ordering::Release);
        self.task.wake();
    }
}

impl<F> WakeGated<F> {
    fn new(inner: F) -> Self {
        let gate = Arc::new(Gate {
            // The first poll always reaches the inner future.
            fired: AtomicBool::new(true),
            task: futures::task::AtomicWaker::new(),
        });
        let waker = Waker::from(Arc::clone(&gate));
        Self { inner, gate, waker }
    }
}

impl<F: std::future::Future + Unpin> std::future::Future for WakeGated<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let this = &mut *self;
        // Register before the read. A wake between the two then either shows in
        // the flag or wakes the task.
        this.gate.task.register(cx.waker());
        if !this.gate.fired.swap(false, Ordering::AcqRel) {
            return Poll::Pending;
        }
        Pin::new(&mut this.inner).poll(&mut Context::from_waker(&this.waker))
    }
}

/// Closes the timers when the connection task ends, also on abort.
struct CloseOnDrop(Option<Arc<ConnTimers>>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        if let Some(timers) = &self.0 {
            timers.close();
        }
    }
}

/// Resolves when a deadline moved before the armed one. Never without timers.
async fn changed(timers: Option<&ConnTimers>) {
    match timers {
        Some(timers) => timers.changed.notified().await,
        None => std::future::pending().await,
    }
}

/// Time a connection gets to close by itself after a graceful shutdown.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// Time a connection with no request can wait for its first request after a
/// graceful shutdown starts. Hyper closes an idle connection at once. That
/// close resets a request that is still in flight.
const FRESH_CONN_GRACE: Duration = Duration::from_secs(2);

/// Resolves at the first request, or when the fresh-connection grace ends.
async fn fresh_wait(first_request: &FirstRequest, until: Option<Instant>) {
    let Some(until) = until else {
        return std::future::pending().await;
    };
    if first_request.is_seen() {
        return;
    }
    tokio::select! {
        () = first_request.notify.notified() => {}
        () = tokio::time::sleep_until(until) => {}
    }
}

async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

// ── Per-connection timers ─────────────────────────────────────────────

#[derive(Debug, Clone, Copy)]
enum Phase {
    Head { since: Instant },
    Busy { in_flight: usize },
    Idle { since: Instant },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Expiry {
    Head,
    Idle,
}

#[derive(Debug)]
struct PhaseState {
    phase: Phase,
    scan: Scan,
    /// Set while a request head (HTTP/1) or a header block (HTTP/2) is open.
    header_block_since: Option<Instant>,
    /// The deadline the connection task sleeps until. `None`: no timer.
    armed: Option<Instant>,
}

/// The HTTP/2 client preface.
const H2_PREFACE: &[u8; 24] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
const H2_FRAME_HEADERS: u8 = 0x1;
const H2_FRAME_CONTINUATION: u8 = 0x9;
const H2_FLAG_END_HEADERS: u8 = 0x4;

/// A scan of the bytes the client sends: HTTP/1, or HTTP/2 frame headers.
#[derive(Debug)]
enum Scan {
    /// Comparing the first bytes with the HTTP/2 preface.
    Preface {
        matched: usize,
    },
    Http1(H1Scan),
    /// Between HTTP/2 frames: `have` bytes of the 9-byte frame header, then
    /// `skip` payload bytes. `ends_block` is set while the payload of the
    /// last frame of a header block (`END_HEADERS`) is still to come.
    Frames {
        header: [u8; 9],
        have: usize,
        skip: usize,
        ends_block: bool,
        /// The header timer started at the first byte of a frame header that
        /// is not complete yet. Control traffic cancels it.
        provisional: bool,
    },
}

/// A minimal HTTP/1 framer. It finds where each request head starts and
/// ends, and skips request bodies (`Content-Length` or chunked). hyper parses
/// the same bytes; this scan only times the heads, so a pipelined partial
/// head is timed too.
#[derive(Debug, Default)]
struct H1Scan {
    state: H1State,
    /// What the scan keeps of the current line.
    line: LineScan,
    content_length: u64,
    chunked: bool,
    position: HeadPosition,
}

/// The parts of the current line that frame a message. The scan reads
/// values byte by byte and does not keep the line, so a long valid line
/// (optional whitespace, leading zeros, chunk extensions) still frames.
#[derive(Debug, Default)]
struct LineScan {
    /// Bytes in the line, without CR.
    len: usize,
    /// The field name, lowercase. Only the first bytes: a longer name is
    /// not a name the scan reads.
    name: Kept<{ H1_NAME_KEEP + 1 }>,
    in_value: bool,
    field: Field,
    /// `Content-Length` (decimal) or the chunk size (hexadecimal).
    number: Number,
    /// The chunk size is complete; the rest is a chunk extension.
    in_extension: bool,
    /// The last bytes of a `Transfer-Encoding` value, lowercase, without
    /// spaces and tabs.
    tail: Kept<{ b"chunked".len() }>,
}

/// Up to `N` bytes, stored inline.
#[derive(Debug)]
struct Kept<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> Default for Kept<N> {
    fn default() -> Self {
        Self {
            bytes: [0; N],
            len: 0,
        }
    }
}

impl<const N: usize> Kept<N> {
    fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    /// Keep `byte` if there is room.
    fn push_first(&mut self, byte: u8) {
        if let Some(slot) = self.bytes.get_mut(self.len) {
            *slot = byte;
            self.len += 1;
        }
    }

    /// Keep `byte`, and drop the oldest one if there is no room.
    fn push_last(&mut self, byte: u8) {
        if self.len == N {
            self.bytes.copy_within(1.., 0);
            self.len -= 1;
        }
        self.push_first(byte);
    }
}

/// A field this scan reads.
#[derive(Debug, Default, Clone, Copy)]
enum Field {
    #[default]
    Other,
    ContentLength,
    TransferEncoding,
}

/// A number read one digit at a time. A comma-separated list is one value
/// if all items are equal, as hyper reads `Content-Length`.
#[derive(Debug, Default)]
struct Number {
    item: Option<u64>,
    first: Option<u64>,
    bad: bool,
}

impl Number {
    fn push(&mut self, byte: u8, radix: u32) {
        match char::from(byte).to_digit(radix) {
            Some(digit) => {
                let next = self
                    .item
                    .unwrap_or(0)
                    .checked_mul(u64::from(radix))
                    .and_then(|v| v.checked_add(u64::from(digit)));
                self.bad |= next.is_none();
                self.item = next;
            }
            None if byte == b',' && radix == 10 => self.end_item(),
            None => self.bad = true,
        }
    }

    const fn end_item(&mut self) {
        match (self.item.take(), self.first) {
            (Some(item), None) => self.first = Some(item),
            (Some(item), Some(first)) if item == first => {}
            (Some(_), Some(_)) => self.bad = true,
            (None, _) => {}
        }
    }

    /// The value, or `None` when it is not a valid number.
    const fn finish(mut self) -> Option<u64> {
        self.end_item();
        if self.bad { None } else { self.first }
    }
}

/// Where the scan is inside the current head.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum HeadPosition {
    /// No byte of the request line yet. A CRLF between messages starts the
    /// head timer but not the request line.
    #[default]
    Before,
    RequestLine,
    Fields,
}

/// Field names longer than this are not names the scan reads.
const H1_NAME_KEEP: usize = 20;

#[derive(Debug, Default, Clone, Copy)]
enum H1State {
    #[default]
    Head,
    Body(u64),
    ChunkSize,
    ChunkData(u64),
    ChunkDataEnd(u8),
    Trailers,
    /// A value hyper rejects. Heads are not timed after it.
    Stopped,
}

impl H1Scan {
    fn scan(&mut self, mut bytes: &[u8], head_since: &mut Option<Instant>) {
        while !bytes.is_empty() {
            match self.state {
                H1State::Stopped => return,
                H1State::Body(n) | H1State::ChunkData(n) => {
                    let k = usize::try_from(n).unwrap_or(usize::MAX).min(bytes.len());
                    bytes = &bytes[k..];
                    let left = n - k as u64;
                    self.state = match (self.state, left) {
                        (H1State::Body(_), 0) => self.next_message(),
                        (H1State::Body(_), _) => H1State::Body(left),
                        (_, 0) => H1State::ChunkDataEnd(2),
                        _ => H1State::ChunkData(left),
                    };
                }
                H1State::ChunkDataEnd(n) => {
                    let k = usize::from(n).min(bytes.len());
                    bytes = &bytes[k..];
                    self.state = match n.saturating_sub(u8::try_from(k).unwrap_or(u8::MAX)) {
                        0 => H1State::ChunkSize,
                        left => H1State::ChunkDataEnd(left),
                    };
                }
                H1State::Head | H1State::ChunkSize | H1State::Trailers => {
                    if self.skips_to_line_end() {
                        let Some(end) = bytes.iter().position(|byte| *byte == b'\n') else {
                            return;
                        };
                        bytes = &bytes[end..];
                    }
                    let byte = bytes[0];
                    bytes = &bytes[1..];
                    if matches!(self.state, H1State::Head) && self.position == HeadPosition::Before
                    {
                        // The first byte after an idle period starts the head
                        // timer, also a CRLF: hyper skips it, but a client must
                        // not stall after it with only the idle timeout.
                        head_since.get_or_insert_with(Instant::now);
                        if byte == b'\r' || byte == b'\n' {
                            continue;
                        }
                        self.position = HeadPosition::RequestLine;
                    }
                    if byte == b'\n' {
                        self.on_line(head_since);
                    } else if byte != b'\r' {
                        self.on_line_byte(byte);
                    }
                }
            }
        }
    }

    /// The rest of the line does not frame a message: the request line after
    /// its first byte, or the value of a field the scan does not read. The
    /// line already counts a byte, so it cannot look like the blank line.
    const fn skips_to_line_end(&self) -> bool {
        matches!(self.state, H1State::Head)
            && match self.position {
                HeadPosition::Before => false,
                HeadPosition::RequestLine => self.line.len > 0,
                HeadPosition::Fields => {
                    self.line.in_value && matches!(self.line.field, Field::Other)
                }
            }
    }

    /// Stop the scan at a value hyper rejects. Fail open: the head timer
    /// does not close the connection.
    const fn stop(&mut self, head_since: &mut Option<Instant>) {
        self.state = H1State::Stopped;
        *head_since = None;
    }

    const fn next_message(&mut self) -> H1State {
        self.content_length = 0;
        self.chunked = false;
        self.position = HeadPosition::Before;
        H1State::Head
    }

    fn on_line_byte(&mut self, byte: u8) {
        let line = &mut self.line;
        line.len = line.len.saturating_add(1);
        let blank = byte == b' ' || byte == b'\t';
        match self.state {
            H1State::Head if self.position == HeadPosition::Fields => {
                if line.in_value {
                    match line.field {
                        // Optional whitespace can be long; values do not need it.
                        _ if blank => {}
                        Field::ContentLength => line.number.push(byte, 10),
                        Field::TransferEncoding => {
                            line.tail.push_last(byte.to_ascii_lowercase());
                        }
                        Field::Other => {}
                    }
                } else if byte == b':' {
                    line.in_value = true;
                    line.field = match line.name.as_slice() {
                        b"content-length" => Field::ContentLength,
                        b"transfer-encoding" => Field::TransferEncoding,
                        _ => Field::Other,
                    };
                } else {
                    line.name.push_first(byte.to_ascii_lowercase());
                }
            }
            H1State::ChunkSize if !line.in_extension && !blank => {
                if byte == b';' {
                    line.in_extension = true;
                } else {
                    line.number.push(byte, 16);
                }
            }
            _ => {}
        }
    }

    fn on_line(&mut self, head_since: &mut Option<Instant>) {
        let line = std::mem::take(&mut self.line);
        let empty = line.len == 0;
        match self.state {
            H1State::Head if empty => {
                *head_since = None;
                // An upgrade (`Upgrade`, `CONNECT`) needs no special case:
                // a rejected one stays HTTP/1, and an accepted one ends the
                // connection task, which closes the timers.
                self.state = if self.chunked {
                    H1State::ChunkSize
                } else if self.content_length > 0 {
                    H1State::Body(self.content_length)
                } else {
                    self.next_message()
                };
            }
            H1State::Head if self.position == HeadPosition::RequestLine => {
                self.position = HeadPosition::Fields;
            }
            H1State::Head => match line.field {
                Field::ContentLength => match line.number.finish() {
                    Some(len) => self.content_length = len,
                    // hyper rejects the head and closes the connection.
                    None => self.stop(head_since),
                },
                // `chunked` must be the last coding.
                Field::TransferEncoding => self.chunked = line.tail.as_slice() == b"chunked",
                Field::Other => {}
            },
            H1State::ChunkSize => match line.number.finish() {
                Some(0) => self.state = H1State::Trailers,
                Some(n) => self.state = H1State::ChunkData(n),
                None => self.stop(head_since),
            },
            H1State::Trailers if empty => self.state = self.next_message(),
            _ => {}
        }
    }
}

impl PhaseState {
    /// Advance the scan over `bytes`. Opens or closes the HTTP/2 header block.
    fn scan(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            match &mut self.scan {
                Scan::Http1(h1) => {
                    h1.scan(bytes, &mut self.header_block_since);
                    return;
                }
                Scan::Preface { matched } => {
                    let rest = &H2_PREFACE[*matched..];
                    let n = rest.len().min(bytes.len());
                    if bytes[..n] != rest[..n] {
                        // HTTP/1: replay the bytes that matched the preface.
                        let mut h1 = H1Scan::default();
                        h1.scan(&H2_PREFACE[..*matched], &mut self.header_block_since);
                        h1.scan(bytes, &mut self.header_block_since);
                        self.scan = Scan::Http1(h1);
                        return;
                    }
                    *matched += n;
                    bytes = &bytes[n..];
                    if *matched == H2_PREFACE.len() {
                        self.scan = Scan::Frames {
                            header: [0; 9],
                            have: 0,
                            skip: 0,
                            ends_block: false,
                            provisional: false,
                        };
                    }
                }
                Scan::Frames {
                    header,
                    have,
                    skip,
                    ends_block,
                    provisional,
                } => {
                    if *skip > 0 {
                        let n = (*skip).min(bytes.len());
                        *skip -= n;
                        bytes = &bytes[n..];
                        // The block ends only when its last payload byte is in.
                        if *skip == 0 && std::mem::take(ends_block) {
                            self.header_block_since = None;
                        }
                        continue;
                    }
                    let n = (9 - *have).min(bytes.len());
                    header[*have..*have + n].copy_from_slice(&bytes[..n]);
                    *have += n;
                    bytes = &bytes[n..];
                    if *have < 9 {
                        // Until the type byte is in, the frame can be a head.
                        let head = *have < 4
                            || header[3] == H2_FRAME_HEADERS
                            || header[3] == H2_FRAME_CONTINUATION;
                        if head && self.header_block_since.is_none() {
                            self.header_block_since = Some(Instant::now());
                            *provisional = true;
                        } else if !head && std::mem::take(provisional) {
                            self.header_block_since = None;
                        }
                        return;
                    }
                    *have = 0;
                    *skip = usize::from(header[0]) << 16
                        | usize::from(header[1]) << 8
                        | usize::from(header[2]);
                    let (kind, flags) = (header[3], header[4]);
                    if kind == H2_FRAME_HEADERS || kind == H2_FRAME_CONTINUATION {
                        *provisional = false;
                        self.header_block_since.get_or_insert_with(Instant::now);
                        *ends_block = flags & H2_FLAG_END_HEADERS != 0;
                        if *ends_block && *skip == 0 {
                            *ends_block = false;
                            self.header_block_since = None;
                        }
                    } else if std::mem::take(provisional) {
                        self.header_block_since = None;
                    }
                }
            }
        }
    }
}

#[derive(Debug)]
struct ConnTimers {
    /// Set when the connection task ends. After an upgrade the IO lives on
    /// (a WebSocket), but no timer applies, so reads skip the scan.
    closed: std::sync::atomic::AtomicBool,
    state: Mutex<PhaseState>,
    changed: Notify,
    header_read_timeout: Option<Duration>,
    keep_alive_timeout: Option<Duration>,
}

impl ConnTimers {
    fn new(limits: &HttpLimits) -> Self {
        Self {
            closed: std::sync::atomic::AtomicBool::new(false),
            state: Mutex::new(PhaseState {
                phase: Phase::Head {
                    since: Instant::now(),
                },
                scan: Scan::Preface { matched: 0 },
                header_block_since: None,
                armed: None,
            }),
            changed: Notify::new(),
            header_read_timeout: limits.header_read_timeout,
            keep_alive_timeout: limits.keep_alive_timeout,
        }
    }

    fn update(&self, f: impl FnOnce(&mut PhaseState)) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut state);
        let wake = self.is_due_before_armed(&state);
        drop(state);
        if wake {
            self.changed.notify_one();
        }
    }

    /// The armed timer fires too late for the deadline in `state`.
    fn is_due_before_armed(&self, state: &PhaseState) -> bool {
        self.next_expiry(state)
            .is_some_and(|(deadline, _)| state.armed.is_none_or(|armed| deadline < armed))
    }

    /// Bytes arrived. On HTTP/1, the first byte after an idle period starts
    /// the head timer. On HTTP/2, an open header block starts it.
    fn on_read(&self, bytes: &[u8]) {
        if self.closed.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let block_before = state.header_block_since.is_some();
        state.scan(bytes);
        let wake =
            block_before != state.header_block_since.is_some() && self.is_due_before_armed(&state);
        drop(state);
        if wake {
            self.changed.notify_one();
        }
    }

    /// The connection task ended. Stop scanning reads.
    fn close(&self) {
        self.closed
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    fn request_started(&self) {
        self.update(|state| {
            state.phase = match state.phase {
                Phase::Busy { in_flight } => Phase::Busy {
                    in_flight: in_flight + 1,
                },
                Phase::Head { .. } | Phase::Idle { .. } => Phase::Busy { in_flight: 1 },
            };
        });
    }

    fn request_finished(&self) {
        self.update(|state| {
            if let Phase::Busy { in_flight } = state.phase {
                state.phase = if in_flight > 1 {
                    Phase::Busy {
                        in_flight: in_flight - 1,
                    }
                } else {
                    Phase::Idle {
                        since: Instant::now(),
                    }
                };
            }
        });
    }

    /// [`deadline`](Self::deadline), recorded as the one the connection task
    /// sleeps until. One lock covers both. So a phase change on another
    /// thread is in this deadline, or it is compared with this deadline and
    /// wakes the task if it is earlier.
    fn arm(&self, grace_until: Option<Instant>) -> Option<Instant> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.armed = self
            .next_expiry(&state)
            .map(|next| after_grace(next, grace_until));
        state.armed
    }

    /// When the connection must close. A slow head closes at once. During a
    /// shutdown grace (`grace_until`), an idle close waits for the grace.
    fn deadline(&self, grace_until: Option<Instant>) -> Option<Instant> {
        self.deadline_and_expiry()
            .map(|next| after_grace(next, grace_until))
    }

    fn deadline_and_expiry(&self) -> Option<(Instant, Expiry)> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.next_expiry(&state)
    }

    fn next_expiry(&self, state: &PhaseState) -> Option<(Instant, Expiry)> {
        let phase = match state.phase {
            // With no head timeout, the idle timeout bounds the wait.
            Phase::Head { since } => self
                .header_read_timeout
                .or(self.keep_alive_timeout)
                .map(|timeout| (since + timeout, Expiry::Head)),
            // An open HTTP/2 header block suspends the idle timer: the new
            // request gets the full header timeout.
            Phase::Idle { .. }
                if state.header_block_since.is_some() && self.header_read_timeout.is_some() =>
            {
                None
            }
            Phase::Idle { since } => self
                .keep_alive_timeout
                .map(|timeout| (since + timeout, Expiry::Idle)),
            Phase::Busy { .. } => None,
        };
        // An open HTTP/2 header block, also next to other streams in flight.
        let block = state
            .header_block_since
            .zip(self.header_read_timeout)
            .map(|(since, timeout)| (since + timeout, Expiry::Head));
        match (phase, block) {
            (Some(a), Some(b)) => Some(if b.0 < a.0 { b } else { a }),
            (a, b) => a.or(b),
        }
    }

    /// The expired timer, if any. The loop checks it again on wake, because
    /// the deadline can move later while the timer sleeps.
    fn expired(&self, grace_until: Option<Instant>) -> Option<Expiry> {
        self.deadline_and_expiry()
            .filter(|next| after_grace(*next, grace_until) <= Instant::now())
            .map(|(_, expiry)| expiry)
    }
}

/// The deadline of `next` during a shutdown grace: an idle close waits for
/// the grace, a slow head does not.
fn after_grace((deadline, expiry): (Instant, Expiry), grace_until: Option<Instant>) -> Instant {
    match (expiry, grace_until) {
        (Expiry::Idle, Some(grace)) => deadline.max(grace),
        _ => deadline,
    }
}

/// The accepted IO, with the connection permit and the read hook.
struct ConnIo<I> {
    inner: I,
    timers: Option<Arc<ConnTimers>>,
    _permit: Option<Slot>,
}

/// Records the first request on a connection, and wakes a waiting task.
#[derive(Default)]
struct FirstRequest {
    seen: std::sync::atomic::AtomicBool,
    notify: Notify,
}

impl FirstRequest {
    fn mark(&self) {
        if !self.seen.swap(true, std::sync::atomic::Ordering::Relaxed) {
            self.notify.notify_one();
        }
    }

    fn is_seen(&self) -> bool {
        self.seen.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl<I: AsyncRead + Unpin> AsyncRead for ConnIo<I> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.inner).poll_read(cx, buf);
        if buf.filled().len() > before
            && let Some(timers) = &self.timers
        {
            timers.on_read(&buf.filled()[before..]);
        }
        result
    }
}

impl<I: AsyncWrite + Unpin> AsyncWrite for ConnIo<I> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
}

/// Marks a request in flight from `call` until its response body is done.
#[derive(Clone)]
struct Tracked<S> {
    inner: S,
    timers: Option<Arc<ConnTimers>>,
    first_request: Arc<FirstRequest>,
}

struct InFlight(Arc<ConnTimers>);

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.request_finished();
    }
}

/// The in-flight mark of an HTTP/2 `CONNECT` stream (a WebSocket, RFC 8441).
///
/// The tunnel stays open after its response, so the mark rides in the
/// request extensions instead of the response body. The WebSocket upgrade
/// keeps it until the socket closes. When no handler keeps it (for example a
/// `404`), it drops with the request.
#[derive(Clone)]
pub(crate) struct TunnelGuard {
    _mark: Arc<InFlight>,
}

/// Keeps an HTTP/2 WebSocket connection out of its idle timer.
///
/// Over HTTP/2, a WebSocket is a `CONNECT` stream. The server counts the
/// connection as busy while the request holds a tunnel mark. A handler on
/// axum's own `WebSocketUpgrade` drops that mark after the handshake, so
/// `keep_alive_timeout_ms` closes the connection while the socket is open.
/// Extract `KeepTunnel` and keep it for the life of the socket.
/// `autumn_web::ws::WebSocketUpgrade` does this for you.
///
/// axum's own extractor needs the `axum-ws` feature. It is in `default`, and
/// `ws` turns it on.
///
/// It never rejects. On HTTP/1, or for a request that is not `CONNECT`, it
/// holds nothing.
///
/// ```rust,ignore
/// use autumn_web::http_server::KeepTunnel;
///
/// async fn raw(tunnel: KeepTunnel, ws: axum::extract::ws::WebSocketUpgrade)
///     -> axum::response::Response
/// {
///     ws.on_upgrade(move |mut socket| async move {
///         let _tunnel = tunnel; // drop it when the socket closes
///         while let Some(Ok(_)) = socket.recv().await {}
///     })
/// }
/// ```
pub struct KeepTunnel {
    guard: Option<TunnelGuard>,
}

impl std::fmt::Debug for KeepTunnel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeepTunnel")
            .field("holds_tunnel", &self.guard.is_some())
            .finish()
    }
}

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for KeepTunnel {
    type Rejection = Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Infallible> {
        Ok(Self {
            guard: parts.extensions.remove::<TunnelGuard>(),
        })
    }
}

impl<S> tower::Service<axum::extract::Request> for Tracked<S>
where
    S: tower::Service<
            axum::extract::Request,
            Response = axum::response::Response,
            Error = Infallible,
        >,
{
    type Response = axum::http::Response<TrackedBody>;
    type Error = Infallible;
    type Future = TrackedFuture<S::Future>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        // hyper polls readiness only for a parsed request. A busy inner
        // service must not make that request look absent.
        self.first_request.mark();
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: axum::extract::Request) -> Self::Future {
        self.first_request.mark();
        let guard = self.timers.as_ref().map(|timers| {
            // A CONNECT stream gets two marks: one on the response body, as
            // for every request, and one for the tunnel, which can outlive
            // the response.
            if req.method() == axum::http::Method::CONNECT {
                timers.request_started();
                req.extensions_mut().insert(TunnelGuard {
                    _mark: Arc::new(InFlight(Arc::clone(timers))),
                });
            }
            timers.request_started();
            InFlight(Arc::clone(timers))
        });
        TrackedFuture {
            inner: self.inner.call(req),
            guard,
        }
    }
}

pin_project_lite::pin_project! {
    /// The response future of [`Tracked`]. Moves the in-flight mark into the
    /// response body.
    struct TrackedFuture<F> {
        #[pin]
        inner: F,
        guard: Option<InFlight>,
    }
}

impl<F> std::future::Future for TrackedFuture<F>
where
    F: std::future::Future<Output = Result<axum::response::Response, Infallible>>,
{
    type Output = Result<axum::http::Response<TrackedBody>, Infallible>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.project();
        let response = std::task::ready!(this.inner.poll(cx))?;
        let guard = this.guard.take();
        Poll::Ready(Ok(response.map(|inner| TrackedBody {
            inner,
            _guard: guard,
        })))
    }
}

/// A response body that ends the in-flight mark when dropped.
struct TrackedBody {
    inner: axum::body::Body,
    _guard: Option<InFlight>,
}

impl http_body::Body for TrackedBody {
    type Data = axum::body::Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        Pin::new(&mut self.inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> PhaseState {
        PhaseState {
            phase: Phase::Busy { in_flight: 0 },
            scan: Scan::Preface { matched: 0 },
            header_block_since: None,
            armed: None,
        }
    }

    fn frame(kind: u8, flags: u8, payload: &[u8]) -> Vec<u8> {
        let len = u8::try_from(payload.len()).expect("small test payload");
        let mut out = vec![0, 0, len, kind, flags, 0, 0, 0, 1];
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn http1_bytes_end_the_scan() {
        let mut state = state();
        state.scan(b"GET / HTTP/1.1\r\n");
        assert!(matches!(state.scan, Scan::Http1(_)));
        assert!(!matches!(state.scan, Scan::Frames { .. }));
    }

    #[test]
    fn http1_head_opens_at_the_first_request_and_closes_at_the_blank_line() {
        let mut state = state();
        state.scan(b"POST /x HTTP/1.1\r\nHost: t\r\n");
        assert!(state.header_block_since.is_some());
        state.scan(b"Content-Length: 12\r\n\r\n");
        assert!(state.header_block_since.is_none(), "head complete");
        state.scan(b"GET / HTTP/1"); // the 12-byte body, not a head
        assert!(state.header_block_since.is_none());
        state.scan(b"GET /next");
        assert!(state.header_block_since.is_some(), "a pipelined head");
    }

    #[test]
    fn http1_a_crlf_between_messages_starts_the_head_timer() {
        let mut state = state();
        state.scan(b"GET / HTTP/1.1\r\nHost: t\r\n\r\n");
        assert!(state.header_block_since.is_none(), "head complete");
        // hyper skips the CRLF, but it is the first byte after the idle
        // period: a client that stalls after it gets the head timeout.
        state.scan(b"\r\n");
        let since = state
            .header_block_since
            .expect("the CRLF starts the head timer");
        state.scan(b"GET /2 HTTP/1.1\r\n");
        assert_eq!(
            state.header_block_since,
            Some(since),
            "more bytes do not restart it"
        );
        state.scan(b"Host: t\r\n\r\n");
        assert!(state.header_block_since.is_none(), "head complete");
    }

    #[test]
    fn http1_pipelined_partial_head_in_one_read_is_open() {
        let mut state = state();
        state.scan(b"GET / HTTP/1.1\r\nHost: t\r\n\r\nGET /2 HTTP/1.1\r\nHo");
        assert!(state.header_block_since.is_some());
    }

    #[test]
    fn http1_chunked_body_is_skipped() {
        let mut state = state();
        state.scan(b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n");
        state.scan(b"5\r\nGET /\r\n0\r\n\r\n");
        assert!(
            state.header_block_since.is_none(),
            "chunk data is not a head"
        );
        state.scan(b"G");
        assert!(state.header_block_since.is_some());
    }

    #[test]
    fn http1_long_whitespace_in_a_field_keeps_the_length() {
        let mut state = state();
        let ows = " ".repeat(300);
        state.scan(format!("POST / HTTP/1.1\r\nContent-Length:{ows}5\r\n\r\n").as_bytes());
        assert!(state.header_block_since.is_none(), "head complete");
        state.scan(b"GET /"); // the 5-byte body, not a head
        assert!(state.header_block_since.is_none());
        state.scan(b"G");
        assert!(state.header_block_since.is_some(), "the next head is timed");
    }

    /// Scan `head`, then `body`, then one byte of the next head. The head
    /// must close, the body must not open a head, and the next head must.
    fn assert_frames(head: &[u8], body: &[u8]) {
        let mut state = state();
        state.scan(head);
        assert!(state.header_block_since.is_none(), "head complete");
        state.scan(body);
        assert!(state.header_block_since.is_none(), "the body is not a head");
        state.scan(b"G");
        assert!(state.header_block_since.is_some(), "the next head is timed");
    }

    #[test]
    fn http1_long_valid_framing_values_still_frame() {
        let zeros = "0".repeat(300);
        assert_frames(
            format!("POST / HTTP/1.1\r\nContent-Length: {zeros}5\r\n\r\n").as_bytes(),
            b"GET /",
        );
        let codings = "gzip, ".repeat(60);
        assert_frames(
            format!("POST / HTTP/1.1\r\nTransfer-Encoding: {codings}chunked\r\n\r\n").as_bytes(),
            b"5\r\nGET /\r\n0\r\n\r\n",
        );
        let ext = "x".repeat(300);
        assert_frames(
            b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n",
            format!("5;{ext}\r\nGET /\r\n0\r\n\r\n").as_bytes(),
        );
        assert_frames(b"POST / HTTP/1.1\r\nContent-Length: 5, 5\r\n\r\n", b"GET /");
    }

    #[test]
    fn http1_chunked_must_be_the_last_coding() {
        // hyper rejects this head; the body is not chunked.
        let mut scan = H1Scan::default();
        let mut since = None;
        scan.scan(
            b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked, gzip\r\n\r\n",
            &mut since,
        );
        assert!(!scan.chunked);
    }

    #[test]
    fn http1_a_value_the_scan_cannot_read_stops_head_timing() {
        let mut state = state();
        state.scan(b"POST / HTTP/1.1\r\nContent-Length: abc\r\n");
        // Fail open: hyper rejects this head and closes the connection.
        assert!(state.header_block_since.is_none());
        state.scan(b"\r\nGET /");
        assert!(state.header_block_since.is_none());
    }

    #[test]
    fn a_rejected_http1_upgrade_keeps_the_scan() {
        let mut state = state();
        state.scan(b"GET /ws HTTP/1.1\r\nUpgrade: websocket\r\n\r\n");
        // The server answered 400, so the next bytes are a new request.
        state.scan(b"GET /next");
        assert!(state.header_block_since.is_some(), "the next head is timed");
    }

    #[test]
    fn a_closed_connection_stops_reading_bytes() {
        let timers = ConnTimers::new(&HttpLimits {
            header_read_timeout: Some(Duration::from_secs(10)),
            ..HttpLimits::default()
        });
        timers.request_started();
        timers.close();
        // After an upgrade, WebSocket frames are not scanned.
        timers.on_read(b"GET /not-a-head");
        assert!(
            timers.state.lock().unwrap().header_block_since.is_none(),
            "a closed connection ignores the bytes"
        );
    }

    #[tokio::test]
    async fn open_header_block_is_tracked_across_split_reads() {
        let mut state = state();
        let mut bytes = H2_PREFACE.to_vec();
        bytes.extend(frame(0x4, 0, &[0; 6])); // SETTINGS with a payload
        bytes.extend(frame(H2_FRAME_HEADERS, 0, &[0x82, 0x86])); // no END_HEADERS
        for chunk in bytes.chunks(5) {
            state.scan(chunk);
        }
        assert!(matches!(state.scan, Scan::Frames { .. }));
        assert!(state.header_block_since.is_some(), "block is open");

        state.scan(&frame(H2_FRAME_CONTINUATION, H2_FLAG_END_HEADERS, &[0x84]));
        assert!(state.header_block_since.is_none(), "END_HEADERS closes it");

        state.scan(&frame(H2_FRAME_HEADERS, H2_FLAG_END_HEADERS | 0x1, &[0x82]));
        assert!(
            state.header_block_since.is_none(),
            "a full block stays closed"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_open_header_block_suspends_the_idle_deadline() {
        let timers = ConnTimers::new(&HttpLimits {
            header_read_timeout: Some(Duration::from_secs(10)),
            keep_alive_timeout: Some(Duration::from_secs(75)),
            ..HttpLimits::default()
        });
        timers.on_read(H2_PREFACE);
        timers.request_started();
        timers.request_finished();
        tokio::time::advance(Duration::from_secs(74)).await;

        // A request starts 1 s before the idle deadline: it gets the full
        // header timeout, not the 1 s that is left of the idle period.
        let full = frame(H2_FRAME_HEADERS, H2_FLAG_END_HEADERS, &[0x82, 0x86, 0x84]);
        timers.on_read(&full[..9]);
        let (deadline, expiry) = timers.deadline_and_expiry().expect("a deadline");
        assert_eq!(expiry, Expiry::Head);
        assert_eq!(deadline, Instant::now() + Duration::from_secs(10));

        timers.on_read(&full[9..]);
        let (_, expiry) = timers.deadline_and_expiry().expect("idle again");
        assert_eq!(expiry, Expiry::Idle);
    }

    fn connect_request() -> axum::extract::Request {
        axum::http::Request::builder()
            .method(axum::http::Method::CONNECT)
            .uri("/ws")
            .body(axum::body::Body::empty())
            .unwrap()
    }

    #[test]
    fn a_huge_connection_cap_does_not_panic() {
        // `Semaphore::new` panics above `MAX_PERMITS`. `HttpLimits` is public,
        // so a value that skipped config validation must still be safe.
        let limits = HttpLimits {
            max_connections: Some(usize::MAX),
            ..HttpLimits::default()
        };
        let slots = limits.slots(false).expect("a cap is set");
        assert_eq!(slots.available_permits(), Semaphore::MAX_PERMITS);
    }

    #[test]
    fn a_small_header_limit_does_not_panic() {
        // hyper's `max_buf_size` panics below its minimum. `HttpLimits` is
        // public, so a value that skipped config validation is raised to it.
        let limits = HttpLimits {
            max_header_bytes: Some(4096),
            ..HttpLimits::default()
        };
        let _ = limits.builder();
    }

    fn idle_timers() -> Arc<ConnTimers> {
        let timers = Arc::new(ConnTimers::new(&HttpLimits {
            keep_alive_timeout: Some(Duration::from_secs(60)),
            ..HttpLimits::default()
        }));
        timers.request_started();
        timers.request_finished();
        timers
    }

    fn expiry(timers: &ConnTimers) -> Option<Expiry> {
        timers.deadline_and_expiry().map(|(_, expiry)| expiry)
    }

    #[tokio::test]
    async fn a_request_waiting_for_service_readiness_counts_as_a_request() {
        use tower::Service as _;
        let first_request = Arc::new(FirstRequest::default());
        let mut service = Tracked {
            first_request: Arc::clone(&first_request),
            inner: tower::service_fn(|_req: axum::extract::Request| async {
                Ok::<_, Infallible>(axum::response::Response::new(axum::body::Body::empty()))
            }),
            timers: None,
        };
        // hyper polls readiness once a request is parsed, before `call`.
        std::future::poll_fn(|cx| service.poll_ready(cx))
            .await
            .unwrap();
        assert!(first_request.is_seen());
    }

    #[tokio::test]
    async fn a_rejected_connect_releases_its_in_flight_mark() {
        use tower::Service as _;
        let timers = idle_timers();
        let mut service = Tracked {
            first_request: Arc::default(),
            inner: tower::service_fn(|_req: axum::extract::Request| async {
                Ok::<_, Infallible>(
                    axum::response::Response::builder()
                        .status(404)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
            }),
            timers: Some(Arc::clone(&timers)),
        };
        drop(service.call(connect_request()).await.unwrap());
        assert_eq!(expiry(&timers), Some(Expiry::Idle));
    }

    #[tokio::test]
    async fn a_kept_tunnel_guard_holds_the_connection_until_dropped() {
        use tower::Service as _;
        let timers = idle_timers();
        let (tx, rx) = std::sync::mpsc::channel::<TunnelGuard>();
        let mut service = Tracked {
            first_request: Arc::default(),
            inner: tower::service_fn(move |mut req: axum::extract::Request| {
                // What the WebSocket upgrade does: keep the guard.
                let guard = req.extensions_mut().remove::<TunnelGuard>();
                tx.send(guard.expect("CONNECT carries a guard")).unwrap();
                async {
                    Ok::<_, Infallible>(axum::response::Response::new(axum::body::Body::empty()))
                }
            }),
            timers: Some(Arc::clone(&timers)),
        };
        drop(service.call(connect_request()).await.unwrap());
        let guard = rx.recv().unwrap();
        assert_eq!(expiry(&timers), None, "the tunnel is still open");
        drop(guard);
        assert_eq!(expiry(&timers), Some(Expiry::Idle));
    }

    #[tokio::test]
    async fn keep_tunnel_holds_the_connection_for_a_raw_upgrade() {
        use axum::extract::FromRequestParts as _;
        use tower::Service as _;
        let timers = idle_timers();
        let (tx, rx) = std::sync::mpsc::channel::<KeepTunnel>();
        let mut service = Tracked {
            first_request: Arc::default(),
            inner: tower::service_fn(move |req: axum::extract::Request| {
                let tx = tx.clone();
                async move {
                    let (mut parts, _) = req.into_parts();
                    let keep = KeepTunnel::from_request_parts(&mut parts, &())
                        .await
                        .unwrap();
                    tx.send(keep).unwrap();
                    Ok::<_, Infallible>(axum::response::Response::new(axum::body::Body::empty()))
                }
            }),
            timers: Some(Arc::clone(&timers)),
        };
        drop(service.call(connect_request()).await.unwrap());
        let keep = rx.recv().unwrap();
        assert_eq!(expiry(&timers), None, "the raw tunnel is still open");
        drop(keep);
        assert_eq!(expiry(&timers), Some(Expiry::Idle));
    }

    #[tokio::test]
    async fn a_connect_response_body_stays_in_flight() {
        use tower::Service as _;
        let timers = idle_timers();
        let mut service = Tracked {
            first_request: Arc::default(),
            // A CONNECT handler that is not a WebSocket: it drops the guard
            // and streams a body.
            inner: tower::service_fn(|_req: axum::extract::Request| async {
                Ok::<_, Infallible>(axum::response::Response::new(axum::body::Body::from(
                    "tunnel bytes",
                )))
            }),
            timers: Some(Arc::clone(&timers)),
        };
        let response = service.call(connect_request()).await.unwrap();
        assert_eq!(expiry(&timers), None, "the response body is still open");
        drop(response);
        assert_eq!(expiry(&timers), Some(Expiry::Idle));
    }

    #[tokio::test]
    async fn a_partial_frame_header_starts_the_head_timer() {
        let mut state = state();
        state.scan(H2_PREFACE);
        let headers = frame(H2_FRAME_HEADERS, 0, &[0x82]);
        state.scan(&headers[..3]);
        let since = state
            .header_block_since
            .expect("timer starts at the first byte");
        state.scan(&headers[3..]);
        assert_eq!(
            state.header_block_since,
            Some(since),
            "a HEADERS frame keeps the time of its first byte"
        );

        let mut state = state_after_preface();
        let ping = frame(0x6, 0, &[0; 8]);
        state.scan(&ping[..3]); // the type byte is not in yet
        assert!(state.header_block_since.is_some());
        state.scan(&ping[3..]);
        assert!(
            state.header_block_since.is_none(),
            "control traffic cancels the timer"
        );
    }

    #[test]
    fn a_known_control_frame_type_cancels_the_provisional_timer() {
        let mut state = state_after_preface();
        let ping = frame(0x6, 0, &[0; 8]); // PING
        state.scan(&ping[..4]); // the type byte is in; the flags are not
        assert!(
            state.header_block_since.is_none(),
            "a PING is not a head, so no head timer"
        );
        let mut state = state_after_preface();
        let headers = frame(H2_FRAME_HEADERS, H2_FLAG_END_HEADERS, &[0x82]);
        state.scan(&headers[..4]);
        assert!(
            state.header_block_since.is_some(),
            "a HEADERS frame is a head"
        );
    }

    fn state_after_preface() -> PhaseState {
        let mut state = state();
        state.scan(H2_PREFACE);
        state
    }

    #[tokio::test]
    async fn end_headers_closes_the_block_only_after_its_payload() {
        let mut state = state();
        state.scan(H2_PREFACE);
        let full = frame(H2_FRAME_HEADERS, H2_FLAG_END_HEADERS, &[0x82, 0x86, 0x84]);
        // Only the 9-byte frame header and one payload byte.
        state.scan(&full[..10]);
        assert!(
            state.header_block_since.is_some(),
            "the head is not complete until the payload is in"
        );
        state.scan(&full[10..]);
        assert!(state.header_block_since.is_none());
    }

    /// Start `serve` on a fresh port. Returns the address, the stop token and
    /// the server task.
    async fn start_server() -> (
        std::net::SocketAddr,
        tokio_util::sync::CancellationToken,
        tokio::task::JoinHandle<io::Result<()>>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let stop = tokio_util::sync::CancellationToken::new();
        let router = axum::Router::new().route("/", axum::routing::get(|| async { "ok" }));
        let signal = {
            let stop = stop.clone();
            async move { stop.cancelled().await }
        };
        let server = tokio::spawn(serve(
            listener,
            router.into_make_service(),
            HttpLimits::default(),
            signal,
        ));
        (addr, stop, server)
    }

    #[tokio::test]
    async fn a_fresh_connection_is_served_when_its_request_is_late() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let (addr, stop, server) = start_server().await;
        let mut client = tokio::net::TcpStream::connect(addr).await.expect("connect");
        tokio::time::sleep(Duration::from_millis(30)).await;
        stop.cancel();
        // Longer than ACCEPT_SETTLE (100 ms).
        tokio::time::sleep(Duration::from_millis(400)).await;
        let _ = client
            .write_all(b"GET / HTTP/1.1\r\nHost: t\r\nConnection: close\r\n\r\n")
            .await;
        let mut raw = Vec::new();
        let _ = client.read_to_end(&mut raw).await;
        server.await.expect("task").expect("serve");
        let text = String::from_utf8_lossy(&raw);
        assert!(text.starts_with("HTTP/1.1 200"), "got {text:?}");
    }

    #[tokio::test]
    async fn a_partial_request_does_not_hold_the_drain_past_the_grace() {
        use tokio::io::AsyncWriteExt as _;
        let (addr, stop, server) = start_server().await;
        let mut client = tokio::net::TcpStream::connect(addr).await.expect("connect");
        tokio::time::sleep(Duration::from_millis(30)).await;
        stop.cancel();
        // A head that never completes. No timers are set.
        client.write_all(b"GET / HT").await.expect("write");
        let done = tokio::time::timeout(FRESH_CONN_GRACE + Duration::from_secs(3), server).await;
        assert!(
            done.is_ok(),
            "an incomplete request must not block the drain"
        );
    }

    #[tokio::test]
    async fn a_silent_connection_does_not_hold_the_drain_past_the_grace() {
        let (addr, stop, server) = start_server().await;
        let _client = tokio::net::TcpStream::connect(addr).await.expect("connect");
        tokio::time::sleep(Duration::from_millis(30)).await;
        stop.cancel();
        let done = tokio::time::timeout(FRESH_CONN_GRACE + Duration::from_secs(3), server).await;
        assert!(
            done.is_ok(),
            "the drain must end after the fresh-connection grace"
        );
    }

    /// The production limits: a head timer and a longer idle timer.
    fn both_timers() -> Arc<ConnTimers> {
        Arc::new(ConnTimers::new(&HttpLimits {
            header_read_timeout: Some(Duration::from_secs(10)),
            keep_alive_timeout: Some(Duration::from_secs(75)),
            ..HttpLimits::default()
        }))
    }

    /// `true` when the connection task was woken since the last call.
    fn woken(timers: &ConnTimers) -> bool {
        use futures::FutureExt as _;
        timers.changed.notified().now_or_never().is_some()
    }

    #[tokio::test(start_paused = true)]
    async fn a_keep_alive_request_does_not_wake_its_connection_task() {
        let timers = both_timers();
        let armed = timers.arm(None).expect("the head timer");
        for _ in 0..3 {
            timers.on_read(b"GET / HTTP/1.1\r\nHost: t\r\n\r\n");
            timers.request_started();
            tokio::time::advance(Duration::from_millis(5)).await;
            timers.request_finished();
            assert!(!woken(&timers), "the armed timer still covers the deadline");
            assert!(timers.deadline(None).expect("idle") >= armed);
        }
    }

    /// One event on a connection, for the property test below.
    #[derive(Debug, Clone)]
    enum Event {
        Read(&'static [u8]),
        RequestStarted,
        RequestFinished,
        Advance(u64),
        DrainStarts(u64),
    }

    fn any_event() -> impl proptest::strategy::Strategy<Value = Event> {
        use proptest::prelude::*;
        prop_oneof![
            prop::sample::select(vec![
                b"GET / HTTP/1.1\r\nHost: t\r\n\r\n".as_slice(),
                b"GET / HT",
                b"POST / HTTP/1.1\r\nContent-Length: 4\r\n\r\n",
                b"body",
                b"\r\n\r\n",
            ])
            .prop_map(Event::Read),
            Just(Event::RequestStarted),
            Just(Event::RequestFinished),
            (0_u64..90_000).prop_map(Event::Advance),
            (0_u64..30_000).prop_map(Event::DrainStarts),
        ]
    }

    proptest::proptest! {
        /// A skipped wake never lets the task sleep past a deadline.
        #[test]
        fn a_sleeping_connection_task_never_misses_a_deadline(
            events in proptest::collection::vec(any_event(), 1..40)
        ) {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .start_paused(true)
                .build()
                .expect("runtime");
            let missed = runtime.block_on(async {
                let timers = both_timers();
                let mut grace = None;
                let mut armed = timers.arm(grace);
                for event in events {
                    match event {
                        Event::Read(bytes) => timers.on_read(bytes),
                        Event::RequestStarted => timers.request_started(),
                        Event::RequestFinished => timers.request_finished(),
                        Event::Advance(ms) => {
                            tokio::time::advance(Duration::from_millis(ms)).await;
                        }
                        Event::DrainStarts(ms) => {
                            grace = Some(Instant::now() + Duration::from_millis(ms));
                            armed = timers.arm(grace);
                        }
                    }
                    let fired = armed.is_some_and(|at| at <= Instant::now());
                    if woken(&timers) || fired {
                        armed = timers.arm(grace);
                    }
                    let covered = timers
                        .deadline(grace)
                        .is_none_or(|due| armed.is_some_and(|at| at <= due));
                    if !covered {
                        return Some((armed, timers.deadline(grace)));
                    }
                }
                None
            });
            proptest::prop_assert_eq!(missed, None);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_deadline_before_the_armed_one_wakes_the_connection_task() {
        let timers = both_timers();
        timers.request_started();
        timers.request_finished();
        let idle = timers.arm(None).expect("the idle timer");
        // The first byte of a head: due in 10 s, not in 75 s.
        timers.on_read(b"GET");
        assert!(woken(&timers), "the head timer is due before the idle one");
        assert!(timers.arm(None).expect("the head timer") < idle);
    }

    #[tokio::test(start_paused = true)]
    async fn an_idle_deadline_wakes_a_task_that_sleeps_without_a_timer() {
        let timers = both_timers();
        timers.request_started();
        assert!(timers.arm(None).is_none(), "no timer applies to a handler");
        timers.request_finished();
        assert!(woken(&timers), "nothing is armed for the idle period");
    }

    /// One request on a connection costs one poll of the connection.
    #[tokio::test(start_paused = true)]
    async fn the_loop_polls_the_connection_once_per_request() {
        let timers = both_timers();
        let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let next = Arc::new(Notify::new());
        let conn = {
            let (timers, polls, next) =
                (Arc::clone(&timers), Arc::clone(&polls), Arc::clone(&next));
            let mut requests = Box::pin(async move {
                loop {
                    next.notified().await;
                    timers.on_read(b"GET / HTTP/1.1\r\n\r\n");
                    timers.request_started();
                    timers.request_finished();
                }
            });
            std::future::poll_fn(move |cx| {
                polls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                std::future::Future::poll(requests.as_mut(), cx)
            })
        };
        let (signal_tx, _signal_rx) = watch::channel(());
        let state = ConnState {
            timers: Some(Arc::clone(&timers)),
            first_request: Arc::default(),
        };
        let task = tokio::spawn(async move {
            let conn = std::pin::pin!(conn);
            drive_connection(conn, |_| {}, &signal_tx, &state).await;
        });
        let settle = || async {
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
        };
        settle().await;
        let before = polls.load(std::sync::atomic::Ordering::Relaxed);
        for _ in 0..10 {
            next.notify_one();
            settle().await;
        }
        assert_eq!(
            polls.load(std::sync::atomic::Ordering::Relaxed) - before,
            10,
            "a request must not make the connection task wake itself"
        );
        task.abort();
    }

    /// A wake for a request does not poll the shutdown signal, whose waiter
    /// list all connections share. The signal still arrives.
    #[tokio::test]
    async fn a_gated_future_is_polled_only_after_its_own_wake() {
        use std::sync::atomic::AtomicUsize;

        let polls = Arc::new(AtomicUsize::new(0));
        let (signal_tx, signal_rx) = watch::channel(());
        let mut closed = Box::pin(signal_tx.closed());
        let mut gated = std::pin::pin!(WakeGated::new(std::future::poll_fn(|cx| {
            polls.fetch_add(1, Ordering::Relaxed);
            std::future::Future::poll(closed.as_mut(), cx)
        })));
        for _ in 0..10 {
            assert!(futures::poll!(gated.as_mut()).is_pending());
        }
        assert_eq!(
            polls.load(Ordering::Relaxed),
            1,
            "only the first poll registers"
        );
        drop(signal_rx);
        assert!(futures::poll!(gated.as_mut()).is_ready());
        assert_eq!(polls.load(Ordering::Relaxed), 2);
    }

    /// The gate wakes the task that polled last, also after the future moved
    /// from one task to another.
    #[tokio::test]
    async fn a_gated_future_wakes_the_task_that_polled_it_last() {
        let (signal_tx, signal_rx) = watch::channel(());
        let task = tokio::spawn(async move {
            let mut gated = WakeGated::new(Box::pin(async move { signal_tx.closed().await }));
            assert!(futures::poll!(&mut gated).is_pending());
            tokio::spawn(gated).await.expect("the second task");
        });
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        drop(signal_rx);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the signal wakes the task")
            .expect("the first task");
    }

    /// The timers still close a connection that goes quiet after requests
    /// that never woke the task.
    #[tokio::test(start_paused = true)]
    async fn an_idle_connection_still_closes_at_its_own_deadline() {
        let timers = both_timers();
        let drained = Arc::new(Notify::new());
        let (signal_tx, _signal_rx) = watch::channel(());
        let task = {
            let state = ConnState {
                timers: Some(Arc::clone(&timers)),
                first_request: Arc::default(),
            };
            let drained = Arc::clone(&drained);
            tokio::spawn(async move {
                let conn = std::pin::pin!(std::future::pending::<()>());
                drive_connection(conn, |_| drained.notify_one(), &signal_tx, &state).await;
            })
        };
        tokio::time::sleep(Duration::from_secs(7)).await;
        timers.request_started();
        timers.request_finished();
        let idle_since = Instant::now();
        drained.notified().await;
        assert_eq!(idle_since.elapsed().as_secs(), 75);
        task.await.expect("the task ends after the grace");
    }

    /// A timer armed for a head can fire during the drain, after that head
    /// completed. The connection is idle by then and keeps its grace.
    #[tokio::test(start_paused = true)]
    async fn an_idle_connection_keeps_its_shutdown_grace() {
        let timers = idle_timers();
        let idle = timers.deadline(None).expect("the idle timer");
        let grace = idle + Duration::from_secs(5);
        tokio::time::sleep_until(idle).await;
        assert_eq!(timers.expired(None), Some(Expiry::Idle));
        assert_eq!(timers.expired(Some(grace)), None);
        tokio::time::sleep_until(grace).await;
        assert_eq!(timers.expired(Some(grace)), Some(Expiry::Idle));
    }

    /// The scan answers the same for every way a read can split the bytes.
    #[test]
    fn http1_scan_does_not_depend_on_read_boundaries() {
        let bytes: &[u8] = b"POST /a:b HTTP/1.1\r\nCookie: a=1; content-length: 9\r\n\
            X-A-Very-Long-Header-Name-Indeed: v\r\nContent-Length: 0003\r\n\r\nabc\
            POST /c HTTP/1.1\r\nTransfer-Encoding: gzip , chunked\r\n\r\n\
            2;x=y\r\nhi\r\n0\r\nT: v\r\n\r\nGET /partial";
        let open_after = |chunk: usize| {
            let mut scan = state();
            for part in bytes.chunks(chunk) {
                scan.scan(part);
            }
            let Scan::Http1(h1) = &scan.scan else {
                panic!("HTTP/1 bytes");
            };
            (scan.header_block_since.is_some(), h1.position)
        };
        for chunk in 1..=bytes.len() {
            assert_eq!(
                open_after(chunk),
                (true, HeadPosition::RequestLine),
                "reads of {chunk} bytes"
            );
        }
    }

    /// Spawn `serve` with the given limits and a stop token as the signal.
    fn start_with(
        listener: tokio::net::TcpListener,
        limits: HttpLimits,
    ) -> (
        tokio::sync::oneshot::Sender<()>,
        tokio::task::JoinHandle<io::Result<()>>,
    ) {
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let router = axum::Router::new().route("/", axum::routing::get(|| async { "ok" }));
        let server = tokio::spawn(serve(
            listener,
            router.into_make_service(),
            limits,
            async move {
                let _ = stopped.await;
            },
        ));
        (stop, server)
    }

    /// The head timer still bounds a fresh connection during the drain.
    #[tokio::test]
    async fn the_head_timer_bounds_the_fresh_wait() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let limits = HttpLimits {
            header_read_timeout: Some(Duration::from_millis(150)),
            ..HttpLimits::default()
        };
        let (stop, server) = start_with(listener, limits);
        let _client = tokio::net::TcpStream::connect(addr).await.expect("connect");
        tokio::time::sleep(Duration::from_millis(30)).await;
        let started = Instant::now();
        let _ = stop.send(());
        tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .expect("the drain must end")
            .expect("task")
            .expect("serve");
        assert!(
            started.elapsed() < FRESH_CONN_GRACE,
            "the head timer must end the wait before the grace, took {:?}",
            started.elapsed()
        );
    }

    /// An HTTP/2 preface is not a request: the drain waits for the HEADERS.
    #[tokio::test]
    async fn an_h2_preface_alone_does_not_start_the_drain() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let (addr, stop, server) = start_server().await;
        let mut client = tokio::net::TcpStream::connect(addr).await.expect("connect");
        client.write_all(H2_PREFACE).await.expect("preface");
        tokio::time::sleep(Duration::from_millis(30)).await;
        stop.cancel();
        tokio::time::sleep(Duration::from_millis(400)).await;
        let settings = [0, 0, 0, 0x4, 0, 0, 0, 0, 0]; // empty SETTINGS, stream 0
        // HPACK: :method GET, :scheme http, :path /, :authority t
        let headers = frame(
            H2_FRAME_HEADERS,
            H2_FLAG_END_HEADERS | 0x1,
            &[0x82, 0x86, 0x84, 0x41, 0x01, b't'],
        );
        let _ = client.write_all(&settings).await;
        let _ = client.write_all(&headers).await;
        let mut raw = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(2), client.read_to_end(&mut raw)).await;
        // A response HEADERS frame must be among the frames. A GOAWAY alone
        // means the request was refused.
        let mut types = Vec::new();
        let mut i = 0;
        while i + 9 <= raw.len() {
            let len = (usize::from(raw[i]) << 16)
                | (usize::from(raw[i + 1]) << 8)
                | usize::from(raw[i + 2]);
            types.push(raw[i + 3]);
            i += 9 + len;
        }
        let _ = tokio::time::timeout(Duration::from_secs(3), server).await;
        assert!(
            types.contains(&H2_FRAME_HEADERS),
            "no response, frame types {types:?}"
        );
    }

    /// A stuck make-service must not hang the drain.
    #[tokio::test]
    async fn a_stuck_make_service_does_not_hang_the_drain() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let stuck = tower::service_fn(|_: IncomingStream<'_, tokio::net::TcpListener>| {
            std::future::pending::<Result<axum::Router, Infallible>>()
        });
        let server = tokio::spawn(serve(listener, stuck, HttpLimits::default(), async move {
            let _ = stopped.await;
        }));
        let _client = tokio::net::TcpStream::connect(addr).await.expect("connect");
        tokio::time::sleep(Duration::from_millis(30)).await;
        let _ = stop.send(());
        tokio::time::timeout(FRESH_CONN_GRACE + Duration::from_secs(3), server)
            .await
            .expect("the drain must end")
            .expect("task")
            .expect("serve");
    }
}
