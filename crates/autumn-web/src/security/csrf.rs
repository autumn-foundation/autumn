//! CSRF (Cross-Site Request Forgery) protection middleware.
//!
//! Protects against CSRF attacks by requiring a token on mutating
//! HTTP methods (POST, PUT, DELETE, PATCH). The token is stored in a
//! cookie and must be echoed back via a request header or form field.
//!
//! # How it works
//!
//! 1. On every response, a CSRF cookie is set (if not already present)
//!    containing a random UUID v4 token.
//! 2. On mutating requests, the middleware checks that the token from
//!    the cookie matches the token in the `X-CSRF-Token` header (or
//!    `_csrf` form field).
//! 3. Safe methods (GET, HEAD, OPTIONS, TRACE) are exempt.
//!
//! # Body-token scanning
//!
//! When the token is carried in a urlencoded / multipart **form body** (rather
//! than the header or query string), the layer scans only a bounded **prefix**
//! of the body — at most `security.csrf.token_scan_bytes` (2 MiB by default) —
//! to locate the `_csrf` field. The remainder of the body is **streamed
//! through unbuffered** to the handler, so a large file upload is never fully
//! copied into memory by this layer (which would otherwise be a DoS-shaped
//! memory cost and would defeat the streaming upload path).
//!
//! **Token-early constraint:** the `_csrf` token must therefore appear within
//! the first `token_scan_bytes` of the body. Scaffolded forms emit the hidden
//! `_csrf` field *before* any file field, so they are always safe. Hand-written
//! forms that place large fields ahead of `_csrf` should move the token earlier
//! or raise the cap. A body whose token sits beyond the prefix is treated as a
//! missing token (403); a genuinely oversized upload is rejected downstream by
//! the real body / upload limits (the natural `413`), which is where that
//! belongs.
//!
//! # Configuration
//!
//! See [`CsrfConfig`] for available settings.
//!
//! # Examples
//!
//! ## Template integration (Maud)
//!
//! ```rust,ignore
//! use autumn_web::prelude::*;
//! use autumn_web::security::CsrfToken;
//!
//! #[get("/form")]
//! async fn form(csrf: CsrfToken) -> Markup {
//!     html! {
//!         form method="POST" action="/submit" {
//!             input type="hidden" name="_csrf" value=(csrf.token());
//!             input type="text" name="title";
//!             button { "Submit" }
//!         }
//!     }
//! }
//! ```
//!
//! ## JavaScript / htmx
//!
//! Read the CSRF token from the `autumn-csrf` cookie and send it
//! as an `X-CSRF-Token` header with every mutating request.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::extract::{FromRequestParts, OptionalFromRequestParts};
use axum::http::{Request, Response, StatusCode};
use futures::StreamExt as _;
use http::header::HeaderName;

use tower::{Layer, Service};
use uuid::Uuid;

use super::config::CsrfConfig;

/// Error body returned with a `403 Forbidden` when CSRF validation fails.
const CSRF_FORBIDDEN_MESSAGE: &str = "CSRF token missing or invalid";

/// Error body returned with a `403 Forbidden` for a `WebSocket` handshake from
/// a foreign `Origin`.
const CROSS_ORIGIN_WEBSOCKET_MESSAGE: &str = "cross-origin WebSocket handshake refused";

/// Outcome of CSRF verification for a mutating request.
enum CsrfVerdict {
    /// A matching token was found — allow the request through.
    Valid,
    /// No valid token was presented — reject with `403 Forbidden`.
    ///
    /// This also covers the case where a form-body token exists but sits beyond
    /// the scanned prefix (`max_scan_bytes`): the token is simply not observed,
    /// so the request is rejected like any other missing token. A genuinely
    /// oversized body streams through and is bounded downstream by the real
    /// body / upload limits.
    Missing,
}

/// The configured CSRF form field name, placed in request extensions by [`CsrfLayer`].
///
/// [`ChangesetForm`](crate::form::ChangesetForm) reads this so `form_tag` emits the
/// hidden input under the correct field name even when `security.csrf.form_field` has
/// been customised from its default `"_csrf"`.
#[derive(Clone, Debug)]
pub struct CsrfFormField(pub String);

/// The configured CSRF token header name, placed in request extensions by [`CsrfLayer`].
///
/// Templates can read this to emit the correct `data-header` attribute on the
/// `<meta name="csrf-token">` tag so JavaScript CSRF helpers (e.g. the admin panel
/// multipart submit handler) use the configured header name rather than defaulting
/// to `X-CSRF-Token`.
#[derive(Clone, Debug)]
pub struct CsrfTokenHeader(pub String);

/// Set by a layer outside CSRF on a request a cross-site page cannot forge,
/// to a route another layer gates itself: an x402-priced route that runs no
/// handler without a `PAYMENT-SIGNATURE` header. The request carries no
/// `Cookie` (no ambient credential to ride) or carries that header (which a
/// cross-site page cannot send without passing CORS). CSRF validation does
/// not apply to it. Crate-private, so only Autumn's own layers set it.
#[derive(Debug, Clone, Copy)]
pub struct CsrfNotApplicable;

/// A CSRF token extracted from the request.
///
/// Use this as a handler parameter to access the CSRF token for embedding
/// in HTML forms. The token is generated per-request and stored in
/// request extensions by the [`CsrfLayer`].
///
/// With CSRF off (`security.csrf.enabled = false`, the dev default), the
/// token is empty and nothing checks it, so one handler works in every
/// profile. To know whether CSRF is on, take `Option<CsrfToken>`: it is
/// `None` with CSRF off.
///
/// ## Examples
///
/// ```rust,ignore
/// use autumn_web::prelude::*;
/// use autumn_web::security::CsrfToken;
///
/// #[get("/edit")]
/// async fn edit_form(csrf: CsrfToken) -> Markup {
///     html! {
///         form method="POST" {
///             input type="hidden" name="_csrf" value=(csrf.token());
///             // ...
///         }
///     }
/// }
/// ```
#[derive(Clone, Debug)]
pub struct CsrfToken(String);

impl CsrfToken {
    /// Returns the CSRF token value for embedding in forms or headers.
    #[must_use]
    pub fn token(&self) -> &str {
        &self.0
    }

    #[cfg(test)]
    pub(crate) const fn new(token: String) -> Self {
        Self(token)
    }
}

impl std::fmt::Display for CsrfToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl<S> FromRequestParts<S> for CsrfToken
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    /// The token from [`CsrfLayer`]. With CSRF off (no layer), an empty
    /// token: nothing checks it.
    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        Ok(parts
            .extensions
            .get::<Self>()
            .cloned()
            .unwrap_or_else(|| Self(String::new())))
    }
}

impl<S> OptionalFromRequestParts<S> for CsrfToken
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Option<Self>, Self::Rejection> {
        Ok(parts.extensions.get::<Self>().cloned())
    }
}

impl<S> FromRequestParts<S> for CsrfFormField
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    /// The configured field name. With CSRF off (no layer), the default
    /// `_csrf`: nothing checks it.
    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        Ok(parts
            .extensions
            .get::<Self>()
            .cloned()
            .unwrap_or_else(|| Self(super::config::default_csrf_field())))
    }
}

impl<S> OptionalFromRequestParts<S> for CsrfFormField
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Option<Self>, Self::Rejection> {
        Ok(parts.extensions.get::<Self>().cloned())
    }
}

impl<S> FromRequestParts<S> for CsrfTokenHeader
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    /// The configured header name. With CSRF off (no layer), the default
    /// `X-CSRF-Token`: nothing checks it.
    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        Ok(parts
            .extensions
            .get::<Self>()
            .cloned()
            .unwrap_or_else(|| Self(super::config::default_csrf_header())))
    }
}

impl<S> OptionalFromRequestParts<S> for CsrfTokenHeader
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Option<Self>, Self::Rejection> {
        Ok(parts.extensions.get::<Self>().cloned())
    }
}

/// Shared CSRF configuration.
#[derive(Debug, Clone)]
struct CsrfSettings {
    cookie_name: String,
    token_header: HeaderName,
    form_field: String,
    safe_methods: Vec<http::Method>,
    exempt_paths: Vec<String>,
    signing_keys: Option<Arc<crate::security::config::ResolvedSigningKeys>>,
    max_scan_bytes: usize,
    /// Origins other than the app's own that may open a `WebSocket` with the
    /// browser's cookies (`[cors] allowed_origins`, without `*`).
    trusted_origins: Vec<String>,
}

/// Tower [`Layer`] that applies CSRF protection.
///
/// Applied automatically when `security.csrf.enabled = true` in config.
#[derive(Clone, Debug)]
pub struct CsrfLayer {
    settings: Arc<CsrfSettings>,
}

impl CsrfLayer {
    /// Create a new CSRF layer from configuration.
    #[must_use]
    pub fn from_config(config: &CsrfConfig) -> Self {
        let safe_methods = config
            .safe_methods
            .iter()
            .filter_map(|m| m.parse::<http::Method>().ok())
            .collect();

        let token_header = config
            .token_header
            .parse::<HeaderName>()
            .unwrap_or_else(|_| HeaderName::from_static("x-csrf-token"));

        Self {
            settings: Arc::new(CsrfSettings {
                cookie_name: config.cookie_name.clone(),
                token_header,
                form_field: config.form_field.clone(),
                safe_methods,
                exempt_paths: config.exempt_paths.clone(),
                signing_keys: None,
                max_scan_bytes: config.token_scan_bytes,
                trusted_origins: Vec::new(),
            }),
        }
    }

    /// Attach signing keys so CSRF tokens are HMAC-signed.
    ///
    /// When set, tokens are in `{uuid}.{hmac_hex}` format. Unsigned tokens are
    /// rejected. Previous keys (see `ResolvedSigningKeys`) allow tokens signed
    /// with an old key to remain valid during a rotation grace window.
    #[must_use]
    pub fn with_signing_keys(
        mut self,
        keys: Arc<crate::security::config::ResolvedSigningKeys>,
    ) -> Self {
        Arc::make_mut(&mut self.settings).signing_keys = Some(keys);
        self
    }

    /// Add a path prefix that is exempt from CSRF validation.
    #[must_use]
    pub fn with_exempt_path(mut self, path: impl Into<String>) -> Self {
        Arc::make_mut(&mut self.settings)
            .exempt_paths
            .push(path.into());
        self
    }

    /// Let these origins open a `WebSocket` on this app, besides its own.
    ///
    /// A `WebSocket` handshake carries no CSRF token, so the layer checks its
    /// `Origin` instead: a handshake whose `Origin` is neither this app nor
    /// one of these origins gets `403`. A handshake with no `Origin` (a client
    /// that is not a browser) is not checked. The router passes
    /// `[cors] allowed_origins` here. A `*` entry trusts nothing: to accept
    /// any origin on a socket path, list the path in `exempt_paths`.
    #[must_use]
    pub fn with_trusted_origins<I, S>(mut self, origins: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Arc::make_mut(&mut self.settings).trusted_origins = origins
            .into_iter()
            .map(Into::into)
            .map(|origin: String| origin.trim().trim_end_matches('/').to_owned())
            .filter(|origin| !origin.is_empty() && origin != "*")
            .collect();
        self
    }

    /// Override the effective body-token scan cap (`max_scan_bytes`).
    ///
    /// The primary bound stays the small `security.csrf.token_scan_bytes`
    /// prefix (2 MiB by default). The router uses this to *clamp* that prefix to
    /// `min(token_scan_bytes, upload.max_request_size_bytes)` so the CSRF scan
    /// never buffers more than the global body limit when an operator lowers
    /// that limit below the prefix cap. See the call site in `router.rs`.
    #[must_use]
    pub fn with_max_scan_bytes(mut self, max_scan_bytes: usize) -> Self {
        Arc::make_mut(&mut self.settings).max_scan_bytes = max_scan_bytes;
        self
    }
}

impl<S> Layer<S> for CsrfLayer {
    type Service = CsrfService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        CsrfService {
            inner,
            settings: Arc::clone(&self.settings),
        }
    }
}

/// Tower [`Service`] produced by [`CsrfLayer`].
#[derive(Clone, Debug)]
pub struct CsrfService<S> {
    inner: S,
    settings: Arc<CsrfSettings>,
}

use subtle::{Choice, ConstantTimeEq};

/// Constant-time string comparison to prevent timing attacks when verifying CSRF tokens.
///
/// The comparison always processes exactly `b.len()` bytes so that execution
/// time is independent of the length of the submitted token `a`.  Neither a
/// length mismatch nor a short input causes an early exit.
#[inline(never)]
fn constant_time_eq(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();

    // Constant-time length check — no early exit.
    let len_eq = a.len().ct_eq(&b.len());

    // Iterate over `a`, the trusted stored token, so the work does not depend on the length of
    // the attacker-controlled `b`. Past the end of `b`, 0xFF never matches a UTF-8 token byte.
    let mut bytes_eq = Choice::from(1u8);
    for (i, &a_byte) in a.iter().enumerate() {
        let b_byte = *b.get(i).unwrap_or(&0xFF);
        bytes_eq &= a_byte.ct_eq(&b_byte);
    }

    (len_eq & bytes_eq).into()
}

/// Extract the CSRF cookie value from the Cookie header.
fn extract_cookie_token(req_headers: &http::HeaderMap, cookie_name: &str) -> Option<String> {
    let mut found_token = None;

    for cookie_header in &req_headers.get_all(http::header::COOKIE) {
        let Ok(cookie_str) = cookie_header.to_str() else {
            continue;
        };

        for pair in cookie_str.split(';') {
            let pair = pair.trim();
            let Some((name, value)) = pair.split_once('=') else {
                continue;
            };

            if name.trim() != cookie_name {
                continue;
            }

            if found_token.is_some() {
                // A duplicate cookie of this name suggests cookie tossing: reject.
                return None;
            }

            found_token = Some(value.trim().to_owned());
        }
    }

    found_token
}

/// Whether `req` skips token verification: a safe method, a `WebSocket`
/// upgrade, a request an outer layer marked [`CsrfNotApplicable`], or an
/// exempt path.
///
/// The exempt-path term is last because it is the one that allocates: it
/// builds the normalized path. A safe method never reaches it.
fn request_is_safe(settings: &CsrfSettings, req: &Request<axum::body::Body>) -> bool {
    settings.safe_methods.contains(req.method())
        // The HTTP/2 `WebSocket` upgrade is safe, like the `GET` upgrade: a
        // browser cannot add a CSRF header to it.
        || crate::security::is_websocket_connect(req)
        || req.extensions().get::<CsrfNotApplicable>().is_some()
        // Match the normalized path so `/api/../submit` (or `%2e%2e`) cannot use an `/api/`
        // exemption to reach another route.
        || (!settings.exempt_paths.is_empty() && {
            let clean = crate::security::path::clean_path(req.uri().path());
            crate::security::path::is_exempt_path(clean.as_str(), &settings.exempt_paths)
        })
}

/// Whether `req` is a `WebSocket` handshake: an HTTP/1.1 `GET` with
/// `Upgrade: websocket`, or an HTTP/2 extended `CONNECT` (RFC 8441).
fn is_websocket_handshake(req: &Request<axum::body::Body>) -> bool {
    crate::security::is_websocket_connect(req)
        || (req.method() == http::Method::GET
            && req
                .headers()
                .get_all(http::header::UPGRADE)
                .iter()
                .filter_map(|value| value.to_str().ok())
                .flat_map(|value| value.split(','))
                .any(|token| token.trim().eq_ignore_ascii_case("websocket")))
}

/// Whether `req` is a `WebSocket` handshake that a page on another origin
/// started.
///
/// The handshake skips token verification, because a browser cannot add a
/// header to it. The browser does send `Origin` on every handshake, and the
/// session cookie with it, so the `Origin` stands in for the token: it must
/// be this app (the same host and scheme check as `_method` overrides) or a
/// trusted origin. No `Origin` means no browser, so nothing to check. An
/// exempt path, or a request an outer layer marked [`CsrfNotApplicable`], is
/// not checked either.
fn is_cross_origin_websocket(settings: &CsrfSettings, req: &Request<axum::body::Body>) -> bool {
    if !is_websocket_handshake(req) || req.extensions().get::<CsrfNotApplicable>().is_some() {
        return false;
    }
    let headers = req.headers();
    let Some(origin) = headers.get(http::header::ORIGIN) else {
        return false;
    };
    // A value that is not text (or the opaque `null`) cannot match below.
    let origin = origin.to_str().unwrap_or("null").trim();
    if !settings.exempt_paths.is_empty() {
        let clean = crate::security::path::clean_path(req.uri().path());
        if crate::security::path::is_exempt_path(clean.as_str(), &settings.exempt_paths) {
            return false;
        }
    }
    let identity = req
        .extensions()
        .get::<crate::security::trusted_proxies::ResolvedClientIdentity>();
    let same_origin = crate::middleware::method_override::origin_matches_request_with_identity(
        origin, headers, identity,
    ) || origin_matches_uri_authority(origin, req);
    let trusted = settings
        .trusted_origins
        .iter()
        .any(|trusted| trusted.eq_ignore_ascii_case(origin));
    !same_origin && !trusted
}

/// An HTTP/2 request carries its host in `:authority`, not in a `Host`
/// header. With no `Host` and no resolved host, compare the `Origin` with the
/// URI's scheme and authority.
fn origin_matches_uri_authority(origin: &str, req: &Request<axum::body::Body>) -> bool {
    let identity = req
        .extensions()
        .get::<crate::security::trusted_proxies::ResolvedClientIdentity>();
    if req.headers().contains_key(http::header::HOST)
        || identity.is_some_and(|identity| identity.host.is_some())
    {
        return false;
    }
    let Some(authority) = req.uri().authority() else {
        return false;
    };
    // A trusted proxy's `X-Forwarded-Proto` names the scheme the browser used.
    let request_scheme = identity
        .and_then(|identity| identity.scheme.as_deref())
        .or_else(|| req.uri().scheme_str());
    let mut headers = http::HeaderMap::new();
    if let Ok(host) = http::HeaderValue::from_str(authority.as_str()) {
        headers.insert(http::header::HOST, host);
    }
    if let Some(scheme) = request_scheme
        && let Ok(proto) = http::HeaderValue::from_str(scheme)
    {
        headers.insert("x-forwarded-proto", proto);
    }
    crate::middleware::method_override::origin_matches_request_with_identity(origin, &headers, None)
}

/// The `403` for a refused request, as problem details or plain text.
fn forbidden_response<ResBody: From<&'static str> + From<String> + Default>(
    req: &Request<axum::body::Body>,
    message: &'static str,
) -> Response<ResBody> {
    if wants_problem_details(req.headers()) {
        let request_id = req
            .extensions()
            .get::<crate::middleware::RequestId>()
            .map(std::string::ToString::to_string);
        let instance = Some(req.uri().path().to_owned());
        return csrf_problem_response(message, request_id, instance);
    }
    let mut response = Response::new(ResBody::from(message));
    *response.status_mut() = StatusCode::FORBIDDEN;
    response.headers_mut().insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

impl<S, ResBody> Service<Request<axum::body::Body>> for CsrfService<S>
where
    S: Service<Request<axum::body::Body>, Response = Response<ResBody>> + Clone + Send + 'static,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
    ResBody: From<&'static str> + From<String> + Default + Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: Request<axum::body::Body>) -> Self::Future {
        if is_cross_origin_websocket(&self.settings, &req) {
            let response = forbidden_response(&req, CROSS_ORIGIN_WEBSOCKET_MESSAGE);
            return Box::pin(async move { Ok(response) });
        }
        let is_safe = request_is_safe(&self.settings, &req);

        // Drop a cookie that fails HMAC verification (unsigned, or signed by a removed key) so a
        // fresh signed token is minted and set. Without signing every cookie passes.
        let cookie_token = extract_cookie_token(req.headers(), &self.settings.cookie_name)
            .filter(|tok| validate_cookie_token_hmac(tok, &self.settings));

        // Only a mutating request compares against the cookie token later, so only it keeps a copy.
        let verify_against = if is_safe { None } else { cookie_token.clone() };

        // Reuse the cookie's token, or mint one and the cookie that sets it.
        // When signing keys are active, the token is {uuid}.{hmac_hex}.
        let (token, set_cookie) = cookie_token.map_or_else(
            || {
                let raw = Uuid::new_v4().to_string();
                let token = if let Some(keys) = &self.settings.signing_keys {
                    let sig = keys.sign(raw.as_bytes());
                    format!("{raw}.{sig}")
                } else {
                    raw
                };
                let set_cookie = format!(
                    "{}={}; Path=/; SameSite=Lax; HttpOnly",
                    self.settings.cookie_name, token
                );
                (token, Some(set_cookie))
            },
            |token| (token, None),
        );

        req.extensions_mut().insert(CsrfToken(token));
        req.extensions_mut()
            .insert(CsrfFormField(self.settings.form_field.clone()));
        req.extensions_mut().insert(CsrfTokenHeader(
            self.settings.token_header.as_str().to_owned(),
        ));

        if is_safe {
            // Nothing runs before the inner call, so the future does not have to own the
            // service. Call the instance that was polled ready, in place: a clone of it copies
            // every service below this one, for a request this layer only forwards.
            let response = self.inner.call(req);
            let Some(cookie) = set_cookie else {
                return Box::pin(response);
            };
            return Box::pin(async move {
                let mut response = response.await?;
                append_set_cookie(&mut response, &cookie);
                Ok(response)
            });
        }

        // Verification reads the body before the inner call, so the future owns the service.
        let settings = Arc::clone(&self.settings);
        let mut inner = self.inner.clone();

        // Swap so the call uses the service that was polled ready.
        std::mem::swap(&mut self.inner, &mut inner);

        Box::pin(async move {
            let verdict = verify_csrf_token(&mut req, &settings, verify_against.as_deref()).await;
            if !matches!(verdict, CsrfVerdict::Valid) {
                // A token beyond the scanned prefix counts as missing. Oversized bodies
                // themselves are rejected downstream by the body and upload limits.
                return Ok(forbidden_response(&req, CSRF_FORBIDDEN_MESSAGE));
            }

            let mut response = inner.call(req).await?;

            if let Some(cookie) = set_cookie {
                append_set_cookie(&mut response, &cookie);
            }

            Ok(response)
        })
    }
}

/// Append the `Set-Cookie` that carries a newly minted token. A cookie that is
/// not a valid header value is left out.
fn append_set_cookie<B>(response: &mut Response<B>, cookie: &str) {
    if let Ok(val) = http::header::HeaderValue::from_str(cookie) {
        response.headers_mut().append(http::header::SET_COOKIE, val);
    }
}

fn wants_problem_details(headers: &http::HeaderMap) -> bool {
    !crate::middleware::error_page_filter::accept_prefers_html(headers)
}

fn csrf_problem_response<ResBody: From<String> + Default>(
    message: &str,
    request_id: Option<String>,
    instance: Option<String>,
) -> Response<ResBody> {
    let mut problem = crate::error::problem_details(
        StatusCode::FORBIDDEN,
        message.to_owned(),
        None,
        Some("https://autumn.dev/problems/csrf"),
        request_id,
        instance,
        true,
    );
    "autumn.csrf".clone_into(&mut problem.code);
    let body = crate::error::problem_details_to_json_string(&problem);

    Response::builder()
        .status(StatusCode::FORBIDDEN)
        .header(http::header::CONTENT_TYPE, "application/problem+json")
        .body(ResBody::from(body))
        .unwrap_or_default()
}

/// Validate a CSRF cookie token's HMAC when signing is active.
///
/// Returns `false` when signing keys are set but the token is unsigned or carries
/// an invalid HMAC (catches tampered or pre-rotation unsigned tokens).
fn validate_cookie_token_hmac(cookie_token: &str, settings: &CsrfSettings) -> bool {
    let Some(keys) = &settings.signing_keys else {
        return true; // signing not active — accept raw token
    };
    // Signed format: "{uuid}.{hmac_hex}"
    let Some((uuid_part, sig)) = cookie_token.split_once('.') else {
        return false; // unsigned token rejected when signing is required
    };
    keys.verify(uuid_part.as_bytes(), sig)
}

/// Verify the submitted token against `cookie_token`.
///
/// `cookie_token` is already known HMAC-valid by the time it gets here:
/// `CsrfService::call` only ever passes `Some` after `validate_cookie_token_hmac`
/// confirmed it (or signing is inactive, where that check is trivially `true`).
/// The candidate-location checks below must not re-run
/// `validate_cookie_token_hmac` on it — that would recompute the same
/// HMAC-SHA256 the caller already paid for, on every mutating request.
async fn verify_csrf_token(
    req: &mut Request<axum::body::Body>,
    settings: &CsrfSettings,
    cookie_token: Option<&str>,
) -> CsrfVerdict {
    let mut token_found = false;

    let header_token = req
        .headers()
        .get(&settings.token_header)
        .and_then(|v| v.to_str().ok());

    if let (Some(c), Some(h)) = (cookie_token, header_token)
        && !c.is_empty()
        && !h.is_empty()
        && constant_time_eq(c, h)
    {
        token_found = true;
    }

    if token_found {
        return CsrfVerdict::Valid;
    }

    let query_token = req.uri().query().and_then(|q| {
        url::form_urlencoded::parse(q.as_bytes())
            .find(|(key, _)| key == "_csrf" || key == settings.form_field.as_str())
            .map(|(_, val)| val.into_owned())
    });

    if let (Some(c), Some(q)) = (cookie_token, &query_token)
        && !c.is_empty()
        && !q.is_empty()
        && constant_time_eq(c, q)
    {
        token_found = true;
    }

    if token_found {
        return CsrfVerdict::Valid;
    }

    let content_type = req
        .headers()
        .get(http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();

    let is_urlencoded =
        crate::media_type::is_media_type(content_type, "application/x-www-form-urlencoded");
    // `multer::parse_boundary` is the parser `axum::extract::Multipart` uses, so the guard and the
    // extractor agree on the boundary, including a quoted one with `;` (`boundary="x;y"`). It
    // returns `Err` for a non-multipart type.
    let multipart_boundary = multer::parse_boundary(content_type).ok();

    if !is_urlencoded && multipart_boundary.is_none() {
        return CsrfVerdict::Missing;
    }

    // Buffer at most `max_scan_bytes` to scan; the rest streams through, so a large upload is
    // never held in memory.
    let body = std::mem::replace(req.body_mut(), axum::body::Body::empty());

    let (prefix, rebuilt) = match collect_body_prefix(body, settings.max_scan_bytes).await {
        CollectedBody::Full(bytes) => {
            let rebuilt = Body::from(bytes.clone());
            (bytes, rebuilt)
        }
        CollectedBody::Oversized { prefix, body } => (prefix, body),
        CollectedBody::Errored(err) => {
            // A body that errored mid-read (e.g. a client disconnect) cannot be rebuilt or
            // confirmed, so it counts as a missing token. The handler never runs.
            tracing::debug!(error = %err, "CSRF token scan: body read error, treating as missing token");
            return CsrfVerdict::Missing;
        }
    };

    if is_urlencoded {
        for (key, value) in url::form_urlencoded::parse(&prefix) {
            if key == settings.form_field {
                if let Some(c) = cookie_token
                    && !c.is_empty()
                    && !value.is_empty()
                    && constant_time_eq(c, value.as_ref())
                {
                    token_found = true;
                }
                break;
            }
        }
    } else if let Some(ref boundary) = multipart_boundary {
        #[allow(clippy::collapsible_if)]
        if let Some(value) =
            super::multipart_scan::scan_multipart_field(&prefix, boundary, &settings.form_field)
        {
            if let Some(c) = cookie_token
                && !c.is_empty()
                && !value.is_empty()
                && constant_time_eq(c, value)
            {
                token_found = true;
            }
        }
    }

    // Downstream extractors read the full body with identical bytes and framing.
    *req.body_mut() = rebuilt;

    if token_found {
        CsrfVerdict::Valid
    } else {
        CsrfVerdict::Missing
    }
}

/// Body buffered up to a bounded scan prefix, plus a reconstruction of the full
/// body for downstream handlers. Mirrors the `collect_body` pattern in
/// [`submit_token`](crate::security::submit_token) so both middlewares scan a
/// bounded prefix and stream the remainder identically.
enum CollectedBody {
    /// The whole body fit within the cap and is fully buffered. The same bytes
    /// serve as both the scan prefix and the rebuilt body.
    Full(Bytes),
    /// The body exceeded the cap. `prefix` is the first `limit` bytes (the scan
    /// window); `body` replays the complete, unmodified body — the buffered
    /// prefix bytes plus the over-limit chunk and the remaining stream — so the
    /// handler receives every byte with the tail streamed rather than buffered.
    Oversized { prefix: Bytes, body: Body },
    /// The body stream errored before EOF. The bytes read so far are discarded:
    /// the caller rejects the request rather than forward a truncated body.
    Errored(axum::Error),
}

/// Buffer `body` up to `limit` bytes into a scan prefix without failing when the
/// body is larger, reconstructing the full body for pass-through.
async fn collect_body_prefix(body: Body, limit: usize) -> CollectedBody {
    let mut buf = Vec::<u8>::new();
    let mut stream = body.into_data_stream();
    loop {
        match stream.next().await {
            None => break,
            Some(Err(err)) => return CollectedBody::Errored(err),
            Some(Ok(chunk)) => {
                let remaining = limit.saturating_sub(buf.len());
                if chunk.len() > remaining {
                    // Fill the prefix from the over-limit chunk, so a leading token is found even
                    // when the first chunk alone exceeds the cap (a body built by `Body::from`).
                    let mut prefix_buf = buf.clone();
                    prefix_buf.extend_from_slice(&chunk[..remaining]);
                    let prefix = Bytes::from(prefix_buf);
                    // Replay the whole body: the buffered bytes, the complete over-limit chunk
                    // (not just its scanned head), then the unbuffered rest of the stream.
                    let mut leading = Vec::with_capacity(2);
                    if !buf.is_empty() {
                        leading.push(Ok::<Bytes, axum::Error>(Bytes::from(buf)));
                    }
                    leading.push(Ok::<Bytes, axum::Error>(chunk));
                    let body = Body::from_stream(futures::stream::iter(leading).chain(stream));
                    return CollectedBody::Oversized { prefix, body };
                }
                buf.extend_from_slice(&chunk);
            }
        }
    }
    CollectedBody::Full(Bytes::from(buf))
}

#[cfg(test)]
mod websocket_origin_tests {
    use super::{CsrfConfig, CsrfLayer, CsrfNotApplicable, is_cross_origin_websocket};
    use axum::body::Body;
    use axum::http::Request;

    fn layer() -> CsrfLayer {
        CsrfLayer::from_config(&CsrfConfig {
            enabled: true,
            exempt_paths: vec!["/public-socket".to_owned()],
            ..Default::default()
        })
        .with_trusted_origins(["https://partner.example/", "*"])
    }

    fn handshake(path: &str, origin: Option<&str>) -> Request<Body> {
        let mut builder = Request::builder()
            .method("GET")
            .uri(path)
            .header("host", "app.example")
            .header("upgrade", "WebSocket");
        if let Some(origin) = origin {
            builder = builder.header("origin", origin);
        }
        builder.body(Body::empty()).unwrap()
    }

    fn refused(req: &Request<Body>) -> bool {
        is_cross_origin_websocket(&layer().settings, req)
    }

    #[test]
    fn a_foreign_or_opaque_origin_is_refused() {
        assert!(refused(&handshake(
            "/feed",
            Some("https://attacker.example")
        )));
        assert!(refused(&handshake("/feed", Some("null"))));
        // A sibling origin under the same site is still another origin.
        assert!(refused(&handshake(
            "/feed",
            Some("https://evil.app.example")
        )));
        // `*` in the trusted list trusts nothing.
        assert!(refused(&handshake("/feed", Some("https://any.example"))));
    }

    #[test]
    fn own_trusted_and_originless_handshakes_pass() {
        assert!(!refused(&handshake("/feed", Some("https://app.example"))));
        assert!(!refused(&handshake(
            "/feed",
            Some("https://PARTNER.example")
        )));
        assert!(!refused(&handshake("/feed", None)));
    }

    #[test]
    fn an_explicit_default_port_on_the_host_still_matches() {
        let req = Request::builder()
            .method("GET")
            .uri("/feed")
            .header("host", "app.example:443")
            .header("x-forwarded-proto", "https")
            .header("upgrade", "websocket")
            .header("origin", "https://app.example")
            .body(Body::empty())
            .unwrap();
        assert!(!refused(&req));
        let other_port = Request::builder()
            .method("GET")
            .uri("/feed")
            .header("host", "app.example:8443")
            .header("upgrade", "websocket")
            .header("origin", "https://app.example")
            .body(Body::empty())
            .unwrap();
        assert!(refused(&other_port));
    }

    #[test]
    fn an_exempt_path_or_a_marked_request_is_not_checked() {
        assert!(!refused(&handshake(
            "/public-socket/x",
            Some("https://attacker.example")
        )));
        let mut req = handshake("/feed", Some("https://attacker.example"));
        req.extensions_mut().insert(CsrfNotApplicable);
        assert!(!refused(&req));
    }

    #[test]
    fn an_http2_connect_handshake_is_checked_and_a_plain_get_is_not() {
        let mut connect = Request::builder()
            .method("CONNECT")
            .uri("https://app.example/feed")
            .header("origin", "https://attacker.example")
            .body(Body::empty())
            .unwrap();
        connect
            .extensions_mut()
            .insert(hyper::ext::Protocol::from_static("websocket"));
        assert!(refused(&connect));

        let mut own = Request::builder()
            .method("CONNECT")
            .uri("https://app.example/feed")
            .header("origin", "https://app.example")
            .body(Body::empty())
            .unwrap();
        own.extensions_mut()
            .insert(hyper::ext::Protocol::from_static("websocket"));
        assert!(!refused(&own), "h2 names its host in :authority, not Host");

        // Behind a TLS-terminating proxy over h2c, the URI says `http` but the
        // resolved scheme says the browser used `https`.
        let mut proxied = Request::builder()
            .method("CONNECT")
            .uri("http://app.example/feed")
            .header("origin", "https://app.example")
            .body(Body::empty())
            .unwrap();
        proxied
            .extensions_mut()
            .insert(hyper::ext::Protocol::from_static("websocket"));
        proxied
            .extensions_mut()
            .insert(crate::security::trusted_proxies::ResolvedClientIdentity {
                addr: None,
                host: None,
                scheme: Some("https".to_owned()),
            });
        assert!(!refused(&proxied));

        let plain = Request::builder()
            .method("GET")
            .uri("/feed")
            .header("host", "app.example")
            .header("origin", "https://attacker.example")
            .body(Body::empty())
            .unwrap();
        assert!(!refused(&plain), "a GET with no Upgrade is not a handshake");
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn post_with_url_encoded_token_passes() {
        let raw_token = "abc+123/xyz=456";
        let encoded_token = "abc%2B123%2Fxyz%3D456";
        let app = Router::new()
            .route("/submit", post(|| async { "created" }))
            .layer(CsrfLayer::from_config(&default_csrf_config()));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/submit")
                    .header("Cookie", format!("autumn-csrf={raw_token}"))
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .body(Body::from(format!("_csrf={encoded_token}")))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn post_with_query_param_token_passes() {
        let raw_token = "abc+123/xyz=456";
        let encoded_token = "abc%2B123%2Fxyz%3D456";
        let app = Router::new()
            .route("/submit", post(|| async { "created" }))
            .layer(CsrfLayer::from_config(&default_csrf_config()));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/submit?_csrf={encoded_token}"))
                    .header("Cookie", format!("autumn-csrf={raw_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
    }

    use super::*;
    use axum::Router;
    use axum::body::Body;
    use axum::routing::{get, post};
    use std::fmt::Write as _;
    use tower::ServiceExt;

    fn default_csrf_config() -> CsrfConfig {
        CsrfConfig {
            enabled: true,
            ..Default::default()
        }
    }

    /// An enabled CSRF config with a custom body-token scan-prefix cap, used to
    /// exercise the bounded-prefix scan boundary without allocating multi-MiB
    /// bodies.
    fn csrf_config_with_scan_bytes(n: usize) -> CsrfConfig {
        CsrfConfig {
            enabled: true,
            token_scan_bytes: n,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn safe_method_passes_without_token() {
        let app = Router::new()
            .route("/", get(|| async { "ok" }))
            .layer(CsrfLayer::from_config(&default_csrf_config()));

        let response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn safe_method_sets_csrf_cookie() {
        let app = Router::new()
            .route("/", get(|| async { "ok" }))
            .layer(CsrfLayer::from_config(&default_csrf_config()));

        let response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        let set_cookie = response
            .headers()
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap();
        assert!(set_cookie.starts_with("autumn-csrf="));
        assert!(set_cookie.contains("HttpOnly"));
    }

    #[tokio::test]
    async fn post_without_token_returns_403() {
        let app = Router::new()
            .route("/submit", post(|| async { "created" }))
            .layer(CsrfLayer::from_config(&default_csrf_config()));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/submit")
                    .header(http::header::ACCEPT, "text/html")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn forbidden_response_has_clear_error_body() {
        let app = Router::new()
            .route("/submit", post(|| async { "created" }))
            .layer(CsrfLayer::from_config(&default_csrf_config()));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/submit")
                    .header(http::header::ACCEPT, "text/html")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            response
                .headers()
                .get(http::header::CONTENT_TYPE)
                .map(|v| v.to_str().unwrap_or_default()),
            Some("text/plain; charset=utf-8")
        );
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let text = std::str::from_utf8(&body).unwrap();
        assert!(
            text.contains("CSRF"),
            "expected CSRF error message, got: {text:?}"
        );
    }

    #[tokio::test]
    async fn exempt_path_skips_csrf_validation() {
        let config = CsrfConfig {
            enabled: true,
            exempt_paths: vec!["/api/".to_string()],
            ..Default::default()
        };
        let app = Router::new()
            .route("/api/items", post(|| async { "created" }))
            .route("/form/submit", post(|| async { "created" }))
            .layer(CsrfLayer::from_config(&config));

        // Exempt API path: POST with no token should succeed.
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/items")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        // Non-exempt form path: POST with no token should still be blocked.
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/form/submit")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn exempt_path_exact_or_subtree_only() {
        let config = CsrfConfig {
            enabled: true,
            exempt_paths: vec!["/webhooks/stripe".to_string()],
            ..Default::default()
        };
        let app = Router::new()
            .route("/webhooks/stripe", post(|| async { "stripe" }))
            .route(
                "/webhooks/stripe/events",
                post(|| async { "stripe events" }),
            )
            .route("/webhooks/stripe-admin", post(|| async { "stripe admin" }))
            .layer(CsrfLayer::from_config(&config));

        // Exact match of exempt path should skip CSRF validation
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/webhooks/stripe")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        // Slash-delimited subtree of exempt path should skip CSRF validation
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/webhooks/stripe/events")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        // Unrelated path starting with same prefix should NOT skip CSRF validation
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/webhooks/stripe-admin")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn post_with_valid_token_passes() {
        let token = Uuid::new_v4().to_string();
        let app = Router::new()
            .route("/submit", post(|| async { "created" }))
            .layer(CsrfLayer::from_config(&default_csrf_config()));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/submit")
                    .header("Cookie", format!("autumn-csrf={token}"))
                    .header("X-CSRF-Token", &token)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn post_with_mismatched_token_returns_403() {
        let cookie_token = Uuid::new_v4().to_string();
        let header_token = Uuid::new_v4().to_string();
        let app = Router::new()
            .route("/submit", post(|| async { "created" }))
            .layer(CsrfLayer::from_config(&default_csrf_config()));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/submit")
                    .header("Cookie", format!("autumn-csrf={cookie_token}"))
                    .header("X-CSRF-Token", &header_token)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn csrf_token_extractor_works() {
        async fn handler(csrf: CsrfToken) -> String {
            csrf.token().to_owned()
        }

        let app = Router::new()
            .route("/", get(handler))
            .layer(CsrfLayer::from_config(&default_csrf_config()));

        let response = app
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let token_str = String::from_utf8(body.to_vec()).unwrap();
        assert!(Uuid::parse_str(&token_str).is_ok());
    }

    /// With CSRF off there is no layer. The required extractors still work:
    /// the token is empty and the names are the defaults. Nothing checks them.
    #[tokio::test]
    async fn csrf_extractors_work_when_csrf_is_off() {
        async fn handler(
            csrf: CsrfToken,
            field: CsrfFormField,
            header: CsrfTokenHeader,
            maybe: Option<CsrfToken>,
        ) -> String {
            let off = if maybe.is_none() { "off" } else { "on" };
            format!("[{}] {} {} {off}", csrf.token(), field.0, header.0)
        }

        let app = Router::new().route("/", get(handler));
        let response = app
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&body[..], b"[] _csrf X-CSRF-Token off");
    }

    /// A safe request that already carries the CSRF cookie hands that exact
    /// value to `CsrfToken` and sends no `Set-Cookie`: the cookie is reused, not
    /// re-minted (pins the move of the cookie value into the extension).
    #[tokio::test]
    async fn safe_request_with_cookie_reuses_it_without_set_cookie() {
        async fn handler(csrf: CsrfToken) -> String {
            csrf.token().to_owned()
        }

        let cookie_token = Uuid::new_v4().to_string();
        let app = Router::new()
            .route("/", get(handler))
            .layer(CsrfLayer::from_config(&default_csrf_config()));

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/")
                    .header("Cookie", format!("autumn-csrf={cookie_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().get("set-cookie").is_none());
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&body[..], cookie_token.as_bytes());
    }

    /// A mutating request still verifies against the cookie's token (its copy
    /// is kept only for that check) and, on success, sends no `Set-Cookie`.
    #[tokio::test]
    async fn mutating_request_with_cookie_verifies_and_reuses_it() {
        async fn handler(csrf: CsrfToken) -> String {
            csrf.token().to_owned()
        }

        let cookie_token = Uuid::new_v4().to_string();
        let app = Router::new()
            .route("/submit", post(handler))
            .layer(CsrfLayer::from_config(&default_csrf_config()));

        let ok = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/submit")
                    .header("Cookie", format!("autumn-csrf={cookie_token}"))
                    .header("X-CSRF-Token", cookie_token.as_str())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
        assert!(ok.headers().get("set-cookie").is_none());
        let body = axum::body::to_bytes(ok.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&body[..], cookie_token.as_bytes());

        // A different submitted token is still rejected against the cookie.
        let rejected = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/submit")
                    .header("Cookie", format!("autumn-csrf={cookie_token}"))
                    .header("X-CSRF-Token", Uuid::new_v4().to_string())
                    .header(http::header::ACCEPT, "text/html")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(rejected.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn extract_cookie_from_header() {
        let mut headers = http::HeaderMap::new();
        headers.insert(
            http::header::COOKIE,
            "autumn-csrf=abc123; other=xyz".parse().unwrap(),
        );
        assert_eq!(
            extract_cookie_token(&headers, "autumn-csrf"),
            Some("abc123".to_owned())
        );
    }

    #[test]
    fn missing_cookie_returns_none() {
        let headers = http::HeaderMap::new();
        assert_eq!(extract_cookie_token(&headers, "autumn-csrf"), None);
    }

    #[test]
    fn extract_cookie_rejects_multiple_cookies() {
        // Multiple cookies with the same name in a single header
        let mut headers = http::HeaderMap::new();
        headers.insert(
            http::header::COOKIE,
            "autumn-csrf=abc123; autumn-csrf=xyz456".parse().unwrap(),
        );
        assert_eq!(extract_cookie_token(&headers, "autumn-csrf"), None);

        // Multiple headers with the same cookie
        let mut headers2 = http::HeaderMap::new();
        headers2.append(http::header::COOKIE, "autumn-csrf=abc123".parse().unwrap());
        headers2.append(http::header::COOKIE, "autumn-csrf=xyz456".parse().unwrap());
        assert_eq!(extract_cookie_token(&headers2, "autumn-csrf"), None);
    }

    #[test]
    fn extract_cookie_ignores_malformed_cookies() {
        let mut headers = http::HeaderMap::new();
        // Missing '='
        headers.insert(http::header::COOKIE, "autumn-csrf abc123".parse().unwrap());
        assert_eq!(extract_cookie_token(&headers, "autumn-csrf"), None);

        // Multiple spaces
        headers.insert(
            http::header::COOKIE,
            "   autumn-csrf  =  abc123  ; other=xyz".parse().unwrap(),
        );
        assert_eq!(
            extract_cookie_token(&headers, "autumn-csrf"),
            Some("abc123".to_owned())
        );
    }

    #[test]
    fn test_constant_time_eq() {
        assert!(super::constant_time_eq("abc", "abc"));
        assert!(!super::constant_time_eq("abc", "ab"));
        assert!(!super::constant_time_eq("abc", "abd"));
        assert!(super::constant_time_eq("", ""));
        assert!(!super::constant_time_eq("a", "b"));
        assert!(!super::constant_time_eq("a", "A"));
    }

    #[tokio::test]
    async fn post_with_empty_cookie_but_valid_header() {
        let token = Uuid::new_v4().to_string();
        let app = Router::new()
            .route("/submit", post(|| async { "created" }))
            .layer(CsrfLayer::from_config(&default_csrf_config()));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/submit")
                    .header("Cookie", "autumn-csrf=")
                    .header("X-CSRF-Token", &token)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn post_with_valid_cookie_but_empty_header() {
        let token = Uuid::new_v4().to_string();
        let app = Router::new()
            .route("/submit", post(|| async { "created" }))
            .layer(CsrfLayer::from_config(&default_csrf_config()));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/submit")
                    .header("Cookie", format!("autumn-csrf={token}"))
                    .header("X-CSRF-Token", "")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn post_with_empty_cookie_but_valid_form_field() {
        let token = Uuid::new_v4().to_string();
        let app = Router::new()
            .route("/submit", post(|| async { "created" }))
            .layer(CsrfLayer::from_config(&default_csrf_config()));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/submit")
                    .header("Cookie", "autumn-csrf=")
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .body(Body::from(format!("_csrf={token}")))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn post_with_valid_cookie_but_empty_form_field() {
        let token = Uuid::new_v4().to_string();
        let app = Router::new()
            .route("/submit", post(|| async { "created" }))
            .layer(CsrfLayer::from_config(&default_csrf_config()));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/submit")
                    .header("Cookie", format!("autumn-csrf={token}"))
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .body(Body::from("_csrf="))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn post_with_large_urlencoded_body_token_first_streams_and_passes() {
        // The token is found in the prefix, and the handler still receives the full body.
        async fn echo_len(body: Body) -> String {
            let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
            bytes.len().to_string()
        }

        let token = Uuid::new_v4().to_string();
        let large_padding = "a".repeat(256 * 1024);
        let body_content = format!("_csrf={token}&pad={large_padding}");
        let full_len = body_content.len();

        // 4 KiB prefix cap: `_csrf=...` is well within it, the body is not.
        let app = Router::new()
            .route("/submit", post(echo_len))
            .layer(CsrfLayer::from_config(&csrf_config_with_scan_bytes(4096)));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/submit")
                    .header("Cookie", format!("autumn-csrf={token}"))
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .body(Body::from(body_content))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let echoed = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let received: usize = std::str::from_utf8(&echoed).unwrap().parse().unwrap();
        assert_eq!(
            received, full_len,
            "handler must receive the full, unmodified body (tail streamed through)"
        );
    }

    #[tokio::test]
    async fn post_with_empty_tokens_returns_403() {
        let app = Router::new()
            .route("/submit", post(|| async { "created" }))
            .layer(CsrfLayer::from_config(&CsrfConfig {
                enabled: true,
                ..Default::default()
            }));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/submit")
                    .header("Cookie", "autumn-csrf=")
                    .header("X-CSRF-Token", "")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn post_with_empty_form_tokens_returns_403() {
        let app = Router::new()
            .route("/submit", post(|| async { "created" }))
            .layer(CsrfLayer::from_config(&CsrfConfig {
                enabled: true,
                ..Default::default()
            }));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/submit")
                    .header("Cookie", "autumn-csrf=")
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .body(Body::from("_csrf="))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn from_config_filters_invalid_methods() {
        let config = CsrfConfig {
            safe_methods: vec![
                "GET".to_string(),
                "INVALID METHOD".to_string(),
                "POST".to_string(),
            ],
            ..Default::default()
        };
        let layer = CsrfLayer::from_config(&config);
        assert_eq!(layer.settings.safe_methods.len(), 2);
        assert!(layer.settings.safe_methods.contains(&http::Method::GET));
        assert!(layer.settings.safe_methods.contains(&http::Method::POST));
    }

    #[test]
    fn with_max_scan_bytes_clamps_effective_scan_cap_below_prefix() {
        // A global body limit below the scan cap bounds it: CSRF never buffers more than that.
        let token_scan_bytes = default_csrf_config().token_scan_bytes; // 2 MiB
        let max_request_size_bytes = 64 * 1024; // 64 KiB
        let effective = token_scan_bytes.min(max_request_size_bytes);

        let layer = CsrfLayer::from_config(&default_csrf_config()).with_max_scan_bytes(effective);

        assert_eq!(layer.settings.max_scan_bytes, 64 * 1024);
    }

    #[test]
    fn with_max_scan_bytes_preserves_small_prefix_in_normal_case() {
        // A large body limit does not raise the scan cap.
        let token_scan_bytes = default_csrf_config().token_scan_bytes; // 2 MiB
        let max_request_size_bytes = 32 * 1024 * 1024; // 32 MiB
        let effective = token_scan_bytes.min(max_request_size_bytes);

        let layer = CsrfLayer::from_config(&default_csrf_config()).with_max_scan_bytes(effective);

        assert_eq!(layer.settings.max_scan_bytes, token_scan_bytes);
        assert_eq!(layer.settings.max_scan_bytes, 2 * 1024 * 1024);
    }

    #[test]
    fn from_config_handles_invalid_header_name() {
        let config = CsrfConfig {
            token_header: "Invalid Header Name\n".to_string(),
            ..Default::default()
        };
        let layer = CsrfLayer::from_config(&config);
        assert_eq!(layer.settings.token_header.as_str(), "x-csrf-token");
    }

    // ── Signed CSRF tokens ────────────────────────────────────────────────

    #[tokio::test]
    async fn csrf_token_is_hmac_signed_when_keys_set() {
        use crate::security::config::{SigningSecretConfig, resolve_signing_keys};
        use std::sync::Arc;

        let keys = Arc::new(resolve_signing_keys(&SigningSecretConfig {
            secret: Some("k".repeat(32)),
            previous_secrets: vec![],
        }));
        let layer = CsrfLayer::from_config(&default_csrf_config()).with_signing_keys(keys);

        let app = Router::new()
            .route("/", get(|| async { "ok" }))
            .layer(layer);

        let resp = app
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();

        let set_cookie = resp
            .headers()
            .get("set-cookie")
            .expect("should set CSRF cookie")
            .to_str()
            .unwrap();
        let cookie_value = set_cookie
            .split('=')
            .nth(1)
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .trim();

        assert!(
            cookie_value.contains('.'),
            "signed CSRF cookie must be {{uuid}}.{{hmac}}, got: {cookie_value}"
        );
        let (_uuid_part, sig_part) = cookie_value.split_once('.').unwrap();
        assert_eq!(sig_part.len(), 64, "HMAC hex must be 64 chars");
    }

    #[tokio::test]
    async fn csrf_signed_token_validates_on_post() {
        use crate::security::config::{SigningSecretConfig, resolve_signing_keys};
        use std::sync::Arc;

        let keys = Arc::new(resolve_signing_keys(&SigningSecretConfig {
            secret: Some("k".repeat(32)),
            previous_secrets: vec![],
        }));
        let layer = CsrfLayer::from_config(&default_csrf_config()).with_signing_keys(keys);

        let app = Router::new()
            .route("/", post(|| async { "created" }))
            .layer(layer);

        let config = SigningSecretConfig {
            secret: Some("k".repeat(32)),
            previous_secrets: vec![],
        };
        let signing_keys = resolve_signing_keys(&config);
        let uuid = uuid::Uuid::new_v4().to_string();
        let sig = signing_keys.sign(uuid.as_bytes());
        let signed_token = format!("{uuid}.{sig}");

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/")
                    .header("Cookie", format!("autumn-csrf={signed_token}"))
                    .header("X-CSRF-Token", &signed_token)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn csrf_unsigned_token_rejected_when_signing_active() {
        use crate::security::config::{SigningSecretConfig, resolve_signing_keys};
        use std::sync::Arc;

        let keys = Arc::new(resolve_signing_keys(&SigningSecretConfig {
            secret: Some("k".repeat(32)),
            previous_secrets: vec![],
        }));
        let layer = CsrfLayer::from_config(&default_csrf_config()).with_signing_keys(keys);

        let app = Router::new()
            .route("/", post(|| async { "created" }))
            .layer(layer);

        // Raw UUID without HMAC — should be rejected when signing is active
        let raw_token = uuid::Uuid::new_v4().to_string();
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/")
                    .header("Cookie", format!("autumn-csrf={raw_token}"))
                    .header("X-CSRF-Token", &raw_token)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "unsigned CSRF token must be rejected when signing is active"
        );
    }

    #[tokio::test]
    async fn csrf_previous_key_signed_token_accepted() {
        use crate::security::config::{
            ResolvedSigningKeys, SigningSecretConfig, resolve_signing_keys,
        };
        use std::sync::Arc;

        let old_secret = "old-key".repeat(5); // 35 bytes
        let old_keys = resolve_signing_keys(&SigningSecretConfig {
            secret: Some(old_secret.clone()),
            previous_secrets: vec![],
        });

        let uuid = uuid::Uuid::new_v4().to_string();
        let old_sig = old_keys.sign(uuid.as_bytes());
        let old_signed_token = format!("{uuid}.{old_sig}");

        let new_keys = Arc::new(ResolvedSigningKeys::new(
            "new-key".repeat(5).into_bytes(),
            vec![old_secret.into_bytes()],
        ));
        let layer = CsrfLayer::from_config(&default_csrf_config()).with_signing_keys(new_keys);

        let app = Router::new()
            .route("/", post(|| async { "created" }))
            .layer(layer);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/")
                    .header("Cookie", format!("autumn-csrf={old_signed_token}"))
                    .header("X-CSRF-Token", &old_signed_token)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "previous-key-signed CSRF token must pass during grace window"
        );
    }

    fn multipart_body(boundary: &str, fields: &[(&str, &str)]) -> String {
        let mut body = String::new();
        for (name, value) in fields {
            let _ = write!(
                body,
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            );
        }
        let _ = write!(body, "--{boundary}--\r\n");
        body
    }

    #[tokio::test]
    async fn post_multipart_with_csrf_field_passes() {
        let token = "test-csrf-token-uuid-1234";
        let boundary = "----WebKitFormBoundaryABC123";
        let body = multipart_body(boundary, &[("_csrf", token), ("name", "alice")]);
        let app = Router::new()
            .route("/upload", post(|| async { "ok" }))
            .layer(CsrfLayer::from_config(&default_csrf_config()));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/upload")
                    .header("Cookie", format!("autumn-csrf={token}"))
                    .header(
                        "Content-Type",
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn post_multipart_csrf_field_after_other_field_passes() {
        // Skipping a non-matching part must not advance past the next part's headers.
        let token = "test-csrf-token-uuid-after";
        let boundary = "----WebKitFormBoundaryORDER";
        let body = multipart_body(boundary, &[("name", "alice"), ("_csrf", token)]);
        let app = Router::new()
            .route("/upload", post(|| async { "ok" }))
            .layer(CsrfLayer::from_config(&default_csrf_config()));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/upload")
                    .header("Cookie", format!("autumn-csrf={token}"))
                    .header(
                        "Content-Type",
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn post_multipart_csrf_field_first_with_file_passes() {
        let token = "test-csrf-token-uuid-5678";
        let boundary = "----WebKitFormBoundaryDEF456";
        // _csrf first, then binary file field
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"_csrf\"\r\n\r\n{token}\r\n"
        );
        let _ = write!(
            body,
            "--{boundary}\r\nContent-Disposition: form-data; name=\"avatar\"; filename=\"photo.jpg\"\r\nContent-Type: image/jpeg\r\n\r\nFAKEJPEGDATA\r\n"
        );
        let _ = write!(body, "--{boundary}--\r\n");

        let app = Router::new()
            .route("/upload", post(|| async { "ok" }))
            .layer(CsrfLayer::from_config(&default_csrf_config()));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/upload")
                    .header("Cookie", format!("autumn-csrf={token}"))
                    .header(
                        "Content-Type",
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn post_multipart_without_csrf_field_rejected() {
        let boundary = "----WebKitFormBoundaryGHI789";
        let body = multipart_body(boundary, &[("file", "fakebytes")]);
        let app = Router::new()
            .route("/upload", post(|| async { "ok" }))
            .layer(CsrfLayer::from_config(&default_csrf_config()));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/upload")
                    .header("Cookie", "autumn-csrf=sometoken")
                    .header(http::header::ACCEPT, "text/html")
                    .header(
                        "Content-Type",
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn post_multipart_with_wrong_csrf_token_rejected() {
        let boundary = "----WebKitFormBoundaryJKL012";
        let body = multipart_body(boundary, &[("_csrf", "wrong-token")]);
        let app = Router::new()
            .route("/upload", post(|| async { "ok" }))
            .layer(CsrfLayer::from_config(&default_csrf_config()));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/upload")
                    .header("Cookie", "autumn-csrf=correct-token")
                    .header(http::header::ACCEPT, "text/html")
                    .header(
                        "Content-Type",
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    /// Build a multipart body larger than the legacy 2 MiB scan cap: a valid
    /// `_csrf` field positioned first, followed by a padded binary file field.
    fn large_multipart_body(boundary: &str, token: &str, pad_bytes: usize) -> Vec<u8> {
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"_csrf\"\r\n\r\n{token}\r\n"
        )
        .into_bytes();
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"avatar\"; \
                 filename=\"photo.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend(std::iter::repeat_n(b'A', pad_bytes));
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        body
    }

    /// Build a multipart body with a large filler field placed BEFORE `_csrf`,
    /// so the token sits `lead_bytes`+ into the body (used to push it past a
    /// scan prefix). Returns `(body, full_len)`.
    fn multipart_token_after_filler(boundary: &str, token: &str, lead_bytes: usize) -> Vec<u8> {
        let mut body =
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"filler\"\r\n\r\n")
                .into_bytes();
        body.extend(std::iter::repeat_n(b'x', lead_bytes));
        body.extend_from_slice(
            format!(
                "\r\n--{boundary}\r\nContent-Disposition: form-data; \
                 name=\"_csrf\"\r\n\r\n{token}\r\n--{boundary}--\r\n"
            )
            .as_bytes(),
        );
        body
    }

    /// Stream-through regression (issue #1866 redesign). A multipart body far
    /// larger than the scan prefix, with `_csrf` as the FIRST field, must:
    ///   1. PASS CSRF — the token is located within the bounded prefix; and
    ///   2. deliver the FULL, unmodified body to the handler — proving the
    ///      remainder streamed through and the reconstruction is lossless.
    /// The scan itself stops at the cap by construction: the 4 KiB prefix cap is
    /// far smaller than the body, yet the request still passes and streams, so
    /// the layer cannot have buffered the whole body to find the token.
    #[tokio::test]
    async fn post_large_multipart_token_first_streams_full_body_and_passes() {
        async fn echo_len(body: Body) -> String {
            let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
            bytes.len().to_string()
        }

        let token = "test-csrf-token-uuid-stream";
        let boundary = "----WebKitFormBoundarySTREAM";
        // _csrf first, then a ~256 KiB file field — body far exceeds the cap.
        let body = large_multipart_body(boundary, token, 256 * 1024);
        let full_len = body.len();
        assert!(full_len > 4096);

        // 4 KiB prefix cap: the leading `_csrf` field is well within it.
        let app = Router::new()
            .route("/upload", post(echo_len))
            .layer(CsrfLayer::from_config(&csrf_config_with_scan_bytes(4096)));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/upload")
                    .header("Cookie", format!("autumn-csrf={token}"))
                    .header(http::header::ACCEPT, "text/html")
                    .header(
                        "Content-Type",
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let echoed = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let received: usize = std::str::from_utf8(&echoed).unwrap().parse().unwrap();
        assert_eq!(
            received, full_len,
            "handler must receive the full, unmodified body (tail streamed through)"
        );
    }

    /// Token-early constraint. When `_csrf` sits AFTER more than `max_scan_bytes`
    /// of preceding data, it is not observed in the prefix and the request is
    /// rejected as a missing token (403) — NOT a 413. A genuinely oversized body
    /// is left to the downstream body / upload limits.
    #[tokio::test]
    async fn post_multipart_token_beyond_scan_prefix_returns_403() {
        let token = "test-csrf-token-uuid-beyond";
        let boundary = "----WebKitFormBoundaryBEYOND";
        // Default 2 MiB cap; place `_csrf` after > 2 MiB of filler.
        let body = multipart_token_after_filler(boundary, token, 2 * 1024 * 1024 + 1024);
        assert!(body.len() > 2 * 1024 * 1024);

        let app = Router::new()
            .route("/upload", post(|| async { "ok" }))
            .layer(CsrfLayer::from_config(&default_csrf_config()));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/upload")
                    .header("Cookie", format!("autumn-csrf={token}"))
                    .header(http::header::ACCEPT, "text/html")
                    .header(
                        "Content-Type",
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    /// Configurable cap moves the scan boundary. The SAME body — with `_csrf`
    /// ~8 KiB into it — is rejected under a 4 KiB cap (token beyond the prefix)
    /// but accepted under a 64 KiB cap (token within the prefix).
    #[tokio::test]
    async fn configurable_scan_cap_moves_token_boundary() {
        let token = "test-csrf-token-uuid-cap";
        let boundary = "----WebKitFormBoundaryCAP";
        let body = multipart_token_after_filler(boundary, token, 8 * 1024);

        let make_request = || {
            Request::builder()
                .method("POST")
                .uri("/upload")
                .header("Cookie", format!("autumn-csrf={token}"))
                .header(http::header::ACCEPT, "text/html")
                .header(
                    "Content-Type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body.clone()))
                .unwrap()
        };

        // Small 4 KiB cap: `_csrf` sits beyond the prefix → not found → 403.
        let small = Router::new()
            .route("/upload", post(|| async { "ok" }))
            .layer(CsrfLayer::from_config(&csrf_config_with_scan_bytes(
                4 * 1024,
            )));
        let resp = small.oneshot(make_request()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // Larger 64 KiB cap: the same `_csrf` now falls within the prefix → 200.
        let large = Router::new()
            .route("/upload", post(|| async { "ok" }))
            .layer(CsrfLayer::from_config(&csrf_config_with_scan_bytes(
                64 * 1024,
            )));
        let resp = large.oneshot(make_request()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    // ── Case-insensitive Content-Type matching (RFC 9110 8.3.1) ───────────────

    #[tokio::test]
    async fn post_mixed_case_multipart_content_type_with_valid_token_passes() {
        // The media type and parameter name match case-insensitively (RFC 9110 8.3.1), as the
        // Multipart extractor does. The mixed-case boundary value also appears verbatim in the
        // body, so its case is preserved (RFC 2046).
        let token = "test-csrf-token-uuid-mixedmp";
        let boundary = "BoUnDaRy-XyZ-123";
        let body = multipart_body(boundary, &[("_csrf", token), ("name", "alice")]);
        let app = Router::new()
            .route("/upload", post(|| async { "ok" }))
            .layer(CsrfLayer::from_config(&default_csrf_config()));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/upload")
                    .header("Cookie", format!("autumn-csrf={token}"))
                    .header(http::header::ACCEPT, "text/html")
                    .header(
                        "Content-Type",
                        format!("Multipart/Form-Data; Boundary={boundary}"),
                    )
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn post_mixed_case_urlencoded_content_type_with_valid_token_passes() {
        // Media types are case-insensitive (RFC 9110 8.3.1), so a mixed-case urlencoded type is
        // still scanned.
        let token = "test-csrf-token-uuid-mixeduenc";
        let app = Router::new()
            .route("/submit", post(|| async { "created" }))
            .layer(CsrfLayer::from_config(&default_csrf_config()));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/submit")
                    .header("Cookie", format!("autumn-csrf={token}"))
                    .header(http::header::ACCEPT, "text/html")
                    .header("Content-Type", "Application/x-www-form-urlencoded")
                    .body(Body::from(format!("_csrf={token}")))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn post_multipart_quoted_boundary_with_semicolon_passes() {
        // A quoted boundary may contain `;`: the extractor reads `boundary="x;y"` as `x;y`, and so
        // must the guard.
        let token = "test-csrf-token-uuid-quotedsemi";
        let boundary = "x;y";
        let body = multipart_body(boundary, &[("_csrf", token), ("name", "alice")]);
        let app = Router::new()
            .route("/upload", post(|| async { "ok" }))
            .layer(CsrfLayer::from_config(&default_csrf_config()));

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/upload")
                    .header("Cookie", format!("autumn-csrf={token}"))
                    .header(http::header::ACCEPT, "text/html")
                    .header(
                        "Content-Type",
                        format!("multipart/form-data; boundary=\"{boundary}\""),
                    )
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
    }

    // ── Requests the layer only forwards ────────────────────────────────────

    use std::sync::atomic::{AtomicUsize, Ordering};

    /// What a [`Probe`] saw, shared by all of its clones.
    #[derive(Default)]
    struct ProbeLog {
        clones: AtomicUsize,
        calls: AtomicUsize,
        unready_calls: AtomicUsize,
    }

    impl ProbeLog {
        fn clones(&self) -> usize {
            self.clones.load(Ordering::SeqCst)
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        fn unready_calls(&self) -> usize {
            self.unready_calls.load(Ordering::SeqCst)
        }
    }

    /// An inner service that counts its clones and its calls, and the calls
    /// made on an instance `poll_ready` did not ready. A clone is not ready.
    ///
    /// The response echoes the request: the token extension in
    /// `x-seen-token`, the method in `x-seen-method`, and the request body.
    /// It carries a `Set-Cookie` of its own.
    struct Probe {
        log: Arc<ProbeLog>,
        ready: bool,
        fail: bool,
    }

    impl Clone for Probe {
        fn clone(&self) -> Self {
            self.log.clones.fetch_add(1, Ordering::SeqCst);
            Self {
                log: Arc::clone(&self.log),
                ready: false,
                fail: self.fail,
            }
        }
    }

    impl Service<Request<Body>> for Probe {
        type Response = Response<Body>;
        type Error = &'static str;
        type Future = std::future::Ready<Result<Self::Response, Self::Error>>;

        fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            self.ready = true;
            Poll::Ready(Ok(()))
        }

        fn call(&mut self, req: Request<Body>) -> Self::Future {
            self.log.calls.fetch_add(1, Ordering::SeqCst);
            if !std::mem::take(&mut self.ready) {
                self.log.unready_calls.fetch_add(1, Ordering::SeqCst);
            }
            if self.fail {
                return std::future::ready(Err("inner failed"));
            }

            let token = req
                .extensions()
                .get::<CsrfToken>()
                .map(|t| t.token().to_owned())
                .unwrap_or_default();
            let has_field = req.extensions().get::<CsrfFormField>().is_some();
            let has_header = req.extensions().get::<CsrfTokenHeader>().is_some();
            let method = req.method().as_str().to_owned();

            let response = Response::builder()
                .header("x-seen-token", token)
                .header("x-seen-method", method)
                .header("x-seen-extensions", format!("{has_field},{has_header}"))
                .header(http::header::SET_COOKIE, "inner=1")
                .body(req.into_body())
                .unwrap();
            std::future::ready(Ok(response))
        }
    }

    /// The CSRF service over a [`Probe`], and the probe's log.
    fn probed(config: &CsrfConfig, fail: bool) -> (CsrfService<Probe>, Arc<ProbeLog>) {
        let log = Arc::new(ProbeLog::default());
        let probe = Probe {
            log: Arc::clone(&log),
            ready: false,
            fail,
        };
        (CsrfLayer::from_config(config).layer(probe), log)
    }

    /// Ready the service, then call it, as a tower caller does.
    async fn drive(
        svc: &mut CsrfService<Probe>,
        req: Request<Body>,
    ) -> Result<Response<Body>, &'static str> {
        ServiceExt::<Request<Body>>::ready(svc)
            .await?
            .call(req)
            .await
    }

    fn request(method: &str, uri: &str) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .unwrap()
    }

    fn with_header(
        mut req: Request<Body>,
        name: &'static str,
        value: &'static str,
    ) -> Request<Body> {
        req.headers_mut()
            .insert(name, http::HeaderValue::from_static(value));
        req
    }

    fn with_body(mut req: Request<Body>, body: &'static str) -> Request<Body> {
        *req.body_mut() = Body::from(body);
        req
    }

    fn websocket_connect(uri: &str) -> Request<Body> {
        let mut req = request("CONNECT", uri);
        req.extensions_mut()
            .insert(hyper::ext::Protocol::from_static("websocket"));
        req
    }

    fn not_applicable_post(uri: &str) -> Request<Body> {
        let mut req = request("POST", uri);
        req.extensions_mut().insert(CsrfNotApplicable);
        req
    }

    /// A `POST` whose header token matches its cookie.
    fn valid_post(uri: &str) -> Request<Body> {
        let req = with_header(request("POST", uri), "cookie", "autumn-csrf=known-token");
        with_header(req, "x-csrf-token", "known-token")
    }

    fn set_cookies(response: &Response<Body>) -> Vec<String> {
        response
            .headers()
            .get_all(http::header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap().to_owned())
            .collect()
    }

    fn seen<'a>(response: &'a Response<Body>, name: &str) -> &'a str {
        response.headers().get(name).unwrap().to_str().unwrap()
    }

    async fn body_of(response: Response<Body>) -> Bytes {
        axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
    }

    fn exempt_api_config() -> CsrfConfig {
        CsrfConfig {
            enabled: true,
            exempt_paths: vec!["/api/".to_owned()],
            ..Default::default()
        }
    }

    /// One request of every kind that skips verification, with no CSRF cookie.
    fn forwarded_requests() -> Vec<(&'static str, Request<Body>)> {
        vec![
            ("GET", request("GET", "/page")),
            ("HEAD", request("HEAD", "/page")),
            ("OPTIONS", request("OPTIONS", "/page")),
            ("TRACE", request("TRACE", "/page")),
            ("exempt POST", request("POST", "/api/items")),
            ("WebSocket CONNECT", websocket_connect("/ws")),
            ("not-applicable POST", not_applicable_post("/paid")),
        ]
    }

    #[tokio::test]
    async fn forwarded_request_without_cookie_gets_a_token_and_no_inner_clone() {
        for (name, req) in forwarded_requests() {
            let (mut svc, log) = probed(&exempt_api_config(), false);
            let method = req.method().as_str().to_owned();

            let response = drive(&mut svc, req).await.unwrap();

            assert_eq!(response.status(), StatusCode::OK, "{name}");
            assert_eq!(log.calls(), 1, "{name}: one inner call");
            assert_eq!(log.unready_calls(), 0, "{name}: on the readied instance");
            assert_eq!(log.clones(), 0, "{name}: no clone of the inner service");

            // The inner service sees the minted token and both name extensions.
            let token = seen(&response, "x-seen-token").to_owned();
            assert!(Uuid::parse_str(&token).is_ok(), "{name}: {token}");
            assert_eq!(seen(&response, "x-seen-extensions"), "true,true", "{name}");
            assert_eq!(seen(&response, "x-seen-method"), method, "{name}");

            // The inner `Set-Cookie` stays, and the minted one is appended after it.
            assert_eq!(
                set_cookies(&response),
                [
                    "inner=1".to_owned(),
                    format!("autumn-csrf={token}; Path=/; SameSite=Lax; HttpOnly"),
                ],
                "{name}"
            );
        }
    }

    #[tokio::test]
    async fn forwarded_request_with_cookie_reuses_it_and_does_not_clone_inner() {
        for (name, req) in forwarded_requests() {
            let (mut svc, log) = probed(&exempt_api_config(), false);
            let req = with_header(req, "cookie", "autumn-csrf=known-token");

            let response = drive(&mut svc, req).await.unwrap();

            assert_eq!(response.status(), StatusCode::OK, "{name}");
            assert_eq!(log.calls(), 1, "{name}: one inner call");
            assert_eq!(log.unready_calls(), 0, "{name}: on the readied instance");
            assert_eq!(log.clones(), 0, "{name}: no clone of the inner service");
            assert_eq!(seen(&response, "x-seen-token"), "known-token", "{name}");
            assert_eq!(set_cookies(&response), ["inner=1"], "{name}");
        }
    }

    #[tokio::test]
    async fn forwarded_request_keeps_its_body() {
        let (mut svc, _log) = probed(&exempt_api_config(), false);
        let req = with_body(request("POST", "/api/items"), "a=1&b=2");

        let response = drive(&mut svc, req).await.unwrap();

        assert_eq!(&body_of(response).await[..], b"a=1&b=2");
    }

    #[tokio::test]
    async fn cookie_that_is_not_a_header_value_is_not_set() {
        // A cookie name with a control character cannot be written as a header value: the
        // response goes out without the CSRF cookie.
        let config = CsrfConfig {
            enabled: true,
            cookie_name: "bad\nname".to_owned(),
            ..Default::default()
        };
        let (mut svc, log) = probed(&config, false);

        let response = drive(&mut svc, request("GET", "/")).await.unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(set_cookies(&response), ["inner=1"]);
        assert_eq!(log.calls(), 1);
    }

    #[tokio::test]
    async fn refused_request_never_reaches_inner_and_sets_no_cookie() {
        let (mut svc, log) = probed(&exempt_api_config(), false);
        let refused = [
            ("no token", request("POST", "/submit")),
            (
                "header token without a cookie",
                with_header(request("POST", "/submit"), "x-csrf-token", "guess"),
            ),
            // A dot segment does not turn a protected route into an exempt one.
            ("dot segment", request("POST", "/api/../submit")),
            ("encoded dot segment", request("POST", "/api/%2e%2e/submit")),
            // A plain `CONNECT` is not a `WebSocket` upgrade.
            ("plain CONNECT", request("CONNECT", "/ws")),
        ];

        for (name, req) in refused {
            let req = with_header(req, "accept", "text/html");

            let response = drive(&mut svc, req).await.unwrap();

            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{name}");
            assert!(set_cookies(&response).is_empty(), "{name}");
            assert_eq!(
                &body_of(response).await[..],
                CSRF_FORBIDDEN_MESSAGE.as_bytes(),
                "{name}"
            );
        }
        assert_eq!(log.calls(), 0);
    }

    #[tokio::test]
    async fn verified_request_reaches_the_readied_inner_with_its_body() {
        let (mut svc, log) = probed(&exempt_api_config(), false);
        let form = "_csrf=known-token&name=alice";
        let req = with_header(
            request("POST", "/submit"),
            "cookie",
            "autumn-csrf=known-token",
        );
        let req = with_header(req, "content-type", "application/x-www-form-urlencoded");

        let response = drive(&mut svc, with_body(req, form)).await.unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(log.calls(), 1);
        assert_eq!(log.unready_calls(), 0);
        assert_eq!(seen(&response, "x-seen-token"), "known-token");
        assert_eq!(set_cookies(&response), ["inner=1"]);
        assert_eq!(&body_of(response).await[..], form.as_bytes());
    }

    #[tokio::test]
    async fn one_service_serves_forwarded_and_verified_requests_in_turn() {
        let (mut svc, log) = probed(&exempt_api_config(), false);
        let requests = [
            (request("GET", "/page"), StatusCode::OK),
            (valid_post("/submit"), StatusCode::OK),
            (request("GET", "/page"), StatusCode::OK),
            (request("POST", "/submit"), StatusCode::FORBIDDEN),
            (request("GET", "/page"), StatusCode::OK),
            (valid_post("/submit"), StatusCode::OK),
            (request("POST", "/api/items"), StatusCode::OK),
        ];

        for (i, (req, expected)) in requests.into_iter().enumerate() {
            let response = drive(&mut svc, req).await.unwrap();
            assert_eq!(response.status(), expected, "request {i}");
        }

        assert_eq!(log.calls(), 6);
        assert_eq!(log.unready_calls(), 0);
    }

    #[tokio::test]
    async fn clone_of_the_service_serves_a_forwarded_request() {
        // A router clones the service for each request and drives the clone one time.
        let (svc, log) = probed(&default_csrf_config(), false);

        let response = svc.clone().oneshot(request("GET", "/page")).await.unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(log.clones(), 1, "only the clone the caller made");
        assert_eq!(log.unready_calls(), 0);
    }

    #[tokio::test]
    async fn inner_error_is_returned_unchanged() {
        let (mut svc, log) = probed(&exempt_api_config(), true);
        let requests = [
            ("forwarded, cookie minted", request("GET", "/")),
            (
                "forwarded, cookie reused",
                with_header(request("GET", "/"), "cookie", "autumn-csrf=known-token"),
            ),
            ("verified", valid_post("/submit")),
        ];

        for (name, req) in requests {
            let result = drive(&mut svc, req).await;
            assert_eq!(result.unwrap_err(), "inner failed", "{name}");
        }

        assert_eq!(log.calls(), 3);
        assert_eq!(log.unready_calls(), 0);
    }

    /// The safe-request test with the exempt-path term first, so the path is
    /// normalized for every request once an exempt path is configured.
    fn reference_request_is_safe(settings: &CsrfSettings, req: &Request<Body>) -> bool {
        let is_exempt = !settings.exempt_paths.is_empty() && {
            let clean = crate::security::path::clean_path(req.uri().path());
            crate::security::path::is_exempt_path(clean.as_str(), &settings.exempt_paths)
        };
        is_exempt
            || settings.safe_methods.contains(req.method())
            || crate::security::is_websocket_connect(req)
            || req.extensions().get::<CsrfNotApplicable>().is_some()
    }

    const METHODS: &[&str] = &[
        "GET", "HEAD", "OPTIONS", "TRACE", "POST", "PUT", "PATCH", "DELETE", "CONNECT",
    ];
    const SEGMENTS: &[&str] = &[
        "api",
        "API",
        "webhooks",
        "stripe",
        "stripe-admin",
        "submit",
        "..",
        ".",
        "%2e%2e",
        "%2F",
        "%C3%A9",
        "",
    ];
    const EXEMPT_PATHS: &[&str] = &[
        "/api/",
        "/api",
        "/webhooks/stripe",
        "/%C3%A9",
        "/",
        "",
        "submit",
    ];
    const PROTOCOLS: &[&str] = &["websocket", "WebSocket", "connect-udp"];

    proptest::proptest! {
        /// The order of the terms does not change which requests skip verification.
        #[test]
        fn request_is_safe_matches_reference(
            method in proptest::sample::select(METHODS),
            segments in proptest::collection::vec(proptest::sample::select(SEGMENTS), 0..6),
            trailing_slash in proptest::prelude::any::<bool>(),
            exempt_paths in
                proptest::collection::vec(proptest::sample::select(EXEMPT_PATHS), 0..4),
            safe_methods in proptest::collection::vec(proptest::sample::select(METHODS), 0..5),
            protocol in proptest::option::of(proptest::sample::select(PROTOCOLS)),
            not_applicable in proptest::prelude::any::<bool>(),
        ) {
            let config = CsrfConfig {
                enabled: true,
                exempt_paths: exempt_paths.iter().map(|p| (*p).to_owned()).collect(),
                safe_methods: safe_methods.iter().map(|m| (*m).to_owned()).collect(),
                ..Default::default()
            };
            let layer = CsrfLayer::from_config(&config);

            let mut uri = format!("/{}", segments.join("/"));
            if trailing_slash && !uri.ends_with('/') {
                uri.push('/');
            }
            let mut req = request(method, &uri);
            if let Some(protocol) = protocol {
                req.extensions_mut()
                    .insert(hyper::ext::Protocol::from_static(protocol));
            }
            if not_applicable {
                req.extensions_mut().insert(CsrfNotApplicable);
            }

            proptest::prop_assert_eq!(
                request_is_safe(&layer.settings, &req),
                reference_request_is_safe(&layer.settings, &req),
                "{} {}", method, uri
            );
        }
    }
}
