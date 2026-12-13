//! The error type of the outbound HTTP client.

// ── Error ────────────────────────────────────────────────────────────────────

/// Errors produced by [`Client`] and [`RequestBuilder`].
///
/// `#[non_exhaustive]`: match it with a `_` arm, so a new variant is not a
/// breaking change.
///
/// [`Client`]: super::client::Client
/// [`RequestBuilder`]: super::request::RequestBuilder
#[non_exhaustive]
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// An underlying `reqwest` transport error.
    #[error("outbound HTTP request failed: {0}")]
    Request(#[from] reqwest::Error),
    /// JSON (de)serialisation failed.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    /// No mock entry matched the outgoing request.
    #[error("no mock registered for {0} {1}")]
    NoMock(String, String),
    /// The outbound circuit breaker is open.
    #[error("outbound circuit breaker is open")]
    CircuitBreakerOpen,
    /// A staging fault (`[fault_injection]`, target `http`) failed the call
    /// before it was sent.
    #[error("{0}")]
    FaultInjected(String),
    /// The client-side adaptive throttle rejected the attempt locally,
    /// because the host rejected too many recent attempts (issue #3068).
    /// See `[http.client.adaptive_throttle]`.
    #[error("outbound request to {host} throttled locally: the host rejects too many requests")]
    ThrottledLocally {
        /// The host (`host` or `host:port`).
        host: String,
    },
    /// The capsule recorded a transport failure for this call, and replay
    /// reproduced it (#1634).
    ///
    /// A recorded transport error cannot be rebuilt as a `reqwest::Error` — it
    /// has no public constructor — but it must not be downgraded to a status
    /// either: a handler whose bug is "we do not handle a connection reset"
    /// has to meet the reset again.
    ///
    /// Its `Display` is the recorded text *exactly*, with no replay marker of
    /// its own. A handler that propagates this error puts the text into the
    /// capsule's outcome, and the replay verdict compares outcome messages
    /// verbatim — so a marker here would report an unchanged failure as a
    /// mismatch, which is the one thing the comparison exists to get right.
    #[error("{0}")]
    ReplayedRequestFailure(String),
    /// Outbound HTTP is blocked because this process is replaying a failure
    /// capsule (see the crate-internal `block_outbound_for_replay`).
    #[error(
        "outbound HTTP is not recorded in a failure capsule and is blocked during replay: {0} {1}"
    )]
    BlockedDuringReplay(String, String),
    /// A resolved connection target (or redirect target) is a blocked
    /// (private / link-local / loopback / reserved) IP address per the built-in
    /// SSRF policy. See [`is_blocked_ip`].
    ///
    /// [`is_blocked_ip`]: super::ssrf::is_blocked_ip
    #[error("SSRF policy blocked address: {0}")]
    SsrfBlocked(String),
    /// A redirect chain exceeded the configured maximum number of hops.
    #[error("too many redirects (max {0})")]
    TooManyRedirects(usize),
    /// A redirect's absolute `Location` target was rejected by the caller's
    /// validator (or by the built-in scheme-downgrade guard).
    #[error("redirect rejected: {0}")]
    RedirectRejected(String),
    /// A URL could not be parsed, was missing a host, or DNS resolution failed
    /// while composing a custom (redirect / pin / SSRF-safe) request.
    #[error("invalid or unresolvable URL: {0}")]
    InvalidUrl(String),
    /// [`pin_to`](crate::http_client::RequestBuilder::pin_to) was combined with
    /// [`follow_redirects`](crate::http_client::RequestBuilder::follow_redirects) — an incompatible
    /// pair. A single pinned `SocketAddr` only covers the first hop; later
    /// redirect hops re-resolve via normal DNS, so following a cross-host `3xx`
    /// would silently escape the pin and defeat its purpose. Use
    /// [`Client::get_ssrf_safe`] for pinned, per-hop-revalidated redirect
    /// following; `pin_to` alone (returns the `3xx` unfollowed); or
    /// `follow_redirects` without `pin_to`.
    ///
    /// [`Client::get_ssrf_safe`]: super::client::Client::get_ssrf_safe
    #[error("{0}")]
    IncompatiblePinRedirect(&'static str),
    /// [`pin_to`](crate::http_client::RequestBuilder::pin_to) was used on a request whose URL host is
    /// an IP literal. reqwest/hyper treat an IP-literal host as already-resolved
    /// and never consult the DNS resolver, so the `resolve_to_addrs` override
    /// that installs the pin is skipped and the socket connects to the literal in
    /// the URL — not the pinned address — silently bypassing the pin. `pin_to`
    /// therefore requires a domain (hostname) host; put the desired IP directly
    /// in the URL, or use a domain host. (`get_ssrf_safe` never sets a pin: it
    /// validates the literal and connects to that same IP, so it is unaffected.)
    #[error("{0}")]
    PinRequiresDomainHost(&'static str),
    /// [`pin_to`](crate::http_client::RequestBuilder::pin_to) was combined with
    /// [`Client::get_ssrf_safe`] — an incompatible pair. The SSRF-safe path runs
    /// its own per-hop resolve→validate→pin and never reads the caller's
    /// `pin_to` address, so an explicit pin would be silently ignored. Use
    /// `pin_to` alone for a caller-chosen fixed address, or `get_ssrf_safe`
    /// alone for guarded automatic per-hop pinning — not both.
    ///
    /// [`Client::get_ssrf_safe`]: super::client::Client::get_ssrf_safe
    #[error("{0}")]
    PinNotAllowedWithSsrfSafe(&'static str),
    /// The simulated network ([`crate::sim::SimNet`], issue #2967) failed the
    /// call: a drop, a partition, a timeout, a host it does not know, or a
    /// request or response it could not build.
    #[error("simulated network: {0}")]
    SimNetwork(String),

    /// A call to an `iroh://` URL failed: the peer could not be reached, the
    /// exchange broke, the client has no iroh endpoint (see
    /// [`Client::from_state`]), or the build has no `iroh` feature.
    ///
    /// [`Client::from_state`]: super::client::Client::from_state
    #[error("iroh: {0}")]
    Iroh(String),

    /// The request deadline passed before an attempt could start (issue
    /// #3058). See [`crate::deadline`].
    #[error("request deadline exceeded before the outbound request could start")]
    DeadlineExceeded,
}
