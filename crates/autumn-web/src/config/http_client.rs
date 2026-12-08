//! The `[http_client]` section: retry budget and adaptive throttle.

#[cfg(feature = "http-client")]
use serde::Deserialize;

use super::AutumnConfig;
#[cfg(feature = "http-client")]
use super::error::ConfigError;

/// Configuration for the outbound HTTP client (`[http.client]` in `autumn.toml`).
///
/// # Example `autumn.toml`
///
/// ```toml
/// [http.client]
/// timeout_secs = 30
/// max_retries  = 3
///
/// [http.client.base_urls]
/// stripe   = "https://api.stripe.com"
/// sendgrid = "https://api.sendgrid.com"
/// ```
#[cfg(feature = "http-client")]
#[derive(Debug, Clone, Deserialize)]
pub struct HttpClientConfig {
    /// Per-request timeout in seconds. Default: 30.
    #[serde(default = "default_http_timeout_secs")]
    pub timeout_secs: u64,

    /// Maximum retry attempts for transient failures on idempotent methods.
    /// Default: 3 (four total attempts).
    #[serde(default = "default_http_max_retries")]
    pub max_retries: u32,

    /// Cap on a `Retry-After` hint, in seconds. Default: 10. The wait is
    /// also at most the backoff plus 5 s (issue #3054), so a value above 5
    /// has no effect.
    #[serde(default = "default_http_max_retry_after_secs")]
    pub max_retry_after_secs: u64,

    /// Cap on the jittered retry backoff in milliseconds. Default: 20 000.
    /// See [`crate::backoff`].
    #[serde(default = "default_http_max_backoff_ms")]
    pub max_backoff_ms: u64,

    /// Named base URL aliases, e.g. `stripe = "https://api.stripe.com"`.
    ///
    /// A [`Client`](crate::http_client::Client) configured with `.named("stripe")` will
    /// prepend this URL to relative request paths and match against mocks
    /// registered for that alias via
    /// [`TestApp::http_mock`](crate::test::TestApp::http_mock).
    #[serde(default)]
    pub base_urls: std::collections::HashMap<String, String>,

    /// Send the time left of the request deadline downstream in the
    /// `x-autumn-deadline-ms` header. The client sends it only when a deadline
    /// is set. Default: `true`.
    #[serde(default = "default_http_send_deadline_header")]
    pub send_deadline_header: bool,

    /// Retry budget (`[http.client.retry_budget]`). See
    /// [`RetryBudgetConfig`].
    #[serde(default)]
    pub retry_budget: RetryBudgetConfig,

    /// Client-side adaptive throttling per host (issue #3068). Off by
    /// default. See [`AdaptiveThrottleConfig`].
    #[serde(default)]
    pub adaptive_throttle: AdaptiveThrottleConfig,
}

/// Retry budget settings (`[http.client.retry_budget]`, issue #3058).
///
/// The outbound client keeps a token bucket for each upstream host. A retry
/// takes tokens. Each first attempt adds `retry_ratio x transient_cost`
/// tokens. A first attempt never waits for tokens. See the
/// [timeouts and budgets guide](https://github.com/autumn-foundation/autumn/blob/trunk/docs/guide/timeouts-and-budgets.md).
///
/// ```toml
/// [http.client.retry_budget]
/// enabled = true
/// capacity = 500
/// transient_cost = 14
/// throttling_cost = 5
/// retry_ratio = 0.1
/// ```
#[cfg(feature = "http-client")]
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RetryBudgetConfig {
    /// Use the retry budget. Default: `true`.
    #[serde(default = "default_retry_budget_enabled")]
    pub enabled: bool,
    /// Tokens in a full bucket. Default: 500.
    #[serde(default = "default_retry_budget_capacity")]
    pub capacity: u32,
    /// Tokens for a retry after a `5xx`, a connect error or a timeout.
    /// Default: 14.
    #[serde(default = "default_retry_budget_transient_cost")]
    pub transient_cost: u32,
    /// Tokens for a retry after a `429`. Default: 5.
    #[serde(default = "default_retry_budget_throttling_cost")]
    pub throttling_cost: u32,
    /// The share of requests that can retry a transient failure when the
    /// bucket is empty. Default: 0.1 (10 %).
    #[serde(default = "default_retry_budget_retry_ratio")]
    pub retry_ratio: f64,
}

#[cfg(feature = "http-client")]
pub(super) const fn default_http_send_deadline_header() -> bool {
    true
}

#[cfg(feature = "http-client")]
pub(super) const fn default_retry_budget_enabled() -> bool {
    true
}

#[cfg(feature = "http-client")]
pub(super) const fn default_retry_budget_capacity() -> u32 {
    500
}

#[cfg(feature = "http-client")]
pub(super) const fn default_retry_budget_transient_cost() -> u32 {
    14
}

#[cfg(feature = "http-client")]
pub(super) const fn default_retry_budget_throttling_cost() -> u32 {
    5
}

#[cfg(feature = "http-client")]
pub(super) const fn default_retry_budget_retry_ratio() -> f64 {
    0.1
}

#[cfg(feature = "http-client")]
impl RetryBudgetConfig {
    /// Reject a ratio outside `0.0..=1.0` and a cost of zero, which would
    /// allow unlimited retries. A disabled budget uses none of these values,
    /// so it is not checked.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Validation`] that names the bad key.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if !self.enabled {
            return Ok(());
        }
        if !(0.0..=1.0).contains(&self.retry_ratio) {
            return Err(ConfigError::Validation(format!(
                "http.client.retry_budget.retry_ratio must be in 0.0..=1.0, got {}",
                self.retry_ratio
            )));
        }
        if self.transient_cost == 0 || self.throttling_cost == 0 {
            return Err(ConfigError::Validation(
                "http.client.retry_budget costs must be 1 or more; set enabled = false \
                 to turn the budget off"
                    .to_owned(),
            ));
        }
        Ok(())
    }
}

#[cfg(feature = "http-client")]
impl Default for RetryBudgetConfig {
    fn default() -> Self {
        Self {
            enabled: default_retry_budget_enabled(),
            capacity: default_retry_budget_capacity(),
            transient_cost: default_retry_budget_transient_cost(),
            throttling_cost: default_retry_budget_throttling_cost(),
            retry_ratio: default_retry_budget_retry_ratio(),
        }
    }
}

/// `[http.client.adaptive_throttle]`: Google SRE client-side throttling.
///
/// When a host rejects too many recent attempts (`429` or `503`, or no
/// response), the client rejects new attempts to that host locally with
/// probability `max(0, (requests − k × accepts) / (requests + 1))`. The
/// error is [`ClientError::ThrottledLocally`](crate::http_client::ClientError::ThrottledLocally).
///
/// ```toml
/// [http.client.adaptive_throttle]
/// enabled = true
/// k = 2.0            # reject once accepts fall below 1/k of requests
/// window_secs = 120
/// ```
#[cfg(feature = "http-client")]
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct AdaptiveThrottleConfig {
    /// Turn the throttle on. Default: `false`.
    #[serde(default)]
    pub enabled: bool,
    /// The multiplier `K`. At least 1.0. Default: 2.0.
    #[serde(default = "default_throttle_k")]
    pub k: f64,
    /// The sliding window, in seconds. At least 1. Default: 120.
    #[serde(default = "default_throttle_window_secs")]
    pub window_secs: u64,
}

#[cfg(feature = "http-client")]
pub(super) const fn default_throttle_k() -> f64 {
    2.0
}

#[cfg(feature = "http-client")]
pub(super) const fn default_throttle_window_secs() -> u64 {
    120
}

#[cfg(feature = "http-client")]
impl Default for AdaptiveThrottleConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            k: default_throttle_k(),
            window_secs: default_throttle_window_secs(),
        }
    }
}

#[cfg(feature = "http-client")]
impl AdaptiveThrottleConfig {
    /// Check the settings.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Validation`] when `k < 1.0` or
    /// `window_secs == 0`.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if !(self.k >= 1.0 && self.k.is_finite()) {
            return Err(ConfigError::Validation(format!(
                "http.client.adaptive_throttle.k = {} must be a number >= 1.0: a smaller k \
                 rejects calls to a healthy host",
                self.k
            )));
        }
        if self.window_secs == 0 {
            return Err(ConfigError::Validation(
                "http.client.adaptive_throttle.window_secs must be at least 1".to_owned(),
            ));
        }
        Ok(())
    }
}

#[cfg(feature = "http-client")]
pub(super) const fn default_http_timeout_secs() -> u64 {
    30
}

#[cfg(feature = "http-client")]
pub(super) const fn default_http_max_retries() -> u32 {
    3
}

#[cfg(feature = "http-client")]
pub(super) const fn default_http_max_retry_after_secs() -> u64 {
    10
}

#[cfg(feature = "http-client")]
pub(super) const fn default_http_max_backoff_ms() -> u64 {
    crate::backoff::DEFAULT_HTTP_MAX_BACKOFF_MS
}

#[cfg(feature = "http-client")]
impl Default for HttpClientConfig {
    fn default() -> Self {
        Self {
            timeout_secs: default_http_timeout_secs(),
            max_retries: default_http_max_retries(),
            max_retry_after_secs: default_http_max_retry_after_secs(),
            max_backoff_ms: default_http_max_backoff_ms(),
            base_urls: std::collections::HashMap::new(),
            send_deadline_header: default_http_send_deadline_header(),
            retry_budget: RetryBudgetConfig::default(),
            adaptive_throttle: AdaptiveThrottleConfig::default(),
        }
    }
}

impl axum::extract::FromRequestParts<crate::AppState> for AutumnConfig {
    type Rejection = crate::AutumnError;

    async fn from_request_parts(
        _parts: &mut http::request::Parts,
        state: &crate::AppState,
    ) -> Result<Self, Self::Rejection> {
        state
            .extension::<Self>()
            .as_deref()
            .cloned()
            .ok_or_else(|| crate::AutumnError::service_unavailable_msg("Config is not available"))
    }
}
