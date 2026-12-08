//! The HTTP client.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use reqwest::Method;
use reqwest::header::HeaderMap;

use crate::config::RetryBudgetConfig;
use crate::retry_budget::RetryBudgets;

use super::budget::{RetrySettings, is_iroh_url, shared_retry_budgets};
use super::mock::{HttpMockRegistryExt, MockRegistry, SharedReqwestClient};
use super::request::{RedirectMode, RequestBuilder, pooled_redirect_policy};
use super::retry_policy::RetryPolicy;
use super::send::PinnedClients;

// ── Client ───────────────────────────────────────────────────────────────────

/// Traced outbound HTTP client with automatic retries and test-mock support.
///
/// Extracted from `AppState` via Axum's extractor machinery — declare it as a
/// handler parameter to get a pre-configured instance that respects
/// `[http.client]` config and, in test builds, intercepts requests against any
/// registered mocks.
///
/// ```rust,no_run
/// use autumn_web::prelude::*;
/// use autumn_web::http::Client;
///
/// #[get("/ping-upstream")]
/// async fn ping(client: Client) -> AutumnResult<&'static str> {
///     client.get("https://api.example.com/health").send().await?;
///     Ok("ok")
/// }
/// ```
///
/// You can also construct a standalone client outside of a handler:
///
/// ```rust
/// use autumn_web::http::Client;
///
/// let client = Client::new();
/// ```
#[derive(Clone)]
pub struct Client {
    pub(super) inner: reqwest::Client,
    /// Named alias — used to look up base URLs from config and to match mocks.
    pub(super) alias: Option<String>,
    /// Base URL prepended to relative paths.
    pub(super) base_url: Option<String>,
    /// Alias → base URL map loaded from `[http.client.base_urls]` config.
    pub(super) base_urls: HashMap<String, String>,
    pub(super) retry_policy: RetryPolicy,
    /// When present (test builds), matching requests bypass the network.
    pub(super) mock: Option<Arc<MockRegistry>>,
    /// Resilience configuration for circuit breakers.
    pub(super) resilience_config: Option<Arc<crate::config::ResilienceConfig>>,
    /// When present (a sim with a `SimNet`), calls go through the simulated
    /// network instead of the real one.
    pub(super) sim_net: Option<Arc<crate::sim::SimNet>>,
    /// Retry budgets and deadline header settings (issue #3058).
    pub(super) retry: RetrySettings,
    /// Source of retry jitter. `from_state` uses the app's entropy, so a sim
    /// seed replays the same delays.
    pub(super) entropy: Arc<dyn crate::entropy::Entropy>,
    /// Client-side adaptive throttle (issue #3068). `None` when off.
    pub(super) throttle: Option<Arc<crate::admission::AdaptiveThrottle>>,
    /// The iroh endpoint that `iroh://` URLs go through.
    pub(super) iroh: IrohLink,
    /// Clients of pinned sends, kept so repeat sends reuse a connection.
    pub(super) pinned_clients: PinnedClients,
}

/// The iroh endpoint a client sends `iroh://` requests through, and whether
/// it may call any peer. Empty without the `iroh` feature.
#[derive(Clone, Default)]
pub(super) struct IrohLink {
    #[cfg(feature = "iroh")]
    pub(super) node: Option<crate::iroh::IrohNode>,
    /// Set by [`Client::allow_any_iroh_peer`].
    #[cfg(feature = "iroh")]
    pub(super) any_peer: bool,
    /// On a request: its `iroh://` URL names a peer in the client's base
    /// URLs.
    #[cfg(feature = "iroh")]
    pub(super) named: bool,
}

/// The app-wide client-side throttle, so that every `Client::from_state`
/// shares one set of per-host counts (issue #3068). `config` is the setting
/// it was built from.
#[derive(Clone)]
pub struct SharedThrottle {
    throttle: Arc<crate::admission::AdaptiveThrottle>,
    config: crate::config::AdaptiveThrottleConfig,
}

/// Put the app-wide throttle in `state` when `[http.client.adaptive_throttle]`
/// is on.
pub fn install_shared_throttle(state: &crate::AppState, config: &crate::config::HttpClientConfig) {
    let _ = shared_throttle(state, config);
}

/// Serializes the replacement of the shared throttle.
pub(super) static THROTTLE_REPLACE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The app-wide throttle for the effective `config`, or `None` when it is
/// off. A `state_initializer` can replace the config after boot. If the
/// shared throttle was built from other settings, or there is none, a new
/// one replaces it, so that all clients share counts for the settings in
/// force.
pub(super) fn shared_throttle(
    state: &crate::AppState,
    config: &crate::config::HttpClientConfig,
) -> Option<Arc<crate::admission::AdaptiveThrottle>> {
    let settings = config.adaptive_throttle;
    if !settings.enabled {
        return None;
    }
    let current = || {
        state
            .extension::<SharedThrottle>()
            .filter(|shared| shared.config == settings)
            .map(|shared| Arc::clone(&shared.throttle))
    };
    if let Some(throttle) = current() {
        return Some(throttle);
    }
    // Replace under a lock and check again, so that concurrent first calls
    // after a config change share one throttle. Only this slow path locks.
    let _guard = THROTTLE_REPLACE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(throttle) = current() {
        return Some(throttle);
    }
    let throttle = throttle_from_config(config)?;
    state.insert_extension(SharedThrottle {
        throttle: Arc::clone(&throttle),
        config: settings,
    });
    Some(throttle)
}

/// A new throttle for `config`, or `None` when it is off.
pub(super) fn throttle_from_config(
    config: &crate::config::HttpClientConfig,
) -> Option<Arc<crate::admission::AdaptiveThrottle>> {
    let t = config.adaptive_throttle;
    t.enabled.then(|| {
        Arc::new(crate::admission::AdaptiveThrottle::new(
            t.k,
            Duration::from_secs(t.window_secs),
        ))
    })
}

/// The entropy a client without app state uses.
pub(super) fn os_entropy() -> Arc<dyn crate::entropy::Entropy> {
    Arc::new(crate::entropy::OsEntropy)
}

impl Client {
    /// Create a new client with default settings (30 s timeout, 3 retries on
    /// idempotent methods).
    #[must_use]
    pub fn new() -> Self {
        Self::with_timeout(Duration::from_secs(30))
    }

    /// Create a client with a custom per-request timeout.
    ///
    /// # Panics
    ///
    /// Panics if the underlying TLS backend cannot be initialised (should not
    /// happen with the framework `ring` config).
    #[must_use]
    pub fn with_timeout(timeout: Duration) -> Self {
        let inner = crate::reqwest_tls::client_builder()
            .timeout(timeout)
            .redirect(pooled_redirect_policy())
            .build()
            .expect("failed to build reqwest client");
        Self {
            inner,
            alias: None,
            base_url: None,
            base_urls: HashMap::new(),
            retry_policy: RetryPolicy {
                request_timeout: Some(timeout),
                ..RetryPolicy::default()
            },
            mock: None,
            resilience_config: None,
            sim_net: None,
            iroh: IrohLink::default(),
            retry: RetrySettings::standalone(),
            entropy: os_entropy(),
            throttle: None,
            pinned_clients: PinnedClients::default(),
        }
    }

    /// Build a bare `reqwest::Client` from `[http.client]` config.
    ///
    /// Used by `build_state` to create the single shared instance registered
    /// in `AppState` at server boot, and as the fallback when no shared client
    /// is available.
    ///
    /// # Panics
    ///
    /// Panics if the underlying TLS backend cannot be initialised.
    pub(crate) fn build_inner(config: &crate::config::HttpClientConfig) -> reqwest::Client {
        crate::reqwest_tls::client_builder()
            .timeout(Duration::from_secs(config.timeout_secs))
            .redirect(pooled_redirect_policy())
            .build()
            .expect("failed to build reqwest client")
    }

    /// Assemble a `Client` around an already-built `reqwest::Client` using the
    /// policy fields from `config`.  The caller supplies the inner client so
    /// the connection pool can be shared across requests.
    fn from_config_with_inner(
        inner: reqwest::Client,
        config: &crate::config::HttpClientConfig,
    ) -> Self {
        let timeout = Duration::from_secs(config.timeout_secs);
        Self {
            inner,
            alias: None,
            base_url: None,
            base_urls: config.base_urls.clone(),
            retry_policy: RetryPolicy {
                max_retries: config.max_retries,
                retry_idempotent_only: true,
                max_retry_after: Duration::from_secs(config.max_retry_after_secs),
                request_timeout: Some(timeout),
                max_backoff: Duration::from_millis(config.max_backoff_ms),
            },
            mock: None,
            resilience_config: None,
            sim_net: None,
            iroh: IrohLink::default(),
            // `from_config` and `from_state` set the budgets.
            retry: RetrySettings {
                budgets: None,
                send_deadline_header: config.send_deadline_header,
            },
            entropy: os_entropy(),
            throttle: throttle_from_config(config),
            pinned_clients: PinnedClients::default(),
        }
    }

    /// Assemble a `Client` with default policy around an already-built
    /// `reqwest::Client`.  Used when a shared inner client is available but
    /// no explicit `[http.client]` config is registered.
    fn with_inner(inner: reqwest::Client) -> Self {
        Self {
            inner,
            alias: None,
            base_url: None,
            base_urls: HashMap::new(),
            retry_policy: RetryPolicy::default(),
            mock: None,
            resilience_config: None,
            sim_net: None,
            iroh: IrohLink::default(),
            // `from_state` sets the budgets.
            retry: RetrySettings {
                budgets: None,
                send_deadline_header: true,
            },
            entropy: os_entropy(),
            throttle: None,
            pinned_clients: PinnedClients::default(),
        }
    }

    /// Create a client from `[http.client]` framework configuration.
    ///
    /// # Panics
    ///
    /// Panics if the underlying TLS backend cannot be initialised (should not
    /// happen with the framework `ring` config).
    #[must_use]
    pub fn from_config(config: &crate::config::HttpClientConfig) -> Self {
        let mut client = Self::from_config_with_inner(Self::build_inner(config), config);
        client.retry.budgets = config
            .retry_budget
            .enabled
            .then(|| Arc::new(RetryBudgets::new(&config.retry_budget)));
        client
    }

    /// Attach a mock registry (used by the test harness).
    pub(crate) fn with_mock(mut self, registry: Arc<MockRegistry>) -> Self {
        self.mock = Some(registry);
        self
    }

    /// Build a client from runtime application state.
    ///
    /// When the server was started via `AppBuilder`, a single `reqwest::Client`
    /// is registered in `AppState` at boot as a `SharedReqwestClient`.  This
    /// method clones that shared instance (O(1), preserves the connection pool)
    /// instead of constructing a new one, eliminating per-request TCP/TLS
    /// handshakes and DNS-resolver-spawn overhead.
    ///
    /// Falls back to `Self::new()` for detached or test state that does not
    /// carry a shared client.
    #[must_use]
    pub fn from_state(state: &crate::AppState) -> Self {
        let autumn_config = state.extension::<crate::config::AutumnConfig>();
        let config = state
            .extension::<crate::config::HttpConfig>()
            .or_else(|| autumn_config.as_ref().map(|c| Arc::new(c.http.clone())));

        // Reuse the shared inner client only if its baked-in timeout matches the config. A state
        // initializer can replace the config after `build_state`, and a stale inner client would
        // silently override the new timeout.
        let effective_timeout_secs = config.as_ref().map_or_else(
            || crate::config::HttpClientConfig::default().timeout_secs,
            |c| c.client.timeout_secs,
        );
        let shared = state.extension::<SharedReqwestClient>().and_then(|s| {
            if s.timeout_secs == effective_timeout_secs {
                Some(s.client.clone())
            } else {
                None
            }
        });

        let budget_config = config
            .as_ref()
            .map_or_else(RetryBudgetConfig::default, |cfg| {
                cfg.client.retry_budget.clone()
            });
        // One throttle for the whole app, so per-host counts add up.
        let throttle = config
            .as_ref()
            .and_then(|cfg| shared_throttle(state, &cfg.client));
        let mut client = match (config, shared) {
            (Some(cfg), Some(inner)) => Self::from_config_with_inner(inner, &cfg.client),
            (Some(cfg), None) => Self::from_config(&cfg.client),
            (None, Some(inner)) => Self::with_inner(inner),
            (None, None) => Self::new(),
        };

        // The extractor builds a new client per request, so the budgets live in the app state
        // and all requests of one app share them.
        client.retry.budgets = shared_retry_budgets(state, &budget_config);

        client.resilience_config = autumn_config.map(|c| Arc::new(c.resilience.clone()));

        if let Some(ext) = state.extension::<HttpMockRegistryExt>() {
            client = client.with_mock(ext.0.clone());
        }
        client.sim_net = state.extension::<crate::sim::SimNet>();
        client.throttle = throttle;
        #[cfg(feature = "iroh")]
        {
            client.iroh.node = state
                .extension::<crate::iroh::IrohNode>()
                .map(|node| (*node).clone());
        }
        // Retry jitter and the automatic key are not made again on capsule
        // replay, so they must not go on the capsule's random tape.
        let entropy = state.entropy_arc();
        client.entropy = entropy.unrecorded().unwrap_or(entropy);

        client
    }

    /// Return a clone of this client scoped to the named alias.
    ///
    /// When a `[http.client.base_urls]` entry exists for the alias the client
    /// will prepend that URL to all relative paths. Mocks registered for the
    /// alias via [`TestApp::http_mock`](crate::test::TestApp::http_mock) will
    /// match requests made through this named client.
    #[must_use]
    pub fn named(&self, alias: &str) -> Self {
        let base_url = self
            .base_urls
            .get(alias)
            .cloned()
            .or_else(|| self.base_url.clone());
        Self {
            inner: self.inner.clone(),
            alias: Some(alias.to_owned()),
            base_url,
            base_urls: self.base_urls.clone(),
            retry_policy: self.retry_policy.clone(),
            mock: self.mock.clone(),
            resilience_config: self.resilience_config.clone(),
            sim_net: self.sim_net.clone(),
            retry: self.retry.clone(),
            entropy: self.entropy.clone(),
            throttle: self.throttle.clone(),
            iroh: self.iroh.clone(),
            pinned_clients: self.pinned_clients.clone(),
        }
    }

    /// Set (or override) the base URL prepended to relative request paths.
    #[must_use]
    pub fn with_base_url(&self, base_url: impl Into<String>) -> Self {
        Self {
            inner: self.inner.clone(),
            alias: self.alias.clone(),
            base_url: Some(base_url.into()),
            base_urls: self.base_urls.clone(),
            retry_policy: self.retry_policy.clone(),
            mock: self.mock.clone(),
            resilience_config: self.resilience_config.clone(),
            sim_net: self.sim_net.clone(),
            retry: self.retry.clone(),
            entropy: self.entropy.clone(),
            throttle: self.throttle.clone(),
            iroh: self.iroh.clone(),
            pinned_clients: self.pinned_clients.clone(),
        }
    }

    /// Send `iroh://` requests through `node`.
    ///
    /// [`Client::from_state`] already uses the app's `[iroh]` endpoint. Use
    /// this for a client built without app state.
    #[cfg(feature = "iroh")]
    #[must_use]
    pub fn with_iroh(&self, node: crate::iroh::IrohNode) -> Self {
        let mut client = self.clone();
        client.iroh.node = Some(node);
        client
    }

    /// Let this client call any iroh peer.
    ///
    /// By default an `iroh://` request goes only to a peer the app named: an
    /// endpoint id in `[iroh] allowed_peers`, in `[http.client.base_urls]`,
    /// or in this client's base URL. A request carries this node's identity,
    /// so a URL that came from a user could otherwise reach any service that
    /// trusts this node. Call this only when the URL does not come from a
    /// user.
    #[cfg(feature = "iroh")]
    #[must_use]
    pub fn allow_any_iroh_peer(&self) -> Self {
        let mut client = self.clone();
        client.iroh.any_peer = true;
        client
    }

    /// Whether the `iroh://` URL `url` names a peer in this client's base
    /// URLs: `[http.client.base_urls]` or its own base URL.
    #[cfg(feature = "iroh")]
    fn names_iroh_peer(&self, url: &str) -> bool {
        let id = |text: &str| {
            reqwest::Url::parse(text)
                .ok()
                .and_then(|url| crate::iroh::IrohTarget::from_url(&url).ok())
                .map(|target| target.id)
        };
        let Some(wanted) = id(url) else {
            return false;
        };
        let names = |base: &str| is_iroh_url(base) && id(base) == Some(wanted);
        self.base_url.as_deref().is_some_and(names)
            || self.base_urls.values().any(|base| names(base))
    }

    fn build_request(&self, method: Method, url: impl AsRef<str>) -> RequestBuilder {
        let url_str = url.as_ref();
        let full_url = if url_str.starts_with("http://")
            || url_str.starts_with("https://")
            || is_iroh_url(url_str)
        {
            url_str.to_owned()
        } else if let Some(base) = &self.base_url {
            format!(
                "{}/{}",
                base.trim_end_matches('/'),
                url_str.trim_start_matches('/')
            )
        } else {
            url_str.to_owned()
        };

        #[cfg(feature = "iroh")]
        let iroh = IrohLink {
            named: is_iroh_url(&full_url) && self.names_iroh_peer(&full_url),
            ..self.iroh.clone()
        };
        #[cfg(not(feature = "iroh"))]
        let iroh = self.iroh.clone();
        RequestBuilder {
            client: self.inner.clone(),
            method,
            url: full_url,
            extra_headers: HeaderMap::new(),
            body: None,
            retry_policy: self.retry_policy.clone(),
            mock: self.mock.clone(),
            alias: self.alias.clone(),
            pending_error: None,
            resilience_config: self.resilience_config.clone(),
            redirect_mode: RedirectMode::Default,
            pin_addr: None,
            ssrf_safe: false,
            discard_response_body: false,
            breaker_scoped: false,
            sim_net: self.sim_net.clone(),
            forward_request_id: true,
            retry: self.retry.clone(),
            entropy: self.entropy.clone(),
            throttle: self.throttle.clone(),
            iroh,
            criticality: None,
            web_bot_auth: None,
            pinned_clients: self.pinned_clients.clone(),
        }
    }

    /// Build a `GET` request.
    #[must_use]
    pub fn get(&self, url: impl AsRef<str>) -> RequestBuilder {
        self.build_request(Method::GET, url)
    }
    /// Build a `POST` request.
    #[must_use]
    pub fn post(&self, url: impl AsRef<str>) -> RequestBuilder {
        self.build_request(Method::POST, url)
    }
    /// Build a `PUT` request.
    #[must_use]
    pub fn put(&self, url: impl AsRef<str>) -> RequestBuilder {
        self.build_request(Method::PUT, url)
    }
    /// Build a `PATCH` request.
    #[must_use]
    pub fn patch(&self, url: impl AsRef<str>) -> RequestBuilder {
        self.build_request(Method::PATCH, url)
    }
    /// Build a `DELETE` request.
    #[must_use]
    pub fn delete(&self, url: impl AsRef<str>) -> RequestBuilder {
        self.build_request(Method::DELETE, url)
    }

    /// Build a `HEAD` request.
    #[must_use]
    pub fn head(&self, url: impl AsRef<str>) -> RequestBuilder {
        self.build_request(Method::HEAD, url)
    }

    /// Build an SSRF-safe `GET` request.
    ///
    /// This is the composed safe path for fetching **untrusted** URLs. Before
    /// connecting it resolves the host **once**, validates every resolved IP
    /// against the built-in SSRF deny-list ([`is_blocked_ip`]) and rejects the
    /// request if *any* address is blocked. The connection is then pinned to the
    /// full set of validated addresses so reqwest cannot re-resolve the host
    /// (closing the DNS-rebinding / TOCTOU window) yet can still fall back across
    /// them in order if the first is unreachable. Redirects are followed manually up to
    /// `SSRF_SAFE_MAX_REDIRECTS` hops, re-running resolve→validate→pin on each
    /// hop; a hop that downgrades the scheme from `https` to `http` is rejected
    /// as defence-in-depth.
    ///
    /// The redirect count and per-hop validation honour a chained builder
    /// override (the built-in resolve→validate→pin and scheme-downgrade guards
    /// always apply):
    ///
    /// - by default, up to `SSRF_SAFE_MAX_REDIRECTS` hops are followed;
    /// - a chained [`no_redirect`](RequestBuilder::no_redirect) returns the
    ///   initial `3xx` verbatim — the initial URL is still resolved, validated
    ///   and pinned, but no redirect is followed;
    /// - a chained [`follow_redirects(max, validator)`](RequestBuilder::follow_redirects)
    ///   caps following at `max` hops (so `max == 0` turns the first `3xx` into
    ///   [`ClientError::TooManyRedirects`]) and additionally runs the caller's
    ///   `validator(&next)` on every hop, on top of the built-in guards.
    ///
    /// Like the test-mock path, this custom send path bypasses the process-wide
    /// circuit-breaker registry to avoid entangling per-URL SSRF fetches with
    /// the shared per-host breaker state.
    ///
    /// **Env proxies are bypassed.** Each pinned per-hop client is built with
    /// `.no_proxy()`, so `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` are ignored
    /// and the socket connects directly to the validated/pinned address. This is
    /// required for the pin to hold: reqwest checks proxy interception before the
    /// connector where the `resolve()` override applies, so a configured proxy
    /// would otherwise receive the request and re-resolve the host — reopening
    /// the DNS-rebinding / SSRF window this API closes.
    ///
    /// **Cannot be combined with [`pin_to`](RequestBuilder::pin_to).** This path
    /// performs its own per-hop resolve→validate→pin and never reads the
    /// `pin_to` address, so an explicit pin would be silently ignored. Chaining
    /// the two is therefore rejected at send time with
    /// [`ClientError::PinNotAllowedWithSsrfSafe`]. Use `pin_to` alone for a
    /// caller-chosen fixed address, or `get_ssrf_safe` alone for guarded
    /// automatic per-hop pinning.
    ///
    /// [`is_blocked_ip`]: super::ssrf::is_blocked_ip
    /// [`ClientError::TooManyRedirects`]: super::error::ClientError::TooManyRedirects
    /// [`ClientError::PinNotAllowedWithSsrfSafe`]: super::error::ClientError::PinNotAllowedWithSsrfSafe
    #[must_use]
    pub fn get_ssrf_safe(&self, url: impl Into<String>) -> RequestBuilder {
        self.build_request(Method::GET, url.into()).ssrf_safe()
    }
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

impl axum::extract::FromRequestParts<crate::AppState> for Client {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        _parts: &mut http::request::Parts,
        state: &crate::AppState,
    ) -> Result<Self, std::convert::Infallible> {
        Ok(Self::from_state(state))
    }
}
