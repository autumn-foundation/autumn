//! The log, telemetry, health, actuator, metrics, CORS and compression sections.

use serde::Deserialize;

use super::defaults::{
    default_access_log, default_access_log_exclude, default_health_enabled, default_health_path,
    default_live_path, default_log_buffered, default_log_level, default_ready_path,
    default_startup_path, default_telemetry_environment, default_telemetry_service_name,
    default_telemetry_service_version,
};
use super::error::ConfigError;

/// Logging configuration.
///
/// Controls the tracing subscriber's filter level and output format.
/// See [`LogFormat`] for output format options.
///
/// # Examples
///
/// ```rust
/// use autumn_web::config::{LogConfig, LogFormat};
///
/// let log = LogConfig::default();
/// assert_eq!(log.level, "info");
/// assert_eq!(log.format, LogFormat::Auto);
/// assert!(log.access_log);
/// assert!(log.buffered);
/// ```
#[derive(Debug, Clone, Deserialize)]
pub struct LogConfig {
    /// Tracing filter directive. Default: `"info"`.
    ///
    /// Supports the full `tracing` filter syntax, e.g.
    /// `"autumn=debug,tower_http=trace"`.
    #[serde(default = "default_log_level")]
    pub level: String,

    /// Log output format. Default: [`LogFormat::Auto`].
    #[serde(default)]
    pub format: LogFormat,

    /// Additional sensitive parameter keys to scrub from logs/traces.
    #[serde(default)]
    pub filter_parameters: Vec<String>,

    /// Explicitly remove default sensitive keys from the built-in deny-list.
    #[serde(default)]
    pub unfilter_parameters: Vec<String>,

    /// Emit one structured access-log event per served HTTP request.
    /// Default: `true`.
    ///
    /// The event (target `autumn::access`, level `INFO`) carries `method`,
    /// `route` (the matched low-cardinality template), `status`,
    /// `duration_ms`, and `request_id`, and is rendered by the standard
    /// subscriber according to [`format`](Self::format). It requires no
    /// telemetry feature or collector.
    #[serde(default = "default_access_log")]
    pub access_log: bool,

    /// Path prefixes excluded from access logging so steady-state probe and
    /// asset traffic does not drown application signal. Default:
    /// `["/health", "/live", "/ready", "/startup", "/actuator", "/static"]`
    /// (the built-in probe, actuator, and static-asset mounts).
    ///
    /// Prefixes match whole path segments: `"/actuator"` excludes
    /// `/actuator/health` but not `/actuators`. Setting this replaces the
    /// default set entirely — and if you move the probe endpoints
    /// (`health.path` etc.), mirror the new paths here.
    #[serde(default = "default_access_log_exclude")]
    pub access_log_exclude: Vec<String>,

    /// Collect JSON log lines while the server accepts requests, and write
    /// them together at most 5 ms later. Default: `true`.
    ///
    /// A `WARN` or `ERROR` line is written at once, together with every line
    /// before it. No line is dropped, but a process that is killed or calls
    /// `std::process::exit` can lose the `INFO` lines of its last 5 ms. Set
    /// `false` to write every line at once. Pretty output is always written at
    /// once.
    #[serde(default = "default_log_buffered")]
    pub buffered: bool,

    /// In-memory log capture buffer for `/actuator/logfile`.
    ///
    /// When enabled, recent structured log entries are visible over HTTP
    /// through the sensitive actuator endpoint without SSH access or an
    /// external log aggregator.  The buffer is bounded and never grows
    /// unbounded.
    #[serde(default)]
    pub capture: crate::log::capture::LogCaptureConfig,
}

/// Log output format.
///
/// Controls how tracing events are rendered. The default ([`Auto`](Self::Auto))
/// auto-detects based on the `AUTUMN_ENV` environment variable.
///
/// | Variant | Behaviour |
/// |---------|-----------|
/// | [`Auto`](Self::Auto) | Pretty in dev, JSON when `AUTUMN_ENV=production` |
/// | [`Pretty`](Self::Pretty) | Always human-readable, colorized |
/// | [`Json`](Self::Json) | Always structured JSON (for log aggregators) |
///
/// # Examples
///
/// ```rust
/// use autumn_web::config::LogFormat;
///
/// assert_eq!(LogFormat::default(), LogFormat::Auto);
/// ```
#[derive(Debug, Clone, Copy, Deserialize, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum LogFormat {
    /// Pretty in dev, JSON in production (based on `AUTUMN_ENV`).
    #[default]
    Auto,
    /// Human-readable, colorized output.
    Pretty,
    /// Structured JSON output suitable for log aggregation pipelines.
    Json,
}

/// Telemetry configuration.
///
/// Controls whether Autumn enables OTLP trace export and how the process
/// identifies itself in resource metadata.
#[derive(Debug, Clone, Deserialize)]
pub struct TelemetryConfig {
    /// Enable framework-managed telemetry. Default: `false`.
    #[serde(default)]
    pub enabled: bool,

    /// Logical service name. Default: `"autumn-app"`.
    #[serde(default = "default_telemetry_service_name")]
    pub service_name: String,

    /// Optional service namespace (e.g. team, domain, or product family).
    #[serde(default)]
    pub service_namespace: Option<String>,

    /// Service version string advertised in resource metadata.
    #[serde(default = "default_telemetry_service_version")]
    pub service_version: String,

    /// Deployment environment label for trace resource metadata.
    #[serde(default = "default_telemetry_environment")]
    pub environment: String,

    /// OTLP collector endpoint. Required when telemetry is enabled.
    #[serde(default)]
    pub otlp_endpoint: Option<String>,

    /// OTLP transport protocol. Default: [`TelemetryProtocol::Grpc`].
    #[serde(default)]
    pub protocol: TelemetryProtocol,

    /// When `true`, telemetry initialization failures abort startup.
    #[serde(default)]
    pub strict: bool,

    /// Fraction of new traces to sample, from `0.0` to `1.0`. Default: `1.0`.
    ///
    /// The sampler is parent-based: a span with a sampled parent is sampled,
    /// and a span with an unsampled parent is not. The ratio applies only to
    /// root spans. A value out of range is clamped. `NaN` reads as `1.0`.
    #[serde(default = "default_telemetry_sample_ratio")]
    pub sample_ratio: f64,
}

pub(super) const fn default_telemetry_sample_ratio() -> f64 {
    1.0
}

/// OTLP transport protocol selection.
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[non_exhaustive]
pub enum TelemetryProtocol {
    /// OTLP over gRPC.
    #[serde(alias = "grpc", alias = "GRPC")]
    #[default]
    Grpc,
    /// OTLP over HTTP/protobuf.
    #[serde(
        alias = "http-protobuf",
        alias = "http_protobuf",
        alias = "HTTP_PROTOBUF"
    )]
    HttpProtobuf,
}

impl TelemetryProtocol {
    pub(super) fn from_env_value(value: &str) -> Option<Self> {
        match value {
            "Grpc" | "grpc" | "GRPC" => Some(Self::Grpc),
            "HttpProtobuf" | "http-protobuf" | "http_protobuf" | "HTTP_PROTOBUF"
            | "httpprotobuf" => Some(Self::HttpProtobuf),
            _ => None,
        }
    }
}

/// Health check endpoint configuration.
///
/// The health check is automatically mounted by [`AppBuilder::run`](crate::app::AppBuilder::run).
/// See the [`health`](crate::health) module for response format details.
///
/// # Examples
///
/// ```rust
/// use autumn_web::config::HealthConfig;
///
/// let health = HealthConfig::default();
/// assert!(health.enabled);
/// assert_eq!(health.path, "/health");
/// assert_eq!(health.live_path, "/live");
/// assert_eq!(health.ready_path, "/ready");
/// assert_eq!(health.startup_path, "/startup");
/// assert!(!health.detailed);
/// assert_eq!(health.cache_ttl_ms, 1_000);
/// assert_eq!(health.ping_timeout_ms, 2_000);
/// assert!(health.db_readiness);
/// assert!(!health.redis_readiness);
/// ```
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent on/off switches of one config section"
)]
#[derive(Debug, Clone, Deserialize)]
pub struct HealthConfig {
    /// When `true` (the default), the framework auto-mounts the built-in
    /// probe endpoints (health/live/ready/startup). Set to `false` to
    /// suppress all built-in probes so an app can own those paths entirely
    /// (or expose none at all). Default: `true` (issue #1971).
    #[serde(default = "default_health_enabled")]
    pub enabled: bool,

    /// Compatibility alias path for readiness. Default: `"/health"`.
    ///
    /// Common alternatives: `"/healthz"`, `"/_health"`.
    #[serde(default = "default_health_path")]
    pub path: String,

    /// URL path for the liveness probe. Default: `"/live"`.
    #[serde(default = "default_live_path")]
    pub live_path: String,

    /// URL path for the readiness probe. Default: `"/ready"`.
    #[serde(default = "default_ready_path")]
    pub ready_path: String,

    /// URL path for the startup probe. Default: `"/startup"`.
    #[serde(default = "default_startup_path")]
    pub startup_path: String,

    /// When `true`, the health endpoint includes detailed info (profile,
    /// uptime, pool stats). Default: `false` (overridden to `true` for
    /// `dev` profile via smart defaults).
    #[serde(default)]
    pub detailed: bool,

    /// How long one dependency check result stays valid, in milliseconds.
    /// Applies to the database pings and to each registered health indicator.
    /// When a result is stale, one probe refreshes it. The other probes wait
    /// for that result. `0` turns the cache off. Default: `1000`.
    #[serde(default = "default_health_cache_ttl_ms")]
    pub cache_ttl_ms: u64,

    /// Time limit for one built-in dependency ping (database `SELECT 1`,
    /// Redis `PING`), in milliseconds. A ping that does not finish in time is
    /// `DOWN`. Keep it below the probe timeout of the platform. Must not be
    /// `0`. Default: `2000`.
    #[serde(default = "default_health_ping_timeout_ms")]
    pub ping_timeout_ms: u64,

    /// When `true`, a failed primary database ping makes `/ready` return
    /// `503`. When `false`, only `/actuator/health` shows it. Default: `true`.
    #[serde(default = "default_health_db_readiness")]
    pub db_readiness: bool,

    /// When `true`, the built-in Redis indicators gate `/ready`. The default
    /// is `false`: they show in `/actuator/health` only. All replicas share
    /// Redis. A Redis failure that gates `/ready` removes every replica from
    /// rotation.
    #[serde(default)]
    pub redis_readiness: bool,
}

impl HealthConfig {
    /// [`Self::cache_ttl_ms`] as a [`Duration`](std::time::Duration).
    #[must_use]
    pub const fn cache_ttl(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.cache_ttl_ms)
    }

    /// [`Self::ping_timeout_ms`] as a [`Duration`](std::time::Duration).
    #[must_use]
    pub const fn ping_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.ping_timeout_ms)
    }

    /// Check the values.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Validation`] when `ping_timeout_ms` is `0`.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.ping_timeout_ms == 0 {
            return Err(ConfigError::Validation(
                "health.ping_timeout_ms must be greater than 0: a zero limit fails every \
                 database and Redis ping, so /ready never returns 200"
                    .to_owned(),
            ));
        }
        Ok(())
    }
}

pub(super) const fn default_health_db_readiness() -> bool {
    true
}

pub(super) const fn default_health_cache_ttl_ms() -> u64 {
    1_000
}

pub(super) const fn default_health_ping_timeout_ms() -> u64 {
    2_000
}

/// Actuator endpoint configuration.
///
/// Controls which operational endpoints are exposed. The `sensitive` flag
/// determines whether sensitive endpoints (env, configprops, loggers,
/// tasks) are available. Defaults to `true` for `dev`, `false` for `prod`.
#[derive(Debug, Clone, Deserialize)]
pub struct ActuatorConfig {
    /// URL prefix for actuator endpoints. Default: `"/actuator"`.
    #[serde(default = "default_actuator_prefix")]
    pub prefix: String,

    /// When `true`, expose sensitive endpoints (env, loggers, tasks).
    /// Defaults vary by profile: `true` for dev, `false` for prod.
    #[serde(default)]
    pub sensitive: bool,

    /// When `true`, mount the `/actuator/prometheus` scrape endpoint.
    ///
    /// This is **independent of [`Self::sensitive`]**: a production app can
    /// expose Prometheus metrics for platform scraping (e.g. Fly.io `[metrics]`)
    /// while keeping `sensitive = false` so env/configprops/loggers/tasks/jobs
    /// stay off the public surface. Set to `false` to remove the scrape
    /// endpoint entirely (it then returns `404`). Default: `true`.
    #[serde(default = "default_actuator_prometheus")]
    pub prometheus: bool,
}

impl Default for ActuatorConfig {
    fn default() -> Self {
        Self {
            prefix: default_actuator_prefix(),
            sensitive: false,
            prometheus: default_actuator_prometheus(),
        }
    }
}

pub(super) fn default_actuator_prefix() -> String {
    "/actuator".to_owned()
}

pub(super) const fn default_actuator_prometheus() -> bool {
    true
}

/// App-metric registry limits (`[metrics]` section).
///
/// These are the three cardinality caps the call-site metrics facade
/// ([`crate::metrics`]) enforces on an app's own counters, gauges, histograms
/// and timers. They exist so a label-cardinality mistake degrades the metric
/// instead of growing memory without bound; they are configurable because the
/// line between "a mistake" and "a large but deliberate label space" is a
/// property of the app, not of the framework.
///
/// Every key defaults to the value the facade shipped with in 0.7.0, so an
/// app with no `[metrics]` section is unaffected.
///
/// # Raising a cap is not free
///
/// A retained series is never evicted — evicting a counter would reset it, and
/// a reset is indistinguishable from a restart to `rate()`. Raising
/// `max_series_per_metric` therefore raises the *permanent* memory an
/// unbounded label value (a user id, a URL, an error string) can claim.
/// Raise it because the app's label space is genuinely larger, not to silence
/// `autumn_metrics_series_dropped_total`.
///
/// # Examples
///
/// ```toml
/// [metrics]
/// max_series_per_metric = 500
/// max_instruments = 512
/// ```
///
/// Each key also takes an environment override:
/// `AUTUMN_METRICS__MAX_SERIES_PER_METRIC`,
/// `AUTUMN_METRICS__MAX_INSTRUMENTS`,
/// `AUTUMN_METRICS__MAX_LABELS_PER_SERIES`.
///
/// # Where it is applied
///
/// `AppBuilder::run` installs this section process-wide before it builds
/// anything from the config, so it is in force before the first call site can
/// record. The registry is process-global, so
/// [`TestApp`](crate::test::TestApp) deliberately does **not** apply it — one
/// test's caps would leak into every test sharing the binary. A test that needs
/// a different cap calls [`crate::metrics::set_limits`] itself and restores the
/// default afterwards.
///
/// See `docs/guide/metrics.md`.
#[derive(Debug, Clone, Deserialize)]
pub struct MetricsConfig {
    /// Distinct **labeled** series retained per instrument. Default: `100`.
    ///
    /// Beyond this, a sample carrying a label set the instrument has not seen
    /// is dropped and counted in `autumn_metrics_series_dropped_total`. The
    /// unlabeled series does not count against it. Range: 1 to
    /// [`MAX_SERIES_PER_METRIC_CEILING`](crate::metrics::MAX_SERIES_PER_METRIC_CEILING).
    #[serde(default = "default_max_series_per_metric")]
    pub max_series_per_metric: usize,

    /// Distinct instruments the process-global registry holds. Default: `256`.
    ///
    /// Beyond this, a new metric name gets an inert handle. Range: 1 to
    /// [`MAX_INSTRUMENTS_CEILING`](crate::metrics::MAX_INSTRUMENTS_CEILING).
    #[serde(default = "default_max_instruments")]
    pub max_instruments: usize,

    /// Labels retained on a single series. Default: `8`.
    ///
    /// Extras are dropped — lexicographically smallest names survive — and
    /// the sample is still recorded. Range: 1 to
    /// [`MAX_LABELS_PER_SERIES_CEILING`](crate::metrics::MAX_LABELS_PER_SERIES_CEILING).
    ///
    /// Changing this changes **series identity**: the same twelve labels
    /// canonicalize to a different key under a cap of 8 than under 12. Set it
    /// once, before the app records anything.
    #[serde(default = "default_max_labels_per_series")]
    pub max_labels_per_series: usize,
}

impl Default for MetricsConfig {
    fn default() -> Self {
        Self {
            max_series_per_metric: default_max_series_per_metric(),
            max_instruments: default_max_instruments(),
            max_labels_per_series: default_max_labels_per_series(),
        }
    }
}

impl MetricsConfig {
    /// This section as the value the metrics registry consumes.
    #[must_use]
    pub const fn limits(&self) -> crate::metrics::Limits {
        crate::metrics::Limits {
            max_series_per_metric: self.max_series_per_metric,
            max_instruments: self.max_instruments,
            max_labels_per_series: self.max_labels_per_series,
        }
    }

    /// Reject an out-of-range cap by name.
    ///
    /// # Errors
    ///
    /// Returns the offending `autumn.toml` key and its accepted range.
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.limits().validate().map_err(ConfigError::Validation)
    }
}

pub(super) const fn default_max_series_per_metric() -> usize {
    crate::metrics::DEFAULT_MAX_SERIES_PER_METRIC
}

pub(super) const fn default_max_instruments() -> usize {
    crate::metrics::DEFAULT_MAX_INSTRUMENTS
}

pub(super) const fn default_max_labels_per_series() -> usize {
    crate::metrics::DEFAULT_MAX_LABELS_PER_SERIES
}

/// CORS (Cross-Origin Resource Sharing) configuration.
///
/// Controls which origins, methods, and headers are allowed for
/// cross-origin requests. Disabled by default -- enable by setting
/// `allowed_origins` in `autumn.toml` or via environment variables.
///
/// # Defaults
///
/// | Field | Default |
/// |-------|---------|
/// | `allowed_origins` | `[]` (CORS disabled) |
/// | `allowed_methods` | `["GET", "POST", "PUT", "DELETE", "PATCH", "OPTIONS"]` |
/// | `allowed_headers` | `["Content-Type", "Authorization"]` |
/// | `allow_credentials` | `false` |
/// | `max_age_secs` | `86400` (24 hours) |
///
/// # Profile smart defaults
///
/// The `dev` profile enables permissive CORS (`allowed_origins = ["*"]`)
/// so local front-end development works out of the box.
///
/// # Examples
///
/// ```toml
/// [cors]
/// allowed_origins = ["https://example.com", "https://app.example.com"]
/// allow_credentials = true
/// ```
///
/// ```rust
/// use autumn_web::config::CorsConfig;
///
/// let cors = CorsConfig::default();
/// assert!(cors.allowed_origins.is_empty());
/// assert!(!cors.allow_credentials);
/// ```
#[derive(Debug, Clone, Deserialize)]
pub struct CorsConfig {
    /// Origins allowed to make cross-origin requests.
    ///
    /// Use `["*"]` to allow any origin (not recommended for production
    /// with credentials). When empty, CORS middleware is not applied.
    #[serde(default)]
    pub allowed_origins: Vec<String>,

    /// HTTP methods allowed for cross-origin requests.
    /// Default: `["GET", "POST", "PUT", "DELETE", "PATCH", "OPTIONS"]`.
    #[serde(default = "default_cors_methods")]
    pub allowed_methods: Vec<String>,

    /// Headers allowed in cross-origin requests.
    /// Default: `["Content-Type", "Authorization"]`.
    #[serde(default = "default_cors_headers")]
    pub allowed_headers: Vec<String>,

    /// Whether to include `Access-Control-Allow-Credentials: true`.
    /// Default: `false`.
    #[serde(default)]
    pub allow_credentials: bool,

    /// How long (in seconds) browsers may cache preflight responses.
    /// Default: `86400` (24 hours).
    #[serde(default = "default_cors_max_age")]
    pub max_age_secs: u64,
}

impl Default for CorsConfig {
    fn default() -> Self {
        Self {
            allowed_origins: Vec::new(),
            allowed_methods: default_cors_methods(),
            allowed_headers: default_cors_headers(),
            allow_credentials: false,
            max_age_secs: default_cors_max_age(),
        }
    }
}

impl CorsConfig {
    /// Validate CORS configuration for combinations rejected by browsers.
    ///
    /// # Errors
    ///
    /// Returns a validation error when `allow_credentials = true` is combined
    /// with a wildcard `"*"` origin. Browsers refuse this combination per the
    /// Fetch spec, and `tower-http`'s `CorsLayer` panics when asked to build
    /// it, so we fail fast at config load with an actionable message.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.allow_credentials && self.allowed_origins.iter().any(|o| o == "*") {
            return Err(ConfigError::Validation(
                "CORS: allow_credentials=true is incompatible with allowed_origins=[\"*\"]; \
                 list explicit origins instead (browsers reject the wildcard+credentials combo)"
                    .to_owned(),
            ));
        }
        Ok(())
    }
}

pub(super) fn default_cors_methods() -> Vec<String> {
    vec![
        "GET".to_owned(),
        "POST".to_owned(),
        "PUT".to_owned(),
        "DELETE".to_owned(),
        "PATCH".to_owned(),
        "OPTIONS".to_owned(),
    ]
}

pub(super) fn default_cors_headers() -> Vec<String> {
    vec!["Content-Type".to_owned(), "Authorization".to_owned()]
}

pub(super) const fn default_cors_max_age() -> u64 {
    86400
}

// ── CompressionConfig ──────────────────────────────────────────────────────

/// Response compression settings (`[compression]` section in `autumn.toml`).
///
/// Compression is **off by default** to avoid the [BREACH/CRIME] class of
/// compression side-channel attacks, where an attacker can infer secret
/// content (e.g. CSRF tokens) by observing how the compressed size changes as
/// they inject attacker-controlled bytes alongside the secret. Enable only when
/// you understand the tradeoff — or when a CDN / reverse-proxy handles TLS and
/// terminates there.
///
/// [BREACH/CRIME]: https://breachattack.com/
///
/// # One-liner opt-in
///
/// ```toml
/// [compression]
/// enabled = true
/// ```
///
/// # Environment variable override
///
/// | Variable | Field | Type |
/// |----------|-------|------|
/// | `AUTUMN_COMPRESSION__ENABLED` | `enabled` | `bool` |
///
/// # `ETag` compatibility
///
/// Autumn's framework-managed compression layer is applied **outside** any
/// user-registered `EtagLayer`, so `ETags` are computed on the uncompressed body.
/// Because `CompressionLayer` sets `Vary: Accept-Encoding`, caches correctly
/// store separate entries per encoding. Using weak `ETags` (`W/`) when
/// compression is enabled is safe per RFC 7232 §2.1 (weak comparison allows
/// encoding variations).
///
/// # Example
///
/// ```rust
/// use autumn_web::config::CompressionConfig;
///
/// let cfg = CompressionConfig::default();
/// assert!(!cfg.enabled);
/// ```
#[derive(Debug, Clone, Deserialize, Default)]
pub struct CompressionConfig {
    /// Enable response compression. Default: `false`.
    ///
    /// When `true`, the framework inserts a `CompressionLayer` that honors the
    /// client's `Accept-Encoding` header (gzip and brotli supported) and sets
    /// `Vary: Accept-Encoding` on all compressible responses.
    /// Non-compressible content types (images, archives) and responses that
    /// already carry `Content-Encoding` are passed through unchanged.
    #[serde(default)]
    pub enabled: bool,
}
