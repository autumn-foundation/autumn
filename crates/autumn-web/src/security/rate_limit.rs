//! Rate limiting middleware.
//!
//! Protects endpoints from abuse by applying a per-client token bucket.
//! The bucket key defaults to client IP and can be changed to
//! authenticated principal or API bearer token via [`KeyStrategy`].
//! Requests that exhaust their bucket receive `429 Too Many Requests`
//! in Problem Details format (RFC 9457) with `Retry-After` and
//! `X-RateLimit-*` headers.
//!
//! # Key strategies
//!
//! | Strategy | Key source | Fallback |
//! |----------|-----------|---------|
//! | `ip` (default) | Connection peer / `X-Forwarded-For` | — |
//! | `api_token` | `Authorization: Bearer <token>` | client IP |
//! | `authenticated_principal` | [`RateLimitPrincipal`] extension | client IP |
//!
//! A public IPv6 client is counted by its /64 network, because one client can
//! use every address in it.
//!
//! # Tiered quotas
//!
//! Register named tiers in `autumn.toml` and map principals to tiers via
//! [`RateLimitLayer::with_tier_hook`]. Callers not assigned a tier use the
//! top-level `requests_per_second` / `burst` defaults.
//!
//! # Per-path overrides
//!
//! Call [`RateLimitLayer::with_path_override`] to apply stricter or laxer
//! limits on specific URL paths without disabling the global limiter.
//!
//! # Backends
//!
//! - `"memory"` (default): in-process LRU, zero-config for development.
//! - `"redis"`: shared atomic bucket across replicas (requires `redis` feature).
//!
//! # Configuration
//!
//! ```toml
//! [security.rate_limit]
//! enabled = true
//! requests_per_second = 10.0
//! burst = 20
//! key_strategy = "authenticated_principal"
//!
//! [security.rate_limit.tiers.free]
//! requests_per_second = 1.0
//! burst = 10
//!
//! [security.rate_limit.tiers.pro]
//! requests_per_second = 10.0
//! burst = 100
//!
//! # Multi-replica: share the budget across all pods
//! backend = "redis"
//! on_backend_failure = "fail_open"
//!
//! [security.rate_limit.redis]
//! url = "redis://redis:6379"
//! key_prefix = "myapp:rate_limit"
//! ```

// autumn-determinism-gate: production code in this module must read time and
// mint identifiers through the framework's injected seams (ClockSource /
// Entropy), never `Instant::now()` / `Timestamp::now()` / `SystemTime::now()` /
// `Uuid::new_v4()` directly. See CONTRIBUTING.md "Determinism seam gate"
// (issue #1797). Justify exceptions with
// #[allow(clippy::disallowed_methods, reason = "…")] at the narrowest scope.
#![cfg_attr(not(test), deny(clippy::disallowed_methods))]

use lru::LruCache;
use std::future::Future;
use std::net::{IpAddr, Ipv6Addr};
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use crate::time::{ClockSource, SystemClock, Timestamp};
use axum::http::{HeaderMap, HeaderValue, Request, Response, StatusCode};
use http::header::{CONTENT_TYPE, HeaderName, RETRY_AFTER};
use tower::{Layer, Service};

#[cfg(feature = "redis")]
use super::config::RateLimitBackendFailure;
use super::config::{
    KeyStrategy, RateLimitBackend, RateLimitConfig, RateLimitTierConfig, TrustedProxiesConfig,
};
use super::trusted_proxies::ProxyResolver;

const X_RATELIMIT_LIMIT: HeaderName = HeaderName::from_static("x-ratelimit-limit");
const X_RATELIMIT_REMAINING: HeaderName = HeaderName::from_static("x-ratelimit-remaining");
const X_RATELIMIT_RESET: HeaderName = HeaderName::from_static("x-ratelimit-reset");

/// A header value holding `n` in decimal: the same bytes as
/// `HeaderValue::from(n)`, in one allocation of exactly that length.
///
/// `HeaderValue::from(integer)` reserves room for the type's longest rendering
/// and then freezes the buffer, which costs a second allocation whenever the
/// number is shorter than that. The quota headers always are: a ten-digit Unix
/// time in a twenty-byte reservation, a small count in a ten-byte one.
fn decimal_header_value(n: u64) -> HeaderValue {
    /// Decimal digits in `u64::MAX`.
    const MAX_DIGITS: usize = 20;

    let mut buf = [0_u8; MAX_DIGITS];
    let mut start = MAX_DIGITS;
    let mut rest = n;
    // Least significant digit first, written from the end of the buffer.
    for slot in buf.iter_mut().rev() {
        // `rest % 10` is a single decimal digit.
        #[allow(clippy::cast_possible_truncation)]
        let digit = (rest % 10) as u8;
        *slot = b'0' + digit;
        start -= 1;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    // ASCII digits are always a valid header value.
    HeaderValue::from_bytes(&buf[start..]).unwrap_or_else(|_| HeaderValue::from(n))
}

// ── Public extension types ────────────────────────────────────────────────────

/// Request extension inserted by auth middleware to identify the authenticated
/// principal for rate-limit keying.
///
/// Auth middleware that wants to participate in principal-keyed rate limiting
/// should insert this type into the request extensions before the rate limiter
/// runs. The value is typically the user ID or session principal ID.
///
/// ```rust,ignore
/// // In auth middleware:
/// req.extensions_mut().insert(RateLimitPrincipal(user_id.to_string().into()));
/// ```
///
/// When `key_strategy = "authenticated_principal"` and this extension is absent,
/// the limiter falls back to IP-based keying so unauthenticated callers are
/// never silently unbounded.
#[derive(Clone, Debug)]
pub struct RateLimitPrincipal(pub crate::auth::PrincipalId);

/// Per-path rate limit override.
///
/// Apply a stricter or laxer limit on a specific URL prefix without disabling
/// the global rate limiter. Register via [`RateLimitLayer::with_path_override`].
///
/// `None` fields inherit from the global config.
///
/// ```rust,ignore
/// let layer = RateLimitLayer::from_config(&config)
///     .with_path_override("/api/free", RateLimitOverride { burst: Some(5), requests_per_second: Some(1.0) });
/// ```
#[derive(Clone, Debug)]
pub struct RateLimitOverride {
    /// Override `requests_per_second` for this path prefix. `None` uses the global value.
    pub requests_per_second: Option<f64>,
    /// Override `burst` for this path prefix. `None` uses the global value.
    pub burst: Option<u32>,
}

// ── Decision ──────────────────────────────────────────────────────────────────

/// Outcome of consuming one token from a bucket.
#[derive(Debug, Clone, Copy)]
enum Decision {
    Allowed {
        remaining: u32,
        /// Unix timestamp (seconds) of when the bucket will be available again.
        reset_at_unix: u64,
    },
    Denied {
        retry_after_secs: u64,
        /// Unix timestamp (seconds) of when the next token will be available.
        reset_at_unix: u64,
    },
}

// ── In-memory bucket store ────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy)]
struct Bucket {
    tokens: f64,
    /// Wall-clock instant of the last refill, read from the injected
    /// [`ClockSource`]. Stored as a [`Timestamp`] (rather than a monotonic
    /// `Instant`) so deterministic test/sim clocks can drive refill under
    /// virtual time.
    last_refill: Timestamp,
}

/// Per-key token bucket state stored in-process.
#[derive(Debug)]
struct MemoryStore {
    buckets: Arc<Mutex<LruCache<String, Bucket>>>,
}

impl Clone for MemoryStore {
    fn clone(&self) -> Self {
        Self {
            buckets: Arc::clone(&self.buckets),
        }
    }
}

impl MemoryStore {
    fn new() -> Self {
        Self {
            buckets: Arc::new(Mutex::new(LruCache::new(
                NonZeroUsize::new(10_000).expect("10_000 is non-zero"),
            ))),
        }
    }

    #[allow(clippy::significant_drop_tightening)]
    fn decide(&self, key: &str, now: Timestamp, burst: f64, refill_per_sec: f64) -> Decision {
        // From the injected clock, not `SystemTime::now()`, so a test clock drives the headers.
        let now_unix = u64::try_from(now.as_second()).unwrap_or(0);

        let tokens_after = {
            let mut buckets = match self.buckets.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };

            // Probe by `&str` so only a first-seen key is copied into a `String`.
            let bucket = buckets.get_or_insert_mut_ref(key, || Bucket {
                tokens: burst,
                last_refill: now,
            });

            // A backwards wall-clock jump yields no refill, matching the Lua's `math.max(0, …)`.
            let elapsed = std::time::Duration::try_from(now.duration_since(bucket.last_refill))
                .unwrap_or(std::time::Duration::ZERO)
                .as_secs_f64();
            bucket.tokens = elapsed.mul_add(refill_per_sec, bucket.tokens).min(burst);
            bucket.last_refill = now;

            if bucket.tokens >= 1.0 {
                bucket.tokens -= 1.0;
                Ok(bucket.tokens)
            } else {
                Err(bucket.tokens)
            }
        };

        match tokens_after {
            Ok(remaining_tokens) => {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let remaining = remaining_tokens.floor() as u32;
                // Under one token left means the next request is denied: report
                // when the next token arrives so clients can back off.
                let reset_at_unix = if remaining_tokens < 1.0 {
                    let secs_to_next = ((1.0 - remaining_tokens) / refill_per_sec).ceil().max(1.0);
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    {
                        now_unix + secs_to_next as u64
                    }
                } else {
                    now_unix
                };
                Decision::Allowed {
                    remaining,
                    reset_at_unix,
                }
            }
            Err(current_tokens) => {
                let deficit = 1.0 - current_tokens;
                let secs = (deficit / refill_per_sec).ceil().max(1.0);
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let retry_after_secs = secs as u64;
                Decision::Denied {
                    retry_after_secs,
                    reset_at_unix: now_unix + retry_after_secs,
                }
            }
        }
    }
}

// ── Redis bucket store ────────────────────────────────────────────────────────

#[cfg(feature = "redis")]
const RATE_LIMIT_LUA: &str = include_str!("rate_limit.lua");

/// The token-bucket script, built once. `Script::new` copies the source and
/// SHA-1-hashes it, and both results are identical on every call. `Script` is
/// immutable, so one shared instance serves every `RedisStore`: `invoke_async`
/// still `EVALSHA`s it and re-`LOAD`s it on `NOSCRIPT`, exactly as a per-call
/// instance did.
#[cfg(feature = "redis")]
static RATE_LIMIT_SCRIPT: std::sync::LazyLock<redis::Script> =
    std::sync::LazyLock::new(|| redis::Script::new(RATE_LIMIT_LUA));

#[cfg(feature = "redis")]
struct RedisStore {
    connection: redis::aio::ConnectionManager,
    key_prefix: String,
    failure_mode: RateLimitBackendFailure,
    /// Set to `true` once on the first Redis error; reset when it recovers.
    outage_logged: Arc<std::sync::atomic::AtomicBool>,
    /// Injected wall-clock; supplies the timestamp handed to the Lua script and
    /// the reset/retry-after header values. Defaults to [`SystemClock`].
    clock: Arc<dyn ClockSource>,
}

#[cfg(feature = "redis")]
impl Clone for RedisStore {
    fn clone(&self) -> Self {
        Self {
            connection: self.connection.clone(),
            key_prefix: self.key_prefix.clone(),
            failure_mode: self.failure_mode,
            outage_logged: Arc::clone(&self.outage_logged),
            clock: Arc::clone(&self.clock),
        }
    }
}

#[cfg(feature = "redis")]
impl std::fmt::Debug for RedisStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RedisStore")
            .field("key_prefix", &self.key_prefix)
            .field("failure_mode", &self.failure_mode)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "redis")]
impl RedisStore {
    fn new(
        connection: redis::aio::ConnectionManager,
        key_prefix: String,
        failure_mode: RateLimitBackendFailure,
        clock: Arc<dyn ClockSource>,
    ) -> Self {
        Self {
            connection,
            key_prefix,
            failure_mode,
            outage_logged: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            clock,
        }
    }

    async fn decide(&self, key: &str, burst: f64, refill_per_sec: f64) -> Option<Decision> {
        let now_unix = crate::time::clock_unix_secs(self.clock.as_ref());

        // `{key_prefix}:{key}`, sized up front instead of growing like `format!`.
        let mut redis_key = String::with_capacity(self.key_prefix.len() + 1 + key.len());
        redis_key.push_str(&self.key_prefix);
        redis_key.push(':');
        redis_key.push_str(key);
        let now_ms = crate::time::clock_unix_duration(self.clock.as_ref()).as_millis();

        let result: redis::RedisResult<Vec<i64>> = {
            let mut conn = self.connection.clone();
            RATE_LIMIT_SCRIPT
                .key(&redis_key)
                .arg(burst)
                .arg(refill_per_sec)
                .arg(i64::try_from(now_ms).unwrap_or(i64::MAX))
                .invoke_async(&mut conn)
                .await
        };

        match result {
            Ok(values) if values.len() == 3 => {
                // Re-arm the outage warning now that Redis answers again.
                self.outage_logged
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                let allowed = values[0] == 1;
                if allowed {
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let remaining = values[1] as u32;
                    Some(Decision::Allowed {
                        remaining,
                        reset_at_unix: now_unix,
                    })
                } else {
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let retry_after_secs = values[2].max(1) as u64;
                    Some(Decision::Denied {
                        retry_after_secs,
                        reset_at_unix: now_unix + retry_after_secs,
                    })
                }
            }
            Err(err) => {
                // Emit one warning per outage, not per request.
                if !self
                    .outage_logged
                    .swap(true, std::sync::atomic::Ordering::Relaxed)
                {
                    tracing::warn!(
                        error = %err,
                        key_prefix = %self.key_prefix,
                        "rate-limit Redis backend unavailable; \
                         switching to on_backend_failure posture"
                    );
                }
                match self.failure_mode {
                    RateLimitBackendFailure::FailOpen => None,
                    RateLimitBackendFailure::FailClosed => Some(Decision::Denied {
                        retry_after_secs: 1,
                        reset_at_unix: now_unix + 1,
                    }),
                }
            }
            Ok(values) => {
                // Unexpected script return shape — treat as backend error.
                if !self
                    .outage_logged
                    .swap(true, std::sync::atomic::Ordering::Relaxed)
                {
                    tracing::warn!(
                        ?values,
                        key_prefix = %self.key_prefix,
                        "rate-limit Redis backend: unexpected script return value; \
                         switching to on_backend_failure posture"
                    );
                }
                match self.failure_mode {
                    RateLimitBackendFailure::FailOpen => None,
                    RateLimitBackendFailure::FailClosed => Some(Decision::Denied {
                        retry_after_secs: 1,
                        reset_at_unix: now_unix + 1,
                    }),
                }
            }
        }
    }
}

// ── Backend enum ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
enum BucketBackend {
    Memory(MemoryStore),
    #[cfg(feature = "redis")]
    Redis(RedisStore),
}

impl BucketBackend {
    /// Point this backend at a different clock. The in-memory store reads `now`
    /// per-call (passed into `decide`), so only the Redis store — which holds
    /// its own clock handle — needs updating.
    #[cfg_attr(
        not(feature = "redis"),
        allow(
            clippy::needless_pass_by_ref_mut,
            clippy::needless_pass_by_value,
            unused_variables
        )
    )]
    fn set_clock(&mut self, clock: Arc<dyn ClockSource>) {
        match self {
            Self::Memory(_) => {}
            #[cfg(feature = "redis")]
            Self::Redis(store) => store.clock = clock,
        }
    }
}

// ── Limiter (shared state) ────────────────────────────────────────────────────

#[allow(clippy::type_complexity)]
struct TierHookFn(Arc<dyn Fn(&str) -> Option<String> + Send + Sync>);

impl TierHookFn {
    fn call(&self, key: &str) -> Option<String> {
        (self.0)(key)
    }
}

impl Clone for TierHookFn {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl std::fmt::Debug for TierHookFn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TierHookFn")
    }
}

/// Shared rate limiter state.
struct Limiter {
    refill_per_sec: f64,
    burst: f64,
    burst_header: HeaderValue,
    resolver: Arc<ProxyResolver>,
    key_strategy: KeyStrategy,
    tiers: Arc<std::collections::HashMap<String, RateLimitTierConfig>>,
    tier_hook: Option<TierHookFn>,
    path_overrides: Vec<(String, RateLimitOverride)>,
    backend: BucketBackend,
    /// Whether this limiter honors the [`RateLimitExempt`] request marker. Only
    /// the framework's own default limiter sets this: it shares a bucket with the
    /// MCP `/mcp` envelope limiter, so a `tools/call` it already counted there
    /// must not be charged twice in the dispatch pipeline. User-installed
    /// limiters (e.g. an `AppBuilder::layer(RateLimitLayer::with_path_override(..))`)
    /// leave it `false` so an MCP replay still consumes their route-specific
    /// bucket, exactly as the equivalent direct HTTP call would.
    honors_mcp_exempt: bool,
    /// Injected wall-clock driving token refill. Defaults to [`SystemClock`]
    /// (byte-identical to the pre-injection behavior); the production
    /// construction sites in `router.rs` swap in `AppState`'s clock via
    /// [`RateLimitLayer::with_clock`] so deterministic sim tests can exhaust and
    /// refill buckets under virtual time.
    clock: Arc<dyn ClockSource>,
}

impl std::fmt::Debug for Limiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Limiter")
            .field("refill_per_sec", &self.refill_per_sec)
            .field("burst", &self.burst)
            .field("burst_header", &self.burst_header)
            .field("resolver", &self.resolver)
            .field("key_strategy", &self.key_strategy)
            .field("tiers", &self.tiers)
            .field("tier_hook", &self.tier_hook)
            .field("path_overrides", &self.path_overrides)
            .field("backend", &self.backend)
            .field("honors_mcp_exempt", &self.honors_mcp_exempt)
            .finish_non_exhaustive()
    }
}

impl Limiter {
    fn from_config(config: &RateLimitConfig) -> Self {
        Self::from_config_with_resolver(config, None)
    }

    fn from_config_with_resolver(
        config: &RateLimitConfig,
        top_level_resolver: Option<ProxyResolver>,
    ) -> Self {
        Self::from_config_with_resolver_and_clock(config, top_level_resolver, Arc::new(SystemClock))
    }

    fn from_config_with_resolver_and_clock(
        config: &RateLimitConfig,
        top_level_resolver: Option<ProxyResolver>,
        clock: Arc<dyn ClockSource>,
    ) -> Self {
        let burst = f64::from(config.burst.max(1));
        let refill_per_sec = config.requests_per_second.max(f64::MIN_POSITIVE);
        let burst_header = HeaderValue::from(config.burst.max(1));

        if top_level_resolver.is_none()
            && (config.trust_forwarded_headers || !config.trusted_proxies.is_empty())
        {
            tracing::warn!(
                "security.rate_limit.trust_forwarded_headers and \
                 security.rate_limit.trusted_proxies are deprecated. \
                 Configure [security.trusted_proxies] instead and the \
                 rate limiter will use the shared policy automatically."
            );
        }

        // Without a top-level resolver, honor the deprecated rate-limit-scoped fields.
        let resolver = top_level_resolver.unwrap_or_else(|| {
            ProxyResolver::from_config(&TrustedProxiesConfig {
                ranges: config.trusted_proxies.clone(),
                trusted_hops: None,
                trust_forwarded_headers: config.trust_forwarded_headers,
            })
        });

        let backend = Self::build_backend(config, &clock);

        Self {
            refill_per_sec,
            burst,
            burst_header,
            resolver: Arc::new(resolver),
            key_strategy: config.key_strategy,
            tiers: Arc::new(config.tiers.clone()),
            tier_hook: None,
            path_overrides: Vec::new(),
            backend,
            honors_mcp_exempt: false,
            clock,
        }
    }

    fn build_backend(
        config: &RateLimitConfig,
        #[cfg_attr(not(feature = "redis"), allow(unused_variables))] clock: &Arc<dyn ClockSource>,
    ) -> BucketBackend {
        if config.backend == RateLimitBackend::Redis {
            #[cfg(not(feature = "redis"))]
            {
                tracing::warn!(
                    "rate-limit backend = \"redis\" requires the `redis` cargo feature; \
                     falling back to memory. Enable the feature or set backend = \"memory\"."
                );
                return BucketBackend::Memory(MemoryStore::new());
            }
        }
        #[cfg(feature = "redis")]
        if config.backend == RateLimitBackend::Redis {
            if let Some(url) = config.redis.url.as_deref().filter(|u| !u.trim().is_empty()) {
                match crate::redis_tls::open_client(url) {
                    Ok(client) => {
                        match redis::aio::ConnectionManager::new_lazy_with_config(
                            client,
                            redis::aio::ConnectionManagerConfig::new(),
                        ) {
                            Ok(conn) => {
                                return BucketBackend::Redis(RedisStore::new(
                                    conn,
                                    config.redis.key_prefix.clone(),
                                    config.on_backend_failure,
                                    Arc::clone(clock),
                                ));
                            }
                            Err(err) => {
                                tracing::warn!(
                                    error = %err,
                                    // A managed Redis carries its access key in
                                    // the URL (#2172).
                                    url = %crate::redis_tls::redact_url(url),
                                    "rate-limit Redis backend: failed to create \
                                     connection manager; falling back to memory"
                                );
                            }
                        }
                    }
                    Err(err) => {
                        // No `url` field: an unparseable URL may defeat the
                        // redactor, and the error text names the problem
                        // without echoing the value (#2172).
                        tracing::warn!(
                            error = %err,
                            "rate-limit Redis backend: invalid Redis URL; \
                             falling back to memory"
                        );
                    }
                }
            } else {
                tracing::warn!(
                    "rate-limit backend = \"redis\" but no redis.url configured; \
                     falling back to memory"
                );
            }
        }
        BucketBackend::Memory(MemoryStore::new())
    }

    /// Resolve explicit path-override params for this request.
    ///
    /// Returns `(opt_burst, opt_rps, key_namespace)` where the `Option` values
    /// are `Some` only when the override explicitly sets that field. `key_namespace`
    /// is non-empty when a path override matched (used to isolate buckets from the
    /// global default pool).
    fn effective_params_with_ns<B>(&self, req: &Request<B>) -> (Option<f64>, Option<f64>, &str) {
        let path = req.uri().path();
        for (prefix, override_) in &self.path_overrides {
            if path.starts_with(prefix.as_str()) {
                let burst = override_.burst.map(|b| f64::from(b.max(1)));
                let rps = override_
                    .requests_per_second
                    .map(|r| r.max(f64::MIN_POSITIVE));
                return (burst, rps, prefix.as_str());
            }
        }
        (None, None, "")
    }

    /// Resolve the bucket key and effective tier params for a request.
    ///
    /// Returns `(bucket_key, burst, rps)` or `None` if rate limiting should
    /// be bypassed for this request (in-process caller with no identifiable peer).
    fn resolve_key_and_params<B>(&self, req: &Request<B>) -> Option<(String, f64, f64)> {
        let (opt_burst, opt_rps, key_ns) = self.effective_params_with_ns(req);

        let raw_key = self.extract_key(req)?;

        let mut burst = opt_burst.unwrap_or(self.burst);
        let mut rps = opt_rps.unwrap_or(self.refill_per_sec);

        // The hook sees the raw value ("user-42", not "principal:user-42"). A field
        // set explicitly by a path override beats the tier's.
        if let Some(hook) = &self.tier_hook {
            let value = strip_key_prefix(&raw_key);
            if let Some(tier_name) = hook.call(value)
                && let Some(tier) = self.tiers.get(&tier_name)
            {
                if opt_burst.is_none() {
                    burst = f64::from(tier.burst.max(1));
                }
                if opt_rps.is_none() {
                    rps = tier.requests_per_second.max(f64::MIN_POSITIVE);
                }
            }
        }

        // The IPv6 network and the tenant go into the bucket key only; the tier hook
        // above saw the unqualified `raw_key`. See `group_ipv6_network` and
        // `tenant_qualify_bucket_key`.
        let tenant_qualified_key =
            tenant_qualify_owned_bucket_key(self.key_strategy, group_ipv6_network(raw_key));

        // Each path override gets its own bucket per client, apart from the global one.
        let key = if key_ns.is_empty() {
            tenant_qualified_key
        } else {
            format!("{key_ns}\0{tenant_qualified_key}")
        };

        Some((key, burst, rps))
    }

    /// Extract the bucket key based on the configured strategy.
    fn extract_key<B>(&self, req: &Request<B>) -> Option<String> {
        self.extract_key_parts(
            req.headers(),
            || ProxyResolver::peer_ip(req),
            || req.extensions().get::<RateLimitPrincipal>(),
        )
    }

    /// [`extract_key`](Self::extract_key) from the parts of a request it
    /// reads: the headers, the TCP peer IP and the [`RateLimitPrincipal`]
    /// extension.
    ///
    /// The single implementation of the keying scheme. A caller that holds
    /// those parts but no `Request` gets the key the global limiter would give
    /// the same request, without rebuilding one around a copy of the headers.
    ///
    /// `peer_ip` and `principal` are closures because each is read under some
    /// strategies only: the peer when the key is the client IP, the principal
    /// under [`KeyStrategy::AuthenticatedPrincipal`].
    fn extract_key_parts<'a>(
        &self,
        headers: &HeaderMap,
        peer_ip: impl FnOnce() -> Option<IpAddr>,
        principal: impl FnOnce() -> Option<&'a RateLimitPrincipal>,
    ) -> Option<String> {
        match self.key_strategy {
            KeyStrategy::Ip => self.client_ip_parts(headers, peer_ip()),
            KeyStrategy::ApiToken => extract_bearer_token(headers).map_or_else(
                || self.client_ip_parts(headers, peer_ip()),
                |token| Some(["token:", token].concat()),
            ),
            KeyStrategy::AuthenticatedPrincipal => principal().map_or_else(
                || self.client_ip_parts(headers, peer_ip()),
                |principal| Some(["principal:", principal.0.as_str()].concat()),
            ),
        }
    }

    /// The `X-RateLimit-Limit` value for a request whose effective burst is
    /// `burst`.
    ///
    /// The limiter's own burst is rendered once, at construction, and shared
    /// from there. Only a burst that a path override or a tier changed is
    /// rendered per request.
    fn limit_header(&self, burst: f64) -> HeaderValue {
        // Both are whole numbers converted from a `u32`, so equal values have
        // equal bits. Unequal bits only cost a render of the same digits.
        if burst.to_bits() == self.burst.to_bits() {
            self.burst_header.clone()
        } else {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let burst = burst as u32;
            decimal_header_value(u64::from(burst))
        }
    }

    /// Consume one token for `key`. Returns `None` when throttling must be bypassed.
    #[allow(clippy::unused_async)]
    async fn decide(&self, key: &str, burst: f64, rps: f64) -> Option<Decision> {
        match &self.backend {
            BucketBackend::Memory(store) => Some(store.decide(key, self.clock.now(), burst, rps)),
            #[cfg(feature = "redis")]
            BucketBackend::Redis(store) => store.decide(key, burst, rps).await,
        }
    }
}

/// Strip the known scheme prefix from an extracted bucket key before passing
/// to the tier hook, so hooks receive the raw value (e.g. "user-42" rather
/// than "principal:user-42"). Only removes `"token:"` and `"principal:"`
/// — bare IP keys (including IPv6 addresses containing colons) are passed through unchanged.
fn strip_key_prefix(key: &str) -> &str {
    key.strip_prefix("token:")
        .or_else(|| key.strip_prefix("principal:"))
        .unwrap_or(key)
}

/// Replace a public IPv6 address in a bucket or quota key with its /64 network,
/// so one client has one bucket.
///
/// A provider gives an IPv6 client a /64 or more, and the client can send each
/// request from another of those 2^64 addresses. With a bucket per address, a
/// per-IP limit would never bind.
///
/// Only global unicast space (`2000::/3`) is handed out this way. Elsewhere one
/// /64 holds many clients, so the address stays whole: IPv4-mapped (every IPv4
/// client of a dual-stack listener), NAT64, unique local and link-local. The
/// `fd00::/8` address that stands for an iroh peer is one of these.
///
/// A `token:` or `principal:` key never parses as an address, so it passes
/// through unchanged.
pub(crate) fn group_ipv6_network(raw_key: String) -> String {
    let Ok(address) = raw_key.parse::<Ipv6Addr>() else {
        return raw_key;
    };
    let [a, b, c, d, ..] = address.segments();
    if a & 0xe000 == 0x2000 {
        format!("{a:x}:{b:x}:{c:x}:{d:x}::/64")
    } else {
        raw_key
    }
}

/// Fold the ambient tenant into a `principal:`-keyed bucket key before it is
/// used to look up a token bucket.
///
/// `AuthenticatedPrincipal` keys on whatever identity value the app stored at
/// login (`session.get(auth_session_key)`, see `RequireAuth`/`RequireApiToken`
/// and the `populate_rate_limit_principal`/`__check_throttle` fallbacks) — and
/// that value is not guaranteed unique across tenants. Autumn's own sharding
/// guide documents that per-tenant primary keys are shard-local `BIGSERIAL`s
/// (docs/guide/sharding.md), so the first user provisioned on two different
/// tenants' shards both land on `id = 1`. Every `tenant_scoped` repository
/// operation resolves `CURRENT_TENANT` ambiently to avoid exactly this; the
/// bucket key must too, or one tenant's user can exhaust another tenant's
/// bucket purely by sharing a principal id.
///
/// Deliberately returns the *bucket* key only — the tier-hook-visible value
/// (`strip_key_prefix`'s output, passed to `with_tier_hook`) must stay the
/// bare principal id the documented hook signature promises, so callers must
/// keep using the original, unqualified `raw_key` for that. The `"principal:"`
/// prefix is preserved (rather than replaced) so `key_class_label` still
/// recognizes the key as an authenticated principal in logs/responses.
///
/// A no-op for `Ip`/`ApiToken` keys, and for the unauthenticated-IP fallback
/// (`raw_key` does not start with `"principal:"` at all in that case): none
/// of those carry a tenant-collision-prone identity, and none can ever
/// collide with a `"principal:"`-prefixed key by construction.
///
/// Both remaining `AuthenticatedPrincipal` cases — tenant resolved, or
/// tenant absent — route through the *same* explicit tagged encoding rather
/// than returning `raw_key` unchanged in the no-tenant case. That matters
/// because `id` (and, when present, `tenant`)
/// are arbitrary app-supplied strings with no excluded byte: `tenancy.rs`'s
/// `"session"`/`"jwt"` source arms only reject an empty-after-trim tenant
/// value, and `RateLimitPrincipal` wraps an unrestricted `String` (a
/// username or email, not necessarily a framework-generated numeric id). If
/// the no-tenant case had stayed as bare `principal:<id>`, an attacker able
/// to choose their own `id` on a tenant-absent request (an app not using
/// `[tenancy]`, or one authenticated request to a `tenancy.public_paths`
/// route) could craft `id` to reproduce byte-for-byte whatever a *different*
/// tenant+id pair's tagged encoding would render, colliding with that real
/// tenant-scoped user's bucket. Tagging both cases with a literal,
/// input-independent marker — `t` (tenant present) vs `n` (no tenant) —
/// immediately after `principal:` makes the two families disjoint no matter
/// what either string contains: which literal byte gets written there is
/// chosen by which branch of the `match` runs, not by any value an attacker
/// controls, so a `t`-tagged key can never equal an `n`-tagged one. Within
/// the `t` case, the tenant is still length-prefixed
/// (`principal:t<tenant.len()>:<tenant><id>`) rather than delimited, for the
/// same reason `\0`/`:` delimiters were rejected in earlier rounds:
/// decoding never searches the tenant/id bytes for a separator, so their
/// content can never change where the boundary falls. `tenant.len()` is a
/// byte length, matching the byte slice taken at decode time.
fn tenant_qualify_bucket_key(key_strategy: KeyStrategy, raw_key: &str) -> String {
    let Some(id) = (key_strategy == KeyStrategy::AuthenticatedPrincipal)
        .then(|| raw_key.strip_prefix("principal:"))
        .flatten()
    else {
        return raw_key.to_owned();
    };
    match crate::tenancy::CURRENT_TENANT.try_with(Clone::clone) {
        Ok(Some(tenant)) => {
            let tenant_len = tenant.as_str().len();
            format!("principal:t{tenant_len}:{tenant}{id}")
        }
        _ => format!("principal:n:{id}"),
    }
}

/// [`tenant_qualify_bucket_key`] for a caller that owns `raw_key` and has no
/// further use for it. It returns `raw_key` as-is (moved, not copied) on every
/// path where the borrowed form would only `to_owned()` it: `Ip`/`ApiToken`
/// keys and the unauthenticated-IP fallback. That is every request under the
/// default `ip` strategy.
fn tenant_qualify_owned_bucket_key(key_strategy: KeyStrategy, raw_key: String) -> String {
    if key_strategy == KeyStrategy::AuthenticatedPrincipal && raw_key.starts_with("principal:") {
        tenant_qualify_bucket_key(key_strategy, &raw_key)
    } else {
        raw_key
    }
}

/// Extract the key string from the `Authorization: Bearer <token>` header,
/// borrowed from the header value. The caller copies it once, into its
/// prefixed bucket key.
fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| {
            let mut parts = s.splitn(2, ' ');
            let scheme = parts.next()?;
            if !scheme.eq_ignore_ascii_case("bearer") {
                return None;
            }
            parts.next().map(str::trim)
        })
        .filter(|t| !t.is_empty())
}

impl Limiter {
    /// The client IP as a bucket key, resolved from a request's headers and
    /// TCP peer IP by the limiter's proxy policy.
    fn client_ip_parts(&self, headers: &HeaderMap, peer_ip: Option<IpAddr>) -> Option<String> {
        self.resolver
            .resolve_client_addr_parts(headers, peer_ip)
            .map(|ip| ip.to_string())
    }
}

// ── Response building helpers ─────────────────────────────────────────────────

/// Build the `application/problem+json` 429 body per RFC 9457.
fn rate_limit_problem_json(key_class: &str) -> String {
    use crate::error::problem_details_json_string;
    use axum::http::StatusCode;

    problem_details_json_string(
        StatusCode::TOO_MANY_REQUESTS,
        format!("Rate limit exceeded for {key_class}"),
        None,
        Some("https://autumn.dev/problems/rate-limited"),
        None,
        None,
        true,
    )
}

/// Every label [`key_class_label`] can return, in
/// [`RATE_LIMIT_PROBLEM_BODIES`] order.
const KEY_CLASS_LABELS: [&str; 3] = ["ip", "api token", "authenticated principal"];

/// The 429 body for each of [`KEY_CLASS_LABELS`], rendered once.
///
/// [`rate_limit_problem_json`] is a pure function of its label (no request id,
/// no instance, no field errors), and a denial is the hot path exactly while a
/// client is being throttled.
static RATE_LIMIT_PROBLEM_BODIES: std::sync::LazyLock<[String; 3]> =
    std::sync::LazyLock::new(|| KEY_CLASS_LABELS.map(rate_limit_problem_json));

/// The 429 body for `key_class`: the pre-rendered copy for a known label,
/// byte-identical to [`rate_limit_problem_json`], which renders anything else.
fn rate_limit_problem_body(key_class: &str) -> std::borrow::Cow<'static, str> {
    KEY_CLASS_LABELS
        .iter()
        .position(|label| *label == key_class)
        .map_or_else(
            || std::borrow::Cow::Owned(rate_limit_problem_json(key_class)),
            |index| std::borrow::Cow::Borrowed(RATE_LIMIT_PROBLEM_BODIES[index].as_str()),
        )
}

/// Classify the bucket key for user-facing error messages without leaking the value.
fn key_class_label(key: &str) -> &'static str {
    if key.starts_with("token:") {
        "api token"
    } else if key.starts_with("principal:") {
        "authenticated principal"
    } else {
        "ip"
    }
}

// ── Tower layer & service ─────────────────────────────────────────────────────

/// Tower [`Layer`] that applies rate limiting.
///
/// Applied automatically when `security.rate_limit.enabled = true`.
///
/// # Per-principal / API-token keying
///
/// Configure `key_strategy` in `autumn.toml` or set it programmatically:
///
/// ```rust,ignore
/// let layer = RateLimitLayer::from_config(&config.security.rate_limit);
/// ```
///
/// # Tiered quotas
///
/// Register a tier-assignment hook after creating the layer:
///
/// ```rust,ignore
/// let layer = RateLimitLayer::from_config(&config.security.rate_limit)
///     .with_tier_hook(|principal_id| match db.get_plan(principal_id) {
///         "pro" => Some("pro".into()),
///         _ => None,
///     });
/// ```
///
/// # Per-path overrides
///
/// ```rust,ignore
/// let layer = RateLimitLayer::from_config(&config.security.rate_limit)
///     .with_path_override("/api/free/", RateLimitOverride { burst: Some(5), requests_per_second: Some(1.0) });
/// ```
/// Request-extension marker that fully exempts a request from rate limiting.
///
/// A request carrying this marker bypasses *every* limiter: the framework's
/// global [`RateLimitLayer`], user-installed path-override limiters, and
/// per-route [`__check_throttle`] `#[throttle]` buckets. It is only ever set
/// internally — external requests cannot carry it, since extensions are not
/// derived from headers.
///
/// This is deliberately broader than [`RateLimitEnvelopeCounted`]: use that
/// narrower marker for the MCP `tools/call` replay path, where the request was
/// already charged at the `/mcp` envelope and only the framework-default
/// limiter (which shares the envelope bucket) should skip it while per-route
/// throttles still charge it.
#[derive(Clone, Copy, Debug)]
pub struct RateLimitExempt;

/// Request-extension marker for a replay that was already charged at the MCP
/// `/mcp` envelope.
///
/// Inserted by the MCP dispatch path on a replayed `tools/call` that the `/mcp`
/// envelope limiter already counted. The framework-default limiter shares that
/// envelope's bucket, so it skips a request carrying this marker to avoid
/// double-counting the same tool call. It is deliberately *narrower* than
/// [`RateLimitExempt`]: user/per-route limiters — path overrides added via
/// `AppBuilder::layer` and `#[throttle]` route buckets — do NOT share the
/// envelope bucket and therefore STILL charge a request carrying this marker,
/// exactly as they would a direct call. Use [`RateLimitExempt`] instead when a
/// request must bypass *every* limiter (including per-route throttles).
///
/// Like [`RateLimitExempt`], it is only ever set internally — external requests
/// cannot carry it, since extensions are not derived from headers.
#[derive(Clone, Copy, Debug)]
pub struct RateLimitEnvelopeCounted;

#[derive(Clone, Debug)]
pub struct RateLimitLayer {
    limiter: Arc<Limiter>,
}

impl RateLimitLayer {
    /// Create a new rate limit layer from configuration.
    #[must_use]
    pub fn from_config(config: &RateLimitConfig) -> Self {
        Self {
            limiter: Arc::new(Limiter::from_config(config)),
        }
    }

    /// Override the proxy resolver with a pre-built [`ProxyResolver`].
    ///
    /// Use this to wire the top-level `[security.trusted_proxies]` policy into
    /// the rate limiter so all middleware share a single trust boundary.
    ///
    /// ```rust,ignore
    /// let resolver = ProxyResolver::from_config(&security_config.trusted_proxies);
    /// let layer = RateLimitLayer::from_config(&security_config.rate_limit)
    ///     .with_proxy_resolver(resolver);
    /// ```
    #[must_use]
    pub fn with_proxy_resolver(self, resolver: ProxyResolver) -> Self {
        let mut limiter = Arc::try_unwrap(self.limiter).unwrap_or_else(|arc| (*arc).deep_clone());
        limiter.resolver = Arc::new(resolver);
        Self {
            limiter: Arc::new(limiter),
        }
    }

    /// Register an app-supplied tier-assignment hook.
    ///
    /// The hook receives the extracted bucket key (principal ID or token, without
    /// the scheme prefix) and returns a tier name that matches a key in
    /// `[security.rate_limit.tiers]`. Returning `None` uses the top-level
    /// `requests_per_second` / `burst` defaults.
    ///
    /// The hook is called synchronously on every request; keep it O(1).
    ///
    /// ```rust,ignore
    /// let layer = RateLimitLayer::from_config(&config)
    ///     .with_tier_hook(|key| {
    ///         if key.starts_with("pro_") { Some("pro".into()) } else { None }
    ///     });
    /// ```
    #[must_use]
    pub fn with_tier_hook<F>(self, hook: F) -> Self
    where
        F: Fn(&str) -> Option<String> + Send + Sync + 'static,
    {
        let mut limiter = Arc::try_unwrap(self.limiter).unwrap_or_else(|arc| (*arc).deep_clone());
        limiter.tier_hook = Some(TierHookFn(Arc::new(hook)));
        Self {
            limiter: Arc::new(limiter),
        }
    }

    /// Register a per-path rate limit override.
    ///
    /// Requests whose URL path starts with `path_prefix` use the override's
    /// `burst` / `requests_per_second` values instead of the global defaults.
    /// The first matching prefix wins (registration order matters).
    ///
    /// The prefix is matched against the path as the client sent it. With
    /// locale-prefixed routing on, `/login` is served at `/en/login`: add an
    /// override for each locale, or put `#[throttle]` on the handler.
    ///
    /// ```rust,ignore
    /// let layer = RateLimitLayer::from_config(&config)
    ///     .with_path_override("/api/strict/", RateLimitOverride {
    ///         burst: Some(1),
    ///         requests_per_second: Some(0.1),
    ///     });
    /// ```
    #[must_use]
    pub fn with_path_override(
        self,
        path_prefix: impl Into<String>,
        override_: RateLimitOverride,
    ) -> Self {
        let mut limiter = Arc::try_unwrap(self.limiter).unwrap_or_else(|arc| (*arc).deep_clone());
        limiter.path_overrides.push((path_prefix.into(), override_));
        Self {
            limiter: Arc::new(limiter),
        }
    }

    /// Mark this as the framework's default limiter, which shares a bucket with
    /// the MCP `/mcp` envelope limiter and therefore honors the
    /// [`RateLimitEnvelopeCounted`] marker (so an envelope-counted `tools/call`
    /// isn't charged a second time on replay). Framework-internal: user-built
    /// limiters must not set this, or MCP replays would skip their per-route
    /// buckets.
    #[must_use]
    pub(crate) fn honoring_mcp_exempt(self) -> Self {
        let mut limiter = Arc::try_unwrap(self.limiter).unwrap_or_else(|arc| (*arc).deep_clone());
        limiter.honors_mcp_exempt = true;
        Self {
            limiter: Arc::new(limiter),
        }
    }

    /// Drive token refill from the supplied [`ClockSource`] instead of the
    /// default [`SystemClock`].
    ///
    /// Wired at the production construction sites in `router.rs` with
    /// `AppState`'s injected clock, so a deterministic test/sim clock can
    /// exhaust a bucket and then refill it under virtual time (via
    /// `Sim::advance` / `TestClient::advance_clock`) with zero real sleep. Under
    /// the default `SystemClock` the limiter behaves exactly as before.
    #[must_use]
    pub fn with_clock(self, clock: Arc<dyn ClockSource>) -> Self {
        let mut limiter = Arc::try_unwrap(self.limiter).unwrap_or_else(|arc| (*arc).deep_clone());
        limiter.backend.set_clock(Arc::clone(&clock));
        limiter.clock = clock;
        Self {
            limiter: Arc::new(limiter),
        }
    }
}

impl Limiter {
    /// Deep-clone for builder mutation (used when `Arc::try_unwrap` fails).
    fn deep_clone(&self) -> Self {
        Self {
            refill_per_sec: self.refill_per_sec,
            burst: self.burst,
            burst_header: self.burst_header.clone(),
            resolver: Arc::clone(&self.resolver),
            key_strategy: self.key_strategy,
            tiers: Arc::clone(&self.tiers),
            tier_hook: self.tier_hook.clone(),
            path_overrides: self.path_overrides.clone(),
            backend: self.backend.clone(),
            honors_mcp_exempt: self.honors_mcp_exempt,
            clock: Arc::clone(&self.clock),
        }
    }
}

impl<S> Layer<S> for RateLimitLayer {
    type Service = RateLimitService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        RateLimitService {
            inner,
            limiter: Arc::clone(&self.limiter),
        }
    }
}

/// Tower [`Service`] produced by [`RateLimitLayer`].
#[derive(Clone, Debug)]
pub struct RateLimitService<S> {
    inner: S,
    limiter: Arc<Limiter>,
}

impl<S, ReqBody, ResBody> Service<Request<ReqBody>> for RateLimitService<S>
where
    S: Service<Request<ReqBody>, Response = Response<ResBody>> + Clone + Send + 'static,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
    ReqBody: Send + 'static,
    ResBody: Default + From<String> + Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request<ReqBody>) -> Self::Future {
        // `RateLimitExempt` bypasses every limiter. `RateLimitEnvelopeCounted` marks an MCP
        // replay already counted at the `/mcp` envelope: only a limiter sharing that bucket
        // (`honors_mcp_exempt`) skips it; a user-installed limiter still charges it.
        if req.extensions().get::<RateLimitExempt>().is_some()
            || (self.limiter.honors_mcp_exempt
                && req.extensions().get::<RateLimitEnvelopeCounted>().is_some())
        {
            // Nothing runs before or after the inner call, so call the instance
            // `poll_ready` readied in place: no clone of the inner stack (#2830).
            return Box::pin(self.inner.call(req));
        }
        let resolved = self.limiter.resolve_key_and_params(&req);

        let limiter = Arc::clone(&self.limiter);
        let mut inner = self.inner.clone();
        // Call the instance `poll_ready` readied; leave the fresh clone in `self`.
        std::mem::swap(&mut self.inner, &mut inner);

        Box::pin(async move {
            let decision = match resolved {
                Some((ref key, burst, rps)) => limiter.decide(key, burst, rps).await,
                None => None,
            };

            let burst_for_header = resolved.as_ref().map_or_else(
                || limiter.burst_header.clone(),
                |(_, burst, _)| limiter.limit_header(*burst),
            );

            match decision {
                Some(Decision::Denied {
                    retry_after_secs,
                    reset_at_unix,
                }) => {
                    let key_class = resolved
                        .as_ref()
                        .map_or("ip", |(k, _, _)| key_class_label(k));
                    // `ResBody` is only `From<String>`, so copy the cached body.
                    let body_json = rate_limit_problem_body(key_class).into_owned();

                    let mut response = Response::new(ResBody::from(body_json));
                    *response.status_mut() = StatusCode::TOO_MANY_REQUESTS;
                    let headers = response.headers_mut();
                    headers.insert(RETRY_AFTER, decimal_header_value(retry_after_secs));
                    headers.insert(X_RATELIMIT_LIMIT, burst_for_header);
                    headers.insert(X_RATELIMIT_REMAINING, HeaderValue::from_static("0"));
                    headers.insert(X_RATELIMIT_RESET, decimal_header_value(reset_at_unix));
                    headers.insert(
                        CONTENT_TYPE,
                        HeaderValue::from_static("application/problem+json"),
                    );
                    Ok(response)
                }
                Some(Decision::Allowed {
                    remaining,
                    reset_at_unix,
                }) => {
                    let mut response = inner.call(req).await?;
                    // Add each global quota header only if the inner service did not
                    // set it: a `#[throttle]` 429 carries its route's values, and the
                    // global bucket's numbers would tell the client quota remains.
                    let headers = response.headers_mut();
                    if !headers.contains_key(X_RATELIMIT_LIMIT) {
                        headers.insert(X_RATELIMIT_LIMIT, burst_for_header);
                    }
                    if !headers.contains_key(X_RATELIMIT_REMAINING) {
                        headers.insert(
                            X_RATELIMIT_REMAINING,
                            decimal_header_value(u64::from(remaining)),
                        );
                    }
                    if !headers.contains_key(X_RATELIMIT_RESET) {
                        headers.insert(X_RATELIMIT_RESET, decimal_header_value(reset_at_unix));
                    }
                    Ok(response)
                }
                None => inner.call(req).await,
            }
        })
    }
}

// ── Per-route throttle (#[throttle] attribute macro backend) ─────────────────

/// Attribute-supplied throttle policy applied to a single handler.
///
/// Emitted by the `#[throttle(...)]` proc macro; instances are `const`-embedded
/// in the generated handler body and passed to [`__check_throttle`] on each
/// request. Users do not construct these directly.
#[derive(Debug, Clone)]
pub enum ThrottleSpec {
    /// Inline `#[throttle(limit = N, per = "…", key = "…")]`.
    Inline {
        /// Requests allowed per `per_secs` window.
        limit: u32,
        /// Window length in seconds.
        per_secs: u64,
        /// Optional keying strategy; `None` means "match the global limiter".
        key: Option<KeyStrategy>,
    },
    /// Named `#[throttle("name")]` referencing a `[security.rate_limit.named.<name>]`
    /// entry.
    Named(&'static str),
}

/// Per-route limiter registry shared across a process.
///
/// Keyed by `route:{route_id}@{matched_path}` for inline `#[throttle(...)]` forms
/// (the runtime matched path isolates a handler mounted at multiple paths; it
/// falls back to `route:{route_id}` when no `MatchedPath` is available) and by
/// `"named:{name}"` for `#[throttle("name")]` forms, so distinct routes pointing
/// at the same named limiter share a single token bucket while inline throttles
/// get an isolated bucket per mounted route path.
///
/// The route/name is further qualified by a
/// [`throttle_config_fingerprint`] so that two `AppState`s with DIFFERENT
/// rate-limit configs sharing one process don't hand each other a limiter built
/// from the wrong app's key strategy, proxy resolver, backend, or Redis prefix.
#[allow(clippy::type_complexity)]
static THROTTLE_REGISTRY: std::sync::OnceLock<
    Mutex<std::collections::HashMap<String, Arc<Limiter>>>,
> = std::sync::OnceLock::new();

fn throttle_registry() -> &'static Mutex<std::collections::HashMap<String, Arc<Limiter>>> {
    THROTTLE_REGISTRY.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

thread_local! {
    /// Scratch buffer [`__check_throttle`] renders its registry cache key into
    /// (`{app_id}:{registry_key}@{fingerprint:016x}`), so a warm lookup — every
    /// request to a throttled route after its first — probes the registry
    /// without allocating; an owned copy is made only on the miss that inserts.
    /// Bounded: it holds one key at a time, and every component of that key is
    /// compile-time (`route_id`, a named limiter's name), a route *template*
    /// (`MatchedPath`, never the request's concrete path) or a number.
    static THROTTLE_CACHE_KEY: std::cell::RefCell<String> =
        const { std::cell::RefCell::new(String::new()) };
}

/// Bucket namespace a `#[throttle]` limiter is cached and Redis-prefixed under.
///
/// Renders (via `Display`) as `route:{route_id}`, `route:{route_id}@{matched_path}`
/// or `named:{name}` — the exact strings this namespace has always used — but
/// is only rendered where those bytes are needed, not per request just to probe
/// the registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThrottleRegistryKey<'a> {
    /// Inline `#[throttle(...)]`: isolated per mounted route path.
    Route {
        route_id: &'static str,
        matched_path: Option<&'a str>,
    },
    /// Named `#[throttle("name")]`: shared by name.
    Named(&'static str),
}

impl std::fmt::Display for ThrottleRegistryKey<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Route {
                route_id,
                matched_path: None,
            } => write!(f, "route:{route_id}"),
            Self::Route {
                route_id,
                matched_path: Some(path),
            } => write!(f, "route:{route_id}@{path}"),
            Self::Named(name) => write!(f, "named:{name}"),
        }
    }
}

/// Clear the process-wide `#[throttle]` limiter registry.
///
/// Only intended for tests; each integration test that uses `#[throttle]`
/// should call this at the top of the test to avoid cross-test bucket bleed
/// through the shared registry.
#[doc(hidden)]
pub fn __throttle_registry_reset() {
    if let Some(reg) = THROTTLE_REGISTRY.get()
        && let Ok(mut guard) = reg.lock()
    {
        guard.clear();
    }
}

/// Process-global lock serializing tests that exercise the shared
/// `#[throttle]` limiter registry.
///
/// Because [`__throttle_registry_reset`] clears the entire process-wide
/// registry, a test that resets mid-run could drop a limiter another test is
/// concurrently relying on, and per-principal buckets can otherwise bleed
/// between the parallel integration tests. Each registry-touching test takes
/// this lock FIRST, then resets, and holds the guard for the whole test so no
/// sibling mutates the registry during its assertions. Mirrors
/// [`crate::circuit_breaker::TEST_LOCK`].
pub static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn build_throttle_limiter(
    global: &RateLimitConfig,
    trusted_proxies: &TrustedProxiesConfig,
    registry_key: &str,
    limit: u32,
    per_secs: u64,
    key: KeyStrategy,
    clock: Arc<dyn ClockSource>,
) -> Arc<Limiter> {
    // On Redis every limiter shares `redis.key_prefix` and `decide()` sees only the
    // client-derived key, so fold `registry_key` into the prefix to keep each route/name
    // apart from the others and from the global limiter (bare prefix). The memory backend
    // is already isolated by a fresh `MemoryStore` per `Limiter`.
    #[cfg(not(feature = "redis"))]
    let _ = registry_key;
    #[cfg(feature = "redis")]
    let redis = {
        let mut redis = global.redis.clone();
        redis.key_prefix = format!("{}:{}", redis.key_prefix, registry_key);
        redis
    };

    let cfg = RateLimitConfig {
        enabled: true,
        requests_per_second: throttle_rps(limit, per_secs),
        burst: limit,
        trust_forwarded_headers: global.trust_forwarded_headers,
        trusted_proxies: global.trusted_proxies.clone(),
        key_strategy: key,
        tiers: std::collections::HashMap::new(),
        named: std::collections::HashMap::new(),
        backend: global.backend,
        #[cfg(feature = "redis")]
        redis,
        #[cfg(feature = "redis")]
        on_backend_failure: global.on_backend_failure,
    };

    // Resolve client IPs as the global layer does (`apply_rate_limit_middleware` in
    // router.rs): `[security.trusted_proxies]`, unless the legacy `security.rate_limit.*`
    // proxy fields are set. Without it, `key = "ip"` behind a proxy keys on the proxy.
    let has_top_level_proxy_config = trusted_proxies.trust_forwarded_headers
        || !trusted_proxies.ranges.is_empty()
        || trusted_proxies.trusted_hops.is_some();
    let has_rate_limit_proxy_config =
        global.trust_forwarded_headers || !global.trusted_proxies.is_empty();
    let top_level_resolver = if has_top_level_proxy_config && !has_rate_limit_proxy_config {
        Some(ProxyResolver::from_config(trusted_proxies))
    } else {
        None
    };

    Arc::new(Limiter::from_config_with_resolver_and_clock(
        &cfg,
        top_level_resolver,
        clock,
    ))
}

/// Stable fingerprint of every config input `build_throttle_limiter` bakes into
/// a `Limiter` at construction time.
///
/// The throttle registry caches `Limiter`s process-wide keyed by route/name.
/// When two `AppState`s with DIFFERENT rate-limit configs run in the same
/// process (multiple `TestApp`s, or one embedded server hosting several apps),
/// keying on route/name alone would hand the FIRST app's cached limiter to
/// every later app for the same route. The `limit`/`rate` are re-supplied to
/// `decide()` on each call and so stay correct, but the cached limiter still
/// carries the first app's **key strategy, trusted-proxy resolver, backend
/// (memory vs Redis), Redis key prefix, and backend-failure posture** — so a
/// later app would silently key on the wrong client/principal or use in-memory
/// storage instead of its configured Redis. Folding this fingerprint into the
/// registry key gives each distinct config its own, correctly-built limiter.
///
/// This must capture EXACTLY the inputs `build_throttle_limiter` reads from
/// config (see that function) so a cached limiter can never mismatch the
/// current app's config; `limit`/`per_secs` are deliberately excluded because
/// they only set construction-time defaults that `decide()` overrides per call.
///
/// Trade-off: two apps whose construction-affecting config is byte-identical
/// still share one bucket. That is acceptable — they build identical limiters,
/// so shared token accounting is behaviorally indistinguishable from per-app
/// accounting. The bug this closes is a later app getting the WRONG config's
/// limiter, not two identical apps sharing one.
fn throttle_config_fingerprint(
    global: &RateLimitConfig,
    trusted_proxies: &TrustedProxiesConfig,
    key: KeyStrategy,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();

    // The fieldless enums here are not `Hash`, so hash their discriminants.
    (key as u8).hash(&mut hasher);

    // Legacy `security.rate_limit.*` proxy resolver inputs.
    global.trust_forwarded_headers.hash(&mut hasher);
    global.trusted_proxies.hash(&mut hasher);

    // Top-level `[security.trusted_proxies]` resolver inputs.
    trusted_proxies.trust_forwarded_headers.hash(&mut hasher);
    trusted_proxies.ranges.hash(&mut hasher);
    trusted_proxies.trusted_hops.hash(&mut hasher);

    (global.backend as u8).hash(&mut hasher);

    #[cfg(feature = "redis")]
    {
        global.redis.url.hash(&mut hasher);
        global.redis.key_prefix.hash(&mut hasher);
        (global.on_backend_failure as u8).hash(&mut hasher);
    }

    hasher.finish()
}

/// Steady-state refill rate for a throttle limiter: `limit` tokens per
/// `per_secs` seconds. `limit` and `per_secs` come from a route attribute or a
/// small config value, so the `f64` casts never lose meaningful precision.
#[allow(clippy::cast_precision_loss)]
fn throttle_rps(limit: u32, per_secs: u64) -> f64 {
    f64::from(limit) / (per_secs as f64).max(1.0)
}

/// De-dupe set of keys for which a throttle misconfiguration warning has
/// already been emitted. A misconfigured named limiter (missing entry or
/// invalid `per`) fails open on *every* request, so without this the warning
/// would be logged on every request; instead it fires once per distinct
/// route/name.
static THROTTLE_WARNED: std::sync::OnceLock<Mutex<std::collections::HashSet<String>>> =
    std::sync::OnceLock::new();

/// Returns `true` the first time it is called with a given `key`, and `false`
/// on every subsequent call with the same key, so a `tracing::warn!` guarded by
/// it fires at most once per distinct misconfiguration.
fn warn_once(key: String) -> bool {
    let set = THROTTLE_WARNED.get_or_init(|| Mutex::new(std::collections::HashSet::new()));
    let mut guard = set
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.insert(key)
}

/// Resolve the effective inline parameters for a spec, given the global config.
///
/// Returns `Some((limit, per_secs, key, registry_key))` when a limiter should
/// be applied, or `None` when the named entry is missing (fail-open with warn).
fn resolve_throttle_params<'a>(
    route_id: &'static str,
    matched_path: Option<&'a str>,
    spec: &ThrottleSpec,
    config: &RateLimitConfig,
) -> Option<(u32, u64, KeyStrategy, ThrottleRegistryKey<'a>)> {
    match spec {
        ThrottleSpec::Inline {
            limit,
            per_secs,
            key,
        } => {
            let key = key.unwrap_or(config.key_strategy);
            // A handler mounted at several paths (e.g. under two `AppBuilder::scoped`
            // prefixes) has one compile-time `route_id`, so the matched path gives each
            // mount its own bucket. Fallbacks and unnested routes have no `MatchedPath`.
            let registry_key = ThrottleRegistryKey::Route {
                route_id,
                matched_path,
            };
            Some((*limit, *per_secs, key, registry_key))
        }
        ThrottleSpec::Named(name) => {
            let Some(entry) = config.named.get(*name) else {
                if warn_once(format!("missing:{route_id}:{name}")) {
                    tracing::warn!(
                        name = %name,
                        "#[throttle(\"{name}\")] references \
                         [security.rate_limit.named.{name}] but no such entry exists in \
                         config; failing open"
                    );
                }
                return None;
            };
            let Some(duration) = crate::task::parse_duration(&entry.per) else {
                if warn_once(format!("badper:{route_id}:{name}")) {
                    tracing::warn!(
                        name = %name,
                        per = %entry.per,
                        "[security.rate_limit.named.{name}] has invalid `per`; failing open"
                    );
                }
                return None;
            };
            // A zero `limit` or `per` cannot be enforced: the `.max(1)` clamps would turn
            // it into one request per window behind a misleading `x-ratelimit-limit: 0`.
            // The inline macro rejects zero at compile time; a named entry fails open.
            if entry.limit == 0 || duration.is_zero() {
                if warn_once(format!("zerolimit:{route_id}:{name}")) {
                    tracing::warn!(
                        name = %name,
                        limit = entry.limit,
                        per = %entry.per,
                        "[security.rate_limit.named.{name}] has a zero `limit` or `per` \
                         window, which cannot be enforced without silently allowing one \
                         request per window; failing open"
                    );
                }
                return None;
            }
            let per_secs = duration.as_secs().max(1);
            let key = entry.key.unwrap_or(config.key_strategy);
            // Unlike inline throttles, a named one is shared by every route that uses it
            // (e.g. `POST /login` and `POST /login/2fa` draw on one budget), so the path is
            // not folded in.
            Some((entry.limit, per_secs, key, ThrottleRegistryKey::Named(name)))
        }
    }
}

/// Extract a bucket key for a throttle check from the parts an axum extractor
/// already broke out.
///
/// It goes through [`Limiter::extract_key_parts`], the implementation behind
/// the global limiter's [`Limiter::extract_key`], so IP-via-proxy-resolver,
/// bearer-token and authenticated-principal keying all behave exactly as they
/// do there: no new keying scheme. The parts are borrowed as they are; nothing
/// is copied to stand in for a request.
fn extract_throttle_key(
    limiter: &Limiter,
    headers: &axum::http::HeaderMap,
    peer: Option<std::net::SocketAddr>,
    principal: Option<&RateLimitPrincipal>,
) -> Option<String> {
    limiter.extract_key_parts(headers, || peer.map(|addr| addr.ip()), || principal)
}

/// Build the 429 problem-details response returned by the `#[throttle]`
/// per-route guard.
///
/// This mirrors the response the global tower layer emits on a denial
/// (same status, `Retry-After`, `x-ratelimit-*` headers, and
/// `application/problem+json` body via [`rate_limit_problem_body`]). The
/// tower layer builds its own copy inline rather than calling this helper
/// because `RateLimitService` is generic over the inner response body type,
/// whereas this guard always returns an `axum` `Body`; keep the two in sync
/// if either side changes.
fn build_rate_limited_response(
    key_class: &str,
    retry_after_secs: u64,
    limit: u32,
    reset_at_unix: u64,
) -> axum::response::Response {
    use axum::body::Body;

    // A known label borrows its pre-rendered `'static` body: no render, no copy.
    let mut response = Response::new(Body::from(rate_limit_problem_body(key_class)));
    *response.status_mut() = StatusCode::TOO_MANY_REQUESTS;
    let hdrs = response.headers_mut();
    hdrs.insert(RETRY_AFTER, decimal_header_value(retry_after_secs));
    hdrs.insert(X_RATELIMIT_LIMIT, decimal_header_value(u64::from(limit)));
    hdrs.insert(X_RATELIMIT_REMAINING, HeaderValue::from_static("0"));
    hdrs.insert(X_RATELIMIT_RESET, decimal_header_value(reset_at_unix));
    hdrs.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/problem+json"),
    );
    response
}

/// Runtime hook invoked by handlers annotated with `#[throttle(...)]`.
///
/// Consults the per-route limiter (lazily initialized on first call) and
/// returns:
///
/// - `Ok(())` when the request is allowed to proceed, when the request carries
///   the [`RateLimitExempt`] marker, or when a named-limiter lookup fails
///   (fail-open) / a backend error is configured as `fail_open`.
/// - `Err(Response)` when the token bucket denies the request or a backend
///   error is configured as `fail_closed`. The response is a `429 Too Many
///   Requests` with `Retry-After` and the standard `x-ratelimit-*` headers.
///
/// This function is `#[doc(hidden)]`-style: it is only meant to be called by
/// the code generated by the `#[throttle]` macro. External callers should
/// build their own `RateLimitLayer` instead.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
// The large `Err` is `axum::response::Response` itself; boxing it would add an
// allocation to every rejection. Allowed here, not workspace-wide, so the lint
// stays on for error types we control.
#[allow(clippy::result_large_err)]
pub async fn __check_throttle(
    state: &crate::AppState,
    route_id: &'static str,
    matched_path: Option<&str>,
    spec: ThrottleSpec,
    headers: &axum::http::HeaderMap,
    peer: Option<std::net::SocketAddr>,
    principal: Option<&RateLimitPrincipal>,
    session: Option<&crate::session::Session>,
    exempt: bool,
) -> Result<(), axum::response::Response> {
    // `RateLimitExempt` bypasses per-route throttles too, so an MCP `tools/call` counted at
    // the `/mcp` envelope is not charged again on replay.
    if exempt {
        return Ok(());
    }

    let config = state.config_arc();
    let rl_config = &config.security.rate_limit;
    let trusted_proxies = &config.security.trusted_proxies;

    let Some((limit, per_secs, key_strategy, registry_key)) =
        resolve_throttle_params(route_id, matched_path, &spec, rl_config)
    else {
        // Fail open: named entry missing or misconfigured (already logged).
        return Ok(());
    };

    // `populate_rate_limit_principal` runs only when the global strategy is
    // `AuthenticatedPrincipal`, so derive the principal from the session here as it
    // does. Otherwise a principal-keyed throttle under the IP default would put every
    // user behind one NAT in one bucket. An explicit `RateLimitPrincipal` wins.
    let derived_principal = if principal.is_none()
        && key_strategy == KeyStrategy::AuthenticatedPrincipal
    {
        match session {
            Some(session) => {
                crate::auth::impersonation::throttle_principal_id(session, state.auth_session_key())
                    .await
                    .map(RateLimitPrincipal)
            }
            None => None,
        }
    } else {
        None
    };
    let principal = principal.or(derived_principal.as_ref());

    // The config fingerprint keeps an app from reusing a limiter built from another
    // app's config; the clone-stable `app_id` keeps two identically configured apps
    // from sharing buckets. Redis keyspaces use only the bare `registry_key`.
    let app_id = state.app_id();
    let fingerprint = throttle_config_fingerprint(rl_config, trusted_proxies, key_strategy);
    // The key is rendered into a reused buffer, so only the miss that inserts
    // allocates. Synchronous: neither the buffer nor the lock spans an `.await`.
    let lookup = |cache_key: &mut String| {
        use std::fmt::Write as _;
        cache_key.clear();
        // `fmt::Write for String` is infallible.
        let _ = write!(cache_key, "{app_id}:{registry_key}@{fingerprint:016x}");
        let mut reg = throttle_registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(limiter) = reg.get(cache_key.as_str()) {
            return Arc::clone(limiter);
        }
        Arc::clone(reg.entry(cache_key.clone()).or_insert_with(|| {
            build_throttle_limiter(
                rl_config,
                trusted_proxies,
                &registry_key.to_string(),
                limit,
                per_secs,
                key_strategy,
                Arc::clone(&state.clock),
            )
        }))
    };
    // The buffer is unavailable during thread-local teardown or if already
    // borrowed; use a fresh `String` then rather than panic.
    let limiter = THROTTLE_CACHE_KEY
        .try_with(|cell| cell.try_borrow_mut().ok().map(|mut buf| lookup(&mut buf)))
        .ok()
        .flatten()
        .unwrap_or_else(|| lookup(&mut String::new()));

    let Some(bucket_key) = extract_throttle_key(&limiter, headers, peer, principal) else {
        // In-process caller with no peer (SSG, tests without ConnectInfo): bypass,
        // as the tower layer does.
        return Ok(());
    };
    // Same IPv6 grouping and tenant fold-in as the global layer; see
    // `group_ipv6_network` and `tenant_qualify_bucket_key`.
    let bucket_key = tenant_qualify_owned_bucket_key(key_strategy, group_ipv6_network(bucket_key));

    let burst = f64::from(limit.max(1));
    let rps = throttle_rps(limit.max(1), per_secs);

    match limiter.decide(&bucket_key, burst, rps).await {
        Some(Decision::Denied {
            retry_after_secs,
            reset_at_unix,
        }) => {
            let key_class = key_class_label(&bucket_key);
            Err(build_rate_limited_response(
                key_class,
                retry_after_secs,
                limit,
                reset_at_unix,
            ))
        }
        Some(Decision::Allowed { .. }) | None => Ok(()),
    }
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::SignedDuration;
    use axum::Router;
    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use axum::routing::get;
    use std::net::{IpAddr, SocketAddr};
    use std::time::Duration;
    use tower::ServiceExt;

    fn cfg(enabled: bool, rps: f64, burst: u32) -> RateLimitConfig {
        RateLimitConfig {
            enabled,
            requests_per_second: rps,
            burst,
            // Tests exercise the key-by-IP path via X-Forwarded-For so
            // they don't need a real TCP listener.
            trust_forwarded_headers: true,
            trusted_proxies: Vec::new(),
            ..Default::default()
        }
    }

    fn app(config: &RateLimitConfig) -> Router {
        Router::new()
            .route("/", get(|| async { "ok" }))
            .layer(RateLimitLayer::from_config(config))
    }

    fn req_with_ip(ip: &str) -> Request<Body> {
        Request::builder()
            .method("GET")
            .uri("/")
            .header("X-Forwarded-For", ip)
            .body(Body::empty())
            .expect("infallible response builder")
    }

    fn limiter(trust: bool) -> Limiter {
        Limiter::from_config(&RateLimitConfig {
            enabled: true,
            requests_per_second: 10.0,
            burst: 5,
            trust_forwarded_headers: trust,
            trusted_proxies: Vec::new(),
            ..Default::default()
        })
    }

    fn limiter_with_trusted_proxies(proxies: &[&str]) -> Limiter {
        Limiter::from_config(&RateLimitConfig {
            enabled: true,
            requests_per_second: 10.0,
            burst: 5,
            trust_forwarded_headers: true,
            trusted_proxies: proxies.iter().map(|proxy| (*proxy).to_owned()).collect(),
            ..Default::default()
        })
    }

    impl Limiter {
        /// The client-IP bucket key of a request: its headers and peer, read
        /// the way [`Limiter::extract_key`] reads them.
        fn client_ip<B>(&self, req: &Request<B>) -> Option<String> {
            self.client_ip_parts(req.headers(), ProxyResolver::peer_ip(req))
        }
    }

    fn req_with_connect_info(xff: &str, peer: &str) -> Request<()> {
        let mut req: Request<()> = Request::builder()
            .header("X-Forwarded-For", xff)
            .body(())
            .expect("infallible response builder");
        let addr: SocketAddr = peer.parse().expect("test peer socket address parses");
        req.extensions_mut().insert(ConnectInfo(addr));
        req
    }

    #[tokio::test]
    async fn requests_under_limit_pass() {
        let app = app(&cfg(true, 1.0, 5));
        for _ in 0..5 {
            let response = app
                .clone()
                .oneshot(req_with_ip("1.1.1.1"))
                .await
                .expect("infallible response builder");
            assert_eq!(response.status(), StatusCode::OK);
            assert!(response.headers().get("x-ratelimit-limit").is_some());
        }
    }

    #[tokio::test]
    async fn request_over_limit_returns_429_with_retry_after() {
        let app = app(&cfg(true, 1.0, 2));

        for _ in 0..2 {
            let response = app
                .clone()
                .oneshot(req_with_ip("2.2.2.2"))
                .await
                .expect("infallible response builder");
            assert_eq!(response.status(), StatusCode::OK);
        }

        let response = app
            .clone()
            .oneshot(req_with_ip("2.2.2.2"))
            .await
            .expect("infallible response builder");
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        let retry_after = response
            .headers()
            .get(RETRY_AFTER)
            .expect("Retry-After header present")
            .to_str()
            .expect("infallible response builder")
            .parse::<u64>()
            .expect("Retry-After parses as integer seconds");
        assert!(retry_after >= 1);

        assert_eq!(
            response
                .headers()
                .get("x-ratelimit-remaining")
                .expect("infallible response builder")
                .to_str()
                .expect("infallible response builder"),
            "0"
        );
    }

    #[tokio::test]
    async fn request_429_has_problem_details_body() {
        let app = app(&cfg(true, 1.0, 1));

        let _ = app.clone().oneshot(req_with_ip("9.9.9.9")).await.unwrap();
        let response = app.clone().oneshot(req_with_ip("9.9.9.9")).await.unwrap();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);

        let ct = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            ct.contains("application/problem+json"),
            "content-type should be application/problem+json, got {ct}"
        );

        let reset = response.headers().get("x-ratelimit-reset");
        assert!(reset.is_some(), "x-ratelimit-reset must be present on 429");
    }

    #[test]
    fn cached_rate_limit_problem_bodies_match_a_fresh_render() {
        for label in KEY_CLASS_LABELS {
            assert_eq!(
                rate_limit_problem_body(label),
                rate_limit_problem_json(label),
                "{label}"
            );
        }
        // Every label key_class_label can produce is served from the cache.
        for key in ["1.2.3.4", "token:abc", "principal:n:u"] {
            let label = key_class_label(key);
            assert!(
                matches!(
                    rate_limit_problem_body(label),
                    std::borrow::Cow::Borrowed(_)
                ),
                "{label}"
            );
        }
        // A label outside the cache still renders, byte-identically.
        let unknown = rate_limit_problem_body("something else");
        assert!(matches!(unknown, std::borrow::Cow::Owned(_)));
        assert_eq!(unknown, rate_limit_problem_json("something else"));
    }

    #[tokio::test]
    async fn request_429_body_is_byte_identical_to_a_fresh_render() {
        // The cached body must match a per-denial render byte for byte.
        let app = app(&cfg(true, 1.0, 1));

        let _ = app.clone().oneshot(req_with_ip("9.9.9.10")).await.unwrap();
        let response = app.clone().oneshot(req_with_ip("9.9.9.10")).await.unwrap();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("429 body is buffered");
        assert_eq!(body, rate_limit_problem_json("ip").as_bytes());
    }

    #[tokio::test]
    async fn request_ok_has_ratelimit_reset_header() {
        let app = app(&cfg(true, 10.0, 5));
        let response = app.clone().oneshot(req_with_ip("8.8.8.8")).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            response.headers().get("x-ratelimit-reset").is_some(),
            "x-ratelimit-reset must be present on allowed responses"
        );
    }

    #[tokio::test]
    async fn different_ips_are_independent() {
        let app = app(&cfg(true, 0.1, 1));

        let ok_a = app
            .clone()
            .oneshot(req_with_ip("10.0.0.1"))
            .await
            .expect("infallible response builder");
        assert_eq!(ok_a.status(), StatusCode::OK);
        let blocked_a = app
            .clone()
            .oneshot(req_with_ip("10.0.0.1"))
            .await
            .expect("infallible response builder");
        assert_eq!(blocked_a.status(), StatusCode::TOO_MANY_REQUESTS);

        // IP B still has a full bucket.
        let ok_b = app
            .clone()
            .oneshot(req_with_ip("10.0.0.2"))
            .await
            .expect("infallible response builder");
        assert_eq!(ok_b.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn tokens_refill_over_time() {
        let app = app(&cfg(true, 50.0, 1));

        let first = app
            .clone()
            .oneshot(req_with_ip("3.3.3.3"))
            .await
            .expect("infallible response builder");
        assert_eq!(first.status(), StatusCode::OK);
        let blocked = app
            .clone()
            .oneshot(req_with_ip("3.3.3.3"))
            .await
            .expect("infallible response builder");
        assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS);

        // Wait long enough for one token to refill (50 rps -> 20ms per token).
        tokio::time::sleep(Duration::from_millis(80)).await;

        let after_refill = app
            .clone()
            .oneshot(req_with_ip("3.3.3.3"))
            .await
            .expect("infallible response builder");
        assert_eq!(after_refill.status(), StatusCode::OK);
    }

    #[test]
    fn build_backend_memory_config_returns_memory() {
        let config = RateLimitConfig {
            backend: RateLimitBackend::Memory,
            ..Default::default()
        };
        let backend = Limiter::build_backend(
            &config,
            &(std::sync::Arc::new(crate::time::SystemClock)
                as std::sync::Arc<dyn crate::time::ClockSource>),
        );
        assert!(matches!(backend, BucketBackend::Memory(_)));
    }

    #[cfg(feature = "redis")]
    #[test]
    fn build_backend_redis_with_empty_url_falls_back_to_memory() {
        let config = RateLimitConfig {
            backend: RateLimitBackend::Redis,
            redis: super::super::config::RateLimitRedisConfig {
                url: Some("   ".to_string()),
                key_prefix: "test".to_string(),
            },
            ..Default::default()
        };
        let backend = Limiter::build_backend(
            &config,
            &(std::sync::Arc::new(crate::time::SystemClock)
                as std::sync::Arc<dyn crate::time::ClockSource>),
        );
        assert!(matches!(backend, BucketBackend::Memory(_)));
    }

    #[test]
    fn memory_store_retry_after_calculation() {
        let store = MemoryStore::new();
        let now: Timestamp = "2025-01-01T00:00:00Z".parse().unwrap();
        // Burst 1.0, Refill 0.1 tokens/sec (10 sec per token)
        let _ = store.decide("ip1", now, 1.0, 0.1); // Consumes 1.0, bucket.tokens = 0.0

        // Immediately after, bucket.tokens = 0.0. Deficit = 1.0. Secs = 1.0 / 0.1 = 10.0
        match store.decide("ip1", now, 1.0, 0.1) {
            Decision::Denied {
                retry_after_secs, ..
            } => assert_eq!(retry_after_secs, 10),
            Decision::Allowed { .. } => panic!("Expected Denied"),
        }

        // 5 seconds later, bucket.tokens = 0.5. Deficit = 0.5. Secs = 0.5 / 0.1 = 5.0
        let later = now + SignedDuration::from_secs(5);
        match store.decide("ip1", later, 1.0, 0.1) {
            Decision::Denied {
                retry_after_secs, ..
            } => assert_eq!(retry_after_secs, 5),
            Decision::Allowed { .. } => panic!("Expected Denied"),
        }

        // 9.5 seconds later, bucket.tokens = 0.95. Deficit = 0.05. Secs = 0.05 / 0.1 = 0.5 -> ceil -> 1.0
        let even_later = now + SignedDuration::from_millis(9500);
        match store.decide("ip1", even_later, 1.0, 0.1) {
            Decision::Denied {
                retry_after_secs, ..
            } => assert_eq!(retry_after_secs, 1),
            Decision::Allowed { .. } => panic!("Expected Denied"),
        }
    }

    #[test]
    fn memory_store_repeat_key_updates_its_bucket_and_refreshes_lru_position() {
        let store = MemoryStore {
            buckets: Arc::new(Mutex::new(LruCache::new(
                NonZeroUsize::new(2).expect("2 is non-zero"),
            ))),
        };
        let now: Timestamp = "2025-01-01T00:00:00Z".parse().unwrap();
        assert!(matches!(
            store.decide("a", now, 2.0, 0.1),
            Decision::Allowed { remaining: 1, .. }
        ));
        assert!(matches!(
            store.decide("b", now, 2.0, 0.1),
            Decision::Allowed { remaining: 1, .. }
        ));
        // A repeat key keeps drawing down its own bucket and moves to the MRU end...
        assert!(matches!(
            store.decide("a", now, 2.0, 0.1),
            Decision::Allowed { remaining: 0, .. }
        ));
        // ...so the next new key evicts "b", not "a".
        assert!(matches!(
            store.decide("c", now, 2.0, 0.1),
            Decision::Allowed { remaining: 1, .. }
        ));
        let buckets = store.buckets.lock().unwrap();
        assert_eq!(buckets.len(), 2);
        assert!(buckets.contains("a") && buckets.contains("c") && !buckets.contains("b"));
        drop(buckets);
        // "a" kept its drained bucket through the eviction.
        match store.decide("a", now, 2.0, 0.1) {
            Decision::Denied {
                retry_after_secs, ..
            } => assert_eq!(retry_after_secs, 10),
            Decision::Allowed { .. } => panic!("Expected Denied"),
        }
        // An evicted key starts over with a full bucket.
        assert!(matches!(
            store.decide("b", now, 2.0, 0.1),
            Decision::Allowed { remaining: 1, .. }
        ));
    }

    #[test]
    fn rate_limit_service_poll_ready() {
        use std::convert::Infallible;
        use tower::Service;
        let config = RateLimitConfig::default();
        let mut service = RateLimitLayer::from_config(&config).layer(tower::service_fn(
            |_req: Request<Body>| async { Ok::<_, Infallible>(Response::new(Body::empty())) },
        ));

        let waker = futures::task::noop_waker();
        let mut cx = std::task::Context::from_waker(&waker);

        let poll = service.poll_ready(&mut cx);
        assert!(poll.is_ready());
    }

    #[test]
    fn client_ip_uses_proxy_appended_entry_without_proxy_list() {
        let req = req_with_connect_info("attacker_spoofed_ip, 198.51.100.77", "203.0.113.10:4000");
        assert_eq!(
            limiter(true).client_ip(&req).as_deref(),
            Some("198.51.100.77")
        );
    }

    #[test]
    fn client_ip_prefers_x_forwarded_for_proxy_appended_entry_without_proxy_list() {
        let req: Request<()> = Request::builder()
            .header("X-Forwarded-For", "1.2.3.4, 5.6.7.8")
            .body(())
            .expect("infallible response builder");
        assert_eq!(limiter(true).client_ip(&req).as_deref(), Some("5.6.7.8"));
    }

    #[test]
    fn client_ip_uses_rightmost_forwarded_entry_without_configured_proxy_list() {
        let req: Request<()> = Request::builder()
            .header("X-Forwarded-For", "198.51.100.77, 203.0.113.10")
            .body(())
            .expect("infallible response builder");

        assert_eq!(
            limiter(true).client_ip(&req).as_deref(),
            Some("203.0.113.10")
        );
    }

    #[test]
    fn client_ip_skips_peer_self_append_without_configured_proxy_list() {
        let req = req_with_connect_info("198.51.100.77, 203.0.113.10", "203.0.113.10:4000");

        assert_eq!(
            limiter(true).client_ip(&req).as_deref(),
            Some("198.51.100.77")
        );
    }

    #[test]
    fn client_ip_skips_configured_trusted_proxy_chain_entries() {
        let req = req_with_connect_info("198.51.100.77, 203.0.113.10", "203.0.113.10:4000");
        assert_eq!(
            limiter_with_trusted_proxies(&["203.0.113.10"])
                .client_ip(&req)
                .as_deref(),
            Some("198.51.100.77")
        );
    }

    #[test]
    fn client_ip_skips_configured_trusted_proxy_cidr_entries() {
        let req = req_with_connect_info("198.51.100.77, 203.0.113.10, 10.0.0.5", "10.0.0.5:4000");
        assert_eq!(
            limiter_with_trusted_proxies(&["203.0.113.0/24", "10.0.0.5"])
                .client_ip(&req)
                .as_deref(),
            Some("198.51.100.77")
        );
    }

    #[test]
    fn client_ip_accepts_forwarded_chain_from_configured_trusted_peer() {
        let req = req_with_connect_info("198.51.100.77, 203.0.113.10", "10.0.0.5:4000");

        assert_eq!(
            limiter_with_trusted_proxies(&["10.0.0.5", "203.0.113.10"])
                .client_ip(&req)
                .as_deref(),
            Some("198.51.100.77")
        );
    }

    #[test]
    fn client_ip_ignores_forwarded_chain_from_untrusted_peer() {
        let req = req_with_connect_info("198.51.100.77, 203.0.113.10", "192.0.2.44:4000");

        assert_eq!(
            limiter_with_trusted_proxies(&["203.0.113.10"])
                .client_ip(&req)
                .as_deref(),
            Some("192.0.2.44")
        );
    }

    #[test]
    fn client_ip_ignores_forwarded_headers_without_peer_when_trusted_proxies_configured() {
        let req: Request<()> = Request::builder()
            .header("X-Forwarded-For", "198.51.100.77, 203.0.113.10")
            .header("X-Real-IP", "198.51.100.88")
            .body(())
            .expect("infallible response builder");

        assert!(
            limiter_with_trusted_proxies(&["203.0.113.10"])
                .client_ip(&req)
                .is_none()
        );
    }

    #[test]
    fn client_ip_falls_back_to_peer_when_all_trusted_proxies_are_invalid() {
        let req = req_with_connect_info("198.51.100.77, 203.0.113.10", "192.0.2.44:4000");

        assert_eq!(
            limiter_with_trusted_proxies(&["203.0.113.10:443", "198.51.100.0/999"])
                .client_ip(&req)
                .as_deref(),
            Some("192.0.2.44")
        );
    }

    #[test]
    fn client_ip_trims_whitespace_when_trusted() {
        let req: Request<()> = Request::builder()
            .header("X-Forwarded-For", "  9.9.9.9  ")
            .body(())
            .expect("infallible response builder");
        assert_eq!(limiter(true).client_ip(&req).as_deref(), Some("9.9.9.9"));
    }

    #[test]
    fn client_ip_falls_back_to_x_real_ip_when_trusted() {
        let req: Request<()> = Request::builder()
            .header("X-Real-IP", "7.7.7.7")
            .body(())
            .expect("infallible response builder");
        assert_eq!(limiter(true).client_ip(&req).as_deref(), Some("7.7.7.7"));
    }

    #[test]
    fn client_ip_falls_back_to_connect_info() {
        let mut req: Request<()> = Request::builder()
            .body(())
            .expect("infallible response builder");
        let addr: SocketAddr = "127.0.0.1:4242"
            .parse()
            .expect("infallible response builder");
        req.extensions_mut().insert(ConnectInfo(addr));
        assert_eq!(limiter(true).client_ip(&req).as_deref(), Some("127.0.0.1"));
        // Untrusted limiter also falls back, since headers are ignored.
        assert_eq!(limiter(false).client_ip(&req).as_deref(), Some("127.0.0.1"));
    }

    #[test]
    fn client_ip_none_when_no_source() {
        // In-process callers without ConnectInfo (SSG, tests) must be
        // bypassed, not collapsed onto a shared fallback bucket.
        let req: Request<()> = Request::builder()
            .body(())
            .expect("infallible response builder");
        assert!(limiter(true).client_ip(&req).is_none());
        assert!(limiter(false).client_ip(&req).is_none());
    }

    #[test]
    fn client_ip_empty_xff_falls_through_to_x_real_ip_when_trusted() {
        let req: Request<()> = Request::builder()
            .header("X-Forwarded-For", "  ")
            .header("X-Real-IP", "8.8.8.8")
            .body(())
            .expect("infallible response builder");
        // The XFF client entry is empty after trim, so we fall back to X-Real-IP.
        assert_eq!(limiter(true).client_ip(&req).as_deref(), Some("8.8.8.8"));
    }

    #[test]
    fn client_ip_ignores_forwarded_headers_by_default() {
        // With `trust_forwarded_headers = false`, spoofed forwarding headers are
        // ignored and the peer address is the key.
        let mut req: Request<()> = Request::builder()
            .header("X-Forwarded-For", "1.2.3.4")
            .header("X-Real-IP", "5.6.7.8")
            .body(())
            .expect("infallible response builder");
        let addr: SocketAddr = "10.0.0.42:1111"
            .parse()
            .expect("infallible response builder");
        req.extensions_mut().insert(ConnectInfo(addr));
        assert_eq!(limiter(false).client_ip(&req).as_deref(), Some("10.0.0.42"));
    }

    #[tokio::test]
    async fn forwarded_headers_cannot_bypass_throttling_when_untrusted() {
        // Untrusted headers with ConnectInfo set: rotating XFF values must not
        // shard the bucket, since the peer IP is the only key source.
        let config = RateLimitConfig {
            enabled: true,
            requests_per_second: 0.1,
            burst: 1,
            trust_forwarded_headers: false,
            trusted_proxies: Vec::new(),
            ..Default::default()
        };
        let app = app(&config);
        let peer: SocketAddr = "198.51.100.1:2000"
            .parse()
            .expect("infallible response builder");

        let make_req = |xff: &str| {
            let mut req = Request::builder()
                .method("GET")
                .uri("/")
                .header("X-Forwarded-For", xff)
                .body(Body::empty())
                .expect("infallible response builder");
            req.extensions_mut().insert(ConnectInfo(peer));
            req
        };

        let first = app
            .clone()
            .oneshot(make_req("1.1.1.1"))
            .await
            .expect("infallible response builder");
        assert_eq!(first.status(), StatusCode::OK);
        // Different XFF value, but same peer → still throttled.
        let blocked = app
            .clone()
            .oneshot(make_req("2.2.2.2"))
            .await
            .expect("infallible response builder");
        assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn forwarded_header_chains_keep_independent_client_buckets() {
        let config = RateLimitConfig {
            enabled: true,
            requests_per_second: 0.1,
            burst: 1,
            trust_forwarded_headers: true,
            trusted_proxies: vec!["203.0.113.10".to_owned()],
            ..Default::default()
        };
        let app = app(&config);

        let req_with_chain = |client_ip: &str| {
            let mut req = Request::builder()
                .method("GET")
                .uri("/")
                .header("X-Forwarded-For", format!("{client_ip}, 203.0.113.10"))
                .body(Body::empty())
                .expect("infallible response builder");
            let peer: SocketAddr = "203.0.113.10:4000"
                .parse()
                .expect("test peer socket address parses");
            req.extensions_mut().insert(ConnectInfo(peer));
            req
        };

        let first_a = app
            .clone()
            .oneshot(req_with_chain("198.51.100.77"))
            .await
            .expect("infallible response builder");
        assert_eq!(first_a.status(), StatusCode::OK);

        let blocked_a = app
            .clone()
            .oneshot(req_with_chain("198.51.100.77"))
            .await
            .expect("infallible response builder");
        assert_eq!(blocked_a.status(), StatusCode::TOO_MANY_REQUESTS);

        let first_b = app
            .clone()
            .oneshot(req_with_chain("198.51.100.88"))
            .await
            .expect("infallible response builder");
        assert_eq!(first_b.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn requests_without_connect_info_bypass_rate_limit() {
        let config = RateLimitConfig {
            enabled: true,
            requests_per_second: 0.001,
            burst: 1,
            trust_forwarded_headers: false,
            trusted_proxies: Vec::new(),
            ..Default::default()
        };
        let app = app(&config);

        for _ in 0..10 {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri("/")
                        .body(Body::empty())
                        .expect("infallible response builder"),
                )
                .await
                .expect("infallible response builder");
            assert_eq!(response.status(), StatusCode::OK);
            assert!(
                response.headers().get("x-ratelimit-limit").is_none(),
                "bypassed requests should not carry rate-limit headers"
            );
        }
    }

    #[tokio::test]
    async fn requests_without_connect_info_bypass_when_trusted_proxies_configured() {
        let config = RateLimitConfig {
            enabled: true,
            requests_per_second: 0.001,
            burst: 1,
            trust_forwarded_headers: true,
            trusted_proxies: vec!["203.0.113.10".to_owned()],
            ..Default::default()
        };
        let app = app(&config);

        for _ in 0..3 {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri("/")
                        .header("X-Forwarded-For", "198.51.100.77, 203.0.113.10")
                        .header("X-Real-IP", "198.51.100.88")
                        .body(Body::empty())
                        .expect("infallible response builder"),
                )
                .await
                .expect("infallible response builder");
            assert_eq!(response.status(), StatusCode::OK);
            assert!(
                response.headers().get("x-ratelimit-limit").is_none(),
                "requests with configured trusted proxies but no peer must not trust forwarded headers"
            );
        }
    }

    #[tokio::test]
    async fn invalid_trusted_proxies_do_not_reopen_forwarded_header_trust() {
        let config = RateLimitConfig {
            enabled: true,
            requests_per_second: 0.001,
            burst: 1,
            trust_forwarded_headers: true,
            trusted_proxies: vec!["203.0.113.10:443".to_owned(), "198.51.100.0/999".to_owned()],
            ..Default::default()
        };
        let app = app(&config);
        let peer: SocketAddr = "192.0.2.44:4000"
            .parse()
            .expect("test peer socket address parses");

        let make_req = |xff: &str| {
            let mut req = Request::builder()
                .method("GET")
                .uri("/")
                .header("X-Forwarded-For", xff)
                .body(Body::empty())
                .expect("infallible response builder");
            req.extensions_mut().insert(ConnectInfo(peer));
            req
        };

        let first = app
            .clone()
            .oneshot(make_req("198.51.100.77"))
            .await
            .expect("infallible response builder");
        assert_eq!(first.status(), StatusCode::OK);

        let blocked = app
            .clone()
            .oneshot(make_req("198.51.100.88"))
            .await
            .expect("infallible response builder");
        assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS);
    }

    // ── Key strategy unit tests ───────────────────────────────────────────────

    #[test]
    fn extract_bearer_token_parses_authorization_header() {
        let req = Request::builder()
            .header("authorization", "Bearer my-secret-token")
            .body(())
            .unwrap();
        assert_eq!(extract_bearer_token(req.headers()), Some("my-secret-token"));
    }

    #[test]
    fn extract_bearer_token_case_insensitive_scheme() {
        let req = Request::builder()
            .header("authorization", "BEARER token123")
            .body(())
            .unwrap();
        assert_eq!(extract_bearer_token(req.headers()), Some("token123"));
    }

    #[test]
    fn extract_bearer_token_returns_none_for_non_bearer() {
        let req = Request::builder()
            .header("authorization", "Basic dXNlcjpwYXNz")
            .body(())
            .unwrap();
        assert!(extract_bearer_token(req.headers()).is_none());
    }

    #[test]
    fn extract_bearer_token_returns_none_when_absent() {
        let req = Request::builder().body(()).unwrap();
        assert!(extract_bearer_token(req.headers()).is_none());
    }

    #[test]
    fn key_class_label_ip() {
        assert_eq!(key_class_label("1.2.3.4"), "ip");
    }

    #[test]
    fn key_class_label_token() {
        assert_eq!(key_class_label("token:abc123"), "api token");
    }

    #[test]
    fn key_class_label_principal() {
        assert_eq!(
            key_class_label("principal:user-42"),
            "authenticated principal"
        );
    }

    #[test]
    fn group_ipv6_network_groups_public_ipv6_only() {
        for (raw, bucket) in [
            ("2001:db8:1:2::1", "2001:db8:1:2::/64"),
            ("2001:db8:1:2:ffff:ffff:ffff:ffff", "2001:db8:1:2::/64"),
            ("2001:db8:1:3::1", "2001:db8:1:3::/64"),
            ("2000::1", "2000:0:0:0::/64"),
            ("3fff:ffff::1", "3fff:ffff:0:0::/64"),
            // The ranges next to 2000::/3.
            ("1fff::1", "1fff::1"),
            ("4000::1", "4000::1"),
            ("::1", "::1"),
            ("::ffff:198.51.100.7", "::ffff:198.51.100.7"),
            ("64:ff9b::c633:6407", "64:ff9b::c633:6407"),
            ("fd00:1:2:3::1", "fd00:1:2:3::1"),
            ("fe80::1", "fe80::1"),
            ("198.51.100.7", "198.51.100.7"),
            ("token:2001:db8:1:2::1", "token:2001:db8:1:2::1"),
            ("principal:2001:db8:1:2::1", "principal:2001:db8:1:2::1"),
        ] {
            assert_eq!(group_ipv6_network(raw.to_owned()), bucket, "{raw}");
        }
    }

    #[test]
    fn the_tier_hook_sees_the_whole_ipv6_address() {
        let config = RateLimitConfig {
            enabled: true,
            ..Default::default()
        };
        let seen = Arc::new(Mutex::new(Vec::new()));
        let hook_seen = Arc::clone(&seen);
        let layer = RateLimitLayer::from_config(&config).with_tier_hook(move |value: &str| {
            hook_seen.lock().unwrap().push(value.to_owned());
            None
        });
        let mut req = Request::new(());
        req.extensions_mut()
            .insert(ConnectInfo(std::net::SocketAddr::from((
                "2001:db8:1:2::1".parse::<Ipv6Addr>().unwrap(),
                4000,
            ))));
        let (key, ..) = layer.limiter.resolve_key_and_params(&req).unwrap();
        assert_eq!(key, "2001:db8:1:2::/64");
        assert_eq!(*seen.lock().unwrap(), ["2001:db8:1:2::1"]);
    }

    #[test]
    fn tenant_qualify_bucket_key_tags_when_tenant_absent() {
        assert_eq!(
            tenant_qualify_bucket_key(KeyStrategy::AuthenticatedPrincipal, "principal:user-42"),
            "principal:n:user-42"
        );
    }

    #[test]
    fn tenant_qualify_bucket_key_ip_fallback_is_noop() {
        // `raw_key` never starts with "principal:" here (the caller never
        // resolved a `RateLimitPrincipal`), so it passes through untouched —
        // and can never collide with a tagged key, which always does.
        assert_eq!(
            tenant_qualify_bucket_key(KeyStrategy::AuthenticatedPrincipal, "1.2.3.4"),
            "1.2.3.4"
        );
    }

    #[test]
    fn tenant_qualify_bucket_key_tenant_present_and_absent_families_are_disjoint() {
        // A tenant-absent request whose id mimics a tenant-qualified encoding
        // must not land in that tenant's bucket: the `t`/`n` tag keeps the two
        // families disjoint whatever the strings contain.
        let tenant_present = crate::tenancy::CURRENT_TENANT
            .sync_scope(Some(crate::tenancy::TenantId::new("a")), || {
                tenant_qualify_bucket_key(KeyStrategy::AuthenticatedPrincipal, "principal:bc")
            });
        let tenant_absent =
            tenant_qualify_bucket_key(KeyStrategy::AuthenticatedPrincipal, "principal:t1:abc");
        assert_ne!(
            tenant_present, tenant_absent,
            "a tenant-qualified key must never equal a tenant-absent key, however the \
             tenant-absent request's principal id is crafted"
        );
    }

    #[test]
    fn tenant_qualify_bucket_key_is_noop_for_non_principal_strategies() {
        crate::tenancy::CURRENT_TENANT.sync_scope(
            Some(crate::tenancy::TenantId::new("tenant-a")),
            || {
                assert_eq!(
                    tenant_qualify_bucket_key(KeyStrategy::Ip, "1.2.3.4"),
                    "1.2.3.4"
                );
                assert_eq!(
                    tenant_qualify_bucket_key(KeyStrategy::ApiToken, "token:abc"),
                    "token:abc"
                );
            },
        );
    }

    #[test]
    fn tenant_qualify_owned_bucket_key_matches_the_borrowed_form() {
        let cases = [
            (KeyStrategy::Ip, "1.2.3.4"),
            (KeyStrategy::ApiToken, "token:abc"),
            (KeyStrategy::AuthenticatedPrincipal, "1.2.3.4"),
            (KeyStrategy::AuthenticatedPrincipal, "principal:user-42"),
        ];
        for tenant in [None, Some("tenant-a".to_owned())] {
            crate::tenancy::CURRENT_TENANT.sync_scope(
                tenant.map(crate::tenancy::TenantId::from),
                || {
                    for (strategy, raw) in cases {
                        assert_eq!(
                            tenant_qualify_owned_bucket_key(strategy, raw.to_owned()),
                            tenant_qualify_bucket_key(strategy, raw),
                            "{strategy:?} {raw:?}"
                        );
                    }
                },
            );
        }
    }

    #[test]
    fn tenant_qualify_owned_bucket_key_moves_an_unqualified_key() {
        // Nothing to qualify: the same allocation comes back, not a copy.
        crate::tenancy::CURRENT_TENANT.sync_scope(
            Some(crate::tenancy::TenantId::new("tenant-a")),
            || {
                for (strategy, raw) in [
                    (KeyStrategy::Ip, "1.2.3.4"),
                    (KeyStrategy::AuthenticatedPrincipal, "1.2.3.4"),
                ] {
                    let raw = raw.to_owned();
                    let ptr = raw.as_ptr();
                    let key = tenant_qualify_owned_bucket_key(strategy, raw);
                    assert_eq!(key, "1.2.3.4");
                    assert_eq!(key.as_ptr(), ptr, "{strategy:?} must move, not copy");
                }
            },
        );
    }

    #[test]
    fn tenant_qualify_bucket_key_folds_in_tenant() {
        crate::tenancy::CURRENT_TENANT.sync_scope(
            Some(crate::tenancy::TenantId::new("tenant-a")),
            || {
                let key = tenant_qualify_bucket_key(
                    KeyStrategy::AuthenticatedPrincipal,
                    "principal:user-42",
                );
                assert!(
                    key.starts_with("principal:"),
                    "must stay classifiable as an authenticated-principal key: {key}"
                );
                assert_ne!(
                    key, "principal:user-42",
                    "must differ from the unqualified key once a tenant is ambient"
                );
            },
        );
    }

    #[test]
    fn tenant_qualify_bucket_key_does_not_confuse_tenant_and_id_boundaries_with_colons() {
        // A `:`-joined "tenant:id" is not injective: tenant="a:b" id="c" and
        // tenant="a" id="b:c" both render as "a:b:c".
        let key_1 = crate::tenancy::CURRENT_TENANT
            .sync_scope(Some(crate::tenancy::TenantId::new("a:b")), || {
                tenant_qualify_bucket_key(KeyStrategy::AuthenticatedPrincipal, "principal:c")
            });
        let key_2 = crate::tenancy::CURRENT_TENANT
            .sync_scope(Some(crate::tenancy::TenantId::new("a")), || {
                tenant_qualify_bucket_key(KeyStrategy::AuthenticatedPrincipal, "principal:b:c")
            });
        assert_ne!(
            key_1, key_2,
            "tenant \"a:b\" + id \"c\" must not produce the same bucket key as tenant \"a\" + \
             id \"b:c\""
        );
    }

    #[test]
    fn tenant_qualify_bucket_key_does_not_confuse_tenant_and_id_boundaries_with_nul() {
        // Session- and JWT-sourced tenants and `RateLimitPrincipal` ids can
        // contain `\0`, so a `\0` delimiter would not be injective either.
        let key_1 = crate::tenancy::CURRENT_TENANT
            .sync_scope(Some(crate::tenancy::TenantId::new("a")), || {
                tenant_qualify_bucket_key(KeyStrategy::AuthenticatedPrincipal, "principal:b\0c")
            });
        let key_2 = crate::tenancy::CURRENT_TENANT
            .sync_scope(Some(crate::tenancy::TenantId::new("a\0b")), || {
                tenant_qualify_bucket_key(KeyStrategy::AuthenticatedPrincipal, "principal:c")
            });
        assert_ne!(
            key_1, key_2,
            "tenant \"a\" + id \"b\\0c\" must not produce the same bucket key as tenant \
             \"a\\0b\" + id \"c\""
        );
    }

    #[test]
    fn key_strategy_extract_api_token_with_header() {
        let config = RateLimitConfig {
            key_strategy: KeyStrategy::ApiToken,
            trust_forwarded_headers: true,
            ..Default::default()
        };
        let limiter = Limiter::from_config(&config);
        let req = Request::builder()
            .header("authorization", "Bearer tok-abc")
            .header("X-Forwarded-For", "1.2.3.4")
            .body(())
            .unwrap();
        let key = limiter.extract_key(&req).unwrap();
        assert_eq!(key, "token:tok-abc");
    }

    #[test]
    fn key_strategy_api_token_falls_back_to_ip() {
        let config = RateLimitConfig {
            key_strategy: KeyStrategy::ApiToken,
            trust_forwarded_headers: true,
            ..Default::default()
        };
        let limiter = Limiter::from_config(&config);
        let req: Request<()> = Request::builder()
            .header("X-Forwarded-For", "5.5.5.5")
            .body(())
            .unwrap();
        let key = limiter.extract_key(&req).unwrap();
        assert_eq!(key, "5.5.5.5");
    }

    #[test]
    fn key_strategy_principal_uses_extension() {
        let config = RateLimitConfig {
            key_strategy: KeyStrategy::AuthenticatedPrincipal,
            trust_forwarded_headers: true,
            ..Default::default()
        };
        let limiter = Limiter::from_config(&config);
        let mut req: Request<()> = Request::builder().body(()).unwrap();
        req.extensions_mut()
            .insert(RateLimitPrincipal("user-99".into()));
        let key = limiter.extract_key(&req).unwrap();
        assert_eq!(key, "principal:user-99");
    }

    #[test]
    fn key_strategy_principal_falls_back_to_ip() {
        let config = RateLimitConfig {
            key_strategy: KeyStrategy::AuthenticatedPrincipal,
            trust_forwarded_headers: true,
            ..Default::default()
        };
        let limiter = Limiter::from_config(&config);
        let req: Request<()> = Request::builder()
            .header("X-Forwarded-For", "5.5.5.5")
            .body(())
            .unwrap();
        let key = limiter.extract_key(&req).unwrap();
        assert_eq!(key, "5.5.5.5");
    }

    // ── Redis backend build_backend fallback tests ────────────────────────────

    #[cfg(feature = "redis")]
    #[tokio::test]
    async fn redis_store_debug_format() {
        use super::super::config::RateLimitBackendFailure;
        let client = crate::redis_tls::open_client("redis://127.0.0.1/").unwrap();
        let connection = redis::aio::ConnectionManager::new_lazy_with_config(
            client,
            redis::aio::ConnectionManagerConfig::new(),
        )
        .unwrap();
        let store = RedisStore::new(
            connection,
            "test_prefix".to_string(),
            RateLimitBackendFailure::FailOpen,
            std::sync::Arc::new(crate::time::SystemClock),
        );
        let dbg = format!("{store:?}");
        assert!(dbg.contains("RedisStore"));
        assert!(dbg.contains("key_prefix"));
        assert!(dbg.contains("test_prefix"));
        assert!(dbg.contains("failure_mode"));
        assert!(dbg.contains("FailOpen"));
    }

    #[cfg(feature = "redis")]
    #[test]
    fn rate_limit_script_is_the_lua_source_built_once() {
        // Same SHA as a per-call `Script::new`, so the `EVALSHA` every
        // decision sends still matches scripts already cached on running
        // Redis servers.
        assert_eq!(
            RATE_LIMIT_SCRIPT.get_hash(),
            redis::Script::new(RATE_LIMIT_LUA).get_hash()
        );
    }

    #[cfg(feature = "redis")]
    #[test]
    fn build_backend_falls_back_to_memory_when_redis_url_missing() {
        use super::super::config::{
            RateLimitBackend, RateLimitBackendFailure, RateLimitRedisConfig,
        };
        let config = RateLimitConfig {
            enabled: true,
            requests_per_second: 10.0,
            burst: 5,
            trust_forwarded_headers: false,
            trusted_proxies: Vec::new(),
            backend: RateLimitBackend::Redis,
            redis: RateLimitRedisConfig {
                url: None,
                key_prefix: "test:rl".to_owned(),
            },
            on_backend_failure: RateLimitBackendFailure::FailOpen,
            ..Default::default()
        };
        let limiter = Limiter::from_config(&config);
        assert!(matches!(limiter.backend, BucketBackend::Memory(_)));
    }

    #[cfg(feature = "redis")]
    #[test]
    fn build_backend_falls_back_to_memory_for_invalid_redis_url() {
        use super::super::config::{
            RateLimitBackend, RateLimitBackendFailure, RateLimitRedisConfig,
        };
        let config = RateLimitConfig {
            enabled: true,
            requests_per_second: 10.0,
            burst: 5,
            trust_forwarded_headers: false,
            trusted_proxies: Vec::new(),
            backend: RateLimitBackend::Redis,
            redis: RateLimitRedisConfig {
                url: Some("not_a_valid_redis_url://???".to_owned()),
                key_prefix: "test:rl".to_owned(),
            },
            on_backend_failure: RateLimitBackendFailure::FailClosed,
            ..Default::default()
        };
        let limiter = Limiter::from_config(&config);
        assert!(matches!(limiter.backend, BucketBackend::Memory(_)));
    }

    // ── #[throttle] per-route limiter construction (bugs #1350) ────────────────

    /// Bug 1: on the shared Redis backend the per-route bucket must be namespaced
    /// by route/name so distinct routes — and the global limiter — never collide.
    #[cfg(feature = "redis")]
    #[tokio::test]
    async fn throttle_limiter_namespaces_redis_key_prefix_by_route() {
        // A lazy Redis `ConnectionManager` needs a Tokio reactor, though no
        // request is issued.
        use super::super::config::{
            RateLimitBackend, RateLimitBackendFailure, RateLimitRedisConfig,
        };

        fn redis_prefix(limiter: &Limiter) -> String {
            match &limiter.backend {
                BucketBackend::Redis(store) => store.key_prefix.clone(),
                BucketBackend::Memory(_) => panic!("expected Redis backend"),
            }
        }

        let global = RateLimitConfig {
            enabled: true,
            requests_per_second: 100.0,
            burst: 100,
            backend: RateLimitBackend::Redis,
            redis: RateLimitRedisConfig {
                // A valid URL builds a *lazy* connection manager without dialing,
                // so we get a real RedisStore whose key_prefix we can inspect.
                url: Some("redis://127.0.0.1/".to_owned()),
                key_prefix: "app:rl".to_owned(),
            },
            on_backend_failure: RateLimitBackendFailure::FailOpen,
            ..Default::default()
        };
        let tp = TrustedProxiesConfig::default();

        let route_a = build_throttle_limiter(
            &global,
            &tp,
            "route:a",
            5,
            60,
            KeyStrategy::Ip,
            std::sync::Arc::new(crate::time::SystemClock),
        );
        let route_b = build_throttle_limiter(
            &global,
            &tp,
            "route:b",
            5,
            60,
            KeyStrategy::Ip,
            std::sync::Arc::new(crate::time::SystemClock),
        );
        let named = build_throttle_limiter(
            &global,
            &tp,
            "named:login",
            5,
            60,
            KeyStrategy::Ip,
            std::sync::Arc::new(crate::time::SystemClock),
        );
        let global_limiter = Limiter::from_config(&global);

        // (i) two different routes for the same client → different Redis keyspace.
        assert_ne!(redis_prefix(&route_a), redis_prefix(&route_b));
        // (ii) a throttled route and the global limiter → different Redis keyspace.
        assert_ne!(redis_prefix(&route_a), redis_prefix(&global_limiter));
        assert_ne!(redis_prefix(&named), redis_prefix(&global_limiter));
        // The route namespace is folded under the shared global prefix.
        assert_eq!(redis_prefix(&route_a), "app:rl:route:a");
        assert_eq!(redis_prefix(&route_b), "app:rl:route:b");
        assert_eq!(redis_prefix(&named), "app:rl:named:login");
        // The global limiter keeps the bare prefix.
        assert_eq!(redis_prefix(&global_limiter), "app:rl");
    }

    /// Bug 2: when the app configures the recommended top-level
    /// `[security.trusted_proxies]` (and no legacy `security.rate_limit.*` proxy
    /// fields), `#[throttle(key = "ip")]` must resolve the real forwarded client
    /// IP — the same resolver the global tower layer uses — not the proxy peer.
    #[test]
    fn throttle_limiter_uses_top_level_trusted_proxies_resolver() {
        let global = RateLimitConfig {
            enabled: true,
            requests_per_second: 10.0,
            burst: 5,
            // Legacy rate-limit proxy fields intentionally unset.
            trust_forwarded_headers: false,
            trusted_proxies: Vec::new(),
            ..Default::default()
        };
        let tp = TrustedProxiesConfig {
            ranges: Vec::new(),
            trusted_hops: Some(1),
            trust_forwarded_headers: true,
        };
        let limiter = build_throttle_limiter(
            &global,
            &tp,
            "route:x",
            5,
            60,
            KeyStrategy::Ip,
            std::sync::Arc::new(crate::time::SystemClock),
        );

        // XFF: real client, then one proxy hop; the TCP peer is the load balancer.
        let req = req_with_connect_info("1.1.1.1, 2.2.2.2", "9.9.9.9:4000");
        // trusted_hops = 1 peels the load balancer, leaving the real client
        // rather than the peer 9.9.9.9.
        assert_eq!(limiter.extract_key(&req).as_deref(), Some("1.1.1.1"));
    }

    /// Bug 2 precedence: an explicit legacy `security.rate_limit.*` proxy config
    /// still wins over the top-level resolver, matching the global tower layer.
    #[test]
    fn throttle_limiter_prefers_legacy_rate_limit_proxy_config() {
        let global = RateLimitConfig {
            enabled: true,
            requests_per_second: 10.0,
            burst: 5,
            // Legacy field set → legacy resolver takes precedence.
            trust_forwarded_headers: true,
            trusted_proxies: Vec::new(),
            ..Default::default()
        };
        let tp = TrustedProxiesConfig {
            ranges: Vec::new(),
            trusted_hops: Some(1),
            trust_forwarded_headers: true,
        };
        let limiter = build_throttle_limiter(
            &global,
            &tp,
            "route:y",
            5,
            60,
            KeyStrategy::Ip,
            std::sync::Arc::new(crate::time::SystemClock),
        );

        let req = req_with_connect_info("1.1.1.1, 2.2.2.2", "9.9.9.9:4000");
        // Legacy resolver (trust_forwarded_headers = true, no hops/ranges) uses
        // the rightmost forwarded entry, not the hop-peeled top-level result.
        assert_eq!(limiter.extract_key(&req).as_deref(), Some("2.2.2.2"));
    }

    /// Bug (#1662 / Codex P2): the process-wide throttle registry was keyed by
    /// route/name only. The fingerprint must differ whenever any input
    /// `build_throttle_limiter` bakes into the `Limiter` differs, and match when
    /// they are identical, so distinct-config apps get distinct limiters while
    /// byte-identical configs still share one bucket.
    #[test]
    fn throttle_config_fingerprint_separates_distinct_configs() {
        let base = RateLimitConfig {
            enabled: true,
            ..Default::default()
        };
        let tp = TrustedProxiesConfig::default();

        // Identical config + key strategy → identical fingerprint (shared bucket).
        assert_eq!(
            throttle_config_fingerprint(&base, &tp, KeyStrategy::Ip),
            throttle_config_fingerprint(&base, &tp, KeyStrategy::Ip),
        );

        // Key strategy differs → fingerprint differs.
        assert_ne!(
            throttle_config_fingerprint(&base, &tp, KeyStrategy::Ip),
            throttle_config_fingerprint(&base, &tp, KeyStrategy::AuthenticatedPrincipal),
        );

        // Top-level trusted-proxy resolver inputs differ → fingerprint differs.
        let tp2 = TrustedProxiesConfig {
            ranges: Vec::new(),
            trusted_hops: Some(2),
            trust_forwarded_headers: true,
        };
        assert_ne!(
            throttle_config_fingerprint(&base, &tp, KeyStrategy::Ip),
            throttle_config_fingerprint(&base, &tp2, KeyStrategy::Ip),
        );

        // Legacy `security.rate_limit.*` proxy inputs differ → fingerprint differs.
        let legacy = RateLimitConfig {
            trust_forwarded_headers: true,
            ..base.clone()
        };
        assert_ne!(
            throttle_config_fingerprint(&base, &tp, KeyStrategy::Ip),
            throttle_config_fingerprint(&legacy, &tp, KeyStrategy::Ip),
        );
    }

    /// Bug (#1662 / Codex P2): under the redis feature, backend selection, Redis
    /// key prefix, and backend-failure posture also bake into the limiter and so
    /// must move the fingerprint.
    #[cfg(feature = "redis")]
    #[test]
    fn throttle_config_fingerprint_separates_redis_config() {
        use super::super::config::{
            RateLimitBackend, RateLimitBackendFailure, RateLimitRedisConfig,
        };

        let memory = RateLimitConfig {
            enabled: true,
            ..Default::default()
        };
        let tp = TrustedProxiesConfig::default();
        let redis = RateLimitConfig {
            backend: RateLimitBackend::Redis,
            redis: RateLimitRedisConfig {
                url: Some("redis://127.0.0.1/".to_owned()),
                key_prefix: "app:rl".to_owned(),
            },
            ..memory.clone()
        };

        // Memory vs Redis backend → fingerprint differs.
        assert_ne!(
            throttle_config_fingerprint(&memory, &tp, KeyStrategy::Ip),
            throttle_config_fingerprint(&redis, &tp, KeyStrategy::Ip),
        );

        // Different Redis key prefix → fingerprint differs.
        let redis_other_prefix = RateLimitConfig {
            redis: RateLimitRedisConfig {
                url: Some("redis://127.0.0.1/".to_owned()),
                key_prefix: "other:rl".to_owned(),
            },
            ..redis.clone()
        };
        assert_ne!(
            throttle_config_fingerprint(&redis, &tp, KeyStrategy::Ip),
            throttle_config_fingerprint(&redis_other_prefix, &tp, KeyStrategy::Ip),
        );

        // Different backend-failure posture → fingerprint differs.
        let redis_fail_closed = RateLimitConfig {
            on_backend_failure: RateLimitBackendFailure::FailClosed,
            ..redis.clone()
        };
        assert_ne!(
            throttle_config_fingerprint(&redis, &tp, KeyStrategy::Ip),
            throttle_config_fingerprint(&redis_fail_closed, &tp, KeyStrategy::Ip),
        );
    }

    /// Bug (#1662 / Codex P2): two `AppState`s with DIFFERENT configs sharing one
    /// process must NOT reuse each other's cached limiter for the same route id.
    /// Exercises the real process-wide registry exactly as `__check_throttle`
    /// does (fingerprint-qualified cache key), using a route id unique to this
    /// test so no sibling test can clear or collide with its entries.
    #[test]
    fn throttle_registry_scopes_cached_limiter_by_config_fingerprint() {
        let route = "route:m1662_multi_app";
        let global = RateLimitConfig {
            enabled: true,
            ..Default::default()
        };
        let tp = TrustedProxiesConfig::default();

        // Mirror `__check_throttle`'s cache lookup against the shared registry,
        // including the app-id prefix the real key carries (fixed here since this
        // test drives the registry directly rather than through an `AppState`).
        let app_id: u64 = 424_242;
        let get = |key_strategy: KeyStrategy| -> Arc<Limiter> {
            let fp = throttle_config_fingerprint(&global, &tp, key_strategy);
            let cache_key = format!("{app_id}:{route}@{fp:016x}");
            let mut reg = throttle_registry()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Arc::clone(reg.entry(cache_key).or_insert_with(|| {
                build_throttle_limiter(
                    &global,
                    &tp,
                    route,
                    5,
                    60,
                    key_strategy,
                    std::sync::Arc::new(crate::time::SystemClock),
                )
            }))
        };

        // App A keys by IP; App B keys by authenticated principal — same route id.
        let app_a = get(KeyStrategy::Ip);
        let app_b = get(KeyStrategy::AuthenticatedPrincipal);

        // Distinct instances: App B did NOT inherit App A's cached limiter.
        assert!(!Arc::ptr_eq(&app_a, &app_b));
        // Each carries its own key strategy.
        assert_eq!(app_a.key_strategy, KeyStrategy::Ip);
        assert_eq!(app_b.key_strategy, KeyStrategy::AuthenticatedPrincipal);

        // Re-requesting App A's exact config returns the SAME cached Arc, so
        // identical configs still share one bucket (registry can't grow unbounded).
        let app_a_again = get(KeyStrategy::Ip);
        assert!(Arc::ptr_eq(&app_a, &app_a_again));
    }

    #[test]
    fn is_trusted_proxy_returns_false_for_untrusted_ip() {
        use crate::security::config::TrustedProxiesConfig;
        use crate::security::trusted_proxies::ProxyResolver;

        let resolver = ProxyResolver::from_config(&TrustedProxiesConfig {
            ranges: vec!["10.0.0.0/8".to_string()],
            trusted_hops: None,
            trust_forwarded_headers: true,
        });

        let untrusted_ip: IpAddr = "192.168.1.1".parse().unwrap();
        let peer_addr: std::net::SocketAddr = format!("{untrusted_ip}:1234").parse().unwrap();
        let mut req: axum::http::Request<()> = axum::http::Request::builder()
            .header("x-forwarded-for", "10.0.0.1")
            .body(())
            .unwrap();
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(peer_addr));
        // Untrusted peer: should return peer IP, not XFF value.
        let client_ip = resolver.resolve_client_addr(&req).unwrap();
        assert_eq!(client_ip, untrusted_ip);
    }

    // ── Path override tests ───────────────────────────────────────────────────

    #[tokio::test]
    async fn path_override_applies_stricter_burst() {
        let config = RateLimitConfig {
            enabled: true,
            requests_per_second: 0.1,
            burst: 5, // global: 5
            trust_forwarded_headers: true,
            ..Default::default()
        };

        let layer = RateLimitLayer::from_config(&config).with_path_override(
            "/strict",
            RateLimitOverride {
                burst: Some(1), // override: 1
                requests_per_second: None,
            },
        );

        let app = Router::new()
            .route("/strict", get(|| async { "strict" }))
            .route("/normal", get(|| async { "normal" }))
            .layer(layer);

        let strict_req = || {
            Request::builder()
                .method("GET")
                .uri("/strict")
                .header("X-Forwarded-For", "2.2.2.2")
                .body(Body::empty())
                .unwrap()
        };
        let normal_req = || {
            Request::builder()
                .method("GET")
                .uri("/normal")
                .header("X-Forwarded-For", "2.2.2.2")
                .body(Body::empty())
                .unwrap()
        };

        // /strict: 1 allowed, then denied.
        let r = app.clone().oneshot(strict_req()).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let r = app.clone().oneshot(strict_req()).await.unwrap();
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);

        // /normal: still uses global burst=5, should pass.
        for _ in 0..3 {
            let r = app.clone().oneshot(normal_req()).await.unwrap();
            assert_eq!(r.status(), StatusCode::OK);
        }
    }

    // ── RateLimitEnvelopeCounted scoping (MCP replay) tests ────────────────────

    fn envelope_counted_req(uri: &str) -> Request<Body> {
        let mut req = Request::builder()
            .method("GET")
            .uri(uri)
            .header("X-Forwarded-For", "2.2.2.2")
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(RateLimitEnvelopeCounted);
        req
    }

    #[tokio::test]
    async fn envelope_counted_marker_honored_only_by_framework_default_limiter() {
        // The framework's default limiter shares the MCP envelope's bucket, so a
        // `RateLimitEnvelopeCounted` replay must bypass it (no double-count).
        let config = RateLimitConfig {
            enabled: true,
            requests_per_second: 0.1,
            burst: 1,
            trust_forwarded_headers: true,
            ..Default::default()
        };
        let layer = RateLimitLayer::from_config(&config).honoring_mcp_exempt();
        let app = Router::new()
            .route("/api/strict", get(|| async { "ok" }))
            .layer(layer);

        // Even past the burst of 1, every envelope-counted request passes.
        for _ in 0..3 {
            let r = app
                .clone()
                .oneshot(envelope_counted_req("/api/strict"))
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::OK);
        }
    }

    #[tokio::test]
    async fn envelope_counted_marker_ignored_by_user_path_override_limiter() {
        // A user path-override limiter does not share the envelope's bucket, so an
        // MCP replay still consumes its route-specific bucket.
        let config = RateLimitConfig {
            enabled: true,
            requests_per_second: 0.1,
            burst: 5,
            trust_forwarded_headers: true,
            ..Default::default()
        };
        let layer = RateLimitLayer::from_config(&config).with_path_override(
            "/api/strict",
            RateLimitOverride {
                burst: Some(1),
                requests_per_second: None,
            },
        );
        let app = Router::new()
            .route("/api/strict", get(|| async { "ok" }))
            .layer(layer);

        // Override burst is 1: the first envelope-counted replay passes, the
        // second is denied despite carrying `RateLimitEnvelopeCounted`.
        let r = app
            .clone()
            .oneshot(envelope_counted_req("/api/strict"))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let r = app
            .clone()
            .oneshot(envelope_counted_req("/api/strict"))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
    }

    fn exempt_req(uri: &str) -> Request<Body> {
        let mut req = Request::builder()
            .method("GET")
            .uri(uri)
            .header("X-Forwarded-For", "2.2.2.2")
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(RateLimitExempt);
        req
    }

    #[tokio::test]
    async fn genuine_exempt_marker_bypasses_framework_default_limiter() {
        // `RateLimitExempt` bypasses every limiter, the framework default included.
        let config = RateLimitConfig {
            enabled: true,
            requests_per_second: 0.1,
            burst: 1,
            trust_forwarded_headers: true,
            ..Default::default()
        };
        let layer = RateLimitLayer::from_config(&config).honoring_mcp_exempt();
        let app = Router::new()
            .route("/api/strict", get(|| async { "ok" }))
            .layer(layer);

        // Burst is 1, yet every exempt request passes.
        for _ in 0..3 {
            let r = app
                .clone()
                .oneshot(exempt_req("/api/strict"))
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::OK);
        }
    }

    #[tokio::test]
    async fn genuine_exempt_marker_bypasses_user_path_override_limiter() {
        // Unlike `RateLimitEnvelopeCounted`, `RateLimitExempt` also bypasses a user
        // path-override limiter, which does not set `honors_mcp_exempt`.
        let config = RateLimitConfig {
            enabled: true,
            requests_per_second: 0.1,
            burst: 5,
            trust_forwarded_headers: true,
            ..Default::default()
        };
        let layer = RateLimitLayer::from_config(&config).with_path_override(
            "/api/strict",
            RateLimitOverride {
                burst: Some(1),
                requests_per_second: None,
            },
        );
        let app = Router::new()
            .route("/api/strict", get(|| async { "ok" }))
            .layer(layer);

        // Override burst is 1, yet every exempt request passes.
        for _ in 0..3 {
            let r = app
                .clone()
                .oneshot(exempt_req("/api/strict"))
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::OK);
        }
    }

    // ── Tier hook tests ───────────────────────────────────────────────────────

    #[tokio::test]
    async fn tier_hook_assigns_correct_burst_to_tier() {
        use super::super::config::RateLimitTierConfig;
        use std::collections::HashMap;

        let mut tiers = HashMap::new();
        tiers.insert(
            "premium".to_owned(),
            RateLimitTierConfig {
                requests_per_second: 0.1,
                burst: 10,
            },
        );

        let config = RateLimitConfig {
            enabled: true,
            requests_per_second: 0.1,
            burst: 1, // default
            key_strategy: KeyStrategy::AuthenticatedPrincipal,
            tiers,
            ..Default::default()
        };

        let layer = RateLimitLayer::from_config(&config).with_tier_hook(|key| {
            // key is the raw value after stripping the scheme prefix.
            if key.starts_with("vip_") {
                Some("premium".to_owned())
            } else {
                None
            }
        });

        let app = Router::new()
            .route("/", get(|| async { "ok" }))
            .layer(layer);

        let make_req = |principal: &str| {
            let mut req = Request::builder()
                .method("GET")
                .uri("/")
                .body(Body::empty())
                .unwrap();
            req.extensions_mut()
                .insert(RateLimitPrincipal(principal.into()));
            req
        };

        // Premium user: burst=10.
        for i in 0..10 {
            let r = app.clone().oneshot(make_req("vip_user")).await.unwrap();
            assert_eq!(r.status(), StatusCode::OK, "premium request {i} failed");
        }
        let r = app.clone().oneshot(make_req("vip_user")).await.unwrap();
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);

        // Regular user: burst=1.
        let r = app.clone().oneshot(make_req("regular_user")).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let r = app.clone().oneshot(make_req("regular_user")).await.unwrap();
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
    }

    // ── #[throttle] unit tests ────────────────────────────────────────────

    #[test]
    fn resolve_throttle_params_inline_uses_defaults_from_global_key_strategy() {
        let global = RateLimitConfig {
            key_strategy: KeyStrategy::AuthenticatedPrincipal,
            ..Default::default()
        };
        let spec = ThrottleSpec::Inline {
            limit: 5,
            per_secs: 60,
            key: None,
        };
        // No MatchedPath (fallback / unnested route): bare route_id.
        let (limit, per, key, reg_key) =
            resolve_throttle_params("m::h", None, &spec, &global).expect("params");
        assert_eq!(limit, 5);
        assert_eq!(per, 60);
        assert_eq!(key, KeyStrategy::AuthenticatedPrincipal);
        assert_eq!(reg_key.to_string(), "route:m::h");
    }

    #[test]
    fn resolve_throttle_params_inline_folds_matched_path_into_registry_key() {
        // One handler mounted at two paths gets a bucket namespace per mount.
        let global = RateLimitConfig::default();
        let spec = ThrottleSpec::Inline {
            limit: 5,
            per_secs: 60,
            key: None,
        };
        let (_, _, _, reg_key_a) =
            resolve_throttle_params("m::h", Some("/a/thing"), &spec, &global).expect("params");
        let (_, _, _, reg_key_b) =
            resolve_throttle_params("m::h", Some("/b/thing"), &spec, &global).expect("params");
        assert_eq!(reg_key_a.to_string(), "route:m::h@/a/thing");
        assert_eq!(reg_key_b.to_string(), "route:m::h@/b/thing");
        assert_ne!(
            reg_key_a, reg_key_b,
            "same handler at two mounted paths must get distinct registry namespaces"
        );
    }

    #[test]
    fn throttle_registry_key_renders_the_historical_namespace() {
        // These bytes are part of the cache key and the Redis keyspace; changing
        // them would orphan existing Redis buckets.
        assert_eq!(
            ThrottleRegistryKey::Route {
                route_id: "m::h",
                matched_path: None,
            }
            .to_string(),
            "route:m::h"
        );
        assert_eq!(
            ThrottleRegistryKey::Route {
                route_id: "m::h",
                matched_path: Some("/a/{id}"),
            }
            .to_string(),
            "route:m::h@/a/{id}"
        );
        assert_eq!(
            ThrottleRegistryKey::Named("login").to_string(),
            "named:login"
        );
    }

    #[test]
    fn resolve_throttle_params_named_ignores_matched_path() {
        // A named limiter is shared on purpose, so the matched path is not folded in.
        use super::super::config::RateLimitNamedConfig;
        let mut named = std::collections::HashMap::new();
        named.insert(
            "login".to_owned(),
            RateLimitNamedConfig {
                limit: 3,
                per: "30s".to_owned(),
                key: None,
            },
        );
        let global = RateLimitConfig {
            named,
            ..Default::default()
        };
        let spec = ThrottleSpec::Named("login");
        let (_, _, _, reg_key_a) =
            resolve_throttle_params("m::a", Some("/a/login"), &spec, &global).expect("params");
        let (_, _, _, reg_key_b) =
            resolve_throttle_params("m::b", Some("/b/login"), &spec, &global).expect("params");
        assert_eq!(reg_key_a.to_string(), "named:login");
        assert_eq!(
            reg_key_a, reg_key_b,
            "named limiters stay shared by name regardless of mounted path"
        );
    }

    #[test]
    fn warn_once_dedupes_per_key() {
        let key = "test::warn_once_dedupes_per_key:unique";
        assert!(warn_once(key.to_owned()), "first call must return true");
        assert!(
            !warn_once(key.to_owned()),
            "repeat call for same key must return false"
        );
        assert!(
            warn_once(format!("{key}:other")),
            "a distinct key must warn on its own first call"
        );
    }

    #[test]
    fn resolve_throttle_params_named_missing_entry_fails_open() {
        let global = RateLimitConfig::default();
        let spec = ThrottleSpec::Named("nonexistent");
        assert!(resolve_throttle_params("m::h", None, &spec, &global).is_none());
    }

    #[test]
    fn resolve_throttle_params_named_uses_config_key_when_present() {
        use super::super::config::RateLimitNamedConfig;
        let mut named = std::collections::HashMap::new();
        named.insert(
            "login".to_owned(),
            RateLimitNamedConfig {
                limit: 3,
                per: "30s".to_owned(),
                key: Some(KeyStrategy::ApiToken),
            },
        );
        let global = RateLimitConfig {
            named,
            ..Default::default()
        };
        let spec = ThrottleSpec::Named("login");
        let (limit, per, key, reg_key) =
            resolve_throttle_params("m::h", None, &spec, &global).expect("params");
        assert_eq!(limit, 3);
        assert_eq!(per, 30);
        assert_eq!(key, KeyStrategy::ApiToken);
        assert_eq!(reg_key.to_string(), "named:login");
    }

    #[test]
    fn resolve_throttle_params_named_zero_limit_fails_open() {
        use super::super::config::RateLimitNamedConfig;
        // Enforcing `limit = 0` would clamp to one request per window behind a
        // misleading `x-ratelimit-limit: 0`, so it fails open like a missing entry.
        let mut named = std::collections::HashMap::new();
        named.insert(
            "zero".to_owned(),
            RateLimitNamedConfig {
                limit: 0,
                per: "1m".to_owned(),
                key: None,
            },
        );
        let global = RateLimitConfig {
            named,
            ..Default::default()
        };
        let spec = ThrottleSpec::Named("zero");
        assert!(
            resolve_throttle_params("m::h", None, &spec, &global).is_none(),
            "a zero named `limit` must fail open, not enforce a budget of 1"
        );
        // A valid (limit >= 1) entry is unaffected.
        let mut named_ok = std::collections::HashMap::new();
        named_ok.insert(
            "ok".to_owned(),
            RateLimitNamedConfig {
                limit: 1,
                per: "1m".to_owned(),
                key: None,
            },
        );
        let global_ok = RateLimitConfig {
            named: named_ok,
            ..Default::default()
        };
        let (limit, _, _, _) =
            resolve_throttle_params("m::h", None, &ThrottleSpec::Named("ok"), &global_ok)
                .expect("valid entry resolves");
        assert_eq!(limit, 1, "a limit of 1 stays enforced");
    }

    #[test]
    fn resolve_throttle_params_named_zero_per_window_fails_open() {
        use super::super::config::RateLimitNamedConfig;
        // A zero-length `per` window is equally unenforceable (the `.max(1)`
        // clamp would silently stretch it to one second); fail open too.
        let mut named = std::collections::HashMap::new();
        named.insert(
            "zeroper".to_owned(),
            RateLimitNamedConfig {
                limit: 5,
                per: "0s".to_owned(),
                key: None,
            },
        );
        let global = RateLimitConfig {
            named,
            ..Default::default()
        };
        assert!(
            resolve_throttle_params("m::h", None, &ThrottleSpec::Named("zeroper"), &global)
                .is_none(),
            "a zero-length `per` window must fail open"
        );
    }

    #[tokio::test]
    async fn check_throttle_named_zero_limit_allows_requests_fail_open() {
        use super::super::config::RateLimitNamedConfig;
        // End to end: a `limit = 0` named limiter allows every request, not one
        // and then 429.
        let mut named = std::collections::HashMap::new();
        named.insert(
            "zero".to_owned(),
            RateLimitNamedConfig {
                limit: 0,
                per: "1m".to_owned(),
                key: Some(KeyStrategy::Ip),
            },
        );
        let mut config = crate::config::AutumnConfig::default();
        config.security.rate_limit.named = named;
        let state = crate::AppState::for_test();
        state.insert_extension(config);

        let headers = axum::http::HeaderMap::new();
        let peer = Some("127.0.0.1:1234".parse().unwrap());
        for i in 0..3 {
            let result = __check_throttle(
                &state,
                "test::check_throttle_named_zero_limit_allows_requests_fail_open",
                None,
                ThrottleSpec::Named("zero"),
                &headers,
                peer,
                None,
                None,
                false,
            )
            .await;
            assert!(
                result.is_ok(),
                "request {i} against a zero-limit named limiter must fail open (be allowed), \
                 got {result:?}"
            );
        }
    }

    #[tokio::test]
    async fn check_throttle_named_missing_entry_returns_ok_fail_open() {
        // No config is installed, so the named lookup misses. A unique route_id
        // isolates the registry entry; resetting the shared registry would race
        // parallel tests.
        let state = crate::AppState::for_test();
        let headers = axum::http::HeaderMap::new();
        let result = __check_throttle(
            &state,
            "test::check_throttle_named_missing_entry_returns_ok_fail_open",
            None,
            ThrottleSpec::Named("does_not_exist"),
            &headers,
            Some("127.0.0.1:1234".parse().unwrap()),
            None,
            None,
            false,
        )
        .await;
        assert!(
            result.is_ok(),
            "missing named limiter must fail-open, got {result:?}"
        );
    }

    #[tokio::test]
    async fn check_throttle_exempt_bypasses_limiter() {
        // Unique route_id: no shared-registry reset, which would race parallel tests.
        let state = crate::AppState::for_test();
        let headers = axum::http::HeaderMap::new();
        let result = __check_throttle(
            &state,
            "test::check_throttle_exempt_bypasses_limiter",
            None,
            ThrottleSpec::Inline {
                limit: 1,
                per_secs: 3600,
                key: Some(KeyStrategy::Ip),
            },
            &headers,
            Some("127.0.0.1:1234".parse().unwrap()),
            None,
            None,
            true,
        )
        .await;
        assert!(result.is_ok(), "exempt request must bypass throttle");
    }

    #[tokio::test]
    async fn check_throttle_inline_denies_after_burst_and_response_carries_headers() {
        // The bucket must persist between r1 and r2, so this test owns its
        // route_id: a parallel registry reset in between would let r2 succeed.
        let state = crate::AppState::for_test();
        let headers = axum::http::HeaderMap::new();
        let peer: SocketAddr = "127.0.0.1:1234".parse().unwrap();
        let spec = ThrottleSpec::Inline {
            limit: 1,
            per_secs: 60,
            key: Some(KeyStrategy::Ip),
        };

        let r1 = __check_throttle(
            &state,
            "test::check_throttle_inline_denies_after_burst",
            None,
            spec.clone(),
            &headers,
            Some(peer),
            None,
            None,
            false,
        )
        .await;
        assert!(r1.is_ok(), "first request must succeed");

        let r2 = __check_throttle(
            &state,
            "test::check_throttle_inline_denies_after_burst",
            None,
            spec,
            &headers,
            Some(peer),
            None,
            None,
            false,
        )
        .await;
        let denied = r2.expect_err("second request must be denied");
        assert_eq!(denied.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(
            denied.headers().get(RETRY_AFTER).is_some(),
            "denied response must include Retry-After"
        );
        assert!(
            denied.headers().get(X_RATELIMIT_LIMIT).is_some(),
            "denied response must include x-ratelimit-limit"
        );
        assert_eq!(
            denied
                .headers()
                .get(X_RATELIMIT_REMAINING)
                .and_then(|v| v.to_str().ok()),
            Some("0"),
        );
        assert!(
            denied.headers().get(X_RATELIMIT_RESET).is_some(),
            "denied response must include x-ratelimit-reset"
        );
        assert_eq!(
            denied
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/problem+json"),
        );
    }

    /// The registry is probed with a key rendered into a reused buffer; the
    /// first call must insert under the exact bytes the old `format!` built,
    /// and every later call must hit that entry rather than build a limiter of
    /// its own (which would hand it a fresh, full bucket).
    #[tokio::test]
    async fn check_throttle_warm_call_hits_the_entry_its_first_call_inserted() {
        let state = crate::AppState::for_test();
        let headers = axum::http::HeaderMap::new();
        let peer: SocketAddr = "127.0.0.1:1234".parse().unwrap();
        let route = "test::check_throttle_warm_call_hits_the_entry_its_first_call_inserted";
        let spec = ThrottleSpec::Inline {
            limit: 2,
            per_secs: 60,
            key: Some(KeyStrategy::Ip),
        };
        let check = || {
            __check_throttle(
                &state,
                route,
                Some("/warm/{id}"),
                spec.clone(),
                &headers,
                Some(peer),
                None,
                None,
                false,
            )
        };

        assert!(check().await.is_ok(), "first call inserts and is allowed");
        assert!(check().await.is_ok(), "warm call is allowed");
        // Only one limiter ever served this route: its bucket of 2 is spent.
        let denied = check().await.expect_err("third call must be denied");
        assert_eq!(denied.status(), StatusCode::TOO_MANY_REQUESTS);

        let config = state.config_arc();
        let fingerprint = throttle_config_fingerprint(
            &config.security.rate_limit,
            &config.security.trusted_proxies,
            KeyStrategy::Ip,
        );
        let expected = format!(
            "{}:route:{route}@/warm/{{id}}@{fingerprint:016x}",
            state.app_id()
        );
        let reg = throttle_registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entries: Vec<String> = reg
            .keys()
            .filter(|key| key.contains(route))
            .cloned()
            .collect();
        drop(reg);
        assert_eq!(
            entries,
            [expected],
            "same key bytes as before, and the warm calls hit instead of inserting again"
        );
    }

    /// Swapping the config on the SAME app (same `app_id`) must still move the
    /// fingerprint and so build a fresh limiter, exactly as before the
    /// registry key was rendered into a reused buffer.
    #[tokio::test]
    async fn check_throttle_config_change_on_one_app_builds_a_fresh_limiter() {
        let state = crate::AppState::for_test();
        let headers = axum::http::HeaderMap::new();
        let peer: SocketAddr = "127.0.0.1:1234".parse().unwrap();
        let route = "test::check_throttle_config_change_on_one_app_builds_a_fresh_limiter";
        let spec = ThrottleSpec::Inline {
            limit: 1,
            per_secs: 60,
            key: Some(KeyStrategy::Ip),
        };
        let check = || {
            __check_throttle(
                &state,
                route,
                None,
                spec.clone(),
                &headers,
                Some(peer),
                None,
                None,
                false,
            )
        };

        assert!(check().await.is_ok(), "first call spends the only token");
        assert!(check().await.is_err(), "same config: same, spent bucket");

        // `insert_extension` swaps the config in place; `app_id` is unchanged.
        let mut config = (*state.config_arc()).clone();
        config.security.rate_limit.trust_forwarded_headers =
            !config.security.rate_limit.trust_forwarded_headers;
        state.insert_extension(config);
        assert!(
            check().await.is_ok(),
            "a changed config must get a fresh limiter with a full bucket"
        );

        let reg = throttle_registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entries = reg.keys().filter(|key| key.contains(route)).count();
        drop(reg);
        assert_eq!(entries, 2, "one limiter per config fingerprint");
    }

    #[tokio::test]
    async fn check_throttle_429_body_is_byte_identical_to_a_fresh_render() {
        // The cached body must match a per-denial render byte for byte.
        let state = crate::AppState::for_test();
        let headers = axum::http::HeaderMap::new();
        let peer: SocketAddr = "127.0.0.1:1234".parse().unwrap();
        let route = "test::check_throttle_429_body_is_byte_identical_to_a_fresh_render";
        let spec = ThrottleSpec::Inline {
            limit: 1,
            per_secs: 60,
            key: Some(KeyStrategy::Ip),
        };
        let check = || {
            __check_throttle(
                &state,
                route,
                None,
                spec.clone(),
                &headers,
                Some(peer),
                None,
                None,
                false,
            )
        };

        assert!(check().await.is_ok(), "first call spends the only token");
        let denied = check().await.expect_err("second call must be denied");
        let body = axum::body::to_bytes(denied.into_body(), usize::MAX)
            .await
            .expect("429 body is buffered");
        assert_eq!(body, rate_limit_problem_json("ip").as_bytes());
    }

    #[tokio::test]
    async fn check_throttle_two_apps_same_route_get_independent_buckets() {
        // Two independently built apps with identical config share a config
        // fingerprint; only the app id keeps their buckets apart.
        let app_a = crate::AppState::for_test();
        let app_b = crate::AppState::for_test();
        assert_ne!(
            app_a.app_id(),
            app_b.app_id(),
            "independently built apps must have distinct ids"
        );

        let headers = axum::http::HeaderMap::new();
        let peer: SocketAddr = "127.0.0.1:1234".parse().unwrap();
        let route = "test::two_apps_same_route_independent_buckets";
        let spec = ThrottleSpec::Inline {
            limit: 1,
            per_secs: 60,
            key: Some(KeyStrategy::Ip),
        };

        let a1 = __check_throttle(
            &app_a,
            route,
            None,
            spec.clone(),
            &headers,
            Some(peer),
            None,
            None,
            false,
        )
        .await;
        assert!(a1.is_ok(), "app A first request must succeed");
        let a2 = __check_throttle(
            &app_a,
            route,
            None,
            spec.clone(),
            &headers,
            Some(peer),
            None,
            None,
            false,
        )
        .await;
        assert_eq!(
            a2.expect_err("app A second request must be denied")
                .status(),
            StatusCode::TOO_MANY_REQUESTS,
        );

        // App B shares config, route and client, yet its bucket is untouched.
        let b1 = __check_throttle(
            &app_b,
            route,
            None,
            spec,
            &headers,
            Some(peer),
            None,
            None,
            false,
        )
        .await;
        assert!(
            b1.is_ok(),
            "app B must have an independent bucket and still succeed after app A is exhausted"
        );
    }

    #[tokio::test]
    async fn check_throttle_session_principal_is_isolated_per_app_and_per_principal() {
        // #1725: a principal derived from the session gets its own bucket per
        // principal and per app, never the shared client IP's. Checked without
        // threads by draining one bucket and probing the others.
        use std::collections::HashMap;
        let session_for = |user: &str| {
            let mut data = HashMap::new();
            data.insert("user_id".to_owned(), user.to_owned());
            crate::session::Session::new_for_test(format!("sid-{user}"), data)
        };
        let app_a = crate::AppState::for_test();
        let app_b = crate::AppState::for_test();
        assert_ne!(app_a.app_id(), app_b.app_id());

        let headers = axum::http::HeaderMap::new();
        // One client IP for all: a fallback to IP keying would collide the principals.
        let peer: SocketAddr = "203.0.113.7:1234".parse().unwrap();
        let route = "test::check_throttle_session_principal_isolation";
        let spec = || ThrottleSpec::Inline {
            limit: 1,
            per_secs: 60,
            key: Some(KeyStrategy::AuthenticatedPrincipal),
        };
        let alice = session_for("alice");
        let bob = session_for("bob");

        // app A, "alice" from the session (no `RateLimitPrincipal`): drain her bucket.
        let a1 = __check_throttle(
            &app_a,
            route,
            None,
            spec(),
            &headers,
            Some(peer),
            None,
            Some(&alice),
            false,
        )
        .await;
        assert!(a1.is_ok(), "alice first request must succeed");
        let a2 = __check_throttle(
            &app_a,
            route,
            None,
            spec(),
            &headers,
            Some(peer),
            None,
            Some(&alice),
            false,
        )
        .await;
        assert_eq!(
            a2.expect_err("alice second request must be denied")
                .status(),
            StatusCode::TOO_MANY_REQUESTS,
        );

        // app A, "bob" on the same IP: his own bucket proves the key is the
        // session principal, not the peer IP.
        let bob_req = __check_throttle(
            &app_a,
            route,
            None,
            spec(),
            &headers,
            Some(peer),
            None,
            Some(&bob),
            false,
        )
        .await;
        assert!(
            bob_req.is_ok(),
            "a distinct session principal must get its own bucket, not fall back to the shared IP",
        );

        // app B, "alice": another app does not inherit app A's drained bucket.
        let b1 = __check_throttle(
            &app_b,
            route,
            None,
            spec(),
            &headers,
            Some(peer),
            None,
            Some(&alice),
            false,
        )
        .await;
        assert!(
            b1.is_ok(),
            "an independent app must have its own principal bucket, unaffected by app A",
        );
    }

    #[tokio::test]
    async fn check_throttle_no_identifiable_peer_bypasses_limiter() {
        // In-process caller without ConnectInfo (SSG, some tests): bypass.
        let state = crate::AppState::for_test();
        let headers = axum::http::HeaderMap::new();
        let result = __check_throttle(
            &state,
            "test::check_throttle_no_identifiable_peer",
            None,
            ThrottleSpec::Inline {
                limit: 1,
                per_secs: 60,
                key: Some(KeyStrategy::Ip),
            },
            &headers,
            None,
            None,
            None,
            false,
        )
        .await;
        assert!(result.is_ok());
    }

    // ── Keying from borrowed parts ────────────────────────────────────────────

    /// The key for a request rebuilt around a copy of the parts: its headers,
    /// its peer as `ConnectInfo` and its principal as an extension, keyed by
    /// [`Limiter::extract_key`] like any request the global limiter sees.
    ///
    /// What [`extract_throttle_key`] must agree with, whatever the parts hold.
    fn key_via_rebuilt_request(
        limiter: &Limiter,
        headers: &HeaderMap,
        peer: Option<SocketAddr>,
        principal: Option<&RateLimitPrincipal>,
    ) -> Option<String> {
        let mut req: Request<()> = Request::new(());
        *req.headers_mut() = headers.clone();
        if let Some(addr) = peer {
            req.extensions_mut().insert(ConnectInfo(addr));
        }
        if let Some(principal) = principal {
            req.extensions_mut().insert(principal.clone());
        }
        limiter.extract_key(&req)
    }

    fn limiter_keyed_by(key_strategy: KeyStrategy, trust: bool) -> Limiter {
        Limiter::from_config(&RateLimitConfig {
            key_strategy,
            trust_forwarded_headers: trust,
            ..Default::default()
        })
    }

    /// Headers from `(name, value)` lines, kept in order, so a repeated name
    /// is a repeated header line.
    fn header_lines(lines: &[(&'static str, &[u8])]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in lines {
            headers.append(*name, HeaderValue::from_bytes(value).unwrap());
        }
        headers
    }

    /// The throttle key for the parts, after checking it is also the key of a
    /// request rebuilt around them.
    fn throttle_key(
        limiter: &Limiter,
        lines: &[(&'static str, &[u8])],
        peer: Option<&str>,
        principal: Option<&str>,
    ) -> Option<String> {
        let headers = header_lines(lines);
        let peer: Option<SocketAddr> = peer.map(|addr| addr.parse().unwrap());
        let principal = principal.map(|id| RateLimitPrincipal(id.into()));
        let key = extract_throttle_key(limiter, &headers, peer, principal.as_ref());
        assert_eq!(
            key,
            key_via_rebuilt_request(limiter, &headers, peer, principal.as_ref()),
            "parts and a request rebuilt from them must key alike"
        );
        key
    }

    #[test]
    fn throttle_key_by_ip_resolves_the_borrowed_headers_and_peer() {
        let trusting = limiter_keyed_by(KeyStrategy::Ip, true);
        let xff: &[(&'static str, &[u8])] = &[("x-forwarded-for", b"1.1.1.1, 2.2.2.2")];
        assert_eq!(
            throttle_key(&trusting, xff, Some("9.9.9.9:4000"), None).as_deref(),
            Some("2.2.2.2")
        );
        // The proxy's own appended address is skipped.
        assert_eq!(
            throttle_key(&trusting, xff, Some("2.2.2.2:4000"), None).as_deref(),
            Some("1.1.1.1")
        );
        // A chain split over several lines reads as one.
        assert_eq!(
            throttle_key(
                &trusting,
                &[
                    ("x-forwarded-for", b"1.1.1.1"),
                    ("accept", b"*/*"),
                    ("x-forwarded-for", b"3.3.3.3"),
                ],
                Some("9.9.9.9:4000"),
                None
            )
            .as_deref(),
            Some("3.3.3.3")
        );
        assert_eq!(
            throttle_key(
                &trusting,
                &[("x-real-ip", b" 7.7.7.7 ")],
                Some("9.9.9.9:4000"),
                None
            )
            .as_deref(),
            Some("7.7.7.7")
        );
        // A principal and a bearer token are not part of an IP key.
        assert_eq!(
            throttle_key(
                &trusting,
                &[("authorization", b"Bearer tok")],
                Some("[2001:db8::7]:4000"),
                Some("user-1")
            )
            .as_deref(),
            Some("2001:db8::7")
        );

        let untrusting = limiter_keyed_by(KeyStrategy::Ip, false);
        assert_eq!(
            throttle_key(&untrusting, xff, Some("9.9.9.9:4000"), None).as_deref(),
            Some("9.9.9.9")
        );
        // No peer and no trusted header: no key, so the caller bypasses.
        assert_eq!(throttle_key(&untrusting, xff, None, None), None);
        assert_eq!(throttle_key(&trusting, &[], None, None), None);
    }

    #[test]
    fn throttle_key_by_api_token_reads_the_borrowed_authorization_header() {
        let limiter = limiter_keyed_by(KeyStrategy::ApiToken, false);
        let peer = Some("9.9.9.9:4000");
        assert_eq!(
            throttle_key(
                &limiter,
                &[("authorization", b"Bearer tok-abc")],
                None,
                None
            )
            .as_deref(),
            Some("token:tok-abc")
        );
        assert_eq!(
            throttle_key(
                &limiter,
                &[("authorization", b"bEaReR   padded  ")],
                peer,
                None
            )
            .as_deref(),
            Some("token:padded")
        );
        // Everything else falls back to the client IP: another scheme, an empty
        // token, a value that is not visible ASCII, and a bearer token that is
        // not on the first `Authorization` line.
        let fallbacks: [&[(&'static str, &[u8])]; 6] = [
            &[],
            &[("authorization", b"Basic dXNlcjpwYXNz")],
            &[("authorization", b"Bearer ")],
            &[("authorization", b"Bearer")],
            &[("authorization", b"Bearer caf\xc3\xa9")],
            &[
                ("authorization", b"Basic dXNlcjpwYXNz"),
                ("authorization", b"Bearer tok-abc"),
            ],
        ];
        for lines in fallbacks {
            assert_eq!(
                throttle_key(&limiter, lines, peer, None).as_deref(),
                Some("9.9.9.9"),
                "{lines:?}"
            );
            assert_eq!(throttle_key(&limiter, lines, None, None), None, "{lines:?}");
        }
    }

    #[test]
    fn throttle_key_by_principal_reads_the_borrowed_principal() {
        let limiter = limiter_keyed_by(KeyStrategy::AuthenticatedPrincipal, false);
        let peer = Some("9.9.9.9:4000");
        assert_eq!(
            throttle_key(&limiter, &[], peer, Some("user-99")).as_deref(),
            Some("principal:user-99")
        );
        assert_eq!(
            throttle_key(&limiter, &[], None, Some("user-99")).as_deref(),
            Some("principal:user-99")
        );
        // The principal is used as given, an empty or non-ASCII one included.
        assert_eq!(
            throttle_key(&limiter, &[], peer, Some("")).as_deref(),
            Some("principal:")
        );
        assert_eq!(
            throttle_key(&limiter, &[], peer, Some("zoë:1")).as_deref(),
            Some("principal:zoë:1")
        );
        // Without one, the client IP; a bearer token is not a principal.
        assert_eq!(
            throttle_key(&limiter, &[("authorization", b"Bearer tok")], peer, None).as_deref(),
            Some("9.9.9.9")
        );
        assert_eq!(throttle_key(&limiter, &[], None, None), None);
    }

    #[test]
    fn extract_key_parts_reads_only_the_parts_its_strategy_keys_on() {
        use std::cell::Cell;

        // (peer reads, principal reads) for one key extraction.
        let reads = |strategy: KeyStrategy, headers: &HeaderMap, principal: Option<&str>| {
            let limiter = limiter_keyed_by(strategy, false);
            let principal = principal.map(|id| RateLimitPrincipal(id.into()));
            let peer_reads = Cell::new(0_u32);
            let principal_reads = Cell::new(0_u32);
            let _ = limiter.extract_key_parts(
                headers,
                || {
                    peer_reads.set(peer_reads.get() + 1);
                    Some(IpAddr::from([9, 9, 9, 9]))
                },
                || {
                    principal_reads.set(principal_reads.get() + 1);
                    principal.as_ref()
                },
            );
            (peer_reads.get(), principal_reads.get())
        };
        let none = HeaderMap::new();
        let bearer = header_lines(&[("authorization", b"Bearer tok")]);

        assert_eq!(reads(KeyStrategy::Ip, &bearer, Some("user-1")), (1, 0));
        assert_eq!(
            reads(KeyStrategy::ApiToken, &bearer, Some("user-1")),
            (0, 0)
        );
        assert_eq!(reads(KeyStrategy::ApiToken, &none, Some("user-1")), (1, 0));
        assert_eq!(
            reads(KeyStrategy::AuthenticatedPrincipal, &bearer, Some("user-1")),
            (0, 1)
        );
        assert_eq!(
            reads(KeyStrategy::AuthenticatedPrincipal, &bearer, None),
            (1, 1)
        );
    }

    // ── Quota header values ───────────────────────────────────────────────────

    /// Whether two header values share one buffer, as a clone of a shared
    /// value does and a freshly rendered one does not.
    fn same_buffer(a: &HeaderValue, b: &HeaderValue) -> bool {
        std::ptr::eq(a.as_bytes().as_ptr(), b.as_bytes().as_ptr())
    }

    #[test]
    fn decimal_header_value_is_byte_identical_to_the_integer_conversion() {
        let mut samples = vec![0_u64, 1, 9, u64::from(u32::MAX), u64::MAX, u64::MAX - 1];
        // Every digit-count boundary: 10^k - 1, 10^k and 10^k + 1.
        let mut power = 1_u64;
        for _ in 0..19 {
            power *= 10;
            samples.extend([power - 1, power, power + 1]);
        }
        for n in samples {
            let value = decimal_header_value(n);
            assert_eq!(value.as_bytes(), n.to_string().as_bytes());
            assert_eq!(value, HeaderValue::from(n));
            assert!(!value.is_sensitive());
            if let Ok(small) = u32::try_from(n) {
                assert_eq!(value, HeaderValue::from(small));
            }
        }
    }

    #[test]
    fn limit_header_shares_the_prerendered_value_for_the_limiters_own_burst() {
        let limiter = limiter(true); // burst 5
        let own = limiter.limit_header(5.0);
        assert_eq!(own, "5");
        assert!(
            same_buffer(&own, &limiter.burst_header),
            "the limiter's own burst must reuse its pre-rendered header value"
        );

        // A burst a path override or a tier changed is rendered for the request.
        for (burst, expected) in [
            (1_u32, "1"),
            (7, "7"),
            (100, "100"),
            (u32::MAX, "4294967295"),
        ] {
            let value = limiter.limit_header(f64::from(burst));
            assert_eq!(value, expected);
            assert_eq!(value, HeaderValue::from(burst));
            assert!(!same_buffer(&value, &limiter.burst_header));
        }

        // A configured burst of zero is clamped to one, in the bucket and the header alike.
        let clamped = Limiter::from_config(&RateLimitConfig {
            burst: 0,
            ..Default::default()
        });
        let own = clamped.limit_header(clamped.burst);
        assert_eq!(own, "1");
        assert!(same_buffer(&own, &clamped.burst_header));
    }

    fn quota_headers<B>(response: &Response<B>) -> [Option<&str>; 4] {
        [
            RETRY_AFTER,
            X_RATELIMIT_LIMIT,
            X_RATELIMIT_REMAINING,
            X_RATELIMIT_RESET,
        ]
        .map(|name| response.headers().get(name).and_then(|v| v.to_str().ok()))
    }

    #[tokio::test]
    async fn quota_headers_carry_exact_decimal_values_when_allowed_and_when_denied() {
        let now = Timestamp::from_second(1_748_736_000).unwrap();
        let layer = RateLimitLayer::from_config(&cfg(true, 0.5, 2))
            .with_clock(Arc::new(crate::time::FixedClock::at(now)));
        let app = Router::new()
            .route("/", get(|| async { "ok" }))
            .layer(layer);

        let first = app.clone().oneshot(req_with_ip("4.4.4.4")).await.unwrap();
        assert_eq!(first.status(), StatusCode::OK);
        assert_eq!(
            quota_headers(&first),
            [None, Some("2"), Some("1"), Some("1748736000")]
        );

        // The last token: the reset moves to when the next one arrives.
        let second = app.clone().oneshot(req_with_ip("4.4.4.4")).await.unwrap();
        assert_eq!(second.status(), StatusCode::OK);
        assert_eq!(
            quota_headers(&second),
            [None, Some("2"), Some("0"), Some("1748736002")]
        );

        let denied = app.clone().oneshot(req_with_ip("4.4.4.4")).await.unwrap();
        assert_eq!(denied.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            quota_headers(&denied),
            [Some("2"), Some("2"), Some("0"), Some("1748736002")]
        );
        assert_eq!(
            denied.headers().get(CONTENT_TYPE).unwrap(),
            "application/problem+json"
        );
    }

    #[tokio::test]
    async fn limit_header_is_the_effective_burst_under_path_overrides_and_tiers() {
        let burst_override = |burst| RateLimitOverride {
            burst,
            requests_per_second: None,
        };
        let mut tiers = std::collections::HashMap::new();
        for (name, burst) in [("premium", 10), ("standard", 5), ("unlimited", 0)] {
            tiers.insert(
                name.to_owned(),
                RateLimitTierConfig {
                    requests_per_second: 0.1,
                    burst,
                },
            );
        }
        let layer = RateLimitLayer::from_config(&RateLimitConfig {
            enabled: true,
            requests_per_second: 0.1,
            burst: 5,
            key_strategy: KeyStrategy::AuthenticatedPrincipal,
            tiers,
            ..Default::default()
        })
        .with_path_override("/strict", burst_override(Some(1)))
        .with_path_override("/same", burst_override(Some(5)))
        .with_path_override("/zero", burst_override(Some(0)))
        .with_path_override(
            "/rate-only",
            RateLimitOverride {
                burst: None,
                requests_per_second: Some(1.0),
            },
        )
        .with_tier_hook(|principal| principal.split_once('-').map(|(tier, _)| tier.to_owned()));
        let own = layer.limiter.burst_header.clone();
        let (mut service, _log) = probed(&layer);

        // (path, principal, limit, whether the value is the limiter's shared one)
        let cases = [
            ("/", "user-1", "5", true),
            ("/strict", "user-1", "1", false),
            ("/same", "user-1", "5", true),
            // A zero burst is clamped to one, as in the bucket.
            ("/zero", "user-1", "1", false),
            ("/rate-only", "user-1", "5", true),
            ("/", "premium-1", "10", false),
            ("/", "standard-1", "5", true),
            ("/", "unlimited-1", "1", false),
            // A burst set by a path override beats the tier's.
            ("/strict", "premium-1", "1", false),
            ("/rate-only", "premium-1", "10", false),
        ];
        for (path, principal, limit, shared) in cases {
            let mut req = Request::builder().uri(path).body(()).unwrap();
            req.extensions_mut()
                .insert(RateLimitPrincipal(principal.into()));
            let response = drive(&mut service, req).await;
            assert_eq!(response.status(), StatusCode::OK, "{path} as {principal}");
            let value = response.headers().get(X_RATELIMIT_LIMIT).unwrap();
            assert_eq!(value, limit, "{path} as {principal}");
            assert_eq!(same_buffer(value, &own), shared, "{path} as {principal}");
        }
    }

    // ── How the limiter drives the inner service ──────────────────────────────

    /// What a [`ProbeService`] and its clones saw.
    #[derive(Debug, Default)]
    struct ProbeLog {
        clones: std::sync::atomic::AtomicUsize,
        calls: std::sync::atomic::AtomicUsize,
        /// Calls that landed on an instance `poll_ready` had not readied.
        unready_calls: std::sync::atomic::AtomicUsize,
    }

    impl ProbeLog {
        /// `(clones, calls, unready calls)` so far.
        fn counts(&self) -> (usize, usize, usize) {
            use std::sync::atomic::Ordering::SeqCst;
            (
                self.clones.load(SeqCst),
                self.calls.load(SeqCst),
                self.unready_calls.load(SeqCst),
            )
        }
    }

    /// Inner service that records how the limiter drives it: each clone, each
    /// call, and whether the called instance is the one `poll_ready` readied.
    /// Readiness belongs to the polled instance; a clone starts without it.
    #[derive(Debug)]
    struct ProbeService {
        log: Arc<ProbeLog>,
        ready: bool,
    }

    impl Clone for ProbeService {
        fn clone(&self) -> Self {
            self.log
                .clones
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Self {
                log: Arc::clone(&self.log),
                ready: false,
            }
        }
    }

    impl Service<Request<()>> for ProbeService {
        type Response = Response<String>;
        type Error = std::convert::Infallible;
        type Future = std::future::Ready<Result<Self::Response, Self::Error>>;

        fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            self.ready = true;
            Poll::Ready(Ok(()))
        }

        fn call(&mut self, _req: Request<()>) -> Self::Future {
            use std::sync::atomic::Ordering::SeqCst;
            self.log.calls.fetch_add(1, SeqCst);
            if !std::mem::take(&mut self.ready) {
                self.log.unready_calls.fetch_add(1, SeqCst);
            }
            std::future::ready(Ok(Response::new("inner".to_owned())))
        }
    }

    fn probed(layer: &RateLimitLayer) -> (RateLimitService<ProbeService>, Arc<ProbeLog>) {
        let log = Arc::new(ProbeLog::default());
        let service = layer.layer(ProbeService {
            log: Arc::clone(&log),
            ready: false,
        });
        (service, log)
    }

    /// Polls the service ready, then calls that same instance.
    async fn drive(
        service: &mut RateLimitService<ProbeService>,
        req: Request<()>,
    ) -> Response<String> {
        let Ok(response) = ServiceExt::<Request<()>>::ready(service)
            .await
            .unwrap()
            .call(req)
            .await;
        response
    }

    fn probe_req() -> Request<()> {
        Request::builder()
            .uri("/")
            .header("x-forwarded-for", "6.6.6.6")
            .body(())
            .unwrap()
    }

    /// [`probe_req`] carrying `marker` as a request extension.
    fn marked_req(marker: impl Clone + Send + Sync + 'static) -> Request<()> {
        let mut req = probe_req();
        req.extensions_mut().insert(marker);
        req
    }

    #[tokio::test]
    async fn exempt_request_calls_the_readied_inner_service_without_cloning_it() {
        let layer = RateLimitLayer::from_config(&cfg(true, 0.1, 1));
        let (mut service, log) = probed(&layer);

        // Past the burst of one, every exempt request reaches the inner service
        // and comes back as the inner service returned it.
        for _ in 0..3 {
            let response = drive(&mut service, marked_req(RateLimitExempt)).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.body(), "inner");
            assert_eq!(quota_headers(&response), [None; 4]);
        }
        assert_eq!(
            log.counts(),
            (0, 3, 0),
            "an exempt request must call the readied inner service in place, with no clone"
        );

        // The exempt requests spent nothing: the client's one token is still there.
        let counted = drive(&mut service, probe_req()).await;
        assert_eq!(counted.status(), StatusCode::OK);
        let denied = drive(&mut service, probe_req()).await;
        assert_eq!(denied.status(), StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn envelope_counted_request_passes_through_only_a_limiter_that_honors_it() {
        let config = cfg(true, 0.1, 1);

        // The framework's default limiter: passed through, in place.
        let honoring = RateLimitLayer::from_config(&config).honoring_mcp_exempt();
        let (mut service, log) = probed(&honoring);
        for _ in 0..3 {
            let response = drive(&mut service, marked_req(RateLimitEnvelopeCounted)).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(quota_headers(&response), [None; 4]);
        }
        assert_eq!(log.counts(), (0, 3, 0));

        // A user-installed limiter still charges it.
        let charging = RateLimitLayer::from_config(&config);
        let (mut service, log) = probed(&charging);
        let statuses = [
            drive(&mut service, marked_req(RateLimitEnvelopeCounted))
                .await
                .status(),
            drive(&mut service, marked_req(RateLimitEnvelopeCounted))
                .await
                .status(),
        ];
        assert_eq!(statuses, [StatusCode::OK, StatusCode::TOO_MANY_REQUESTS]);
        // The denied request never reaches the inner service.
        assert_eq!(log.counts().1, 1);
    }

    #[tokio::test]
    async fn counted_request_calls_the_readied_inner_service() {
        let layer = RateLimitLayer::from_config(&cfg(true, 0.1, 5));
        let (mut service, log) = probed(&layer);

        for calls in 1..=3 {
            let response = drive(&mut service, probe_req()).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.body(), "inner");
            // The decision is made inside the returned future, so the readied
            // instance moves into it and a fresh clone stays behind.
            assert_eq!(log.counts(), (calls, calls, 0));
            assert!(!service.inner.ready);
        }
    }

    // ── Property tests ────────────────────────────────────────────────────────

    mod proptests {
        use super::*;
        use proptest::prelude::*;

        static PEERS: [&str; 4] = [
            "10.0.0.1:4000",
            "9.9.9.9:4000",
            "2.2.2.2:4000",
            "[2001:db8::7]:4000",
        ];

        /// One header line the key extraction reads, by name.
        fn header_line() -> impl Strategy<Value = (&'static str, Vec<u8>)> {
            let authorization = prop_oneof![
                4 => "Bearer [a-z0-9-]{1,8}".prop_map(String::into_bytes),
                1 => Just(b"bEaReR   padded  ".to_vec()),
                1 => Just(b"Bearer ".to_vec()),
                1 => Just(b"Bearer".to_vec()),
                1 => Just(b"Basic dXNlcjpwYXNz".to_vec()),
                1 => Just(b"Bearer caf\xc3\xa9".to_vec()),
                1 => Just(Vec::new()),
            ];
            let forwarded = prop_oneof![
                Just(&b"1.1.1.1"[..]),
                Just(&b"1.1.1.1, 2.2.2.2"[..]),
                Just(&b" 3.3.3.3 , 10.0.0.7 ,"[..]),
                Just(&b"10.0.0.7:8080"[..]),
                Just(&b"[2001:db8::1]:443"[..]),
                Just(&b"unknown"[..]),
                Just(&b""[..]),
                Just(&b"caf\xc3\xa9"[..]),
            ]
            .prop_map(<[u8]>::to_vec);
            prop_oneof![
                3 => authorization.prop_map(|value| ("authorization", value)),
                4 => forwarded.clone().prop_map(|value| ("x-forwarded-for", value)),
                2 => forwarded.prop_map(|value| ("x-real-ip", value)),
                1 => Just(("accept", b"*/*".to_vec())),
            ]
        }

        /// A limiter under any key strategy and any proxy policy: the
        /// rate-limit section's own fields, or a top-level resolver.
        fn any_limiter() -> impl Strategy<Value = Limiter> {
            let ranges = || {
                prop::sample::subsequence(vec!["10.0.0.0/8", "2.2.2.2", "not-a-range"], 0..=3)
                    .prop_map(|ranges| ranges.into_iter().map(str::to_owned).collect::<Vec<_>>())
            };
            (
                prop::sample::select(vec![
                    KeyStrategy::Ip,
                    KeyStrategy::ApiToken,
                    KeyStrategy::AuthenticatedPrincipal,
                ]),
                any::<bool>(),
                ranges(),
                prop::option::of((any::<bool>(), ranges(), prop::option::of(0_u32..3))),
            )
                .prop_map(|(key_strategy, trust, trusted_proxies, top_level)| {
                    let config = RateLimitConfig {
                        key_strategy,
                        trust_forwarded_headers: trust,
                        trusted_proxies,
                        ..Default::default()
                    };
                    let resolver = top_level.map(|(trust, ranges, trusted_hops)| {
                        ProxyResolver::from_config(&TrustedProxiesConfig {
                            ranges,
                            trusted_hops,
                            trust_forwarded_headers: trust,
                        })
                    });
                    Limiter::from_config_with_resolver(&config, resolver)
                })
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(512))]

            /// The throttle key from borrowed parts is the key of a request
            /// rebuilt around a copy of them: any headers, peer and principal,
            /// under any key strategy and proxy policy.
            #[test]
            fn throttle_key_from_parts_matches_a_rebuilt_request(
                limiter in any_limiter(),
                lines in prop::collection::vec(header_line(), 0..6),
                peer in prop::option::of(prop::sample::select(&PEERS[..])),
                principal in prop::option::of(".{0,8}"),
            ) {
                let mut headers = HeaderMap::new();
                for (name, value) in &lines {
                    headers.append(*name, HeaderValue::from_bytes(value).unwrap());
                }
                let peer: Option<SocketAddr> = peer.map(|addr| addr.parse().unwrap());
                let principal = principal.map(|id| RateLimitPrincipal(id.into()));

                prop_assert_eq!(
                    extract_throttle_key(&limiter, &headers, peer, principal.as_ref()),
                    key_via_rebuilt_request(&limiter, &headers, peer, principal.as_ref())
                );
            }

            /// The quota headers' decimal rendering holds the bytes the
            /// `HeaderValue` integer conversions hold.
            #[test]
            fn decimal_header_value_matches_the_integer_conversions(
                wide in any::<u64>(),
                narrow in any::<u32>(),
            ) {
                let value = decimal_header_value(wide);
                prop_assert_eq!(&value, &HeaderValue::from(wide));
                prop_assert_eq!(value.as_bytes().to_vec(), wide.to_string().into_bytes());
                prop_assert!(!value.is_sensitive());

                let value = decimal_header_value(u64::from(narrow));
                prop_assert_eq!(&value, &HeaderValue::from(narrow));
                prop_assert_eq!(value.as_bytes().to_vec(), narrow.to_string().into_bytes());
            }
        }
    }
}
