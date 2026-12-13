//! The send path: transport, pinned clients, throttle and the retry loop.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use reqwest::Method;
use reqwest::header::{HeaderMap, HeaderValue};

use crate::deadline::DEADLINE_HEADER;
use crate::retry_budget::RetryKind;

use super::budget::{
    MIN_ATTEMPT, RetryGate, is_idempotent_method, retry_kind, ssrf_safe_deadline_error,
};
use super::error::ClientError;
use super::redirect::redirect_location;
use super::request::RequestBuilder;
use super::response::Response;
use super::retry_policy::{RetryPolicy, is_retryable_response, retry_hint};
use super::trace::{
    client_attempt_span, inject_trace_context, log_request, read_body_in_span, send_in_span,
    trace_context_headers, trace_headers_to_send,
};

/// Add the [`DEADLINE_HEADER`] for an attempt with `timeout`, then the
/// caller's headers. The caller's own deadline header is left out when the
/// gate sends one, which is never longer than the caller's.
pub(super) fn with_caller_headers(
    mut req: reqwest::RequestBuilder,
    gate: &RetryGate,
    timeout: Option<Duration>,
    caller: &HeaderMap,
    url: &str,
) -> reqwest::RequestBuilder {
    let deadline_value = gate.header(timeout, caller);
    let sends_deadline = deadline_value.is_some();
    if let Some(value) = deadline_value {
        req = req.header(DEADLINE_HEADER, value);
    }
    // A Web Bot Auth signature is made new for each attempt. A cross-origin
    // hop already dropped the old one, and gets none.
    let fresh = gate
        .signer
        .as_ref()
        .filter(|_| caller.contains_key("signature"))
        .and_then(|signer| signer.sign_url(url));
    for (name, value) in caller {
        if sends_deadline && name == DEADLINE_HEADER {
            continue;
        }
        if fresh.is_some()
            && matches!(
                name.as_str(),
                "signature" | "signature-input" | "signature-agent"
            )
        {
            continue;
        }
        req = req.header(name.clone(), value.clone());
    }
    if let Some(h) = fresh {
        req = req
            .header("signature-agent", h.signature_agent)
            .header("signature-input", h.signature_input)
            .header("signature", h.signature);
    }
    req
}

// ── Custom send-path helpers (redirect / pin / SSRF-safe) ─────────────────────

/// Where the attempts of [`RequestBuilder::send_attempts`] go.
pub(super) enum Transport<'a> {
    /// The simulated network, to the host named `host`.
    Sim {
        net: &'a crate::sim::SimNet,
        host: &'a str,
    },
    /// An iroh peer, through the node's endpoint.
    #[cfg(feature = "iroh")]
    Iroh {
        node: &'a crate::iroh::IrohNode,
        target: &'a crate::iroh::IrohTarget,
    },
}

impl Transport<'_> {
    /// The error for a transient failure that the retries did not clear.
    pub(super) const fn network_error(&self, message: String) -> ClientError {
        match self {
            Self::Sim { .. } => ClientError::SimNetwork(message),
            #[cfg(feature = "iroh")]
            Self::Iroh { .. } => ClientError::Iroh(message),
        }
    }
}

/// Why one attempt of the sim or iroh path failed.
pub(super) enum AttemptError {
    /// A drop, a partition or a timeout: retried while attempts remain.
    Transient(String),
    /// Not retried.
    Fatal(ClientError),
}

/// The request one attempt of the sim or iroh path sends: the caller's
/// method, headers and body, the trace context, the deadline header, a
/// `Content-Length` and a fresh Web Bot Auth signature over `url`. `uri` is
/// the request target. `host`, when given, goes in `Host` unless the caller
/// set one.
pub(super) fn outbound_request(
    request: &RequestBuilder,
    url: &reqwest::Url,
    uri: String,
    host: Option<&str>,
    deadline_header: Option<HeaderValue>,
) -> Result<axum::http::Request<Bytes>, String> {
    let mut builder = axum::http::Request::builder()
        .method(request.method.clone())
        .uri(uri);
    if let Some(host) = host
        && !request.extra_headers.contains_key(reqwest::header::HOST)
    {
        builder = builder.header(reqwest::header::HOST, host);
    }
    // Trace context first, as on the real send path. A caller header wins.
    for (name, value) in trace_headers_to_send(trace_context_headers(), &request.extra_headers) {
        builder = builder.header(name, value);
    }
    let sends_deadline = deadline_header.is_some();
    if let Some(value) = deadline_header {
        builder = builder.header(DEADLINE_HEADER, value);
    }
    // The real client sends a `Content-Length` for a known-size body. A
    // caller header of the same name wins.
    if let Some(body) = &request.body
        && !request
            .extra_headers
            .contains_key(reqwest::header::CONTENT_LENGTH)
    {
        builder = builder.header(reqwest::header::CONTENT_LENGTH, body.len());
    }
    // A Web Bot Auth signature is made new for each attempt, as on the real
    // send path (`with_caller_headers`).
    let fresh = request
        .web_bot_auth
        .as_ref()
        .filter(|_| request.extra_headers.contains_key("signature"))
        .and_then(|signer| signer.sign_url(url.as_str()));
    for (name, value) in &request.extra_headers {
        if sends_deadline && name == DEADLINE_HEADER {
            continue;
        }
        if fresh.is_some()
            && matches!(
                name.as_str(),
                "signature" | "signature-input" | "signature-agent"
            )
        {
            continue;
        }
        builder = builder.header(name, value);
    }
    if let Some(h) = fresh {
        builder = builder
            .header("signature-agent", h.signature_agent)
            .header("signature-input", h.signature_input)
            .header("signature", h.signature);
    }
    let body = request.body.clone().unwrap_or_default();
    builder.body(body).map_err(|error| error.to_string())
}

/// Serve one request from a simulated host's router (issue #2967).
pub(super) async fn serve_sim_host(
    router: axum::Router,
    request: &RequestBuilder,
    url: reqwest::Url,
    deadline_header: Option<HeaderValue>,
) -> Result<Response, ClientError> {
    let target = url.query().map_or_else(
        || url.path().to_owned(),
        |query| format!("{}?{query}", url.path()),
    );
    // Host and port as the URL writes them, so an IPv6 host keeps its
    // brackets (`[::1]:8080`).
    let authority = &url[url::Position::BeforeHost..url::Position::AfterPort];
    let http_request = outbound_request(request, &url, target, Some(authority), deadline_header)
        .map_err(ClientError::SimNetwork)?
        .map(axum::body::Body::from);
    // The host is another process: it must not see the caller's task-local
    // deadline. Only the deadline header goes to it.
    let response = crate::deadline::unscoped(tower::ServiceExt::oneshot(router, http_request))
        .await
        .unwrap_or_else(|never| match never {});
    let status = response.status();
    let headers = response.headers().clone();
    let body = if request.discard_response_body {
        Bytes::new()
    } else {
        axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .map_err(|error| ClientError::SimNetwork(error.to_string()))?
    };
    Ok(Response {
        status,
        headers,
        body,
        url: Some(url),
    })
}

/// Build a `reqwest::Client` for the custom send path: no redirects, the
/// given client timeout, and an optional DNS `resolve` override.
///
/// **Proxy bypass on pinned clients.** When a `resolve` override is present the
/// client is built with `.no_proxy()` so the request connects DIRECTLY to the
/// validated/pinned address. reqwest evaluates proxy interception (from
/// `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY`) BEFORE the connector where the
/// `resolve()` override applies, so a configured env proxy would otherwise send
/// the request to the proxy — which re-resolves the target host, reopening the
/// exact DNS-rebinding / SSRF window that pinning closes. Non-pinned callers
/// (`resolve == None`) keep reqwest's default proxy behaviour untouched.
pub(super) fn build_oneshot_client(
    resolve: Option<(String, Vec<SocketAddr>)>,
    timeout: Option<Duration>,
) -> Result<reqwest::Client, ClientError> {
    let mut builder =
        crate::reqwest_tls::client_builder().redirect(reqwest::redirect::Policy::none());
    if let Some(timeout) = timeout {
        builder = builder.timeout(timeout);
    }
    if let Some((host, addrs)) = resolve
        && !addrs.is_empty()
    {
        // Pin the full validated set: reqwest falls back across it in order, and every address
        // was validated, so the SSRF guarantee holds. A pinned request never goes through a
        // re-resolving proxy.
        builder = builder.no_proxy().resolve_to_addrs(&host, &addrs);
    }
    builder.build().map_err(ClientError::Request)
}

/// Most pinned clients one [`Client`] keeps. A send that would add one more
/// drops them all first.
pub(super) const MAX_PINNED_CLIENTS: usize = 64;

/// The key of a pinned client: the host, the addresses its connections go
/// to, and the client timeout.
#[derive(PartialEq, Eq, Hash)]
pub(super) struct PinnedClientKey {
    host: String,
    addrs: Vec<SocketAddr>,
    timeout: Option<Duration>,
}

/// The clients of the custom send path that pin a host to addresses
/// (`pin_to`, `ssrf_safe()`), shared by the clones of one [`Client`].
///
/// Each one is built with [`build_oneshot_client`]. A new client has an empty
/// connection pool, so a client per send opens a new connection (and, for
/// `https`, makes a new TLS handshake) for every request. Keeping the client
/// for its key lets repeat sends to one host reuse a kept-alive connection.
///
/// Reuse keeps the pin: a client only connects to the addresses in its key,
/// and the SSRF-safe path checks the addresses before it looks the client up,
/// so a key is only ever a set that passed the check of the current send.
#[derive(Clone, Default)]
pub(super) struct PinnedClients(pub(super) Arc<Mutex<HashMap<PinnedClientKey, reqwest::Client>>>);

impl PinnedClients {
    /// The client for `resolve` and `timeout`. A send without a pin gets a new
    /// client, as before: it has no address set to key it by.
    pub(super) fn client(
        &self,
        resolve: Option<(String, Vec<SocketAddr>)>,
        timeout: Option<Duration>,
    ) -> Result<reqwest::Client, ClientError> {
        let Some((host, addrs)) = resolve.filter(|(_, addrs)| !addrs.is_empty()) else {
            return build_oneshot_client(None, timeout);
        };
        let key = PinnedClientKey {
            host,
            addrs,
            timeout,
        };
        if let Some(client) = self.lock().get(&key) {
            return Ok(client.clone());
        }
        // Built outside the lock. Two sends that race here keep the first client.
        let client = build_oneshot_client(Some((key.host.clone(), key.addrs.clone())), timeout)?;
        let mut clients = self.lock();
        if clients.len() >= MAX_PINNED_CLIENTS && !clients.contains_key(&key) {
            clients.clear();
        }
        Ok(clients.entry(key).or_insert(client).clone())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<PinnedClientKey, reqwest::Client>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The retries a redirect chain shares (see `follow_pooled`).
pub(super) struct ChainRetries {
    /// Retries the chain may still make.
    left: AtomicU32,
    /// Retries already made, so a later hop's backoff goes on from them.
    used: AtomicU32,
    /// When the attempt that answered with the redirect being followed runs
    /// out of its `request_timeout`. As with reqwest's own redirects, one
    /// timeout covers all hops of an attempt.
    attempt_end: Mutex<Option<Instant>>,
}

impl ChainRetries {
    pub(super) const fn new(retries: u32) -> Self {
        Self {
            left: AtomicU32::new(retries),
            used: AtomicU32::new(0),
            attempt_end: Mutex::new(None),
        }
    }

    /// Take the end of the attempt that led to this hop.
    fn take_attempt_end(&self) -> Option<Instant> {
        self.attempt_end
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    /// Carry `end` to the next hop's first attempt.
    fn set_attempt_end(&self, end: Option<Instant>) {
        *self
            .attempt_end
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = end;
    }
}

/// One attempt that the throttle let through. [`Self::record`] counts the
/// outcome. A ticket dropped without an outcome (the caller cancelled the
/// call) counts as an accept: the host did not reject it.
pub(super) struct ThrottleTicket {
    throttle: Arc<crate::admission::AdaptiveThrottle>,
    host: String,
    recorded: bool,
}

impl ThrottleTicket {
    pub(super) fn record(mut self, accepted: bool) {
        self.recorded = true;
        self.throttle
            .record(&self.host, crate::time::ambient_instant(), accepted);
    }
}

impl Drop for ThrottleTicket {
    fn drop(&mut self) {
        if !self.recorded {
            self.throttle
                .record(&self.host, crate::time::ambient_instant(), true);
        }
    }
}

/// Ask `throttle` for one attempt to `host` (issue #3068).
/// [`ClientError::ThrottledLocally`] when it rejects.
pub(super) fn admit_throttle(
    throttle: &Arc<crate::admission::AdaptiveThrottle>,
    host: String,
    entropy: &dyn crate::entropy::Entropy,
) -> Result<ThrottleTicket, ClientError> {
    let now = crate::time::ambient_instant();
    if throttle.admit(&host, now, || entropy.next_u64()) {
        Ok(ThrottleTicket {
            throttle: Arc::clone(throttle),
            host,
            recorded: false,
        })
    } else {
        tracing::debug!(host = %host, "outbound request throttled locally");
        Err(ClientError::ThrottledLocally { host })
    }
}

/// Count a whole call that took one throttle `ticket`. A call that the
/// caller's deadline stopped says nothing about the host (issue #3058): its
/// ticket is dropped, which counts as an accept.
pub(super) fn record_call(ticket: Option<ThrottleTicket>, res: &Result<Response, ClientError>) {
    if let Some(ticket) = ticket
        && !matches!(res, Err(ClientError::DeadlineExceeded))
    {
        ticket.record(matches!(res, Ok(r) if throttle_accepts(r.status.as_u16())));
    }
}

/// `false` for the statuses a host uses to reject for overload.
pub(super) const fn throttle_accepts(status: u16) -> bool {
    !matches!(status, 429 | 503)
}

/// The throttle key of `url`: `host`, or `host:port` with an explicit port.
pub(super) fn throttle_host(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    Some(
        parsed
            .port()
            .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}")),
    )
}

/// The switches of one [`send_one`] call.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct SendOptions {
    /// Drop the response body unread. See
    /// `RequestBuilder::discard_response_body`.
    pub(super) discard_response_body: bool,
    /// Make one attempt only, whatever the retry policy says: a half-open
    /// circuit-breaker probe.
    pub(super) suppress_retries: bool,
    /// Do not read the body of a 3xx that the caller follows.
    pub(super) skip_redirect_body: bool,
}

/// Send a single request through `client` (no manual redirect following — the
/// client's redirect policy governs that) with the same transient-error and
/// 429/5xx retry behaviour as the shared path, and collect the [`Response`].
///
/// `deadline`, when set, bounds the *retry loop* — checked before each
/// backoff sleep, so a retry that would start after the deadline is skipped
/// in favour of failing the call immediately with a deadline error, rather
/// than a stale response/error from an attempt that already ran. This exists
/// for
/// [`RequestBuilder::send_ssrf_safe`] (#2480 review, round 8): passing a
/// shrunk per-hop `timeout` into `client`'s own reqwest-level timeout, as
/// every other caller here already does, bounds one attempt's connect/
/// response wait, but `client` is reused across every retry `send_one`
/// itself performs — each gets that same per-attempt timeout again, and the
/// backoff/`Retry-After` sleeps between attempts are outside it entirely, so
/// a retried, timing-out SSRF-safe hop could still run well past the overall
/// deadline the caller computed. Checked only before sleeping (never wrapped
/// around an in-flight attempt), so it cannot race an attempt's own
/// reqwest-level timeout the way an outer `tokio::time::timeout` would (see
/// round 7's `ClientError::Request`/`.is_timeout()` regression) — the first
/// attempt's error shape is always preserved unchanged. Other callers pass
/// `None`, so their behavior is exactly as before this parameter existed.
///
/// Two more `deadline` seams round 9 found `send_ssrf_safe`'s own deadline
/// fix had missed: `client`'s own reqwest-level timeout is fixed at
/// build-hop-start, so a retry within the same hop still got the *original*
/// per-attempt budget rather than what's actually left; and the
/// `Retry-After` wait was not checked against the deadline. Both are fixed
/// here. Every attempt sends with an explicit per-request `.timeout()`
/// recomputed from `deadline`. This overrides `client`'s own timeout only
/// when `deadline` is set, so callers that pass `None` see no change. If a
/// `Retry-After` wait (on a 429 or 503, issue #3054) reaches the deadline,
/// the loop does not sleep. It returns that response as final, as it does
/// when `max_attempts` runs out.
///
/// `options.suppress_retries`, when `true`, forces a single attempt regardless of
/// `retry_policy` — the same thing [`RequestBuilder::send_inner`]'s own
/// `suppress_retries` parameter does for the plain (non-custom) breaker path
/// during a circuit-breaker half-open probe (#2480 review, round 10): a
/// probe is a budgeted, limited trial, and letting this retry loop turn one
/// trial into several real network attempts spends that budget on one
/// logical delivery rather than testing recovery with independent probes.
#[allow(
    clippy::too_many_arguments,
    reason = "one seam shared by three call sites (plain custom path, follow_loop, send_ssrf_safe); \
              splitting the request-shape fields into their own struct would still leave the \
              retry/discard/deadline/half-open knobs alongside it, for no reduction in what a \
              caller reasons about"
)]
#[allow(
    clippy::too_many_lines,
    reason = "one retry loop; the deadline and budget checks (#3058) sit at each decision"
)]
pub(super) async fn send_one(
    client: &reqwest::Client,
    method: &Method,
    url: &str,
    extra_headers: &HeaderMap,
    body: Option<&Bytes>,
    retry_policy: &RetryPolicy,
    entropy: &dyn crate::entropy::Entropy,
    options: SendOptions,
    deadline: Option<Instant>,
    gate: &RetryGate,
    chain: Option<&ChainRetries>,
    throttle: Option<&Arc<crate::admission::AdaptiveThrottle>>,
) -> Result<Response, ClientError> {
    let SendOptions {
        discard_response_body,
        suppress_retries,
        skip_redirect_body,
    } = options;
    let start = crate::time::ambient_instant();
    let mut last_retry = None;
    let mut max_attempts = if suppress_retries {
        1
    } else if is_idempotent_method(method) || !retry_policy.retry_idempotent_only {
        retry_policy.max_retries.saturating_add(1)
    } else {
        1
    };
    // A redirect chain shares one retry count (see `follow_pooled`), and
    // its backoff goes on from the retries earlier hops made.
    let retries_before = chain.map_or(0, |chain| chain.used.load(Ordering::Relaxed));
    if let Some(chain) = chain {
        max_attempts = max_attempts.min(chain.left.load(Ordering::Relaxed).saturating_add(1));
    }
    let mut last_transient_err: Option<reqwest::Error> = None;

    // A prior attempt's connect/timeout error may be why the deadline is gone. Surface it, so
    // callers keep `is_timeout()`, rather than an unrelated `InvalidUrl`.
    let deadline_exceeded_err = |last_transient_err: &mut Option<reqwest::Error>| {
        last_transient_err.take().map_or_else(
            || ssrf_safe_deadline_error(url),
            |e| ClientError::Request(e.without_url()),
        )
    };

    // `true` when a wait of `wait` leaves less than `MIN_ATTEMPT` before the
    // hop deadline, so no retry can run after it. `RetryGate::allow` keeps
    // the same margin before the request deadline.
    let reaches_hop_deadline = |wait: Duration| {
        deadline.is_some_and(|d| {
            crate::time::ambient_instant()
                .checked_add(wait.saturating_add(MIN_ATTEMPT))
                .is_none_or(|resume| resume >= d)
        })
    };

    let mut delay = Duration::ZERO;
    for attempt in 0..max_attempts {
        let last = attempt + 1 == max_attempts;
        if attempt > 0 {
            if let Some(chain) = chain {
                chain.left.fetch_sub(1, Ordering::Relaxed);
                chain.used.fetch_add(1, Ordering::Relaxed);
            }
            if deadline.is_some_and(|d| crate::time::ambient_instant() >= d) {
                return Err(gate.classify(deadline_exceeded_err(&mut last_transient_err)));
            }
            let mut sleep_for = delay;
            if let Some(d) = deadline {
                sleep_for =
                    sleep_for.min(d.saturating_duration_since(crate::time::ambient_instant()));
            }
            tokio::time::sleep(sleep_for).await;
            if deadline.is_some_and(|d| crate::time::ambient_instant() >= d) {
                return Err(gate.classify(deadline_exceeded_err(&mut last_transient_err)));
            }
        }

        // With `throttle`, each attempt asks it (issue #3068), as on the plain
        // path: a throttled retry ends the call. It asks before
        // `RetryGate::check`, so a throttled attempt refills no budget.
        if gate.expired() {
            return Err(ClientError::DeadlineExceeded);
        }
        let ticket = match throttle.zip(throttle_host(url)) {
            Some((throttle, host)) => Some(admit_throttle(throttle, host, entropy)?),
            None => None,
        };
        gate.check()?;
        let mut req = client.request(method.clone(), url);
        // Recomputed every attempt: `client`'s own timeout was fixed at hop start, and a retry
        // late in the hop must get only what is left before `deadline`.
        let attempt_start = crate::time::ambient_instant();
        let hop_timeout = deadline.map(|d| d.saturating_duration_since(attempt_start));
        // On a chain the client follows itself, the first attempt of a later
        // hop goes on with the attempt that answered with the redirect, and
        // keeps what is left of its `request_timeout`. A retry is a new
        // attempt, with a new timeout.
        let carried_end = if attempt == 0 {
            chain.and_then(ChainRetries::take_attempt_end)
        } else {
            None
        };
        let per_try = match (retry_policy.request_timeout, carried_end) {
            (Some(_), Some(end)) => Some(end.saturating_duration_since(attempt_start)),
            (limit, _) => limit,
        };
        let attempt_end = carried_end.or_else(|| {
            retry_policy
                .request_timeout
                .and_then(|limit| attempt_start.checked_add(limit))
        });
        // The request deadline (issue #3058) can make it shorter again.
        let attempt_timeout = if gate.deadline.is_some() {
            gate.attempt_timeout(hop_timeout.or(per_try))
        } else if carried_end.is_some() {
            // A later hop of a chain without a deadline.
            hop_timeout.or(per_try)
        } else {
            hop_timeout
        };
        if let Some(timeout) = attempt_timeout {
            req = req.timeout(timeout);
        }
        let span = client_attempt_span(method, url, attempt);
        req = span.in_scope(|| inject_trace_context(req, extra_headers));
        req = with_caller_headers(req, gate, attempt_timeout, extra_headers, url);
        if let Some(body) = body {
            req = req.body(body.clone());
        }

        match send_in_span(req, &span).await {
            Ok(resp) => {
                let status = resp.status();
                let headers = resp.headers().clone();
                let url_used = resp.url().clone();

                if is_retryable_response(status.as_u16())
                    && !last
                    && deadline.is_none_or(|d| crate::time::ambient_instant() < d)
                {
                    let hint = retry_hint(status.as_u16(), &headers);
                    let next = retry_policy.retry_delay(
                        entropy,
                        retries_before.saturating_add(attempt),
                        hint,
                    );
                    // A wait (hinted or not) that reaches the deadline cannot
                    // retry in time, so this response is the final outcome.
                    let kind = retry_kind(status.as_u16());
                    if !reaches_hop_deadline(next) && gate.allow(kind, next) {
                        if let Some(ticket) = ticket {
                            ticket.record(throttle_accepts(status.as_u16()));
                        }
                        delay = next;
                        last_retry = Some(kind);
                        continue;
                    }
                }
                // A redirect the caller follows: its body is not needed, and
                // may be large or never end.
                let followed = skip_redirect_body
                    && matches!(redirect_location(status, &headers, url), Ok(Some(_)));
                if followed && let Some(chain) = chain {
                    chain.set_attempt_end(attempt_end);
                }
                let body = if discard_response_body || followed {
                    // Dropped unread — see `RequestBuilder::discard_response_body`.
                    Ok(Bytes::new())
                } else {
                    read_body_in_span(resp, &span, gate).await
                };
                // Count the attempt only now: a body that fails to arrive is
                // a transport error, not an accept. A body the caller's
                // deadline stopped drops the ticket, which counts as an accept.
                if let Some(ticket) = ticket
                    && !matches!(body, Err(ClientError::DeadlineExceeded))
                {
                    ticket.record(body.is_ok() && throttle_accepts(status.as_u16()));
                }
                let body = body?;
                // Refund only after the body arrived.
                gate.finish(last_retry, status.as_u16());
                log_request(
                    method.as_str(),
                    &url_used,
                    status.as_u16(),
                    crate::time::ambient_instant().saturating_duration_since(start),
                    extra_headers,
                );
                return Ok(Response {
                    status,
                    headers,
                    body,
                    url: Some(url_used),
                });
            }
            // The request deadline stopped the attempt.
            Err(e) if e.is_timeout() && gate.expired() => {
                return Err(ClientError::DeadlineExceeded);
            }
            Err(e) if (e.is_connect() || e.is_timeout()) && !last => {
                if let Some(ticket) = ticket {
                    ticket.record(false);
                }
                let wait =
                    retry_policy.retry_delay(entropy, retries_before.saturating_add(attempt), None);
                // No retry fits in the hop, so none is charged.
                if reaches_hop_deadline(wait) || !gate.allow(RetryKind::Transient, wait) {
                    return Err(ClientError::Request(e.without_url()));
                }
                delay = wait;
                last_retry = Some(RetryKind::Transient);
                last_transient_err = Some(e);
            }
            Err(e) => {
                if let Some(ticket) = ticket {
                    ticket.record(false);
                }
                return Err(ClientError::Request(e.without_url()));
            }
        }
    }

    unreachable!("retry loop exited without returning a result — this is a bug")
}
