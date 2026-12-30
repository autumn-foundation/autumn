//! Bot protection via pluggable CAPTCHA providers (Issue #828).
//!
//! Protects public-facing forms against automated abuse by verifying a
//! CAPTCHA token server-side before allowing a request to reach its handler.
//!
//! # Quick start
//!
//! ## 1. Configure in `autumn.toml`
//!
//! ```toml
//! [bot_protection]
//! enabled = true
//! provider = "turnstile"   # "turnstile" (default) or "hcaptcha"
//! site_key  = "..."        # client-side widget key
//! secret_key = "..."       # server-side verification secret (use env var!)
//! ```
//!
//! ## 2. Add the widget to your Maud form
//!
//! ```rust,ignore
//! use autumn_web::prelude::*;
//! use autumn_web::security::captcha::bot_protection_widget;
//!
//! #[get("/signup")]
//! async fn signup_form(config: AutumnConfig) -> Markup {
//!     html! {
//!         form method="POST" action="/signup" {
//!             input type="text" name="email";
//!             (bot_protection_widget(&config.bot_protection))
//!             button { "Sign up" }
//!         }
//!     }
//! }
//! ```
//!
//! ## 3. The middleware verifies automatically
//!
//! When `bot_protection.enabled = true` the framework wires [`BotProtectionLayer`]
//! into every POST/PUT/PATCH/DELETE request.  Requests without a valid CAPTCHA
//! token receive a `400 Bad Request` Problem Details response before reaching
//! the handler.
//!
//! ## Dev-mode bypass
//!
//! Omitting `secret_key` does **not** bypass verification — the real provider
//! is still constructed, and every *challenged* submission (non-exempt path,
//! `application/x-www-form-urlencoded`) fails closed (rejected, with a
//! warning logged), since an empty secret can never verify a token. Exempt
//! paths and non-urlencoded requests (JSON, multipart) are unaffected — see
//! [`BotProtectionLayer`]'s own docs for exactly what's challenged. Set
//! `dev_bypass = true` explicitly to skip verification in local development:
//!
//! ```toml
//! [bot_protection]
//! enabled = true
//! dev_bypass = true   # skip verification; any token (or none) passes
//! ```
//!
//! # Pluggable providers
//!
//! Implement [`CaptchaProvider`] to add a custom CAPTCHA backend.  Pass it to
//! [`BotProtectionLayer::new`] for use in tests or custom deployments.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::http::{Request, Response, StatusCode};
use tower::{Layer, Service};

use super::body_prefix::CollectedBody;

use serde::Deserialize;

// ── Configuration ──────────────────────────────────────────────────────────

/// Which CAPTCHA backend to use.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CaptchaProviderKind {
    /// Cloudflare Turnstile — privacy-first, free tier, no PII collected.
    /// Form field: `cf-turnstile-response`.
    #[default]
    Turnstile,
    /// hCaptcha — widely deployed alternative.
    /// Form field: `h-captcha-response`.
    HCaptcha,
}

/// Bot-protection configuration block (`[bot_protection]` in `autumn.toml`).
///
/// # Example
///
/// ```toml
/// [bot_protection]
/// enabled    = true
/// provider   = "turnstile"
/// site_key   = "0x4AAAA..."          # shown in the widget (safe to commit)
/// secret_key = "..."                 # server-side secret (use AUTUMN_BOT_PROTECTION__SECRET_KEY env var)
/// dev_bypass = false
/// ```
///
/// `Debug` hides `secret_key`.
#[derive(Clone, Default, Deserialize)]
pub struct BotProtectionConfig {
    /// Wire the bot-protection middleware globally. Default: `false`.
    ///
    /// When `false`, the global auto-wired layer is not applied but you can
    /// still apply [`BotProtectionLayer::new`] manually to a scoped router.
    /// [`bot_protection_widget`] renders the widget whenever `site_key` is set,
    /// regardless of this flag — so forms work correctly in the scoped pattern.
    #[serde(default)]
    pub enabled: bool,

    /// Which CAPTCHA provider to use. Default: `turnstile`.
    #[serde(default)]
    pub provider: CaptchaProviderKind,

    /// Public site key (safe to commit; rendered into the widget HTML).
    #[serde(default)]
    pub site_key: Option<String>,

    /// Private secret key used for server-side token verification.
    ///
    /// Set via the `AUTUMN_BOT_PROTECTION__SECRET_KEY` environment variable
    /// in production — never commit this value.
    #[serde(default)]
    pub secret_key: Option<String>,

    /// Override the default form field name for the CAPTCHA token.
    ///
    /// Defaults to the provider's canonical name:
    /// - Turnstile: `cf-turnstile-response`
    /// - hCaptcha: `h-captcha-response`
    #[serde(default)]
    pub form_field: Option<String>,

    /// Skip token verification entirely.
    ///
    /// When `true`, any request passes regardless of whether a CAPTCHA token
    /// is present or valid.  Use in local development and test environments.
    /// Default: `false`.
    #[serde(default)]
    pub dev_bypass: bool,
}

impl std::fmt::Debug for BotProtectionConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BotProtectionConfig")
            .field("enabled", &self.enabled)
            .field("provider", &self.provider)
            .field("site_key", &self.site_key)
            .field(
                "secret_key",
                &self.secret_key.as_ref().map(|_| format_args!("<redacted>")),
            )
            .field("form_field", &self.form_field)
            .field("dev_bypass", &self.dev_bypass)
            .finish()
    }
}

impl BotProtectionConfig {
    /// Returns the form field name for the CAPTCHA token.
    ///
    /// Uses the custom field name if set, otherwise the provider's canonical default.
    #[must_use]
    pub fn effective_form_field(&self) -> &str {
        self.form_field.as_deref().unwrap_or(match self.provider {
            CaptchaProviderKind::Turnstile => "cf-turnstile-response",
            CaptchaProviderKind::HCaptcha => "h-captcha-response",
        })
    }
}

// ── Provider trait ─────────────────────────────────────────────────────────

/// Object-safe async CAPTCHA provider.
///
/// Implement this to add a custom CAPTCHA backend.  The built-in
/// implementations are [`TurnstileProvider`] and [`HCaptchaProvider`].
///
/// For testing, use [`AlwaysPassProvider`] or [`TestCaptchaProvider`].
pub trait CaptchaProvider: Send + Sync + 'static {
    /// Verify a CAPTCHA response token server-side.
    ///
    /// Returns `true` when the token is genuine and has not been replayed.
    fn verify<'a>(&'a self, token: &'a str) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>>;

    /// The HTML form field name that holds the CAPTCHA response token.
    ///
    /// For example `"cf-turnstile-response"` (Turnstile) or
    /// `"h-captcha-response"` (hCaptcha).
    fn form_field_name(&self) -> &'static str;

    /// Whether a non-empty token must be present for verification to proceed.
    ///
    /// When `true` (the default), the middleware rejects requests with a missing
    /// or empty CAPTCHA field locally — without making an outbound verification
    /// call — so bots that simply omit the field are rejected cheaply.
    ///
    /// Override to return `false` for bypass providers like [`AlwaysPassProvider`]
    /// that should let requests through regardless of whether a token is present.
    fn requires_token(&self) -> bool {
        true
    }

    /// Emit the provider-specific widget `Markup` for embedding in Maud templates.
    ///
    /// Includes both the placeholder `<div>` and the provider `<script>` tag.
    #[cfg(feature = "maud")]
    fn widget_markup(&self, site_key: &str) -> maud::Markup;
}

// ── Built-in providers ─────────────────────────────────────────────────────

/// Cloudflare Turnstile CAPTCHA provider.
///
/// Verifies tokens against `https://challenges.cloudflare.com/turnstile/v0/siteverify`.
#[cfg(feature = "http-client")]
pub struct TurnstileProvider {
    secret_key: String,
    client: reqwest::Client,
}

#[cfg(feature = "http-client")]
impl TurnstileProvider {
    /// Create a new Turnstile provider with the given secret key.
    ///
    /// # Panics
    ///
    /// Panics if the underlying TLS backend cannot be initialised (extremely rare).
    pub fn new(secret_key: impl Into<String>) -> Self {
        Self {
            secret_key: secret_key.into(),
            client: crate::reqwest_tls::client_builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .expect("failed to build reqwest client"),
        }
    }
}

#[cfg(feature = "http-client")]
impl CaptchaProvider for TurnstileProvider {
    fn verify<'a>(&'a self, token: &'a str) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        Box::pin(async move {
            // This client bypasses the recorded outbound seam, so it checks egress here (#2351).
            #[cfg(feature = "reporting")]
            if crate::capsule::guard_egress(
                "captcha",
                "POST",
                "https://challenges.cloudflare.com/turnstile/v0/siteverify",
            )
            .is_err()
            {
                return false;
            }
            let params = [("secret", self.secret_key.as_str()), ("response", token)];
            match self
                .client
                .post("https://challenges.cloudflare.com/turnstile/v0/siteverify")
                .form(&params)
                .send()
                .await
            {
                Ok(resp) => {
                    let json: serde_json::Value =
                        resp.json().await.unwrap_or(serde_json::Value::Null);
                    json.get("success")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false)
                }
                Err(_) => false,
            }
        })
    }

    fn form_field_name(&self) -> &'static str {
        "cf-turnstile-response"
    }

    #[cfg(feature = "maud")]
    fn widget_markup(&self, site_key: &str) -> maud::Markup {
        maud::html! {
            div .cf-turnstile data-sitekey=(site_key) {}
            script src="https://challenges.cloudflare.com/turnstile/v0/api.js" async="true" defer="true" {}
        }
    }
}

/// hCaptcha CAPTCHA provider.
///
/// Verifies tokens against `https://hcaptcha.com/siteverify`.
#[cfg(feature = "http-client")]
pub struct HCaptchaProvider {
    secret_key: String,
    client: reqwest::Client,
}

#[cfg(feature = "http-client")]
impl HCaptchaProvider {
    /// Create a new hCaptcha provider with the given secret key.
    ///
    /// # Panics
    ///
    /// Panics if the underlying TLS backend cannot be initialised (extremely rare).
    pub fn new(secret_key: impl Into<String>) -> Self {
        Self {
            secret_key: secret_key.into(),
            client: crate::reqwest_tls::client_builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .expect("failed to build reqwest client"),
        }
    }
}

#[cfg(feature = "http-client")]
impl CaptchaProvider for HCaptchaProvider {
    fn verify<'a>(&'a self, token: &'a str) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        Box::pin(async move {
            // This client bypasses the recorded outbound seam, so it checks egress here (#2351).
            #[cfg(feature = "reporting")]
            if crate::capsule::guard_egress(
                "captcha",
                "POST",
                "https://api.hcaptcha.com/siteverify",
            )
            .is_err()
            {
                return false;
            }
            let params = [("secret", self.secret_key.as_str()), ("response", token)];
            match self
                .client
                .post("https://api.hcaptcha.com/siteverify")
                .form(&params)
                .send()
                .await
            {
                Ok(resp) => {
                    let json: serde_json::Value =
                        resp.json().await.unwrap_or(serde_json::Value::Null);
                    json.get("success")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false)
                }
                Err(_) => false,
            }
        })
    }

    fn form_field_name(&self) -> &'static str {
        "h-captcha-response"
    }

    #[cfg(feature = "maud")]
    fn widget_markup(&self, site_key: &str) -> maud::Markup {
        maud::html! {
            div .h-captcha data-sitekey=(site_key) {}
            script src="https://js.hcaptcha.com/1/api.js" async="true" defer="true" {}
        }
    }
}

// ── Test / dev providers ───────────────────────────────────────────────────

/// A CAPTCHA provider that always passes verification.
///
/// Use this in dev environments and tests where you want requests to flow
/// through without any CAPTCHA challenge.
pub struct AlwaysPassProvider;

/// A CAPTCHA provider that always fails verification.
///
/// Used internally when bot protection is enabled but the `http-client`
/// feature is not compiled in — fail closed rather than silently bypass.
#[cfg(not(feature = "http-client"))]
pub(crate) struct AlwaysFailProvider;

#[cfg(not(feature = "http-client"))]
impl CaptchaProvider for AlwaysFailProvider {
    fn verify<'a>(&'a self, _token: &'a str) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        Box::pin(std::future::ready(false))
    }

    fn form_field_name(&self) -> &'static str {
        "cf-turnstile-response"
    }

    #[cfg(feature = "maud")]
    fn widget_markup(&self, _site_key: &str) -> maud::Markup {
        maud::html! {}
    }
}

impl CaptchaProvider for AlwaysPassProvider {
    fn verify<'a>(&'a self, _token: &'a str) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        Box::pin(std::future::ready(true))
    }

    fn form_field_name(&self) -> &'static str {
        "cf-turnstile-response"
    }

    fn requires_token(&self) -> bool {
        false
    }

    #[cfg(feature = "maud")]
    fn widget_markup(&self, site_key: &str) -> maud::Markup {
        maud::html! {
            div .cf-turnstile data-sitekey=(site_key) {}
        }
    }
}

/// A deterministic CAPTCHA provider for unit and integration tests.
///
/// Accepts exactly one hard-coded token value; all other tokens are rejected.
///
/// ```rust,ignore
/// use std::sync::Arc;
/// use autumn_web::security::captcha::{BotProtectionLayer, TestCaptchaProvider};
///
/// let layer = BotProtectionLayer::new(Arc::new(TestCaptchaProvider::new("my-test-token")));
/// ```
pub struct TestCaptchaProvider {
    valid_token: String,
}

impl TestCaptchaProvider {
    /// Create a test provider that accepts only `valid_token`.
    pub fn new(valid_token: impl Into<String>) -> Self {
        Self {
            valid_token: valid_token.into(),
        }
    }
}

impl CaptchaProvider for TestCaptchaProvider {
    fn verify<'a>(&'a self, token: &'a str) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        let is_valid = token == self.valid_token;
        Box::pin(std::future::ready(is_valid))
    }

    fn form_field_name(&self) -> &'static str {
        "cf-turnstile-response"
    }

    #[cfg(feature = "maud")]
    fn widget_markup(&self, site_key: &str) -> maud::Markup {
        maud::html! {
            input type="hidden" name="cf-turnstile-response" value=(site_key);
        }
    }
}

// ── Tower Layer ────────────────────────────────────────────────────────────

/// Shared bot-protection settings, threaded through the service clone.
#[derive(Clone)]
struct BotProtectionSettings {
    provider: Arc<dyn CaptchaProvider>,
    dev_bypass: bool,
    /// Effective form field name (may override provider default via config).
    form_field: String,
    /// Maximum body bytes scanned when searching for the CAPTCHA token field.
    max_scan_bytes: usize,
    /// Paths that are exempt from CAPTCHA verification (e.g. inbound webhook endpoints).
    exempt_paths: Vec<String>,
}

/// Tower [`Layer`] that enforces CAPTCHA verification on mutating requests.
///
/// Applied automatically when `bot_protection.enabled = true` in config.
/// For custom test providers, use [`BotProtectionLayer::new`].
///
/// # Layer ordering
///
/// Bot protection is applied after the rate limiter and CSRF layer so that
/// abusive bots are rejected as early as possible.
#[derive(Clone)]
pub struct BotProtectionLayer {
    settings: Arc<BotProtectionSettings>,
}

impl BotProtectionLayer {
    /// Create a layer from an already-constructed provider.
    ///
    /// Prefer this constructor in tests and custom deployments.
    ///
    /// ```rust,ignore
    /// use std::sync::Arc;
    /// use autumn_web::security::captcha::{BotProtectionLayer, TestCaptchaProvider};
    ///
    /// let layer = BotProtectionLayer::new(Arc::new(TestCaptchaProvider::new("my-token")));
    /// ```
    pub fn new(provider: Arc<dyn CaptchaProvider>) -> Self {
        let form_field = provider.form_field_name().to_owned();
        Self {
            settings: Arc::new(BotProtectionSettings {
                provider,
                dev_bypass: false,
                form_field,
                max_scan_bytes: 2 * 1024 * 1024,
                exempt_paths: Vec::new(),
            }),
        }
    }

    /// Create a layer from [`BotProtectionConfig`].
    ///
    /// Selects the built-in provider based on `config.provider`.
    /// When `config.enabled` is `false` or `config.dev_bypass` is `true`,
    /// an [`AlwaysPassProvider`] is used so that manually-scoped layers respect
    /// the same flag that controls the global auto-wired middleware.
    ///
    /// # Panics
    ///
    /// Does not panic. When `secret_key` is absent and `dev_bypass` is `false`
    /// the real provider is still constructed (requests will always fail
    /// verification because the secret is empty).
    pub fn from_config(config: &BotProtectionConfig) -> Self {
        let provider: Arc<dyn CaptchaProvider> = if !config.enabled || config.dev_bypass {
            Arc::new(AlwaysPassProvider)
        } else {
            let secret = config.secret_key.clone().unwrap_or_default();
            if secret.is_empty() {
                tracing::warn!(
                    "bot_protection: enabled is true and dev_bypass is false, but secret_key is \
                     missing or empty — all CAPTCHA verifications will fail!"
                );
            }
            match config.provider {
                #[cfg(feature = "http-client")]
                CaptchaProviderKind::Turnstile => Arc::new(TurnstileProvider::new(secret)),
                #[cfg(feature = "http-client")]
                CaptchaProviderKind::HCaptcha => {
                    if config.form_field.is_some() {
                        tracing::warn!(
                            "bot_protection: hCaptcha does not support the form_field override — \
                             the widget always submits as \"h-captcha-response\"; \
                             set form_field only when using Turnstile"
                        );
                    }
                    Arc::new(HCaptchaProvider::new(secret))
                }
                #[cfg(not(feature = "http-client"))]
                _ => {
                    tracing::warn!(
                        "bot_protection: http-client feature is disabled; \
                         CAPTCHA verification is unavailable — all protected form \
                         submissions will be rejected (fail closed)"
                    );
                    Arc::new(AlwaysFailProvider)
                }
            }
        };

        let form_field = config.effective_form_field().to_owned();
        Self {
            settings: Arc::new(BotProtectionSettings {
                provider,
                dev_bypass: config.dev_bypass,
                form_field,
                max_scan_bytes: 2 * 1024 * 1024,
                exempt_paths: Vec::new(),
            }),
        }
    }

    /// Override the form field name scanned for the CAPTCHA token.
    ///
    /// Use this when applying a scoped layer with [`BotProtectionLayer::new`]
    /// and `bot_protection.form_field` is set in `autumn.toml` — otherwise the
    /// widget submits under the configured field name while the layer scans the
    /// provider default, causing every submission to be rejected.
    ///
    /// ```rust,ignore
    /// BotProtectionLayer::new(Arc::new(TurnstileProvider::new(secret)))
    ///     .with_form_field(config.bot_protection.effective_form_field())
    /// ```
    #[must_use]
    pub fn with_form_field(mut self, field: impl Into<String>) -> Self {
        let settings = Arc::make_mut(&mut self.settings);
        settings.form_field = field.into();
        self
    }

    /// Override the maximum number of body bytes scanned when looking for the
    /// CAPTCHA token field.  Wired to `security.upload.max_request_size_bytes`
    /// by the framework so the limit matches the configured request size.
    ///
    /// The layer buffers at most this number of bytes. A urlencoded form that
    /// is larger gets 413, and the handler does not run.
    #[must_use]
    pub fn with_max_scan_bytes(mut self, bytes: usize) -> Self {
        let settings = Arc::make_mut(&mut self.settings);
        settings.max_scan_bytes = bytes;
        self
    }

    /// Set the path prefixes exempt from CAPTCHA verification.
    ///
    /// POST requests whose URI path starts with any prefix in `paths` skip the
    /// CAPTCHA check entirely. Use this for webhook endpoints that call into
    /// the application programmatically (e.g. inbound mail, payment callbacks)
    /// and therefore cannot present a CAPTCHA token.
    ///
    /// The framework wires CSRF-exempt paths and webhook endpoint paths
    /// automatically; use this builder only when constructing a scoped
    /// [`BotProtectionLayer`] directly.
    #[must_use]
    pub fn with_exempt_paths(mut self, paths: Vec<String>) -> Self {
        let settings = Arc::make_mut(&mut self.settings);
        settings.exempt_paths = paths;
        self
    }
}

impl<S> Layer<S> for BotProtectionLayer {
    type Service = BotProtectionService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        BotProtectionService {
            inner,
            settings: Arc::clone(&self.settings),
        }
    }
}

// ── Tower Service ──────────────────────────────────────────────────────────

/// Tower [`Service`] produced by [`BotProtectionLayer`].
#[derive(Clone)]
pub struct BotProtectionService<S> {
    inner: S,
    settings: Arc<BotProtectionSettings>,
}

/// Safe HTTP methods that are exempt from CAPTCHA verification.
const fn is_safe_method(method: &axum::http::Method) -> bool {
    matches!(
        *method,
        axum::http::Method::GET
            | axum::http::Method::HEAD
            | axum::http::Method::OPTIONS
            | axum::http::Method::TRACE
    )
}

/// The result of the token scan of a form body.
enum FormScan {
    /// The body is not larger than the limit. This is the token, if the form
    /// has one. The handler gets the full body.
    Token(Option<String>),
    /// The body is larger than the limit.
    TooLarge,
    /// The body stream failed. The body is incomplete.
    ReadFailed(axum::Error),
}

/// Read the CAPTCHA token from an `application/x-www-form-urlencoded` body.
///
/// Buffers at most `max_bytes` bytes. When the body is larger, the scan stops
/// and the request must get 413. When the body declares a larger size, the
/// scan does not read it.
async fn extract_token_from_form(
    req: &mut Request<axum::body::Body>,
    field_name: &str,
    max_bytes: usize,
) -> FormScan {
    let content_type = req
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();

    if !crate::media_type::may_be_read_as_urlencoded(content_type) {
        return FormScan::Token(None);
    }

    let declared = http_body::Body::size_hint(req.body()).lower();
    if u64::try_from(max_bytes).is_ok_and(|max| declared > max) {
        return FormScan::TooLarge;
    }

    let body = std::mem::replace(req.body_mut(), axum::body::Body::empty());
    match super::body_prefix::collect_body_prefix(body, max_bytes).await {
        CollectedBody::Full(bytes) => {
            let token = url::form_urlencoded::parse(&bytes)
                .find(|(key, _)| key == field_name)
                .map(|(_, value)| value.into_owned());
            *req.body_mut() = axum::body::Body::from(bytes);
            FormScan::Token(token)
        }
        CollectedBody::Oversized { .. } => FormScan::TooLarge,
        CollectedBody::Errored(err) => FormScan::ReadFailed(err),
    }
}

/// A Problem Details response for `req`.
fn problem_response<ResBody: From<String> + Default>(
    req: &Request<axum::body::Body>,
    status: StatusCode,
    detail: &str,
    problem_type: Option<&'static str>,
) -> Response<ResBody> {
    let request_id = req
        .extensions()
        .get::<crate::middleware::RequestId>()
        .map(std::string::ToString::to_string);
    let instance = Some(req.uri().path().to_owned());
    let mut problem = crate::error::problem_details(
        status,
        detail.to_owned(),
        None,
        problem_type,
        request_id,
        instance,
        true,
    );
    if problem_type.is_some() {
        "autumn.bot_protection".clone_into(&mut problem.code);
    }
    let body = crate::error::problem_details_to_json_string(&problem);

    Response::builder()
        .status(status)
        .header(axum::http::header::CONTENT_TYPE, "application/problem+json")
        .body(ResBody::from(body))
        .unwrap_or_default()
}

/// The 400 response for a missing or invalid CAPTCHA token.
fn refusal<ResBody: From<String> + Default>(req: &Request<axum::body::Body>) -> Response<ResBody> {
    problem_response(
        req,
        StatusCode::BAD_REQUEST,
        "CAPTCHA token missing or invalid. Please complete the challenge and try again.",
        Some("https://autumn.dev/problems/bot-protection"),
    )
}

/// The 413 response for a form larger than the scan limit.
fn too_large<ResBody: From<String> + Default>(
    req: &Request<axum::body::Body>,
) -> Response<ResBody> {
    problem_response(
        req,
        StatusCode::PAYLOAD_TOO_LARGE,
        "Form body is larger than the CAPTCHA scan limit.",
        None,
    )
}

/// Whether `req` must carry a CAPTCHA token: a urlencoded form sent with a
/// mutating method to a path that is not exempt, while `dev_bypass` is off.
/// Every other request is forwarded as it is.
fn is_challenged(settings: &BotProtectionSettings, req: &Request<axum::body::Body>) -> bool {
    if is_safe_method(req.method()) || crate::security::is_websocket_connect(req) {
        return false;
    }

    // Match the normalized path so `/inbound/mailgun/../other` cannot use an exemption to reach
    // another route.
    let clean = crate::security::path::clean_path(req.uri().path());
    if crate::security::path::is_exempt_path(clean.as_str(), &settings.exempt_paths) {
        return false;
    }

    if settings.dev_bypass {
        return false;
    }

    // Only urlencoded forms are challenged. JSON APIs, multipart uploads and webhooks pass.
    // The match is as loose as axum's `Form`: a stricter one lets a client skip the challenge
    // with a type that only the handler reads as a form.
    let content_type = req
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    crate::media_type::may_be_read_as_urlencoded(content_type)
}

impl<S, ResBody> Service<Request<axum::body::Body>> for BotProtectionService<S>
where
    S: Service<Request<axum::body::Body>, Response = Response<ResBody>> + Clone + Send + 'static,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
    ResBody: From<String> + Default + Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: Request<axum::body::Body>) -> Self::Future {
        if !is_challenged(&self.settings, &req) {
            // Nothing runs before the inner call, so the future does not have to own the
            // service. Call the instance that was polled ready, in place: a clone of it copies
            // every service below this one, for a request this layer only forwards.
            return Box::pin(self.inner.call(req));
        }

        // Verification runs before the inner call, so the future owns the service. The swap
        // makes the call use the instance that was polled ready.
        let settings = Arc::clone(&self.settings);
        let mut inner = self.inner.clone();
        std::mem::swap(&mut self.inner, &mut inner);

        Box::pin(async move {
            // Do not scan when the provider needs no token. The scan buffers the body.
            let token = if settings.provider.requires_token() {
                match extract_token_from_form(
                    &mut req,
                    &settings.form_field,
                    settings.max_scan_bytes,
                )
                .await
                {
                    FormScan::Token(token) => token,
                    FormScan::TooLarge => {
                        tracing::debug!(
                            path = %req.uri().path(),
                            max_scan_bytes = settings.max_scan_bytes,
                            "bot_protection: form larger than the scan limit, request refused"
                        );
                        return Ok(too_large(&req));
                    }
                    FormScan::ReadFailed(err) => {
                        tracing::debug!(
                            path = %req.uri().path(),
                            error = %err,
                            "bot_protection: body read failed, request refused"
                        );
                        return Ok(refusal(&req));
                    }
                }
            } else {
                None
            };

            let token_str = token.as_deref().unwrap_or("");

            // Reject an empty token before any outbound call, unless the provider allows it.
            let valid = if token_str.is_empty() && settings.provider.requires_token() {
                false
            } else {
                settings.provider.verify(token_str).await
            };

            if !valid {
                tracing::debug!(
                    path = %req.uri().path(),
                    token_present = token.is_some(),
                    "bot_protection: CAPTCHA token missing or invalid"
                );
                return Ok(refusal(&req));
            }

            inner.call(req).await
        })
    }
}

// ── Maud widget helper ─────────────────────────────────────────────────────

/// Emit the provider-specific CAPTCHA widget markup for embedding in Maud forms.
///
/// Renders the placeholder `<div>` and the provider `<script>` tag required to
/// load the widget JavaScript.  No manual `<script>` tags needed.
///
/// The widget renders whenever `site_key` is set, regardless of
/// `config.enabled`.  This allows the scoped-layer pattern (where `enabled =
/// false` disables global auto-wiring but a manually-applied
/// [`BotProtectionLayer`] protects specific routes) to still render the widget
/// in forms.
///
/// # Example
///
/// ```rust,ignore
/// use autumn_web::prelude::*;
/// use autumn_web::security::captcha::bot_protection_widget;
///
/// #[get("/signup")]
/// async fn signup_form(config: AutumnConfig) -> Markup {
///     html! {
///         form method="POST" {
///             input type="text" name="email";
///             (bot_protection_widget(&config.bot_protection))
///             button { "Sign up" }
///         }
///     }
/// }
/// ```
#[cfg(feature = "maud")]
#[must_use]
pub fn bot_protection_widget(config: &BotProtectionConfig) -> maud::Markup {
    if config.dev_bypass {
        // A hidden placeholder keeps the form submittable in dev.
        return maud::html! {
            input type="hidden" name=(config.effective_form_field()) value="dev-bypass";
        };
    }

    let site_key = match config.site_key.as_deref() {
        Some(k) if !k.is_empty() => k,
        _ => {
            tracing::warn!(
                "bot_protection: site_key is not configured; \
                 rendering no widget — CAPTCHA tokens cannot be generated \
                 and every form submission will be rejected"
            );
            return maud::html! {};
        }
    };

    // Turnstile supports data-response-field-name to customise the submitted
    // field name; hCaptcha does not — the token is always submitted as
    // "h-captcha-response" regardless of any attribute.
    let custom_field = config.form_field.as_deref();

    match config.provider {
        CaptchaProviderKind::Turnstile => maud::html! {
            div .cf-turnstile
                data-sitekey=(site_key)
                data-response-field-name=[custom_field]
                {}
            script src="https://challenges.cloudflare.com/turnstile/v0/api.js" async="true" defer="true" {}
        },
        CaptchaProviderKind::HCaptcha => maud::html! {
            div .h-captcha
                data-sitekey=(site_key)
                {}
            script src="https://js.hcaptcha.com/1/api.js" async="true" defer="true" {}
        },
    }
}

// ── Unit tests ─────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Body;
    use axum::routing::post;
    use tower::ServiceExt;

    async fn ok_handler() -> &'static str {
        "ok"
    }

    #[test]
    fn config_debug_hides_the_secret_key() {
        let config = BotProtectionConfig {
            site_key: Some("public-site-key".to_owned()),
            secret_key: Some("private-secret-key".to_owned()),
            ..BotProtectionConfig::default()
        };
        let debug = format!("{config:?}");
        assert!(!debug.contains("private-secret-key"), "{debug}");
        assert!(debug.contains("public-site-key"), "{debug}");
    }

    fn router_with_layer(layer: BotProtectionLayer) -> Router {
        Router::new()
            .route("/submit", post(ok_handler))
            .layer(layer)
    }

    #[tokio::test]
    async fn always_pass_provider_allows_any_token() {
        let provider = Arc::new(AlwaysPassProvider);
        assert!(provider.verify("anything").await);
        assert!(provider.verify("").await);
    }

    #[tokio::test]
    async fn test_provider_accepts_valid_token() {
        let provider = TestCaptchaProvider::new("secret");
        assert!(provider.verify("secret").await);
        assert!(!provider.verify("wrong").await);
        assert!(!provider.verify("").await);
    }

    #[tokio::test]
    async fn missing_token_returns_400() {
        let layer = BotProtectionLayer::new(Arc::new(TestCaptchaProvider::new("tok")));
        let app = router_with_layer(layer);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/submit")
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .body(Body::from("field=value"))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let ct = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        assert!(ct.contains("application/problem+json"));
    }

    #[tokio::test]
    async fn valid_token_passes_through() {
        let layer = BotProtectionLayer::new(Arc::new(TestCaptchaProvider::new("correct")));
        let app = router_with_layer(layer);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/submit")
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .body(Body::from("cf-turnstile-response=correct&other=val"))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn invalid_token_returns_400() {
        let layer = BotProtectionLayer::new(Arc::new(TestCaptchaProvider::new("correct")));
        let app = router_with_layer(layer);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/submit")
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .body(Body::from("cf-turnstile-response=wrong"))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn dev_bypass_skips_verification() {
        let settings = BotProtectionConfig {
            dev_bypass: true,
            ..Default::default()
        };
        let layer = BotProtectionLayer::from_config(&settings);
        let app = router_with_layer(layer);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/submit")
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .body(Body::from("field=value"))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn get_request_passes_without_token() {
        let layer = BotProtectionLayer::new(Arc::new(TestCaptchaProvider::new("required")));
        let app = Router::new()
            .route("/page", axum::routing::get(ok_handler))
            .layer(layer);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/page")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[cfg(feature = "maud")]
    #[test]
    fn widget_turnstile_contains_script_and_div() {
        let config = BotProtectionConfig {
            enabled: true,
            provider: CaptchaProviderKind::Turnstile,
            site_key: Some("test-key".to_string()),
            ..Default::default()
        };
        let html = bot_protection_widget(&config).into_string();
        assert!(html.contains("cf-turnstile"));
        assert!(html.contains("test-key"));
        assert!(html.contains("challenges.cloudflare.com"));
    }

    #[cfg(feature = "maud")]
    #[test]
    fn widget_hcaptcha_contains_script_and_div() {
        let config = BotProtectionConfig {
            enabled: true,
            provider: CaptchaProviderKind::HCaptcha,
            site_key: Some("hkey".to_string()),
            ..Default::default()
        };
        let html = bot_protection_widget(&config).into_string();
        assert!(html.contains("h-captcha"));
        assert!(html.contains("hkey"));
        assert!(html.contains("js.hcaptcha.com"));
    }

    #[cfg(feature = "maud")]
    #[test]
    fn widget_dev_bypass_emits_hidden_input() {
        let config = BotProtectionConfig {
            enabled: true,
            dev_bypass: true,
            ..Default::default()
        };
        let html = bot_protection_widget(&config).into_string();
        assert!(html.contains("type=\"hidden\""));
        assert!(html.contains("dev-bypass"));
    }

    #[cfg(feature = "maud")]
    #[test]
    fn widget_renders_when_enabled_false_but_site_key_set() {
        // Scoped-layer pattern: enabled=false disables global auto-wiring but
        // the widget must still render so the manually-layered router can verify tokens.
        let config = BotProtectionConfig {
            enabled: false,
            provider: CaptchaProviderKind::Turnstile,
            site_key: Some("0x4AAAA".to_string()),
            ..Default::default()
        };
        let html = bot_protection_widget(&config).into_string();
        assert!(html.contains("cf-turnstile"));
        assert!(html.contains("0x4AAAA"));
        assert!(html.contains("challenges.cloudflare.com"));
    }

    #[cfg(feature = "maud")]
    #[test]
    fn widget_empty_when_no_site_key() {
        let config = BotProtectionConfig {
            enabled: false,
            ..Default::default()
        };
        let html = bot_protection_widget(&config).into_string();
        assert!(html.is_empty());
    }

    #[tokio::test]
    async fn exempt_path_does_not_bleed_to_adjacent_routes() {
        let layer = BotProtectionLayer::new(Arc::new(TestCaptchaProvider::new("required")))
            .with_exempt_paths(vec!["/webhook/inbound".to_string()]);
        let app = Router::new()
            .route("/webhook/inbound", post(ok_handler))
            .route("/webhook/inbound-other", post(ok_handler))
            .layer(layer);

        let exempt = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/webhook/inbound")
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .body(Body::from("field=value"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            exempt.status(),
            StatusCode::OK,
            "exact path should be exempt"
        );

        let adjacent = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/webhook/inbound-other")
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .body(Body::from("field=value"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            adjacent.status(),
            StatusCode::BAD_REQUEST,
            "adjacent route must not be exempt"
        );
    }

    #[tokio::test]
    async fn dot_segment_path_does_not_match_exemption() {
        // `/webhook/../protected` normalizes to `/protected`, which is not exempt, so the
        // tokenless request is rejected. The same holds for percent-encoded dot-segments.
        let layer = BotProtectionLayer::new(Arc::new(TestCaptchaProvider::new("required")))
            .with_exempt_paths(vec!["/webhook/".to_string()]);
        let app = Router::new()
            .route("/webhook/inbound", post(ok_handler))
            .route("/protected", post(ok_handler))
            .layer(layer);

        for uri in ["/webhook/../protected", "/webhook/%2e%2e/protected"] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(uri)
                        .header("Content-Type", "application/x-www-form-urlencoded")
                        .body(Body::from("field=value"))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::BAD_REQUEST,
                "dot-segment path {uri} must not be treated as exempt"
            );
        }
    }

    #[tokio::test]
    async fn exempt_path_bypasses_captcha() {
        let layer = BotProtectionLayer::new(Arc::new(TestCaptchaProvider::new("required")))
            .with_exempt_paths(vec!["/webhook/".to_string()]);
        let app = Router::new()
            .route("/webhook/inbound", post(ok_handler))
            .layer(layer);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/webhook/inbound")
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .body(Body::from("field=value"))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn json_post_passes_without_captcha_token() {
        let layer = BotProtectionLayer::new(Arc::new(TestCaptchaProvider::new("required")));
        let app = router_with_layer(layer);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/submit")
                    .header("Content-Type", "application/json")
                    .body(Body::from(r#"{"key":"value"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn multipart_post_passes_without_captcha_token() {
        let layer = BotProtectionLayer::new(Arc::new(TestCaptchaProvider::new("required")));
        let app = router_with_layer(layer);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/submit")
                    .header("Content-Type", "multipart/form-data; boundary=----boundary")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn mixed_case_urlencoded_post_still_requires_captcha_token() {
        let layer = BotProtectionLayer::new(Arc::new(TestCaptchaProvider::new("required")));
        let app = router_with_layer(layer);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/submit")
                    .header("Content-Type", " Application/X-WWW-Form-Urlencoded")
                    .body(Body::from("field=value"))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn extract_token_reads_mixed_case_urlencoded_body() {
        let mut req = Request::builder()
            .method("POST")
            .header(
                "Content-Type",
                "APPLICATION/X-WWW-FORM-URLENCODED; charset=UTF-8",
            )
            .body(Body::from("captcha=abc&x=1"))
            .unwrap();
        let scan = extract_token_from_form(&mut req, "captcha", 1024).await;
        assert!(matches!(scan, FormScan::Token(Some(ref t)) if t == "abc"));
    }

    #[tokio::test]
    async fn extract_token_ignores_other_content_types() {
        let mut req = Request::builder()
            .method("POST")
            .header("Content-Type", "text/plain")
            .body(Body::from("captcha=abc"))
            .unwrap();
        assert!(matches!(
            extract_token_from_form(&mut req, "captcha", 1024).await,
            FormScan::Token(None)
        ));
    }

    #[test]
    fn effective_form_field_uses_custom_if_set() {
        let config = BotProtectionConfig {
            form_field: Some("my-captcha".to_string()),
            ..Default::default()
        };
        assert_eq!(config.effective_form_field(), "my-captcha");
    }

    #[test]
    fn effective_form_field_defaults_to_turnstile() {
        let config = BotProtectionConfig::default();
        assert_eq!(config.effective_form_field(), "cf-turnstile-response");
    }

    #[test]
    fn effective_form_field_defaults_to_hcaptcha() {
        let config = BotProtectionConfig {
            provider: CaptchaProviderKind::HCaptcha,
            ..Default::default()
        };
        assert_eq!(config.effective_form_field(), "h-captcha-response");
    }

    #[tokio::test]
    async fn with_form_field_overrides_provider_default() {
        // Scoped layer using a custom form field: widget submits "my-captcha",
        // so the layer must also scan "my-captcha", not "cf-turnstile-response".
        let layer = BotProtectionLayer::new(Arc::new(TestCaptchaProvider::new("tok")))
            .with_form_field("my-captcha");
        let app = router_with_layer(layer);

        // Correct token in the custom field → 200
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/submit")
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .body(Body::from("my-captcha=tok"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // Token in the provider default field (wrong field) → 400
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/submit")
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .body(Body::from("cf-turnstile-response=tok"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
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
    /// The response echoes the request method in `x-seen-method`, and the
    /// request body.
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

            let response = Response::builder()
                .header("x-seen-method", req.method().as_str())
                .body(req.into_body())
                .unwrap();
            std::future::ready(Ok(response))
        }
    }

    /// `layer` over a [`Probe`], and the probe's log.
    fn probed(
        layer: &BotProtectionLayer,
        fail: bool,
    ) -> (BotProtectionService<Probe>, Arc<ProbeLog>) {
        let log = Arc::new(ProbeLog::default());
        let probe = Probe {
            log: Arc::clone(&log),
            ready: false,
            fail,
        };
        (layer.layer(probe), log)
    }

    /// A layer that needs the token `tok`, with `/inbound/` exempt.
    fn challenging_layer() -> BotProtectionLayer {
        BotProtectionLayer::new(Arc::new(TestCaptchaProvider::new("tok")))
            .with_exempt_paths(vec!["/inbound/".to_owned()])
    }

    /// Ready the service, then call it, as a tower caller does.
    async fn drive(
        svc: &mut BotProtectionService<Probe>,
        req: Request<Body>,
    ) -> Result<Response<Body>, &'static str> {
        ServiceExt::<Request<Body>>::ready(svc)
            .await?
            .call(req)
            .await
    }

    fn request(
        method: &str,
        uri: &str,
        content_type: Option<&str>,
        body: &'static str,
    ) -> Request<Body> {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(content_type) = content_type {
            builder = builder.header("Content-Type", content_type);
        }
        builder.body(Body::from(body)).unwrap()
    }

    const FORM: Option<&str> = Some("application/x-www-form-urlencoded");

    async fn body_of(response: Response<Body>) -> axum::body::Bytes {
        axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
    }

    /// One request of every kind [`challenging_layer`] does not challenge.
    /// None carries a CAPTCHA token.
    fn forwarded_requests() -> Vec<(&'static str, Request<Body>, &'static str)> {
        let mut websocket = request("CONNECT", "/ws", None, "");
        websocket
            .extensions_mut()
            .insert(hyper::ext::Protocol::from_static("websocket"));
        vec![
            ("GET", request("GET", "/page", None, ""), ""),
            ("GET form", request("GET", "/page", FORM, "a=1"), "a=1"),
            ("HEAD", request("HEAD", "/page", None, ""), ""),
            ("OPTIONS", request("OPTIONS", "/page", None, ""), ""),
            ("TRACE", request("TRACE", "/page", None, ""), ""),
            ("WebSocket CONNECT", websocket, ""),
            (
                "exempt form POST",
                request("POST", "/inbound/mailgun", FORM, "a=1&b=2"),
                "a=1&b=2",
            ),
            (
                "JSON POST",
                request("POST", "/submit", Some("application/json"), "{\"a\":1}"),
                "{\"a\":1}",
            ),
            (
                "multipart POST",
                request(
                    "POST",
                    "/submit",
                    Some("multipart/form-data; boundary=x"),
                    "--x--\r\n",
                ),
                "--x--\r\n",
            ),
            (
                "POST without a content type",
                request("POST", "/submit", None, "raw"),
                "raw",
            ),
        ]
    }

    #[tokio::test]
    async fn forwarded_request_reaches_the_readied_inner_without_a_clone() {
        for (name, req, body) in forwarded_requests() {
            let (mut svc, log) = probed(&challenging_layer(), false);
            let method = req.method().as_str().to_owned();

            let response = drive(&mut svc, req).await.unwrap();

            assert_eq!(response.status(), StatusCode::OK, "{name}");
            assert_eq!(log.calls(), 1, "{name}: one inner call");
            assert_eq!(log.unready_calls(), 0, "{name}: on the readied instance");
            assert_eq!(log.clones(), 0, "{name}: no clone of the inner service");
            assert_eq!(
                response.headers().get("x-seen-method").unwrap(),
                method.as_str(),
                "{name}"
            );
            assert_eq!(&body_of(response).await[..], body.as_bytes(), "{name}");
        }
    }

    #[tokio::test]
    async fn dev_bypass_forwards_a_form_post_without_a_clone() {
        let layer = BotProtectionLayer::from_config(&BotProtectionConfig {
            dev_bypass: true,
            ..Default::default()
        });
        let (mut svc, log) = probed(&layer, false);

        let response = drive(&mut svc, request("POST", "/submit", FORM, "field=value"))
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(log.calls(), 1);
        assert_eq!(log.unready_calls(), 0);
        assert_eq!(log.clones(), 0);
        assert_eq!(&body_of(response).await[..], b"field=value");
    }

    #[tokio::test]
    async fn challenged_form_reaches_inner_only_with_a_valid_token() {
        let (mut svc, log) = probed(&challenging_layer(), false);
        let refused = [
            ("no token", request("POST", "/submit", FORM, "field=value")),
            (
                "wrong token",
                request("POST", "/submit", FORM, "cf-turnstile-response=nope"),
            ),
            // A dot segment does not turn a challenged route into an exempt one.
            (
                "dot segment",
                request("POST", "/inbound/../submit", FORM, "field=value"),
            ),
            // A plain `CONNECT` is not a `WebSocket` upgrade.
            ("plain CONNECT", request("CONNECT", "/ws", FORM, "a=1")),
        ];
        for (name, req) in refused {
            let response = drive(&mut svc, req).await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{name}");
        }
        assert_eq!(log.calls(), 0);

        // The scanned body is restored for the inner service.
        let form = "other=1&cf-turnstile-response=tok";
        let response = drive(&mut svc, request("POST", "/submit", FORM, form))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(log.calls(), 1);
        assert_eq!(log.unready_calls(), 0);
        assert_eq!(&body_of(response).await[..], form.as_bytes());
    }

    #[tokio::test]
    async fn one_service_serves_forwarded_and_challenged_requests_in_turn() {
        let (mut svc, log) = probed(&challenging_layer(), false);
        let valid = "cf-turnstile-response=tok";
        let requests = [
            (request("GET", "/page", None, ""), StatusCode::OK),
            (request("POST", "/submit", FORM, valid), StatusCode::OK),
            (request("GET", "/page", None, ""), StatusCode::OK),
            (
                request("POST", "/submit", FORM, "a=1"),
                StatusCode::BAD_REQUEST,
            ),
            (
                request("POST", "/inbound/hook", FORM, "a=1"),
                StatusCode::OK,
            ),
            (request("POST", "/submit", FORM, valid), StatusCode::OK),
            (
                request("POST", "/submit", Some("application/json"), "{}"),
                StatusCode::OK,
            ),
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
        let (svc, log) = probed(&challenging_layer(), false);

        let response = svc
            .clone()
            .oneshot(request("GET", "/page", None, ""))
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(log.clones(), 1, "only the clone the caller made");
        assert_eq!(log.unready_calls(), 0);
    }

    #[tokio::test]
    async fn inner_error_is_returned_unchanged() {
        let (mut svc, log) = probed(&challenging_layer(), true);
        let requests = [
            ("safe method", request("GET", "/page", None, "")),
            ("exempt path", request("POST", "/inbound/hook", FORM, "a=1")),
            (
                "not a form",
                request("POST", "/submit", Some("application/json"), "{}"),
            ),
            (
                "challenged",
                request("POST", "/submit", FORM, "cf-turnstile-response=tok"),
            ),
        ];

        for (name, req) in requests {
            let result = drive(&mut svc, req).await;
            assert_eq!(result.unwrap_err(), "inner failed", "{name}");
        }

        assert_eq!(log.calls(), 4);
        assert_eq!(log.unready_calls(), 0);
    }

    // ── Bodies larger than the scan limit ───────────────────────────────────

    /// The scan limit for the tests below.
    const SCAN_BYTES: usize = 64;

    /// Two forms larger than [`SCAN_BYTES`]: the token first, and the token
    /// last. Widgets put the token near the end of the form.
    fn oversized_forms() -> [String; 2] {
        let text = "x".repeat(4 * SCAN_BYTES);
        [
            format!("cf-turnstile-response=tok&text={text}"),
            format!("text={text}&cf-turnstile-response=tok"),
        ]
    }

    /// A urlencoded `POST /submit` with `form` as one chunk.
    fn form_request(form: &str) -> Request<Body> {
        form_request_with(Body::from(form.to_owned()))
    }

    /// A urlencoded `POST /submit` with `body`.
    fn form_request_with(body: Body) -> Request<Body> {
        Request::builder()
            .method("POST")
            .uri("/submit")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body)
            .unwrap()
    }

    /// A body that arrives as `chunks`. It has no size hint.
    fn streamed(chunks: Vec<Result<axum::body::Bytes, std::io::Error>>) -> Body {
        Body::from_stream(futures::stream::iter(chunks))
    }

    /// `form` in chunks of 7 bytes. Each chunk is smaller than the limit.
    fn small_chunks(form: &str) -> Body {
        streamed(
            form.as_bytes()
                .chunks(7)
                .map(|chunk| Ok(axum::body::Bytes::copy_from_slice(chunk)))
                .collect(),
        )
    }

    /// A body that declares `0` bytes and never sends one. Reading it hangs.
    struct DeclaredOnly(u64);

    impl http_body::Body for DeclaredOnly {
        type Data = axum::body::Bytes;
        type Error = std::convert::Infallible;

        fn poll_frame(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
            Poll::Pending
        }

        fn size_hint(&self) -> http_body::SizeHint {
            http_body::SizeHint::with_exact(self.0)
        }
    }

    fn assert_too_large(response: &Response<Body>, name: &str) {
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE, "{name}");
        assert_eq!(
            response.headers()[axum::http::header::CONTENT_TYPE],
            "application/problem+json",
            "{name}"
        );
    }

    #[tokio::test]
    async fn oversized_form_gets_413_before_inner() {
        let layer = challenging_layer().with_max_scan_bytes(SCAN_BYTES);
        let (mut svc, log) = probed(&layer, false);

        for (i, form) in oversized_forms().iter().enumerate() {
            let requests = [
                ("one chunk", form_request(form)),
                ("small chunks", form_request_with(small_chunks(form))),
            ];
            for (name, req) in requests {
                let response = drive(&mut svc, req).await.unwrap();
                assert_too_large(&response, &format!("form {i}, {name}"));
            }
        }
        assert_eq!(log.calls(), 0);
    }

    #[tokio::test]
    async fn declared_oversized_body_gets_413_without_a_read() {
        let layer = challenging_layer().with_max_scan_bytes(SCAN_BYTES);
        let (mut svc, log) = probed(&layer, false);
        let req = form_request_with(Body::new(DeclaredOnly(SCAN_BYTES as u64 + 1)));

        let response =
            tokio::time::timeout(std::time::Duration::from_secs(5), drive(&mut svc, req))
                .await
                .expect("the layer must not read a body declared over the limit")
                .unwrap();

        assert_too_large(&response, "declared");
        assert_eq!(log.calls(), 0);
    }

    #[tokio::test]
    async fn form_at_the_limit_reaches_inner_intact() {
        let layer = challenging_layer().with_max_scan_bytes(SCAN_BYTES);
        let (mut svc, log) = probed(&layer, false);
        let head = "cf-turnstile-response=tok&text=";
        let form = format!("{head}{}", "x".repeat(SCAN_BYTES - head.len()));
        assert_eq!(form.len(), SCAN_BYTES);
        let requests = [
            ("one chunk", form_request(&form)),
            ("small chunks", form_request_with(small_chunks(&form))),
        ];

        for (name, req) in requests {
            let response = drive(&mut svc, req).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{name}");
            assert_eq!(&body_of(response).await[..], form.as_bytes(), "{name}");
        }
        assert_eq!(log.calls(), 2);
        assert_eq!(log.unready_calls(), 0);
    }

    #[tokio::test]
    async fn provider_without_token_forwards_an_oversized_form_intact() {
        let layer =
            BotProtectionLayer::new(Arc::new(AlwaysPassProvider)).with_max_scan_bytes(SCAN_BYTES);
        let (mut svc, log) = probed(&layer, false);
        let [form, _] = oversized_forms();
        let requests = [
            ("one chunk", form_request(&form)),
            ("small chunks", form_request_with(small_chunks(&form))),
        ];

        for (name, req) in requests {
            let response = drive(&mut svc, req).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{name}");
            assert_eq!(&body_of(response).await[..], form.as_bytes(), "{name}");
        }
        assert_eq!(log.calls(), 2);
        assert_eq!(log.unready_calls(), 0);
    }

    #[tokio::test]
    async fn body_read_error_is_refused_before_inner() {
        let (mut svc, log) = probed(&challenging_layer(), false);
        let req = form_request_with(streamed(vec![
            Ok(axum::body::Bytes::from_static(
                b"cf-turnstile-response=tok&a=1",
            )),
            Err(std::io::Error::other("connection reset")),
        ]));

        let response = drive(&mut svc, req).await.unwrap();

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            log.calls(),
            0,
            "a part of a body must not reach the handler"
        );
    }

    #[tokio::test]
    async fn app_gives_413_for_an_oversized_form() {
        async fn text(
            axum::Form(form): axum::Form<std::collections::HashMap<String, String>>,
        ) -> String {
            form.get("text").cloned().unwrap_or_default()
        }
        // The framework sets the scan limit to the request size limit. This test does the same.
        let app = Router::new()
            .route("/submit", post(text))
            .layer(challenging_layer().with_max_scan_bytes(SCAN_BYTES))
            .layer(axum::extract::DefaultBodyLimit::max(SCAN_BYTES));

        let response = app
            .clone()
            .oneshot(form_request("cf-turnstile-response=tok&text=hi"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(&body_of(response).await[..], b"hi");

        for form in oversized_forms() {
            let response = app.clone().oneshot(form_request(&form)).await.unwrap();
            assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE, "{form}");
        }
    }
}
