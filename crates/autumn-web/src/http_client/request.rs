//! The request builder.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use reqwest::Method;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::Serialize;

use crate::deadline::{DEADLINE_HEADER, Deadline};
use crate::retry_budget::RetryKind;

use super::budget::{
    RetryGate, RetrySettings, breaker_for_url, deadline_remaining_or_timeout, is_idempotent_method,
    is_iroh_url, retry_kind, settle_breaker, ssrf_safe_deadline_error, url_host,
};
use super::capsule::OutboundRecorder;
#[cfg(feature = "reporting")]
use super::capsule::{caller_headers, encode_body, replayed_response};
use super::client::IrohLink;
use super::error::ClientError;
use super::mock::MockRegistry;
#[cfg(feature = "reporting")]
use super::mock::outbound_blocked_for_replay;
use super::redirect::{
    host_of, redirect_target, resolve_and_validate, rewrite_after_redirect, scheme_is_https,
    strip_sensitive_headers_if_cross_origin, url_host_is_ip_literal,
};
use super::response::Response;
use super::retry_policy::{IDEMPOTENCY_KEY, RetryPolicy, is_retryable_response, retry_hint};
#[cfg(feature = "iroh")]
use super::send::outbound_request;
use super::send::{
    AttemptError, ChainRetries, PinnedClients, SendOptions, ThrottleTicket, Transport,
    admit_throttle, record_call, send_one, serve_sim_host, throttle_accepts, throttle_host,
    with_caller_headers,
};
use super::trace::{
    add_current_request_id, client_attempt_span, inject_trace_context, log_request,
    read_body_in_span, record_attempt_error, record_attempt_status, record_send_outcome,
};

// ── RequestBuilder ───────────────────────────────────────────────────────────

/// Type alias for a redirect-`Location` validator.
pub(super) type RedirectValidator = Arc<dyn Fn(&str) -> bool + Send + Sync>;

tokio::task_local! {
    /// The redirect targets the pooled client followed during one send, in
    /// order. An error does not say which host failed after a redirect, and
    /// every host on the way gets its refill, so the plain path reads them
    /// here.
    static FOLLOWED: std::cell::RefCell<Vec<String>>;
    /// `true` while the plain path follows redirects itself, so the pooled
    /// client returns each redirect (see `pooled_redirect_policy`).
    static MANUAL_REDIRECTS: bool;
}

/// Send `req` on the pooled client. Also return the redirect targets the
/// HTTP stack followed, in order.
pub(super) async fn send_tracking_redirects(
    req: reqwest::RequestBuilder,
) -> (Result<reqwest::Response, reqwest::Error>, Vec<String>) {
    FOLLOWED
        .scope(std::cell::RefCell::new(Vec::new()), async {
            let sent = req.send().await;
            (sent, FOLLOWED.with(std::cell::RefCell::take))
        })
        .await
}

/// Set `Referer` for a redirect from `previous` to `next`, as reqwest does:
/// the previous URL without credentials or fragment, and none on an
/// `https` to `http` hop.
pub(super) fn set_referer(headers: &mut HeaderMap, next: &str, previous: &str) {
    let (Ok(next), Ok(mut referer)) = (url::Url::parse(next), url::Url::parse(previous)) else {
        return;
    };
    if next.scheme() == "http" && referer.scheme() == "https" {
        headers.remove(reqwest::header::REFERER);
        return;
    }
    let _ = referer.set_username("");
    let _ = referer.set_password(None);
    referer.set_fragment(None);
    if let Ok(value) = HeaderValue::from_str(referer.as_str()) {
        headers.insert(reqwest::header::REFERER, value);
    }
}

/// The hop limit of the plain send path, as in reqwest's default policy.
pub(super) const PLAIN_MAX_REDIRECTS: usize = 10;

/// The redirect policy of the pooled client: reqwest's default of
/// [`PLAIN_MAX_REDIRECTS`] hops, but no automatic hop while a request
/// deadline is set. The plain send path then follows the redirect itself, so
/// each hop sends the time left at that hop in [`DEADLINE_HEADER`] (issue
/// #3058).
pub(super) fn pooled_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if Deadline::current().is_some() || MANUAL_REDIRECTS.try_with(|m| *m).unwrap_or(false) {
            attempt.stop()
        } else if attempt.previous().len() > PLAIN_MAX_REDIRECTS {
            // `previous` holds the first URL too, as in reqwest's own limit.
            attempt.error("too many redirects")
        } else {
            let _ = FOLLOWED.try_with(|hops| hops.borrow_mut().push(attempt.url().to_string()));
            attempt.follow()
        }
    })
}

/// The client of one hop of [`RequestBuilder::follow_loop`].
#[derive(Clone, Copy)]
pub(super) enum HopClient<'a> {
    /// The pooled client of the plain path.
    Pooled(&'a reqwest::Client),
    /// A new client per hop, with this timeout.
    OneShot(Duration),
}

/// Per-request redirect handling.
///
/// `Default` preserves the historical behaviour exactly (the shared-client fast
/// path with reqwest's built-in auto-follow). `None` and `Follow` route the
/// request through the custom one-shot-client send path.
pub(super) enum RedirectMode {
    /// Historical behaviour: shared client, reqwest auto-follows up to 10 hops.
    Default,
    /// Never follow: a 3xx is returned to the caller verbatim.
    None,
    /// Follow up to `max` hops, calling `validator` on each absolute target
    /// before following it.
    Follow {
        max: usize,
        validator: RedirectValidator,
    },
}

/// Default hop cap for the composed [`Client::get_ssrf_safe`] safe path.
pub(super) const SSRF_SAFE_MAX_REDIRECTS: usize = 5;

/// Fluent outbound request builder produced by [`Client`] methods.
///
/// [`Client`]: super::client::Client
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent per-request switches; each has its own builder method"
)]
pub struct RequestBuilder {
    pub(super) client: reqwest::Client,
    pub(super) method: Method,
    pub(super) url: String,
    pub(super) extra_headers: HeaderMap,
    /// Request body. `Bytes` gives O(1) clones across retry attempts.
    pub(super) body: Option<Bytes>,
    pub(super) retry_policy: RetryPolicy,
    pub(super) mock: Option<Arc<MockRegistry>>,
    pub(super) alias: Option<String>,
    /// Captures errors from `json()` or invalid headers to surface in `send()`.
    pub(super) pending_error: Option<ClientError>,
    /// Resilience configuration for circuit breakers.
    pub(super) resilience_config: Option<Arc<crate::config::ResilienceConfig>>,
    /// Per-request redirect handling (see [`RedirectMode`]).
    pub(super) redirect_mode: RedirectMode,
    /// When set, connect directly to this socket, skipping DNS resolution while
    /// preserving the original `Host` header + SNI. See [`RequestBuilder::pin_to`].
    pub(super) pin_addr: Option<Vec<SocketAddr>>,
    /// When `true`, use the composed SSRF-safe send path (resolve→validate→pin
    /// with per-hop redirect validation). Set by [`Client::get_ssrf_safe`].
    pub(super) ssrf_safe: bool,
    /// When `true`, the response body is dropped unread. See
    /// [`RequestBuilder::discard_response_body`].
    pub(super) discard_response_body: bool,
    /// When `true`, `send_recorded` keeps circuit-breaker accounting even on
    /// the custom send path (`needs_custom_path()`). See
    /// [`RequestBuilder::breaker_scoped`].
    pub(super) breaker_scoped: bool,
    /// The simulated network, when the client came from a sim app state.
    pub(super) sim_net: Option<Arc<crate::sim::SimNet>>,
    /// When `true` (the default), `send` adds the current request's id as
    /// `x-request-id`. See [`RequestBuilder::without_request_id`].
    pub(super) forward_request_id: bool,
    /// Retry budgets and deadline header settings (issue #3058).
    pub(super) retry: RetrySettings,
    /// Source of retry jitter and of the automatic `Idempotency-Key`.
    pub(super) entropy: Arc<dyn crate::entropy::Entropy>,
    /// Client-side adaptive throttle (issue #3068).
    pub(super) throttle: Option<Arc<crate::admission::AdaptiveThrottle>>,
    /// The criticality to send. `None` sends the inbound request's.
    pub(super) criticality: Option<crate::admission::Criticality>,
    /// Web Bot Auth signer: each attempt sends a fresh signature.
    pub(super) web_bot_auth: Option<Arc<crate::aeo::web_bot_auth::WebBotAuthSigner>>,
    /// The iroh endpoint that an `iroh://` URL goes through.
    #[cfg_attr(
        not(feature = "iroh"),
        expect(dead_code, reason = "only the iroh send path reads it")
    )]
    pub(super) iroh: IrohLink,
    /// The client's pinned clients (see [`PinnedClients`]).
    pub(super) pinned_clients: PinnedClients,
}

impl RequestBuilder {
    /// Do not send the current request's id as `x-request-id`.
    ///
    /// By default, a request sent during an inbound request carries that
    /// request's id (issue #3064). Use this for a host that must not see it.
    #[must_use]
    pub const fn without_request_id(mut self) -> Self {
        self.forward_request_id = false;
        self
    }

    /// Send this criticality in the `X-Autumn-Criticality` header (issue
    /// #3068). Without this call, the client sends the criticality of the
    /// inbound request that it serves, if any.
    #[must_use]
    pub const fn criticality(mut self, criticality: crate::admission::Criticality) -> Self {
        self.criticality = Some(criticality);
        self
    }

    /// Append a request header.
    ///
    /// Headers named `authorization`, `cookie`, or `set-cookie` are accepted
    /// normally but are **redacted** in tracing events and log output.
    /// Invalid header names or values emit a `tracing::warn!` and are skipped.
    #[must_use]
    pub fn header(mut self, name: impl AsRef<str>, value: impl AsRef<str>) -> Self {
        let name_str = name.as_ref();
        let value_str = value.as_ref();
        match (
            HeaderName::from_bytes(name_str.as_bytes()),
            HeaderValue::from_str(value_str),
        ) {
            (Ok(n), Ok(v)) => {
                self.extra_headers.insert(n, v);
            }
            (Err(e), _) => {
                tracing::warn!(header.name = name_str, error = %e, "invalid header name — header skipped");
            }
            (_, Err(e)) => {
                tracing::warn!(header.name = name_str, error = %e, "invalid header value — header skipped");
            }
        }
        self
    }

    /// Sign this request with Web Bot Auth (RFC 9421 HTTP Message
    /// Signatures), so the receiving site can verify that it comes from this
    /// app. Adds `Signature-Agent`, `Signature-Input`, and `Signature`.
    ///
    /// The URL must be absolute. Each attempt (a retry, a same-origin
    /// redirect) sends a new signature, so a held builder or a late retry
    /// never sends an expired one. See [`crate::aeo::web_bot_auth`].
    #[must_use]
    pub fn sign_web_bot_auth(
        mut self,
        signer: &crate::aeo::web_bot_auth::WebBotAuthSigner,
    ) -> Self {
        if let Some(h) = signer.sign_url(&self.url) {
            self.web_bot_auth = Some(Arc::new(signer.clone()));
            return self
                .header("signature-agent", h.signature_agent)
                .header("signature-input", h.signature_input)
                .header("signature", h.signature);
        }
        self.pending_error = Some(ClientError::InvalidUrl(format!(
            "Web Bot Auth needs an absolute URL, got {:?}",
            self.url
        )));
        self
    }

    /// Serialise `body` as JSON and set `Content-Type: application/json`.
    ///
    /// Serialisation errors are captured and returned when [`send`](Self::send)
    /// is called rather than being silently discarded.
    #[must_use]
    pub fn json<T: Serialize>(mut self, body: &T) -> Self {
        match serde_json::to_vec(body) {
            Ok(bytes) => {
                self.body = Some(Bytes::from(bytes));
                self = self.header("content-type", "application/json");
            }
            Err(e) => {
                self.pending_error = Some(ClientError::Json(e));
            }
        }
        self
    }

    /// Set a plain-text body.
    #[must_use]
    pub fn text_body(mut self, body: impl Into<String>) -> Self {
        self.body = Some(Bytes::from(body.into().into_bytes()));
        self
    }

    /// Set a raw byte body, without assuming any content type.
    ///
    /// Use this for binary payloads — [`text_body`](Self::text_body) takes a
    /// `String` and so cannot carry bytes that are not valid UTF-8. Set the
    /// content type yourself with [`header`](Self::header). The Web Push
    /// transport uses this for RFC 8291-encrypted bodies.
    #[must_use]
    pub fn bytes_body(mut self, body: impl Into<Bytes>) -> Self {
        self.body = Some(body.into());
        self
    }

    /// Override the maximum retry count for this request.
    ///
    /// This does not enable retries for `POST` and `PATCH`. Use
    /// [`retry_non_idempotent`](Self::retry_non_idempotent) for that.
    #[must_use]
    pub const fn retries(mut self, max: u32) -> Self {
        self.retry_policy.max_retries = max;
        self
    }

    /// Retry non-idempotent methods (`POST`, `PATCH`) too.
    ///
    /// A retried `POST` can run two times on the server. So for a
    /// non-idempotent method, the client sends an `Idempotency-Key` header
    /// with a random value, the same on every attempt. A key you set with
    /// [`header`](Self::header) is kept.
    #[must_use]
    pub const fn retry_non_idempotent(mut self) -> Self {
        self.retry_policy.retry_idempotent_only = false;
        self
    }

    /// Override the cap on the jittered backoff between attempts.
    #[must_use]
    pub const fn max_backoff(mut self, max: Duration) -> Self {
        self.retry_policy.max_backoff = max;
        self
    }

    /// Override the maximum `Retry-After` sleep duration for this request.
    #[must_use]
    pub const fn max_retry_after(mut self, max: Duration) -> Self {
        self.retry_policy.max_retry_after = max;
        self
    }

    /// Disable retries for this request.
    #[must_use]
    pub const fn no_retry(mut self) -> Self {
        self.retry_policy.max_retries = 0;
        self
    }

    /// Disable redirect following for this request.
    ///
    /// A `3xx` response is returned to the caller verbatim (status, headers and
    /// body) rather than being followed. Routes the request through the custom
    /// one-shot-client send path, which bypasses the process-wide circuit
    /// breaker.
    #[must_use]
    pub fn no_redirect(mut self) -> Self {
        self.redirect_mode = RedirectMode::None;
        self
    }

    /// Return the status and headers without reading the response body.
    ///
    /// Every other path collects the whole body into memory with no ceiling,
    /// which is the right default for an API call whose payload the caller
    /// wants. It is the wrong default when the *remote host* is untrusted and
    /// the caller needs only the status: a server that streams indefinitely
    /// then costs one unbounded allocation per request until the timeout
    /// fires.
    ///
    /// Web Push is exactly that shape — the endpoint URL is chosen by the
    /// client, and the transport only ever reads the status code — so it sets
    /// this. [`Response::bytes`] then returns empty; dropping the underlying
    /// response closes the connection without draining it.
    #[must_use]
    pub const fn discard_response_body(mut self) -> Self {
        self.discard_response_body = true;
        self
    }

    /// Follow up to `max` redirects, validating each hop before following it.
    ///
    /// Before following a `3xx`, the `Location` header is resolved to an
    /// absolute URL (relative locations are joined against the current URL) and
    /// `validator(&absolute_location)` is called. If it returns `false` the
    /// request fails with [`ClientError::RedirectRejected`]. If the chain would
    /// exceed `max` hops the request fails with
    /// [`ClientError::TooManyRedirects`] (so `max == 0` turns the first `3xx`
    /// into an error). Routes the request through the custom one-shot-client
    /// send path, which bypasses the process-wide circuit breaker.
    ///
    /// **TOCTOU / rebinding limitation.** The `validator` receives the redirect
    /// target as a *string* (not a resolved IP), and the subsequent connection
    /// re-resolves that host via normal DNS. So a validator that inspects IP
    /// literals sees only literal hosts, has a connect-time TOCTOU window
    /// against a hostname that re-resolves between check and connect, and
    /// provides no address pinning. When you need pinned, rebind-safe following
    /// that validates every resolved IP and pins the connection per hop, use
    /// [`Client::get_ssrf_safe`] instead.
    ///
    /// [`Client::get_ssrf_safe`]: super::client::Client::get_ssrf_safe
    #[must_use]
    pub fn follow_redirects<F>(mut self, max: usize, validator: F) -> Self
    where
        F: Fn(&str) -> bool + Send + Sync + 'static,
    {
        self.redirect_mode = RedirectMode::Follow {
            max,
            validator: Arc::new(validator),
        };
        self
    }

    /// Pin the connection to `addr`, skipping DNS resolution.
    ///
    /// The original `Host` header and TLS SNI are preserved; only the
    /// address the socket connects to is overridden. This protects against
    /// DNS-rebinding / TOCTOU attacks where a hostname re-resolves to a
    /// different (private) address between validation and connection.
    ///
    /// **Requires a domain (hostname) URL host.** The pin is enforced via a DNS
    /// `resolve` override, but reqwest/hyper treat an IP-literal URL host as
    /// already-resolved and never consult the resolver — so the override is
    /// skipped and the socket would connect to the literal in the URL, not the
    /// pinned address. A `pin_to` request whose URL host is an IP literal
    /// (IPv4 or IPv6) is therefore **rejected at send time** with
    /// [`ClientError::PinRequiresDomainHost`]. Put the desired IP directly in the
    /// URL (no pin needed), or use a domain host.
    ///
    /// **Pinning applies to the initial connection only.** Redirects are **not**
    /// followed under `pin_to`: a `3xx` is returned to the caller verbatim (as if
    /// [`no_redirect`](Self::no_redirect) were set) rather than being
    /// auto-followed to a possibly-different host that would be re-resolved via
    /// normal DNS, silently escaping the pin. If you need pinned, rebind-safe
    /// per-hop following, use [`Client::get_ssrf_safe`] instead.
    ///
    /// **Cannot be combined with [`follow_redirects`](Self::follow_redirects).**
    /// Because the pin only covers the first hop while later hops would re-resolve
    /// via DNS, chaining `pin_to` with `follow_redirects` (in either order) is
    /// rejected at send time with [`ClientError::IncompatiblePinRedirect`] rather
    /// than silently following a redirect off the pinned address. Use
    /// [`Client::get_ssrf_safe`] for pinned, per-hop-revalidated redirect
    /// following, `pin_to` alone (which returns the `3xx` unfollowed), or
    /// `follow_redirects` without `pin_to`.
    ///
    /// Implemented via a one-shot `reqwest::ClientBuilder::resolve(host, addr)`
    /// scoped to this request. Note that reqwest ignores the **port** in the
    /// resolve override and connects to the port from the request URL, so
    /// `addr.port()` is only honoured when it matches the URL's port (which it
    /// does for addresses obtained by resolving that same URL). Routes the
    /// request through the custom one-shot-client send path, which bypasses the
    /// process-wide circuit breaker.
    ///
    /// **Env proxies are bypassed.** The pinned client is built with
    /// `.no_proxy()`, so `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` are ignored
    /// and the socket connects directly to `addr`. This is required for the pin
    /// to hold: reqwest checks proxy interception before the connector where the
    /// `resolve()` override applies, so a configured proxy would otherwise
    /// receive the request and re-resolve the host — defeating the pin.
    ///
    /// [`Client::get_ssrf_safe`]: super::client::Client::get_ssrf_safe
    #[must_use]
    pub fn pin_to(self, addr: SocketAddr) -> Self {
        self.pin_to_addrs([addr])
    }

    /// Like [`pin_to`](Self::pin_to), but accepts several addresses for one
    /// host.
    ///
    /// All addresses go to one request. reqwest tries the next address only
    /// if it cannot connect. A loop over `pin_to` could send a `POST` body
    /// twice.
    ///
    /// An empty set makes `send` fail. It never drops the pin. Every other
    /// rule of `pin_to` applies.
    #[must_use]
    pub fn pin_to_addrs(mut self, addrs: impl IntoIterator<Item = SocketAddr>) -> Self {
        self.pin_addr = Some(addrs.into_iter().collect());
        self
    }

    /// Route this request through the SSRF-safe resolve→validate→pin send path
    /// documented on [`Client::get_ssrf_safe`], for any HTTP method.
    ///
    /// [`Client::get_ssrf_safe`] only builds `GET` requests, but the guarantee
    /// it describes — reject a resolved address on the built-in SSRF deny-list,
    /// pin the connection to the validated set, re-validate on every redirect
    /// hop — is implemented by [`Self::send`] purely from this flag and is not
    /// GET-specific. Any outbound call whose destination is not a value the
    /// app itself chose — a webhook subscriber's `target_url`, a user-supplied
    /// callback, an OAuth discovery endpoint — needs this on **every** verb it
    /// uses, not only reads. Chain it after [`Client::post`], [`Client::put`],
    /// etc.:
    ///
    /// ```rust,ignore
    /// client.post(target_url).ssrf_safe().json(&payload).send().await?;
    /// ```
    ///
    /// Same incompatibility with [`pin_to`](Self::pin_to) as `get_ssrf_safe`:
    /// this path performs its own per-hop resolve→validate→pin, so chaining an
    /// explicit pin is rejected at send time with
    /// [`ClientError::PinNotAllowedWithSsrfSafe`].
    ///
    /// [`Client::get_ssrf_safe`]: super::client::Client::get_ssrf_safe
    /// [`Client::post`]: super::client::Client::post
    /// [`Client::put`]: super::client::Client::put
    #[must_use]
    pub const fn ssrf_safe(mut self) -> Self {
        self.ssrf_safe = true;
        self
    }

    /// Keep circuit-breaker accounting even when this request also needs the
    /// custom send path (`ssrf_safe()`, `pin_to()`, `no_redirect()`,
    /// `follow_redirects()`).
    ///
    /// That custom path otherwise bypasses `send_recorded`'s breaker block
    /// entirely — right for its usual case, a one-off fetch of an arbitrary
    /// caller-chosen URL, where per-host breaker state is mostly noise. A
    /// caller instead making *repeated* calls to a small, durable set of
    /// hosts — outbound webhook delivery is the motivating case (#2480 code
    /// review) — still wants the breaker: without it, a down receiver never
    /// fails fast, and every queued delivery pays a full
    /// DNS-resolve-and-connect timeout instead of the open-breaker
    /// short-circuit every other outbound call gets.
    ///
    /// This flag is read from *inside* `send_recorded`, not layered on
    /// externally, which is what makes it free to get right on every other
    /// axis `send` already handles correctly: a mocked client's `self.mock.is_some()`
    /// check runs first regardless (mock behavior is unaffected); a capsule
    /// replay's `current_tape()` check happens even earlier, in `send` itself,
    /// before `send_recorded` is ever reached (an open-breaker attempt is
    /// therefore never gated on live state during replay, and — because it
    /// stays behind `send`'s own capture tee — an open-breaker attempt made
    /// *while capturing* is recorded into the capsule exactly like any other
    /// outcome, so a later replay of that exact run reproduces
    /// `CircuitBreakerOpen` instead of diverging).
    ///
    /// Breaker keying always uses this request's *resolved* URL (`self.url`
    /// — already expanded past any `[http.client.base_urls]` alias by
    /// `Client::build_request`), so an alias-targeted destination keys the
    /// same breaker bucket a literal-URL request to the same host would.
    #[must_use]
    pub(crate) const fn breaker_scoped(mut self) -> Self {
        self.breaker_scoped = true;
        self
    }

    /// Send the request, applying retries and returning a [`Response`].
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Json`] if a prior `.json()` call failed to
    /// serialise the body.  Returns [`ClientError::Request`] for transport
    /// errors that exhaust all retry attempts.  Returns [`ClientError::NoMock`]
    /// if the request is made in a test context without a matching mock entry.
    ///
    /// # Panics
    ///
    /// Contains an internal `unreachable!()` that guards against a logic error
    /// in the retry loop; it cannot be reached in practice.
    pub async fn send(self) -> Result<Response, ClientError> {
        if let Some(err) = self.pending_error {
            return Err(err);
        }

        // Replay serves outbound calls from the capsule's effect tape (#1634) and never dials
        // the peer; a call the tape cannot answer fails closed. The block below is the backstop
        // for replay work with no tape (boot, state initializers, spawned tasks). The check sits
        // here, not on the client, because a handler can build a client any way it likes.
        #[cfg(feature = "reporting")]
        if let Some(tape) = crate::capsule::effects::current_tape() {
            let method = self.method.to_string();
            // Derived as `OutboundRecorder::arm` derives the recorded half. No body cap: the
            // capsule's cap applied at record time, and a recording that hit it never replays.
            let headers = caller_headers(&self);
            let body = self
                .body
                .as_ref()
                .map_or(crate::capsule::CapsuleBody::Absent, |body| {
                    encode_body(body, usize::MAX)
                });
            return replayed_response(
                &tape,
                &crate::capsule::effects::OutboundRequest {
                    method: &method,
                    url: &self.url,
                    headers: &headers,
                    body: &body,
                },
            );
        }
        // Only capsule replay (`reporting`) sets the block.
        #[cfg(feature = "reporting")]
        if outbound_blocked_for_replay() {
            return Err(ClientError::BlockedDuringReplay(
                self.method.to_string(),
                crate::capsule::redact::hide_url_userinfo(&self.url),
            ));
        }

        // Recording wraps every send path (mock, custom, breaker-guarded), so a capsule cannot
        // miss an exchange made with `no_redirect` or a pinned address.
        let recorder = OutboundRecorder::arm(&self);
        let result = self.send_recorded().await;
        recorder.finish(&result);
        result
    }

    /// [`send`](Self::send), minus the replay gate and the capture tee.
    async fn send_recorded(mut self) -> Result<Response, ClientError> {
        // Staging fault injection (#3071). Inert outside a fault scope.
        crate::fault_injection::inject(crate::fault_injection::FaultTarget::Http)
            .await
            .map_err(|fault| ClientError::FaultInjected(fault.to_string()))?;
        // Added after the capture tee armed, so a capsule records only the caller's own headers:
        // replay compares like with like and needs no random idempotency key.
        if self.forward_request_id {
            add_current_request_id(&mut self.extra_headers);
        }
        self.ensure_idempotency_key();
        self.ensure_criticality_header();

        // A sim network serves every send path, so nothing reaches the real
        // network. Like mocks, it bypasses the process-global breaker.
        if let Some(net) = self.sim_net.clone() {
            return self.send_sim(&net).await;
        }

        // Mocks bypass the circuit breaker.
        if self.mock.is_some() {
            return self.send_inner(false).await;
        }

        if is_iroh_url(&self.url) {
            return self.send_iroh_guarded().await;
        }

        // The custom path (no_redirect / follow_redirects / pin_to / get_ssrf_safe) handles
        // redirects by hand. It bypasses the per-host breaker registry, since its calls often go
        // to one-off URLs, unless the caller opted in with `breaker_scoped()`.
        if self.needs_custom_path() {
            if self.breaker_scoped {
                return self.send_custom_breaker_guarded().await;
            }
            return self.send_custom(false).await;
        }

        let breaker = breaker_for_url(self.resilience_config.as_ref(), &self.url);

        let Ok(guard) = breaker.admit() else {
            return Err(ClientError::CircuitBreakerOpen);
        };

        let is_half_open = breaker.state() == crate::circuit_breaker::CircuitState::HalfOpen;
        let res = self.send_inner(is_half_open).await;
        settle_breaker(guard, &res);
        res
    }

    /// Send to an `iroh://` URL, with circuit-breaker accounting keyed on
    /// the peer's endpoint id.
    #[cfg_attr(
        not(feature = "iroh"),
        expect(
            clippy::unused_async,
            reason = "without the iroh feature the call fails before any I/O"
        )
    )]
    async fn send_iroh_guarded(self) -> Result<Response, ClientError> {
        if self.ssrf_safe
            || self.pin_addr.is_some()
            || matches!(self.redirect_mode, RedirectMode::Follow { .. })
        {
            return Err(ClientError::Iroh(
                "pin_to, get_ssrf_safe and follow_redirects do not apply to an iroh:// URL: \
                 it names the peer's key, not an address to resolve, and a redirect comes \
                 back unfollowed"
                    .to_owned(),
            ));
        }
        #[cfg(feature = "iroh")]
        {
            let url = reqwest::Url::parse(&self.url)
                .map_err(|error| ClientError::InvalidUrl(format!("{}: {error}", self.url)))?;
            let target =
                crate::iroh::IrohTarget::from_url(&url).map_err(ClientError::InvalidUrl)?;
            let Some(node) = self.iroh.node.clone() else {
                return Err(ClientError::Iroh(
                    "this client has no iroh endpoint: build it with Client::from_state in an \
                     app with [iroh] enabled = true, or call with_iroh"
                        .to_owned(),
                ));
            };
            if !self.iroh.any_peer && !self.iroh.named && !node.allowed_peers().contains(&target.id)
            {
                return Err(ClientError::Iroh(format!(
                    "{} is not a peer this app named: put it in [iroh] allowed_peers or \
                     [http.client.base_urls], or call Client::allow_any_iroh_peer",
                    target.id
                )));
            }
            let peer = target.id.to_string();
            let breaker =
                breaker_for_url(self.resilience_config.as_ref(), &format!("iroh://{peer}"));
            let Ok(guard) = breaker.admit() else {
                return Err(ClientError::CircuitBreakerOpen);
            };
            let is_half_open = breaker.state() == crate::circuit_breaker::CircuitState::HalfOpen;
            let res = self
                .send_attempts(
                    &url,
                    &peer,
                    is_half_open,
                    Transport::Iroh {
                        node: &node,
                        target: &target,
                    },
                )
                .await;
            settle_breaker(guard, &res);
            res
        }
        #[cfg(not(feature = "iroh"))]
        {
            Err(ClientError::Iroh(
                "an iroh:// URL needs autumn-web's `iroh` feature".to_owned(),
            ))
        }
    }

    /// One attempt to an iroh peer: the request as h3 on its connection.
    #[cfg(feature = "iroh")]
    async fn iroh_attempt(
        &self,
        node: &crate::iroh::IrohNode,
        target: &crate::iroh::IrohTarget,
        url: &reqwest::Url,
        deadline_header: Option<HeaderValue>,
    ) -> Result<Response, AttemptError> {
        use crate::iroh::SendError;

        // h3 sends the authority from the URI: the endpoint id names the peer.
        // An `iroh://` URL with no path has an empty one; h3 needs `/`.
        let path = match url.path() {
            "" => "/",
            path => path,
        };
        let query = url
            .query()
            .map_or_else(String::new, |query| format!("?{query}"));
        let uri = format!("https://{}{path}{query}", target.id);
        // A Web Bot Auth signature covers the authority that h3 sends.
        let sent = reqwest::Url::parse(&uri)
            .map_err(|error| AttemptError::Fatal(ClientError::Iroh(error.to_string())))?;
        let mut request = outbound_request(self, &sent, uri, None, deadline_header)
            .map_err(|error| AttemptError::Fatal(ClientError::Iroh(error)))?;
        // A `Host` that is not the authority makes h3 close the connection,
        // which other requests share.
        request.headers_mut().remove(reqwest::header::HOST);
        let start = crate::time::ambient_instant();
        let response =
            crate::iroh::send_request(node, target, request, self.discard_response_body, None)
                .await
                .map_err(|error| match error {
                    SendError::NotSent(message) => AttemptError::Transient(message),
                    // The peer may have run the request: only an idempotent one is sent again.
                    SendError::Sent(message) if is_idempotent_method(&self.method) => {
                        AttemptError::Transient(message)
                    }
                    SendError::Sent(message) | SendError::WrongPeer(message) => {
                        AttemptError::Fatal(ClientError::Iroh(message))
                    }
                })?;
        let (parts, body) = response.into_parts();
        log_request(
            self.method.as_str(),
            url,
            parts.status.as_u16(),
            crate::time::ambient_instant().saturating_duration_since(start),
            &self.extra_headers,
        );
        Ok(Response {
            status: parts.status,
            headers: parts.headers,
            body,
            url: Some(url.clone()),
        })
    }

    /// The custom send path (`send_custom`), with breaker accounting exactly
    /// like the plain-path breaker block above: `admit` gate,
    /// `CircuitBreakerGuard` covering the call (its `Drop` releases a
    /// half-open slot if this future is cancelled or panics before finishing),
    /// `< 500` success threshold. Only reached when `breaker_scoped()` was
    /// set — see its doc comment for why this has to live here rather than in
    /// an external wrapper around `send()`.
    async fn send_custom_breaker_guarded(self) -> Result<Response, ClientError> {
        let breaker = breaker_for_url(self.resilience_config.as_ref(), &self.url);
        let Ok(guard) = breaker.admit() else {
            return Err(ClientError::CircuitBreakerOpen);
        };
        // The throttle keeps per-host state, so on the custom path it covers only
        // `breaker_scoped` calls; unscoped calls go to arbitrary URLs and would grow it without
        // bound. The ticket is taken after the breaker admits and counts the whole call once,
        // retries included. A local reject leaves the breaker neutral.
        let ticket = match self.throttle_attempt(None) {
            Ok(ticket) => ticket,
            Err(error) => {
                drop(guard);
                return Err(error);
            }
        };
        // A half-open probe gets a single attempt, as on the plain path: retrying inside one
        // trial would spend the limited `half_open_trial_count` on one delivery (#2480).
        let is_half_open = breaker.state() == crate::circuit_breaker::CircuitState::HalfOpen;
        let res = self.send_custom(is_half_open).await;
        record_call(ticket, &res);
        match &res {
            Ok(resp) if resp.status().as_u16() < 500 => guard.success(),
            // The caller ran out of time, not the upstream (#3058): counts only past the
            // slow-call threshold.
            Err(ClientError::DeadlineExceeded) => drop(guard),
            _ => guard.failure(),
        }
        res
    }

    async fn send_inner(self, suppress_retries: bool) -> Result<Response, ClientError> {
        if let Some(ref mock) = self.mock {
            return self.mock_response(mock);
        }

        let start = crate::time::ambient_instant();
        let max_attempts = self.max_attempts(suppress_retries);
        let mut gate = self.retry_gate(url_host(&self.url).as_deref());
        if gate.deadline.is_some() || self.follows_redirects_itself() {
            return self.follow_pooled(suppress_retries, &gate).await;
        }
        let mut last_retry = None;
        let mut delay = Duration::ZERO;
        // Hosts refilled for this request: the first one already was.
        let mut refilled: std::collections::HashSet<String> =
            url_host(&self.url).into_iter().collect();

        for attempt in 0..max_attempts {
            if attempt > 0 {
                tokio::time::sleep(delay).await;
            }
            // A throttled attempt ends the call, retry or not.
            let ticket = self.begin_attempt(&gate, None)?;
            let last = attempt + 1 == max_attempts;
            let (span, sent, followed) =
                self.send_plain_attempt(&gate, attempt, &mut refilled).await;
            match sent {
                Ok(resp) => {
                    let status = resp.status();
                    let headers = resp.headers().clone();
                    let url_used = resp.url().clone();

                    // 429 and 502-504: retry while attempts, time and budget
                    // remain. The HTTP stack may have followed a redirect, so
                    // charge the host that answered.
                    if is_retryable_response(status.as_u16()) && !last {
                        gate.rekey(url_used.as_str());
                        let wait = self.retry_policy.retry_delay(
                            &*self.entropy,
                            attempt,
                            retry_hint(status.as_u16(), &headers),
                        );
                        let kind = retry_kind(status.as_u16());
                        if gate.allow(kind, wait) {
                            if let Some(ticket) = ticket {
                                ticket.record(throttle_accepts(status.as_u16()));
                            }
                            delay = wait;
                            last_retry = Some(kind);
                            continue;
                        }
                    }

                    let body = if self.discard_response_body {
                        // Dropped unread — see `discard_response_body`.
                        Ok(Bytes::new())
                    } else {
                        read_body_in_span(resp, &span, &gate).await
                    };
                    // Count the attempt only now: a body that fails to arrive
                    // is a transport error, not an accept.
                    if let Some(ticket) = ticket {
                        ticket.record(body.is_ok() && throttle_accepts(status.as_u16()));
                    }
                    let body = body?;
                    // Refund only after the body arrived.
                    gate.finish(last_retry, status.as_u16());
                    let elapsed = crate::time::ambient_instant().saturating_duration_since(start);
                    log_request(
                        self.method.as_str(),
                        &url_used,
                        status.as_u16(),
                        elapsed,
                        &self.extra_headers,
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
                // Only connect and timeout errors are transient; anything else fails at once.
                Err(e) if (e.is_connect() || e.is_timeout()) && !last => {
                    if let Some(ticket) = ticket {
                        ticket.record(false);
                    }
                    // The HTTP stack may have followed a redirect: charge the host that failed.
                    gate.rekey(followed.last().map_or(self.url.as_str(), String::as_str));
                    let wait = self.retry_policy.retry_delay(&*self.entropy, attempt, None);
                    if !gate.allow(RetryKind::Transient, wait) {
                        return Err(ClientError::Request(e.without_url()));
                    }
                    delay = wait;
                    last_retry = Some(RetryKind::Transient);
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

    /// The deadline and retry budget for one send to `host`.
    fn retry_gate(&self, host: Option<&str>) -> RetryGate {
        let mut gate = RetryGate::start(
            self.retry.budgets.clone(),
            host,
            self.retry.send_deadline_header,
        );
        gate.signer.clone_from(&self.web_bot_auth);
        gate
    }

    /// `true` when a header needs the client to follow redirects itself:
    ///
    /// - A caller's own deadline header needs a new value per attempt and
    ///   per hop.
    /// - An HTTP message signature is a credential that the pooled client's
    ///   redirects would carry to the next host; the manual follow strips it
    ///   on a cross-origin hop.
    fn follows_redirects_itself(&self) -> bool {
        self.extra_headers
            .get(DEADLINE_HEADER)
            .and_then(crate::deadline::parse_header)
            .is_some()
            || self.extra_headers.contains_key("signature")
    }

    /// The plain path under a request deadline. The pooled client does not
    /// follow a redirect then (see `pooled_redirect_policy`), so this follows
    /// it, and each hop sends the time left at that hop.
    async fn follow_pooled(
        self,
        suppress_retries: bool,
        gate: &RetryGate,
    ) -> Result<Response, ClientError> {
        // `send_one` asks the throttle (issue #3068) for each attempt of
        // each hop, as the plain path does for each attempt.
        let client = self.client.clone();
        MANUAL_REDIRECTS
            .scope(
                true,
                self.follow_loop(
                    PLAIN_MAX_REDIRECTS,
                    Arc::new(|_: &str| true),
                    HopClient::Pooled(&client),
                    suppress_retries,
                    gate,
                ),
            )
            .await
    }

    /// Add an `Idempotency-Key` header when this request can retry a
    /// non-idempotent method and the caller set no key. Every attempt sends
    /// the same key, so the server can drop a duplicate.
    pub(super) fn ensure_idempotency_key(&mut self) {
        let retries_unsafe_method = !is_idempotent_method(&self.method)
            && !self.retry_policy.retry_idempotent_only
            && self.retry_policy.max_retries > 0;
        if !retries_unsafe_method || self.extra_headers.contains_key(IDEMPOTENCY_KEY) {
            return;
        }
        let key = self.entropy.uuid_v4().to_string();
        if let Ok(value) = HeaderValue::from_str(&key) {
            self.extra_headers
                .insert(HeaderName::from_static(IDEMPOTENCY_KEY), value);
        }
    }

    /// Add the `X-Autumn-Criticality` header (issue #3068): the value set by
    /// [`Self::criticality`], else the inbound request's when it is not
    /// `default` (a missing header means `default`, so the client does not
    /// send it to every host). A header that the caller set wins.
    fn ensure_criticality_header(&mut self) {
        if self
            .extra_headers
            .contains_key(crate::admission::CRITICALITY_HEADER)
        {
            return;
        }
        let inbound = crate::admission::current_criticality()
            .filter(|c| *c != crate::admission::Criticality::Default);
        if let Some(c) = self.criticality.or(inbound) {
            self.extra_headers.insert(
                HeaderName::from_static(crate::admission::CRITICALITY_HEADER),
                HeaderValue::from_static(c.as_str()),
            );
        }
    }

    /// Start one attempt: stop at the deadline, ask the throttle, then let
    /// the gate record the attempt. The throttle is asked before
    /// [`RetryGate::check`], so a throttled attempt refills no budget.
    fn begin_attempt(
        &self,
        gate: &RetryGate,
        host: Option<&str>,
    ) -> Result<Option<ThrottleTicket>, ClientError> {
        if gate.expired() {
            return Err(ClientError::DeadlineExceeded);
        }
        let ticket = self.throttle_attempt(host)?;
        gate.check()?;
        Ok(ticket)
    }

    /// Send one plain-path attempt in its own CLIENT span (issue #3064). The
    /// trace context is injected inside the span, so the next service's
    /// parent is this attempt. Returns the span, so the caller reads the body
    /// in it, the send result and the redirect targets followed. Each host
    /// that served a redirect gets its refill, even when the send or the body
    /// fails later.
    async fn send_plain_attempt(
        &self,
        gate: &RetryGate,
        attempt: u32,
        refilled: &mut std::collections::HashSet<String>,
    ) -> (
        tracing::Span,
        Result<reqwest::Response, reqwest::Error>,
        Vec<String>,
    ) {
        let span = client_attempt_span(&self.method, &self.url, attempt);
        let req = self.plain_attempt(gate, &span);
        let (sent, followed) =
            tracing::Instrument::instrument(send_tracking_redirects(req), span.clone()).await;
        record_send_outcome(&span, &sent);
        gate.record_destinations(&followed, refilled);
        (span, sent, followed)
    }

    /// The request of one plain-path attempt: the attempt timeout under a
    /// deadline, the trace context, then the caller's headers, which may
    /// override or extend the trace headers.
    fn plain_attempt(&self, gate: &RetryGate, span: &tracing::Span) -> reqwest::RequestBuilder {
        let timeout = gate.attempt_timeout(self.retry_policy.request_timeout);
        let mut req = self.client.request(self.method.clone(), &self.url);
        if gate.deadline.is_some()
            && let Some(timeout) = timeout
        {
            req = req.timeout(timeout);
        }
        req = span.in_scope(|| inject_trace_context(req, &self.extra_headers));
        req = with_caller_headers(req, gate, timeout, &self.extra_headers, &self.url);
        if let Some(body) = &self.body {
            req = req.body(body.clone());
        }
        req
    }

    /// Ask the throttle for one attempt (issue #3068). `host` is the throttle
    /// key; `None` takes it from the URL. Returns `Ok(None)` without a
    /// throttle, and [`ClientError::ThrottledLocally`] when it rejects.
    fn throttle_attempt(&self, host: Option<&str>) -> Result<Option<ThrottleTicket>, ClientError> {
        let Some(throttle) = &self.throttle else {
            return Ok(None);
        };
        let Some(host) = host.map(str::to_owned).or_else(|| throttle_host(&self.url)) else {
            return Ok(None);
        };
        admit_throttle(throttle, host, &*self.entropy).map(Some)
    }

    /// How many attempts the retry policy allows for this request.
    pub(super) const fn max_attempts(&self, suppress_retries: bool) -> u32 {
        if suppress_retries {
            1
        } else if is_idempotent_method(&self.method) || !self.retry_policy.retry_idempotent_only {
            self.retry_policy.max_retries.saturating_add(1)
        } else {
            1
        }
    }

    /// The canned response for this request from `mock`, or
    /// [`ClientError::NoMock`].
    fn mock_response(&self, mock: &MockRegistry) -> Result<Response, ClientError> {
        let Some(mock_resp) = mock.find_match(&self.method, &self.url, self.alias.as_deref())
        else {
            // A mock registry is present but nothing matched — treat as a test
            // failure rather than falling through to the network.
            return Err(ClientError::NoMock(
                self.method.to_string(),
                self.url.clone(),
            ));
        };
        let status =
            reqwest::StatusCode::from_u16(mock_resp.status).unwrap_or(reqwest::StatusCode::OK);
        let body_bytes = mock_resp
            .body
            .as_ref()
            .map(|v| serde_json::to_vec(v).unwrap_or_default())
            .unwrap_or_default();

        tracing::info!(
            http.method = %self.method,
            http.url = %self.url,
            http.status = mock_resp.status,
            "[mock] outbound request intercepted"
        );

        Ok(Response {
            status,
            headers: HeaderMap::new(),
            body: Bytes::from(body_bytes),
            url: None,
        })
    }

    /// Send through the simulated network (issue #2967).
    async fn send_sim(self, net: &crate::sim::SimNet) -> Result<Response, ClientError> {
        let url = self.sim_url()?;
        let host = url
            .host_str()
            .ok_or_else(|| ClientError::InvalidUrl(format!("{}: no host", self.url)))?
            .to_owned();
        self.send_attempts(&url, &host, false, Transport::Sim { net, host: &host })
            .await
    }

    /// The attempt loop of the sim and iroh paths, with the attempts,
    /// jittered backoff, `Retry-After` on 429 and 503, and per-attempt
    /// timeout of the real retry loop. Each attempt goes over `transport`.
    async fn send_attempts(
        self,
        url: &reqwest::Url,
        host: &str,
        suppress_retries: bool,
        transport: Transport<'_>,
    ) -> Result<Response, ClientError> {
        use tracing::Instrument as _;

        let max_attempts = self.max_attempts(suppress_retries);
        // The sim keys retry budgets on the URL's host, as the real paths do. An
        // iroh peer's budget is keyed on its endpoint id, as its breaker is.
        let gate_key = match &transport {
            Transport::Sim { .. } => url_host(url.as_str()),
            #[cfg(feature = "iroh")]
            Transport::Iroh { .. } => Some(host.to_owned()),
        };
        let gate = self.retry_gate(gate_key.as_deref());
        let mut last_retry = None;
        let mut delay = Duration::ZERO;
        for attempt in 0..max_attempts {
            if attempt > 0 {
                tokio::time::sleep(delay).await;
            }
            let ticket = self.begin_attempt(&gate, Some(host))?;
            let last = attempt + 1 == max_attempts;
            // One CLIENT span per attempt, as on the real send paths. The host
            // router sees this span in its `traceparent`.
            let span = client_attempt_span(&self.method, url.as_str(), attempt);
            let timeout = gate.attempt_timeout(self.retry_policy.request_timeout);
            let deadline_header = gate.header(timeout, &self.extra_headers);
            let exchange = self
                .attempt_over(&transport, url, timeout, deadline_header)
                .instrument(span.clone());
            // Under a deadline, check it before each poll of the attempt, as
            // the real paths' request timeout does: `tokio::time::timeout`
            // polls the attempt first, so an answer ready at the deadline
            // would still be used.
            let exchange = async {
                match gate.deadline {
                    Some(deadline) => crate::deadline::Bounded::until(deadline, exchange)
                        .await
                        .unwrap_or_else(|crate::deadline::DeadlineExceeded| {
                            Err(AttemptError::Transient(format!(
                                "request to {host} reached the request deadline"
                            )))
                        }),
                    None => exchange.await,
                }
            };
            let outcome = match timeout {
                Some(limit) => {
                    tokio::time::timeout(limit, exchange)
                        .await
                        .unwrap_or_else(|_elapsed| {
                            Err(AttemptError::Transient(format!(
                                "request to {host} timed out after {limit:?}"
                            )))
                        })
                }
                None => exchange.await,
            };
            match &outcome {
                Ok(response) => record_attempt_status(&span, response.status.as_u16()),
                Err(AttemptError::Transient(_)) => record_attempt_error(&span, "network"),
                Err(AttemptError::Fatal(_)) => record_attempt_error(&span, "request"),
            }
            drop(span);
            // A transient failure at the caller's deadline says nothing about
            // the host: its ticket is dropped, which counts as an accept.
            let deadline_stop =
                matches!(outcome, Err(AttemptError::Transient(_))) && gate.expired();
            if let Some(ticket) = ticket
                && !deadline_stop
            {
                ticket.record(matches!(&outcome, Ok(r) if throttle_accepts(r.status.as_u16())));
            }
            let response = match outcome {
                Ok(response) => response,
                // A drop or a timeout is transient, like a real connect or
                // timeout error, so it is retried.
                Err(AttemptError::Transient(_)) if gate.expired() => {
                    return Err(ClientError::DeadlineExceeded);
                }
                Err(AttemptError::Transient(message)) if !last => {
                    let wait = self.retry_policy.retry_delay(&*self.entropy, attempt, None);
                    if !gate.allow(RetryKind::Transient, wait) {
                        return Err(transport.network_error(message));
                    }
                    delay = wait;
                    last_retry = Some(RetryKind::Transient);
                    continue;
                }
                Err(AttemptError::Transient(message)) => {
                    return Err(transport.network_error(message));
                }
                Err(AttemptError::Fatal(error)) => return Err(error),
            };
            let status = response.status.as_u16();
            if is_retryable_response(status) && !last {
                let wait = self.retry_policy.retry_delay(
                    &*self.entropy,
                    attempt,
                    retry_hint(status, &response.headers),
                );
                let kind = retry_kind(status);
                if gate.allow(kind, wait) {
                    delay = wait;
                    last_retry = Some(kind);
                    continue;
                }
            }
            gate.finish(last_retry, status);
            return Ok(response);
        }
        unreachable!("the attempt loop returns on its last attempt")
    }

    /// One attempt over `transport`.
    async fn attempt_over(
        &self,
        transport: &Transport<'_>,
        url: &reqwest::Url,
        timeout: Option<Duration>,
        deadline_header: Option<HeaderValue>,
    ) -> Result<Response, AttemptError> {
        match transport {
            Transport::Sim { net, host } => {
                self.sim_attempt(net, host, url, timeout, deadline_header)
                    .await
            }
            #[cfg(feature = "iroh")]
            // Boxed: the h3 exchange is large, and every send would carry it.
            Transport::Iroh { node, target } => {
                Box::pin(self.iroh_attempt(node, target, url, deadline_header)).await
            }
        }
    }

    /// The absolute URL a sim call goes to. A relative URL on a named client
    /// (`client.named("payments").get("/charge")`) goes to the host named by
    /// the alias, as a named http mock would match it.
    fn sim_url(&self) -> Result<reqwest::Url, ClientError> {
        match (reqwest::Url::parse(&self.url), self.alias.as_deref()) {
            (Ok(url), _) => Ok(url),
            (Err(url::ParseError::RelativeUrlWithoutBase), Some(alias)) => {
                let path = self.url.trim_start_matches('/');
                reqwest::Url::parse(&format!("http://{alias}/{path}"))
                    .map_err(|error| ClientError::InvalidUrl(format!("{}: {error}", self.url)))
            }
            (Err(error), _) => Err(ClientError::InvalidUrl(format!("{}: {error}", self.url))),
        }
    }

    /// One attempt through the simulated network: the network, then the host
    /// router or the http mocks.
    async fn sim_attempt(
        &self,
        net: &crate::sim::SimNet,
        host: &str,
        url: &reqwest::Url,
        timeout: Option<Duration>,
        deadline_header: Option<HeaderValue>,
    ) -> Result<Response, AttemptError> {
        net.transmit(host, timeout)
            .await
            .map_err(|fault| AttemptError::Transient(format!("request to {host} {fault}")))?;
        match (net.service(host), self.mock.as_ref()) {
            (Some(router), _) => serve_sim_host(router, self, url.clone(), deadline_header)
                .await
                .map_err(AttemptError::Fatal),
            (None, Some(mock)) => self.mock_response(mock).map_err(AttemptError::Fatal),
            (None, None) => Err(AttemptError::Fatal(ClientError::SimNetwork(format!(
                "no sim host named {host}"
            )))),
        }
    }

    /// `true` when any security-hardening option requires the custom send path.
    const fn needs_custom_path(&self) -> bool {
        self.ssrf_safe
            || self.pin_addr.is_some()
            || !matches!(self.redirect_mode, RedirectMode::Default)
    }

    /// Dispatch to the appropriate custom send path. Consumes `self`.
    ///
    /// `is_half_open`: `true` when this call is a circuit-breaker half-open
    /// probe (only ever passed by [`Self::send_custom_breaker_guarded`]);
    /// forces every `send_one` this dispatch reaches down to a single
    /// attempt, exactly like the plain-path breaker block's own
    /// `send_inner(is_half_open)` already does — see
    /// `send_custom_breaker_guarded`'s doc comment.
    async fn send_custom(self, is_half_open: bool) -> Result<Response, ClientError> {
        // The combination checks below run before any network I/O, so a misuse fails the same
        // way every time.
        if self.ssrf_safe && self.pin_addr.is_some() {
            return Err(ClientError::PinNotAllowedWithSsrfSafe(
                "get_ssrf_safe cannot be combined with pin_to: the SSRF-safe path \
                 performs its own per-hop resolve/validate/pin and never reads the \
                 pin_to address, so an explicit pin would be silently ignored. Use \
                 pin_to alone for a caller-chosen address, or get_ssrf_safe alone \
                 for guarded automatic per-hop pinning.",
            ));
        }

        if self.pin_addr.is_some() && matches!(self.redirect_mode, RedirectMode::Follow { .. }) {
            return Err(ClientError::IncompatiblePinRedirect(
                "pin_to cannot be combined with follow_redirects: the pin only \
                 covers the first hop and later redirect hops re-resolve via DNS, \
                 escaping the pin. Use get_ssrf_safe for pinned, per-hop-revalidated \
                 redirect following; pin_to alone (which returns the 3xx unfollowed); \
                 or follow_redirects without pin_to.",
            ));
        }

        // An empty pin set would send the request unpinned. Fail closed.
        if self.pin_addr.as_ref().is_some_and(Vec::is_empty) {
            return Err(ClientError::InvalidUrl(
                "pin_to_addrs needs at least one address".to_owned(),
            ));
        }

        // reqwest never resolves an IP-literal host, so the `resolve_to_addrs` override that
        // enforces the pin would be skipped. `get_ssrf_safe` validates the literal itself.
        if self.pin_addr.is_some() && url_host_is_ip_literal(&self.url)? {
            return Err(ClientError::PinRequiresDomainHost(
                "pin_to cannot be honored for an IP-literal URL host because the \
                 HTTP stack connects to the literal directly and skips the pinned \
                 address; put the desired IP directly in the URL, or use a domain host.",
            ));
        }

        // One gate for the whole send, across redirect hops. The request
        // deadline also makes the one-shot client timeout shorter.
        let gate = self.retry_gate(url_host(&self.url).as_deref());
        // Only the deadline here: the first-attempt refill waits for
        // `send_one`, after DNS and address checks that may stop the call.
        if gate.expired() {
            return Err(ClientError::DeadlineExceeded);
        }
        let timeout = gate
            .attempt_timeout(self.retry_policy.request_timeout)
            .unwrap_or_else(|| Duration::from_secs(30));

        if self.ssrf_safe {
            return self.send_ssrf_safe(timeout, is_half_open, &gate).await;
        }

        // End the borrow of `self` before `follow_loop` moves it.
        let follow = match &self.redirect_mode {
            RedirectMode::Follow { max, validator } => Some((*max, validator.clone())),
            RedirectMode::None | RedirectMode::Default => None,
        };
        if let Some((max, validator)) = follow {
            return self
                .follow_loop(
                    max,
                    validator,
                    HopClient::OneShot(timeout),
                    is_half_open,
                    &gate,
                )
                .await;
        }

        // Only `no_redirect` and pin-only calls reach here. A 3xx is returned unfollowed: on the
        // pin-only path, following it would re-resolve the new host via DNS and escape the pin.
        let resolve = self.pin_resolve()?;
        let client = self.pinned_clients.client(resolve, Some(timeout))?;
        send_one(
            &client,
            &self.method,
            &self.url,
            &self.extra_headers,
            self.body.as_ref(),
            &self.retry_policy,
            &*self.entropy,
            SendOptions {
                discard_response_body: self.discard_response_body,
                suppress_retries: is_half_open,
                skip_redirect_body: false,
            },
            None,
            &gate,
            None,
            None,
        )
        .await
    }

    /// Compute the `(host, addr)` resolve override for a pinned request, if any.
    fn pin_resolve(&self) -> Result<Option<(String, Vec<SocketAddr>)>, ClientError> {
        match &self.pin_addr {
            Some(addrs) => Ok(Some((host_of(&self.url)?, addrs.clone()))),
            None => Ok(None),
        }
    }

    /// Manual redirect-following loop with per-hop validation (Feature #1238).
    async fn follow_loop(
        self,
        max: usize,
        validator: RedirectValidator,
        hop_client: HopClient<'_>,
        is_half_open: bool,
        gate: &RetryGate,
    ) -> Result<Response, ClientError> {
        let original =
            url::Url::parse(&self.url).map_err(|e| ClientError::InvalidUrl(e.to_string()))?;
        let mut current = self.url.clone();
        // Threaded across hops so header stripping and method/body rewriting accumulate.
        let mut method = self.method.clone();
        let mut headers = self.extra_headers.clone();
        let mut body = self.body.clone();
        // On the pooled path the whole chain shares one retry count, as when
        // reqwest follows the redirects. It comes from the original method:
        // a `POST` that a 303 turns into a `GET` gets no retries the `POST`
        // did not have.
        let chain_retries = matches!(hop_client, HopClient::Pooled(_))
            .then(|| ChainRetries::new(self.max_attempts(is_half_open).saturating_sub(1)));
        // Hosts refilled for this chain: the first one already was.
        let mut refilled: std::collections::HashSet<String> =
            url_host(&self.url).into_iter().collect();
        for hop in 0.. {
            // Pin only applies to the first hop's original target.
            let resolve = if hop == 0 {
                match &self.pin_addr {
                    Some(addrs) => Some((host_of(&current)?, addrs.clone())),
                    None => None,
                }
            } else {
                None
            };
            // Drop credential-bearing headers on a cross-origin hop; once stripped they stay so.
            if hop > 0 {
                strip_sensitive_headers_if_cross_origin(&mut headers, &original, &current)?;
            }
            let client = match hop_client {
                HopClient::Pooled(client) => client.clone(),
                HopClient::OneShot(timeout) => {
                    self.pinned_clients.client(resolve, Some(timeout))?
                }
            };
            // Each hop uses the retry budget of its own host.
            let hop_gate;
            let hop_gate = if hop == 0 {
                gate
            } else {
                hop_gate = gate.for_hop(&current, &mut refilled);
                &hop_gate
            };
            let resp = send_one(
                &client,
                &method,
                &current,
                &headers,
                body.as_ref(),
                &self.retry_policy,
                &*self.entropy,
                SendOptions {
                    discard_response_body: self.discard_response_body,
                    suppress_retries: is_half_open,
                    skip_redirect_body: true,
                },
                None,
                hop_gate,
                chain_retries.as_ref(), // The custom path counts a whole call instead (see
                // `send_custom_breaker_guarded`).
                matches!(hop_client, HopClient::Pooled(_))
                    .then_some(self.throttle.as_ref())
                    .flatten(),
            )
            .await?;

            let next = match redirect_target(&resp, &current) {
                Ok(Some(next)) => next,
                Ok(None) => return Ok(resp),
                // reqwest returns a redirect with a bad `Location` as is.
                Err(ClientError::InvalidUrl(_)) if matches!(hop_client, HopClient::Pooled(_)) => {
                    return Ok(resp);
                }
                Err(error) => return Err(error),
            };
            if hop >= max {
                return Err(ClientError::TooManyRedirects(max));
            }
            if !validator(&next) {
                return Err(ClientError::RedirectRejected(next));
            }
            // RFC 7231/7538 method+body rewriting before the next hop.
            rewrite_after_redirect(resp.status(), &mut method, &mut body, &mut headers);
            // The pooled client stands in for reqwest's own redirect
            // handling, which sets `Referer`.
            if matches!(hop_client, HopClient::Pooled(_)) {
                set_referer(&mut headers, &next, &current);
            }
            current = next;
        }
        unreachable!("redirect loop is bounded by `max` and always returns")
    }

    /// Derive the SSRF-safe redirect plan `(follow, max)` from the builder's
    /// [`RedirectMode`], so a chained `no_redirect()` / `follow_redirects(..)`
    /// overrides the default hop cap on the SSRF-safe path:
    ///
    /// - [`RedirectMode::Default`] → `(true, SSRF_SAFE_MAX_REDIRECTS)`.
    /// - [`RedirectMode::None`] (`no_redirect()`) → `(false, 0)` — the initial
    ///   `3xx` is returned verbatim (the `max` is unused).
    /// - [`RedirectMode::Follow { max, .. }`] (`follow_redirects(max, ..)`) →
    ///   `(true, max)`. The caller's per-hop validator is pulled from
    ///   `self.redirect_mode` separately inside the send loop.
    pub(super) const fn ssrf_redirect_plan(&self) -> (bool, usize) {
        match &self.redirect_mode {
            RedirectMode::Default => (true, SSRF_SAFE_MAX_REDIRECTS),
            RedirectMode::None => (false, 0),
            RedirectMode::Follow { max, .. } => (true, *max),
        }
    }

    /// Composed SSRF-safe send path (Features #1238 + #1239). Resolves and
    /// validates every hop, pins the connection, and rejects scheme downgrades.
    ///
    /// The follow/hop-cap behaviour comes from [`ssrf_redirect_plan`](Self::ssrf_redirect_plan),
    /// so a chained `no_redirect()` / `follow_redirects(max, ..)` overrides the
    /// default cap while every per-hop safety step (resolve→validate→pin,
    /// https→http downgrade block, sensitive-header stripping, method/body
    /// rewrite) still applies.
    /// Runs the whole resolve→validate→pin→redirect operation against one
    /// deadline `timeout` from now, rather than handing every phase of every
    /// hop a fresh `timeout`-length budget.
    ///
    /// Without this, `timeout` only bounded each hop's own connect/response
    /// wait — the DNS lookup in [`resolve_and_validate`] had no timeout of
    /// its own, and every redirect hop got a full fresh `timeout` regardless
    /// of how long earlier hops already took. A subscriber-controlled
    /// destination (the motivating case: outbound webhook delivery, #2480
    /// code review) with stalled DNS or a slow multi-hop redirect chain
    /// could therefore occupy a job worker for `timeout × (hops + 1)` plus
    /// unbounded DNS wait, rather than the single `timeout` every other
    /// outbound call is bounded by.
    ///
    /// The budget shrinks across two seams per hop — the DNS lookup, then
    /// the connect/response reqwest performs — rather than being enforced by
    /// one coarse outer `tokio::time::timeout` wrapping the whole call: a
    /// coarse wrap would race the *same* duration against both this
    /// operation's start and each hop's own reqwest-level timeout, and since
    /// the outer clock always starts first it would almost always fire
    /// first, silently reclassifying an ordinary single-hop stall from
    /// `ClientError::Request` (a `reqwest::Error` callers can query with
    /// `.is_timeout()`) into `ClientError::InvalidUrl` (#2480 review, round
    /// 7). Shrinking the *reqwest* timeout instead means a connect/response
    /// stall in the common (no-redirect) case still times out inside
    /// reqwest itself and keeps that exact, already-documented error shape;
    /// only a stall in the DNS lookup — which had no error shape of its own
    /// to preserve, because it had no timeout at all before this fix —
    /// surfaces as `InvalidUrl`, consistent with the DNS-failure case
    /// immediately below reusing the same variant.
    async fn send_ssrf_safe(
        self,
        timeout: Duration,
        is_half_open: bool,
        gate: &RetryGate,
    ) -> Result<Response, ClientError> {
        let deadline = crate::time::ambient_instant() + timeout;
        let (follow, max) = self.ssrf_redirect_plan();
        let original =
            url::Url::parse(&self.url).map_err(|e| ClientError::InvalidUrl(e.to_string()))?;
        let mut current = self.url.clone();
        // Threaded across hops so header stripping and method/body rewriting accumulate.
        let mut method = self.method.clone();
        let mut headers = self.extra_headers.clone();
        let mut body = self.body.clone();
        // Hosts refilled for this chain: the first one already was.
        let mut refilled: std::collections::HashSet<String> =
            url_host(&self.url).into_iter().collect();
        for hop in 0.. {
            let remaining_for_lookup = deadline_remaining_or_timeout(deadline, &current)
                .map_err(|error| gate.classify(error))?;
            // Rejects the host if any resolved IP is blocked, then pins the full validated set so
            // reqwest cannot re-resolve but can fall back across it. The lookup gets only what is
            // left of the deadline.
            let addrs = tokio::time::timeout(remaining_for_lookup, resolve_and_validate(&current))
                .await
                .map_err(|_| gate.classify(ssrf_safe_deadline_error(&current)))??;
            let host = host_of(&current)?;
            // Checked again after the lookup: a lookup that used up the deadline ends the send.
            deadline_remaining_or_timeout(deadline, &current)
                .map_err(|error| gate.classify(error))?;
            // No client timeout: `send_one` gets `deadline` and gives every attempt a request
            // timeout of what is left of it, so slow DNS shrinks the connect/response budget.
            let client = self.pinned_clients.client(Some((host, addrs)), None)?;
            // Drop credential-bearing headers on a cross-origin hop; once stripped they stay so.
            if hop > 0 {
                strip_sensitive_headers_if_cross_origin(&mut headers, &original, &current)?;
            }
            // Each hop uses the retry budget of its own host.
            let hop_gate;
            let hop_gate = if hop == 0 {
                gate
            } else {
                hop_gate = gate.for_hop(&current, &mut refilled);
                &hop_gate
            };
            let resp = send_one(
                &client,
                &method,
                &current,
                &headers,
                body.as_ref(),
                &self.retry_policy,
                &*self.entropy,
                SendOptions {
                    discard_response_body: self.discard_response_body,
                    suppress_retries: is_half_open,
                    skip_redirect_body: false,
                },
                Some(deadline),
                hop_gate,
                None,
                None,
            )
            .await?;

            // Under `no_redirect()`, return before parsing `Location`: a malformed one from an
            // untrusted server must not turn the verbatim 3xx into an `InvalidUrl` error.
            if !follow {
                return Ok(resp);
            }
            let Some(next) = redirect_target(&resp, &current)? else {
                return Ok(resp);
            };
            if hop >= max {
                return Err(ClientError::TooManyRedirects(max));
            }
            if scheme_is_https(&current)? && !scheme_is_https(&next)? {
                return Err(ClientError::RedirectRejected(format!(
                    "https→http scheme downgrade on redirect to {next}"
                )));
            }
            // The caller's validator runs in addition to the built-in resolve/validate/pin.
            if let RedirectMode::Follow { validator, .. } = &self.redirect_mode
                && !validator(&next)
            {
                return Err(ClientError::RedirectRejected(next));
            }
            // RFC 7231/7538 method+body rewriting before the next hop.
            rewrite_after_redirect(resp.status(), &mut method, &mut body, &mut headers);
            current = next;
            // The next iteration re-resolves and re-validates `current`, so a redirect to a
            // blocked address fails there with `SsrfBlocked`.
        }
        unreachable!("redirect loop is bounded by the SSRF-safe redirect plan")
    }
}
