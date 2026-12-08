//! Per-route attribute tables and the request timeout layer.

use std::sync::Arc;
use std::time::Duration;

use crate::app::ScopedGroup;
use crate::config::AutumnConfig;
use crate::route::Route;
use crate::state::AppState;
use axum::response::IntoResponse;
use http::Request;
/// With `idempotency` off no layer is ever built, so `Identity` stands in.
#[cfg(not(feature = "idempotency"))]
use tower::layer::util::Identity as IdempotencyLayer;

use super::collisions::effective_mount_method;
use super::cors::mirror_cors_headers;
use super::idempotency_layers::timeout_retry_after_secs;
#[cfg(feature = "i18n")]
use super::locale_prefix::matches_locale_exclude_prefix;
use super::openapi_mount::join_nested_path;

/// Per-route timeout lookup table, keyed by the fully-qualified route template
/// (matching [`axum::extract::MatchedPath`]) and then by HTTP method, so an
/// override on one handler never bleeds onto sibling methods sharing the path
/// (e.g. `GET /items` vs `POST /items`). The nested layout also lets the
/// middleware resolve the deadline from a borrowed `&str` + `&Method`, avoiding
/// any allocation on exempt/disabled routes. Built once at router-assembly time
/// from each [`Route`]'s `timeout` field and shared (cheaply cloned) into the
/// global timeout middleware.
pub(super) type RouteTimeoutTable = RouteAttrTable<crate::route::RouteTimeout>;

/// A per-route attribute lookup table, keyed like [`RouteTimeoutTable`]:
/// route template (as [`axum::extract::MatchedPath`]), then HTTP method.
pub type RouteAttrTable<T> =
    std::sync::Arc<std::collections::HashMap<String, std::collections::HashMap<http::Method, T>>>;

/// Error surfaced as the cause of the `503` when an inbound request exceeds its
/// wall-clock deadline. Carried into [`crate::error::AutumnError::service_unavailable`]
/// so the response flows through the standard Problem Details / error-page stack
/// (JSON for API clients, HTML for browsers) instead of a raw tower `BoxError`.
#[derive(Debug)]
pub(super) struct RequestDeadlineExceeded {
    timeout_ms: u64,
}

impl std::fmt::Display for RequestDeadlineExceeded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the server did not produce a response within the configured {}ms deadline",
            self.timeout_ms
        )
    }
}

impl std::error::Error for RequestDeadlineExceeded {}

/// Response-extension marker stamped on the `503` produced when the inbound
/// request-timeout deadline cancels the handler future.
///
/// The session layer is applied *outer* to the timeout layer, so when the
/// deadline fires it observes the (still-shared) `Session` handle as dirty even
/// though the handler was cancelled mid-flight. Persisting that partial mutation
/// would commit half-finished state — e.g. a login that set the user id but
/// never finished — so `SessionService` checks for this marker and skips the
/// dirty save/destroy when it is present. Only the timeout handler sets it, so
/// ordinary handler-produced `503`s still persist session changes as before.
#[derive(Clone, Copy, Debug)]
pub struct RequestDeadlineCancelled;

/// Build the per-route timeout override table from the top-level routes and any
/// scoped (prefixed) groups. Group routes are keyed by their nested template so
/// the runtime lookup matches [`axum::extract::MatchedPath`].
///
/// `config` is only consulted (behind the `i18n` feature) to expand each
/// locale-prefix-eligible entry under `/{locale}{path}` too — see
/// [`expand_route_timeout_table_for_locale_prefix`].
pub(super) fn build_route_timeout_table(
    route_list: &[Route],
    scoped_groups: &[ScopedGroup],
    config: &AutumnConfig,
) -> RouteTimeoutTable {
    // `Inherit` carries no override, so it never needs a table entry.
    build_route_attr_table(route_list, scoped_groups, config, |route| {
        (!matches!(route.timeout, crate::route::RouteTimeout::Inherit)).then_some(route.timeout)
    })
}

/// Build the per-route criticality table (issue #3068). Routes with the
/// default criticality get no entry, so an app without `criticality = ...`
/// gets an empty table and no `CriticalityLayer`.
pub(super) fn build_route_criticality_table(
    route_list: &[Route],
    scoped_groups: &[ScopedGroup],
    config: &AutumnConfig,
) -> RouteAttrTable<crate::admission::Criticality> {
    build_route_attr_table(route_list, scoped_groups, config, |route| {
        (route.criticality != crate::admission::Criticality::Default).then_some(route.criticality)
    })
}

/// Build a [`RouteAttrTable`] from the values `value` returns. A route for
/// which `value` returns `None` gets no entry.
pub(super) fn build_route_attr_table<T: Copy>(
    route_list: &[Route],
    scoped_groups: &[ScopedGroup],
    #[cfg_attr(not(feature = "i18n"), allow(unused_variables))] config: &AutumnConfig,
    value: impl Fn(&Route) -> Option<T>,
) -> RouteAttrTable<T> {
    let mut table: std::collections::HashMap<String, std::collections::HashMap<http::Method, T>> =
        std::collections::HashMap::new();
    let mut insert = |path: String, method: &http::Method, timeout: T| {
        // Keyed by (path, effective method) so an override never bleeds onto sibling methods.
        // `RequestTimeoutService` looks up `req.method()`, which differs from the declared method
        // for HEAD (served by a `#[get]`) and `#[ws]` (mounted as GET).
        let by_method = table.entry(path).or_default();
        by_method.insert(effective_mount_method(method), timeout);
        // Only a real GET also serves HEAD, not the WS→GET alias.
        if *method == http::Method::GET {
            by_method.insert(http::Method::HEAD, timeout);
        }
        // A WS route also takes the HTTP/2 upgrade, which arrives as `CONNECT`.
        if method.as_str() == "WS" {
            by_method.insert(http::Method::CONNECT, timeout);
        }
    };
    for route in route_list {
        if let Some(v) = value(route) {
            insert(route.path.to_owned(), &route.method, v);
        }
    }
    for group in scoped_groups {
        for route in &group.routes {
            if let Some(v) = value(route) {
                insert(
                    join_nested_path(&group.prefix, route.path),
                    &route.method,
                    v,
                );
            }
        }
    }
    #[cfg(feature = "i18n")]
    expand_route_timeout_table_for_locale_prefix(&mut table, route_list, &config.i18n);
    std::sync::Arc::new(table)
}

/// `Router::nest("/{locale}", ...)` mounts each locale under a *literal*
/// segment (`"/en"`, `"/es"`, ...), not an axum path parameter, so axum
/// reports `MatchedPath` for a locale-prefixed request as `/{locale}{path}`
/// verbatim (see `join_nested_path_matches_axum_matched_path`, which pins the
/// same literal-concatenation behavior for scoped groups). The base timeout
/// table above is built from `route_list`'s bare, unprefixed paths, so a
/// request that actually matched through a locale nest would never find its
/// override there — this duplicates every locale-prefix-eligible entry under
/// each supported locale's segment too (Codex review). Scoped-group routes are
/// deliberately excluded: they mount after locale-prefix nesting and are never
/// locale-prefixed themselves (see `scoped_group_routes_are_not_locale_prefixed`).
#[cfg(feature = "i18n")]
pub(super) fn expand_route_timeout_table_for_locale_prefix<T: Clone>(
    table: &mut std::collections::HashMap<String, std::collections::HashMap<http::Method, T>>,
    route_list: &[Route],
    i18n: &crate::i18n::I18nConfig,
) {
    if !i18n.locale_prefix_enabled || i18n.supported_locales.is_empty() {
        return;
    }
    for route in route_list {
        if i18n
            .locale_prefix_exclude_exact
            .iter()
            .any(|p| p == route.path)
            || matches_locale_exclude_prefix(route.path, &i18n.locale_prefix_exclude)
        {
            continue;
        }
        let Some(by_method) = table.get(route.path).cloned() else {
            continue;
        };
        for locale in &i18n.supported_locales {
            let prefixed_path = if route.path == "/" {
                format!("/{locale}")
            } else {
                format!("/{locale}{}", route.path)
            };
            table
                .entry(prefixed_path)
                .or_default()
                .extend(by_method.clone());
        }
    }
}

/// Apply the built-in inbound request timeout.
///
/// A single global layer enforces `config.server.timeouts.request_timeout_ms`
/// (the `prod` profile smart-defaults this to 30s) as a per-request wall-clock
/// deadline, with per-route overrides resolved from `route_timeouts` via the
/// matched route template. On expiry the handler returns a framework-standard
/// `503 Service Unavailable` (Problem Details JSON for API clients, the error
/// page for browsers — never a raw tower `BoxError`).
///
/// Streaming responses are exempt by construction: the deadline bounds the time
/// to produce the response head, not the duration of body streaming, so SSE and
/// chunked responses are never interrupted once the head is sent. Long-poll
/// handlers, which block *before* returning the head, are bound by the deadline
/// and must opt out via `timeout = "off"`. WebSocket routes inherit the deadline
/// ([`RouteTimeout::Inherit`](crate::route::RouteTimeout), emitted by `#[ws]`),
/// so it bounds a hung pre-upgrade handshake but never the established socket —
/// that future runs on a separate task via `on_upgrade` and is unbounded by
/// design.
///
/// The layer is a no-op (zero overhead) when the global timeout is disabled and
/// no route declares an `Override`.
///
/// `mirror_cors` makes a synthesized 503 carry the CORS response headers a
/// normal response would. Set it for the main ingress stack, where this layer
/// sits *outside* `CorsLayer` (see the order in `apply_middleware`) so the 503
/// never flows back through it; leave it off for the `/mcp` envelope, whose
/// timeout is applied *inner* to its `CorsLayer` and whose 503 is therefore
/// already CORS-readable.
///
/// Kept as a router-level wrapper for the `/mcp` envelope and this module's
/// unit tests; the main ingress stack composes the layer directly (see
/// `apply_middleware`).
#[cfg(any(test, feature = "mcp"))]
pub(super) fn apply_request_timeout_middleware(
    router: axum::Router<AppState>,
    config: &AutumnConfig,
    state: &AppState,
    route_timeouts: RouteTimeoutTable,
    mirror_cors: bool,
) -> axum::Router<AppState> {
    let Some(settings) = build_request_timeout_settings(config, state, route_timeouts, mirror_cors)
    else {
        return router;
    };
    router.layer(RequestTimeoutLayer::new(settings))
}

/// Everything [`RequestTimeoutService`] needs, resolved once at
/// router-assembly time.
///
/// Held behind an `Arc` by [`RequestTimeoutLayer`] because the produced service
/// is cloned on the request path: every field is individually cheap to clone
/// (`RouteTimeoutTable` and the CORS snapshot are already `Arc`s), but one
/// refcount bump for the whole struct beats four.
pub(super) struct RequestTimeoutSettings {
    global: Option<Duration>,
    route_timeouts: RouteTimeoutTable,
    metrics: crate::middleware::MetricsCollector,
    cors: Option<std::sync::Arc<crate::config::CorsConfig>>,
    /// Read the caller's [`crate::deadline::DEADLINE_HEADER`] (issue #3058).
    accept_deadline_header: bool,
    /// The jitter source for the timeout `Retry-After` (seeded in a sim).
    entropy: Arc<dyn crate::entropy::Entropy>,
}

/// Resolve the request-timeout settings, or `None` when no global timeout is
/// configured and no route declares an override.
///
/// In that case [`apply_request_timeout_middleware`] (the `/mcp` envelope)
/// installs no layer at all, and [`apply_middleware`] contributes an
/// `option_layer` `Either` branch that forwards straight to the inner service —
/// no allocation, no `Route` box, no nesting level. Either way the documented
/// zero-overhead default holds.
///
/// Split out of [`apply_request_timeout_middleware`] so [`apply_middleware`] can
/// place the layer in the composed ingress stack (issue #2193).
pub(super) fn build_request_timeout_settings(
    config: &AutumnConfig,
    state: &AppState,
    route_timeouts: RouteTimeoutTable,
    mirror_cors: bool,
) -> Option<RequestTimeoutSettings> {
    let global = config
        .server
        .timeouts
        .request_timeout_ms
        .filter(|ms| *ms > 0)
        .map(std::time::Duration::from_millis);
    let has_override = route_timeouts
        .values()
        .flat_map(std::collections::HashMap::values)
        .any(|t| matches!(t, crate::route::RouteTimeout::Override(_)));
    // Adaptive admission must see `timeout = "off"` routes, to skip their
    // latency samples (#3068).
    let has_off_for_admission = config.server.admission.mode
        == crate::config::AdmissionMode::Adaptive
        && route_timeouts
            .values()
            .flat_map(std::collections::HashMap::values)
            .any(|t| matches!(t, crate::route::RouteTimeout::Disabled));
    if global.is_none() && !has_override && !has_off_for_admission {
        return None;
    }
    if let Some(duration) = global {
        tracing::info!(
            timeout_ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
            "Inbound request timeout enabled"
        );
    }
    // Without any origin configured, `CorsLayer` itself is absent: nothing to mirror.
    let cors = (mirror_cors && !config.cors.allowed_origins.is_empty())
        .then(|| std::sync::Arc::new(config.cors.clone()));
    Some(RequestTimeoutSettings {
        global,
        route_timeouts,
        metrics: state.metrics.clone(),
        cors,
        accept_deadline_header: config.server.timeouts.accept_deadline_header,
        entropy: state.entropy_arc(),
    })
}

/// Tower [`Layer`](tower::Layer) applying the framework's per-request deadline.
///
/// Replaces the `axum::middleware::from_fn` closure both call sites used to
/// build. `from_fn` had to `Box::pin` the async block it wrapped — one heap
/// allocation per request, sized by the whole downstream continuation the block
/// captured across its `.await` — and clone its inner service to move it in
/// there. [`RequestTimeoutFuture`] holds `tokio::time::Timeout<S::Future>`
/// (itself a named type) in place instead, so a deadline costs no allocation
/// and an exempt route costs not even a timer (issue #2214).
#[derive(Clone)]
pub struct RequestTimeoutLayer {
    settings: Arc<RequestTimeoutSettings>,
}

impl RequestTimeoutLayer {
    pub(super) fn new(settings: RequestTimeoutSettings) -> Self {
        Self {
            settings: Arc::new(settings),
        }
    }
}

impl<S> tower::Layer<S> for RequestTimeoutLayer {
    type Service = RequestTimeoutService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        RequestTimeoutService {
            inner,
            settings: Arc::clone(&self.settings),
        }
    }
}

/// Tower [`Service`](tower::Service) produced by [`RequestTimeoutLayer`].
#[derive(Clone)]
pub struct RequestTimeoutService<S> {
    inner: S,
    settings: Arc<RequestTimeoutSettings>,
}

impl<S> RequestTimeoutService<S> {
    /// The deadline that applies to `req`, or `None` when it is exempt.
    ///
    /// Uses borrowed lookups throughout so an exempt or deadline-free route
    /// allocates nothing.
    fn deadline_for<B>(&self, req: &Request<B>) -> Option<Duration> {
        // `autumn build` and ISR regeneration render a `#[static_get]` route via `oneshot` with no
        // client connection, and tag the request `RenderDeadlineExempt`.
        if req
            .extensions()
            .get::<crate::static_gen::RenderDeadlineExempt>()
            .is_some()
        {
            return None;
        }

        let route_timeout = req
            .extensions()
            .get::<axum::extract::MatchedPath>()
            .map(axum::extract::MatchedPath::as_str)
            .and_then(|p| self.settings.route_timeouts.get(p))
            .and_then(|by_method| by_method.get(req.method()))
            .copied()
            .unwrap_or(crate::route::RouteTimeout::Inherit);
        let route_deadline = match route_timeout {
            crate::route::RouteTimeout::Disabled => None,
            crate::route::RouteTimeout::Override(d) => Some(d),
            crate::route::RouteTimeout::Inherit => self.settings.global,
        }?;
        // The caller's deadline header can only make the deadline shorter.
        let caller_deadline = self
            .settings
            .accept_deadline_header
            .then(|| req.headers().get(crate::deadline::DEADLINE_HEADER))
            .flatten()
            .and_then(crate::deadline::parse_header);
        Some(caller_deadline.map_or(route_deadline, |caller| caller.min(route_deadline)))
    }

    /// `true` when the matched route has `timeout = "off"`.
    fn route_timeout_is_off<B>(&self, req: &Request<B>) -> bool {
        req.extensions()
            .get::<axum::extract::MatchedPath>()
            .and_then(|p| self.settings.route_timeouts.get(p.as_str()))
            .and_then(|by_method| by_method.get(req.method()))
            .is_some_and(|t| matches!(t, crate::route::RouteTimeout::Disabled))
    }
}

impl<S> tower::Service<Request<axum::body::Body>> for RequestTimeoutService<S>
where
    S: tower::Service<Request<axum::body::Body>, Response = axum::response::Response>,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = RequestTimeoutFuture<S::Future>;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: Request<axum::body::Body>) -> Self::Future {
        let Some(duration) = self.deadline_for(&req) else {
            if self.route_timeout_is_off(&req) {
                // Tell adaptive admission that this route's latency is not a
                // capacity signal (#3068).
                req.extensions_mut()
                    .insert(crate::admission::InboundDeadline::Off);
            }
            return RequestTimeoutFuture::Unbounded {
                inner: self.inner.call(req),
            };
        };
        // In a fault scope, take only the time left: a fault wait before this
        // layer used part of the request timeout (#3071).
        let duration =
            crate::fault_injection::time_left().map_or(duration, |left| duration.min(left));
        // Adaptive admission tells a cancel at this deadline (overload) from a
        // client that goes away (#3068).
        if let Some(at) = tokio::time::Instant::now().checked_add(duration) {
            req.extensions_mut()
                .insert(crate::admission::InboundDeadline::At(at));
        }

        // For the warn log. Cloning axum's `Arc<str>` is a refcount bump, not a copy.
        let matched_path = req
            .extensions()
            .get::<axum::extract::MatchedPath>()
            .cloned();
        let request_id = req
            .extensions()
            .get::<crate::middleware::RequestId>()
            .cloned();
        // Captured before `req` is consumed, so a timeout 503 can mirror CORS headers.
        let cors_origin = self
            .settings
            .cors
            .as_ref()
            .and_then(|_| req.headers().get(http::header::ORIGIN).cloned());

        // Start the clock and arm the deadline before the downstream `call` runs, so both measure
        // the same interval and synchronous work in `call` counts against it. The handler sees the
        // deadline through `Deadline::current()` (#3058).
        //
        // `Bounded` creates a tokio timer, so `call` must run inside a Tokio runtime, as
        // `tower::timeout::Timeout::call` must. Every driver here goes through
        // `ServiceExt::oneshot`, which calls `call` only from inside a poll.
        let start = crate::time::ambient_instant();
        // A deadline of 0 (from the caller's header) leaves no time: answer
        // with the timeout response without calling the handler at all.
        if duration.is_zero() {
            return RequestTimeoutFuture::Elapsed {
                response: Some(deadline_exceeded_response(
                    &self.settings,
                    duration,
                    matched_path
                        .as_ref()
                        .map(axum::extract::MatchedPath::as_str),
                    request_id.as_ref(),
                    cors_origin.as_ref(),
                    start,
                )),
            };
        }
        let deadline = crate::deadline::Deadline::after(duration);
        let inner = deadline.sync_scope(|| self.inner.call(req));

        RequestTimeoutFuture::Bounded {
            inner: crate::deadline::Bounded::until(deadline, inner),
            settings: Arc::clone(&self.settings),
            duration,
            matched_path,
            request_id,
            cors_origin,
            start,
        }
    }
}

pin_project_lite::pin_project! {
    /// Future returned by [`RequestTimeoutService`].
    ///
    /// `Unbounded` is the exempt path and is literally the inner service's own
    /// future; `Bounded` wraps it in [`crate::deadline::Bounded`], which is a
    /// named type, so neither variant is heap-allocated. It checks the
    /// deadline before every poll of the handler, so a handler woken at or
    /// after the deadline does not run on (issue #3058).
    ///
    /// `Elapsed` exists to make the deadline actually *cancel*.
    /// `Bounded::poll` does not drop the future it wraps when the deadline
    /// passes — it just reports `Err(DeadlineExceeded)` — so a `Bounded` variant
    /// that returned the `503` in place would keep the whole cancelled handler
    /// tree (its database connection guards, its load-shed slot, its webhook
    /// [`ReplayKeyGuard`](crate::webhook)) alive until whatever owns *this*
    /// future is itself dropped, several response layers later. The `from_fn`
    /// form dropped it at the deadline, because its `tokio::time::timeout(..)`
    /// was a `match` scrutinee temporary. Transitioning to `Elapsed` restores
    /// that: `Pin::set` drops the old variant in place, so the handler tree is
    /// released before the `503` starts travelling back out.
    #[project = RequestTimeoutFutureProj]
    pub enum RequestTimeoutFuture<F> {
        Unbounded {
            #[pin]
            inner: F,
        },
        Bounded {
            #[pin]
            inner: crate::deadline::Bounded<F>,
            settings: Arc<RequestTimeoutSettings>,
            duration: Duration,
            matched_path: Option<axum::extract::MatchedPath>,
            request_id: Option<crate::middleware::RequestId>,
            cors_origin: Option<http::HeaderValue>,
            start: std::time::Instant,
        },
        Elapsed {
            response: Option<axum::response::Response>,
        },
    }
}

impl<F, E> std::future::Future for RequestTimeoutFuture<F>
where
    F: std::future::Future<Output = Result<axum::response::Response, E>>,
{
    type Output = Result<axum::response::Response, E>;

    #[allow(
        clippy::expect_used,
        reason = "unreachable: future not polled after Ready"
    )]
    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        loop {
            let elapsed = match self.as_mut().project() {
                RequestTimeoutFutureProj::Unbounded { inner } => return inner.poll(cx),
                RequestTimeoutFutureProj::Bounded {
                    inner,
                    settings,
                    duration,
                    matched_path,
                    request_id,
                    cors_origin,
                    start,
                } => match std::task::ready!(inner.poll(cx)) {
                    Ok(response) => return std::task::Poll::Ready(response),
                    Err(crate::deadline::DeadlineExceeded) => Self::Elapsed {
                        response: Some(deadline_exceeded_response(
                            settings,
                            *duration,
                            matched_path
                                .as_ref()
                                .map(axum::extract::MatchedPath::as_str),
                            request_id.as_ref(),
                            cors_origin.as_ref(),
                            *start,
                        )),
                    },
                },
                RequestTimeoutFutureProj::Elapsed { response } => {
                    return std::task::Poll::Ready(Ok(response
                        .take()
                        .expect("RequestTimeoutFuture polled after completion")));
                }
            };
            // Drops the `Bounded` variant, and the cancelled handler future in it, before the `503`
            // leaves this layer.
            self.as_mut().set(elapsed);
        }
    }
}

/// Build the `503` a request that blew its deadline receives, recording the
/// timeout metric and emitting the structured `autumn::timeout` warn on the way.
///
/// Split out of [`RequestTimeoutFuture::poll`] so that hot method stays a
/// dispatch and nothing else.
pub(super) fn deadline_exceeded_response(
    settings: &RequestTimeoutSettings,
    duration: Duration,
    matched_path: Option<&str>,
    request_id: Option<&crate::middleware::RequestId>,
    cors_origin: Option<&http::HeaderValue>,
    start: std::time::Instant,
) -> axum::response::Response {
    let elapsed_ms = u64::try_from(
        crate::time::ambient_instant()
            .saturating_duration_since(start)
            .as_millis(),
    )
    .unwrap_or(u64::MAX);
    let route = matched_path.unwrap_or("<unmatched>");
    tracing::warn!(
        target: "autumn::timeout",
        route = route,
        elapsed_ms = elapsed_ms,
        timeout_ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
        request_id = request_id.map(ToString::to_string),
        "inbound request exceeded deadline"
    );
    settings.metrics.record_request_timeout();
    // Through `AutumnError`, so the error-page stack negotiates JSON vs HTML and adds the
    // request id.
    let mut response = crate::error::AutumnError::service_unavailable(RequestDeadlineExceeded {
        timeout_ms: u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
    })
    .into_response();
    // Tag the 503 so the outer session layer skips persisting any partial
    // session mutation the cancelled handler made before the deadline.
    response.extensions_mut().insert(RequestDeadlineCancelled);
    // Jitter spreads the retries (#3058).
    response.headers_mut().insert(
        http::header::RETRY_AFTER,
        http::HeaderValue::from(timeout_retry_after_secs(settings.entropy.as_ref())),
    );
    // In the main stack this 503 never passes back through `CorsLayer`; without mirrored headers a
    // cross-origin client sees an opaque CORS failure.
    if let Some(cors) = settings.cors.as_deref() {
        mirror_cors_headers(cors, cors_origin, &mut response);
    }
    response
}
