//! The `[server]` section: timeouts, upgrade and admission.

use serde::Deserialize;

use super::defaults::{
    default_host, default_port, default_prestop_grace, default_shutdown_timeout,
    default_upgrade_enabled, default_upgrade_ready_timeout,
};
use super::error::ConfigError;
use super::tls::{Http3Config, TlsConfig};

/// Per-request timeout configuration.
///
/// Controls how long the server waits for a complete request-response cycle
/// before it returns `503 Service Unavailable`. A value of `None` or `0`
/// disables the timeout. The default is disabled. The `prod` profile sets
/// `30000` (30s).
///
/// # `autumn.toml` example
///
/// ```toml
/// [server.timeouts]
/// request_timeout_ms = 30000  # 30 seconds
/// ```
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RequestTimeoutsConfig {
    /// Maximum time in milliseconds allowed for a complete request-response
    /// cycle. When exceeded the framework returns `503 Service Unavailable`
    /// rendered as Problem Details JSON for API clients (and the standard error
    /// page for browser requests). `None` (default) or `0` disables the timeout.
    ///
    /// The deadline bounds the time to produce the response *head*: once the
    /// status and headers are sent, the streaming body is not interrupted, so
    /// SSE, chunked responses, and WebSocket upgrades (all of which emit their
    /// head promptly and then stream) run unbounded afterward. Long-poll
    /// handlers are the exception — they intentionally withhold the response
    /// head while waiting for data, so they *are* subject to this deadline and
    /// will return `503` if it fires before they respond. Give such routes a
    /// per-route override via the route macro
    /// (`#[get("/poll", timeout_ms = 120000)]` or `timeout = "off"`), which is
    /// also how any other slow route can raise or disable its own deadline.
    ///
    /// A second exception applies to *mutating* requests carrying an
    /// `Idempotency-Key`: the idempotency layer buffers the full response body
    /// (so the response can be cached and replayed) before the head is returned,
    /// so those responses are bounded by the deadline even when the handler
    /// streams them. Give such endpoints a per-route override if they
    /// legitimately produce slow or large idempotent bodies.
    ///
    /// The `prod` profile smart-defaults this to `30000` (30s); `dev` and custom
    /// profiles leave it disabled. Configured via
    /// `AUTUMN_SERVER__TIMEOUTS__REQUEST_TIMEOUT_MS`.
    #[serde(default)]
    pub request_timeout_ms: Option<u64>,

    /// Read the caller's `x-autumn-deadline-ms` header (issue #3058). The
    /// header can only make the route deadline shorter. A route with no
    /// deadline ignores it. Default: `false`. Configured via
    /// `AUTUMN_SERVER__TIMEOUTS__ACCEPT_DEADLINE_HEADER`.
    #[serde(default)]
    pub accept_deadline_header: bool,
}

/// `[server.http]` — connection limits for the HTTP server (issue #3065).
///
/// Every key is optional. When a key is not set, the server applies no limit
/// for it, or the hyper default. The `prod` profile sets safe values for all
/// keys.
///
/// ```toml
/// [server.http]
/// header_read_timeout_ms = 10000
/// keep_alive_timeout_ms = 75000
/// max_header_bytes = 65536
/// http2_max_concurrent_streams = 100
/// max_connections = 10000
/// ```
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct HttpServerConfig {
    /// Maximum time to receive a full request head. The timer starts when the
    /// connection opens, or at the first byte after an idle period. The server
    /// disconnects a client that is too slow. This stops slowloris attacks.
    /// `None` or `0` disables it.
    #[serde(default)]
    pub header_read_timeout_ms: Option<u64>,

    /// Maximum time a connection stays open with no request in flight. `None`
    /// or `0` disables it.
    #[serde(default)]
    pub keep_alive_timeout_ms: Option<u64>,

    /// Maximum size of the request head, in bytes. HTTP/1 requests over the
    /// limit get `431`. Must be `8192` or more.
    #[serde(default)]
    pub max_header_bytes: Option<usize>,

    /// Maximum number of concurrent HTTP/2 streams on one connection.
    #[serde(default)]
    pub http2_max_concurrent_streams: Option<u32>,

    /// Maximum number of open connections. At the limit, the server stops
    /// accepting until a connection closes. Upgraded connections (WebSocket)
    /// count until they close. `None` or `0` disables it.
    #[serde(default)]
    pub max_connections: Option<usize>,
}

impl HttpServerConfig {
    /// Smallest `max_header_bytes` the server accepts.
    pub const MIN_HEADER_BYTES: usize = 8192;

    /// Largest `max_connections` the server accepts: the most permits a
    /// Tokio semaphore can hold.
    pub const MAX_CONNECTIONS: usize = tokio::sync::Semaphore::MAX_PERMITS;

    /// Reject values the server cannot use.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Validation`] when `max_header_bytes` is below
    /// [`Self::MIN_HEADER_BYTES`], `http2_max_concurrent_streams` is `0`, or
    /// `max_connections` is above [`Self::MAX_CONNECTIONS`].
    pub fn validate(&self) -> Result<(), ConfigError> {
        if let Some(bytes) = self.max_header_bytes
            && bytes < Self::MIN_HEADER_BYTES
        {
            return Err(ConfigError::Validation(format!(
                "server.http.max_header_bytes must be {} or more (got {bytes})",
                Self::MIN_HEADER_BYTES
            )));
        }
        if self.http2_max_concurrent_streams == Some(0) {
            return Err(ConfigError::Validation(
                "server.http.http2_max_concurrent_streams must be greater than zero".to_owned(),
            ));
        }
        if let Some(max) = self.max_connections
            && max > Self::MAX_CONNECTIONS
        {
            return Err(ConfigError::Validation(format!(
                "server.http.max_connections must be {} or less (got {max})",
                Self::MAX_CONNECTIONS
            )));
        }
        Ok(())
    }
}

/// `[server.upgrade]` — in-place upgrades (issue #1674).
///
/// On `SIGUSR2` a running app hands its listening socket and its designated
/// live state to a freshly-execed build, waits for that build to serve, and
/// only then drains itself. See `docs/guide/hot-upgrades.md`.
#[derive(Debug, Clone, Deserialize)]
pub struct UpgradeConfig {
    /// Whether `SIGUSR2` triggers an in-place upgrade. Default: `true`.
    ///
    /// With this off the signal is logged and ignored — which is still safer
    /// than the default disposition of `SIGUSR2`, which terminates the process.
    #[serde(default = "default_upgrade_enabled")]
    pub enabled: bool,

    /// Seconds to wait for the successor to signal that it is serving before
    /// abandoning the upgrade and carrying on with the current build.
    /// Default: `30`.
    ///
    /// The wait ends early — with the upgrade abandoned — if the successor
    /// exits first, so this only bounds a successor that hangs during startup.
    #[serde(default = "default_upgrade_ready_timeout")]
    pub ready_timeout_secs: u64,
}

/// HTTP server configuration.
///
/// Controls which address the server binds to and how graceful shutdown
/// behaves.
///
/// # Defaults
///
/// | Field | Default |
/// |-------|---------|
/// | `port` | `3000` |
/// | `host` | `"127.0.0.1"` |
/// | `shutdown_timeout_secs` | `30` |
///
/// # Examples
///
/// ```rust
/// use autumn_web::config::ServerConfig;
///
/// let server = ServerConfig::default();
/// assert_eq!(server.port, 3000);
/// assert_eq!(server.host, "127.0.0.1");
/// ```
#[derive(Debug, Clone, Deserialize)]
pub struct ServerConfig {
    /// Port to listen on. Default: `3000`.
    #[serde(default = "default_port")]
    pub port: u16,

    /// Host/IP to bind to. Default: `"127.0.0.1"`.
    ///
    /// Set to `"0.0.0.0"` to accept connections from all interfaces
    /// (typical for containerized deployments).
    #[serde(default = "default_host")]
    pub host: String,

    /// Exit startup if any unknown config keys are found in autumn.toml/profiles.
    ///
    /// The `prod` profile sets `true` (#3057). Override via
    /// `AUTUMN_SERVER__STRICT_CONFIG`.
    #[serde(default)]
    pub strict_config: bool,

    /// When `strict_config` is enabled, also hard-fail on unknown keys in the
    /// config sections that only became strictly validated by the #1890
    /// schema-walk fix (everything except `server`, `deploy`, and `database`,
    /// whose keys were already validated). Defaults to `false` for one release:
    /// unknown keys in those newly-covered sections WARN loudly at startup
    /// instead of failing, so configs that silently passed before keep booting.
    /// Set to `true` to enforce immediately; a future release makes `true` the
    /// default and removes this transitional gate.
    #[serde(default)]
    pub strict_config_enforce_all: bool,

    /// Seconds to wait for in-flight requests during graceful shutdown.
    /// Default: `30`.
    ///
    /// When the server receives a shutdown signal, it stops accepting
    /// new connections and waits up to this many seconds for in-flight
    /// requests to complete before forcibly terminating.
    #[serde(default = "default_shutdown_timeout")]
    pub shutdown_timeout_secs: u64,

    /// Seconds between `/ready` returning 503 and the TCP listener
    /// closing to new connections. Default: `5`.
    ///
    /// This gap gives upstream load balancers time to deregister the
    /// replica before it stops accepting new connections, preventing
    /// connection resets on in-flight requests from the LB tier.
    /// Must be tuned to match the LB's health-check interval + deregistration
    /// propagation time. Set to `0` to disable the grace period.
    #[serde(default = "default_prestop_grace")]
    pub prestop_grace_secs: u64,

    /// In-place upgrade settings (`SIGUSR2` handoff to a new binary).
    ///
    /// See [`UpgradeConfig`] and `docs/guide/hot-upgrades.md`.
    #[serde(default)]
    pub upgrade: UpgradeConfig,

    /// Per-request timeout configuration.
    ///
    /// Controls request-cycle timeouts for `DoS` protection. By default
    /// all timeouts are disabled so existing applications are unaffected.
    /// Set `request_timeout_ms` in `[server.timeouts]` to enable.
    #[serde(default)]
    pub timeouts: RequestTimeoutsConfig,

    /// Connection limits. See [`HttpServerConfig`].
    #[serde(default)]
    pub http: HttpServerConfig,

    /// Bind to a Unix domain socket at this path instead of `host:port`.
    ///
    /// When set, the server binds a `UnixListener` at the given path
    /// (replacing the TCP `host:port` bind) — the local-daemon transport
    /// used by `autumn serve`. The socket is created with `0600`
    /// permissions and removed on graceful shutdown. Unix-only; on other
    /// platforms a configured value is rejected at startup.
    ///
    /// Configured via `AUTUMN_SERVER__UNIX_SOCKET`. Default: `None` (TCP).
    #[serde(default)]
    pub unix_socket: Option<String>,

    /// Ceiling on concurrent in-flight requests (admission control / load
    /// shedding). `0` disables the ceiling. `None` (the default) uses the
    /// capacity contract, then the profile default: primary pool size ×
    /// [`PROD_REQUESTS_PER_POOL_CONNECTION`](super::PROD_REQUESTS_PER_POOL_CONNECTION)
    /// under `prod` (#3057), no ceiling under other profiles.
    ///
    /// Once this many requests are admitted and still in flight, additional
    /// requests receive an immediate `503 Service Unavailable` with a
    /// `Retry-After` header, before the handler runs or the request body is
    /// read. This bounds total concurrent work (and therefore memory) under
    /// a traffic spike or a slow dependency, trading a fast, clean "try
    /// another replica" signal for the alternative — admitted requests
    /// piling up unbounded until the process is OOM-killed.
    ///
    /// Liveness/readiness/health probe routes (`health.*` paths and the
    /// actuator prefix) are never shed, so a merely-busy replica is not
    /// killed by its orchestrator.
    ///
    /// A reasonable starting point is the number of worker threads times a
    /// small multiple (e.g. 2-4x), sized to keep admitted-request tail
    /// latency stable under the expected peak concurrency; tune based on
    /// observed `autumn_requests_shed_total` and per-route latency.
    ///
    /// Configured via `AUTUMN_SERVER__MAX_CONCURRENT_REQUESTS`.
    #[serde(default)]
    pub max_concurrent_requests: Option<usize>,

    /// Path to the committed capacity contract (`capacity.lock`) this deploy
    /// should admit against (issue #1733).
    ///
    /// When set — and [`Self::max_concurrent_requests`] is *not* — the
    /// load-shedding ceiling is sourced from the contract's proven envelope
    /// instead of a hand-tuned guess, so the binary sheds at the edge someone
    /// actually measured. Relative paths resolve against the process working
    /// directory.
    ///
    /// An explicit `max_concurrent_requests` always wins, and every failure
    /// along the contract path (missing file, malformed document, a contract
    /// measured on a different host class) degrades to the profile default
    /// (unlimited outside `prod`) with a warning — see
    /// [`capacity::resolve_admission_limit_with_default`](crate::capacity::resolve_admission_limit_with_default).
    ///
    /// Configured via `AUTUMN_SERVER__CAPACITY_CONTRACT`.
    #[serde(default)]
    pub capacity_contract: Option<String>,

    /// Terminate HTTPS directly in the app process (issue #1603).
    ///
    /// When set, the server serves TLS on `host:port` using the configured
    /// certificate chain and private key — no sidecar reverse proxy required.
    /// Absent (the default), the server keeps serving plain HTTP, so existing
    /// applications are unaffected.
    ///
    /// This field is always parsed, regardless of build features, so a
    /// misconfiguration is a clear "built without the `tls` feature" error
    /// rather than a silently-ignored section. The serving code itself is
    /// gated behind the off-by-default `tls` feature.
    ///
    /// Configured via `[server.tls]` (`cert_path`, `key_path`,
    /// `reload_interval_secs`, `handshake_timeout_secs`) or the matching
    /// `AUTUMN_SERVER__TLS__CERT_PATH` / `AUTUMN_SERVER__TLS__KEY_PATH` /
    /// `AUTUMN_SERVER__TLS__RELOAD_INTERVAL_SECS` /
    /// `AUTUMN_SERVER__TLS__HANDSHAKE_TIMEOUT_SECS` /
    /// `AUTUMN_SERVER__TLS__KEY_EXCHANGE` env vars.
    #[serde(default)]
    pub tls: Option<TlsConfig>,

    /// HTTP/3 over QUIC beside the `[server.tls]` listener. Off by default.
    ///
    /// Always parsed. The listener needs the `http3` feature.
    /// See [`Http3Config`].
    #[serde(default)]
    pub http3: Http3Config,

    /// Admission control: static or adaptive limit, and criticality
    /// partitions (issue #3068). See [`AdmissionConfig`].
    ///
    /// Configured via `[server.admission]` or `AUTUMN_SERVER__ADMISSION__*`.
    #[serde(default)]
    pub admission: AdmissionConfig,
}

/// How admission control sets its concurrency limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum AdmissionMode {
    /// A fixed ceiling from `server.max_concurrent_requests`, the capacity
    /// contract, or the profile default.
    #[default]
    Static,
    /// A ceiling that follows measured latency. See [`AdmissionAlgorithm`].
    Adaptive,
}

impl std::str::FromStr for AdmissionMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "static" => Ok(Self::Static),
            "adaptive" => Ok(Self::Adaptive),
            other => Err(format!("unknown admission mode {other:?}")),
        }
    }
}

/// The algorithm that moves an adaptive limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum AdmissionAlgorithm {
    /// Netflix Gradient2: compares the latest RTT with a long-term average.
    #[default]
    Gradient2,
    /// Netflix Vegas: estimates the queue from the lowest RTT seen.
    Vegas,
    /// Additive increase, multiplicative decrease. It backs off on a `504`,
    /// a cancel at the request deadline, or a response slower than
    /// [`AdmissionConfig::latency_threshold_ms`].
    Aimd,
}

impl std::str::FromStr for AdmissionAlgorithm {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "gradient2" => Ok(Self::Gradient2),
            "vegas" => Ok(Self::Vegas),
            "aimd" => Ok(Self::Aimd),
            other => Err(format!("unknown admission algorithm {other:?}")),
        }
    }
}

/// `[server.admission]`: admission control settings (issue #3068).
///
/// ```toml
/// [server.admission]
/// mode = "adaptive"          # "static" (default) or "adaptive"
/// algorithm = "gradient2"    # "gradient2" (default), "vegas" or "aimd"
/// min_limit = 8
/// max_limit = 1000           # default: the static ceiling, else 1000
/// initial_limit = 20
/// trust_criticality_header = false
///
/// [server.admission.partitions]
/// default = 1.0              # share of the limit for `default` requests
/// sheddable = 0.5            # share of the limit for `sheddable` requests
/// ```
///
/// The defaults change nothing for routes without a criticality.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct AdmissionConfig {
    /// `static` (default) or `adaptive`.
    #[serde(default)]
    pub mode: AdmissionMode,
    /// The adaptive algorithm. Not used in `static` mode.
    #[serde(default)]
    pub algorithm: AdmissionAlgorithm,
    /// The lowest adaptive limit. At least 1. Default: 8.
    #[serde(default = "default_admission_min_limit")]
    pub min_limit: usize,
    /// The highest adaptive limit. Default: the static ceiling (from
    /// `max_concurrent_requests`, the capacity contract or the profile), or
    /// [`DEFAULT_ADMISSION_MAX_LIMIT`] when there is none.
    #[serde(default)]
    pub max_limit: Option<usize>,
    /// The adaptive limit before the first sample. Default: 20.
    #[serde(default = "default_admission_initial_limit")]
    pub initial_limit: usize,
    /// For `aimd`: a response slower than this backs the limit off.
    /// Default: 1000 ms.
    #[serde(default = "default_admission_latency_threshold_ms")]
    pub latency_threshold_ms: u64,
    /// Read the criticality of an inbound request from the
    /// `X-Autumn-Criticality` header. The header replaces the route's value.
    /// Default: `false`. Set it only when you trust all callers, or when an
    /// edge proxy removes or sets the header.
    #[serde(default)]
    pub trust_criticality_header: bool,
    /// The share of the limit for each criticality.
    #[serde(default)]
    pub partitions: AdmissionPartitionsConfig,
}

/// The highest adaptive limit when no static ceiling applies.
pub const DEFAULT_ADMISSION_MAX_LIMIT: usize = 1000;

pub(super) const fn default_admission_min_limit() -> usize {
    8
}

pub(super) const fn default_admission_initial_limit() -> usize {
    20
}

pub(super) const fn default_admission_latency_threshold_ms() -> u64 {
    1000
}

impl Default for AdmissionConfig {
    fn default() -> Self {
        Self {
            mode: AdmissionMode::default(),
            algorithm: AdmissionAlgorithm::default(),
            min_limit: default_admission_min_limit(),
            max_limit: None,
            initial_limit: default_admission_initial_limit(),
            latency_threshold_ms: default_admission_latency_threshold_ms(),
            trust_criticality_header: false,
            partitions: AdmissionPartitionsConfig::default(),
        }
    }
}

/// `[server.admission.partitions]`: the share of the limit that each
/// criticality can fill. `critical` always gets the full limit.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct AdmissionPartitionsConfig {
    /// The share for `default` requests, in `0.0..=1.0`. Default: 1.0.
    #[serde(default = "default_partition_default")]
    pub default: f64,
    /// The share for `sheddable` requests, in `0.0..=default`. Default: 0.5.
    #[serde(default = "default_partition_sheddable")]
    pub sheddable: f64,
}

pub(super) const fn default_partition_default() -> f64 {
    1.0
}

pub(super) const fn default_partition_sheddable() -> f64 {
    0.5
}

impl Default for AdmissionPartitionsConfig {
    fn default() -> Self {
        Self {
            default: default_partition_default(),
            sheddable: default_partition_sheddable(),
        }
    }
}

impl AdmissionConfig {
    /// The partition shares.
    ///
    /// # Errors
    ///
    /// Returns an error when a share is out of range or out of order.
    pub fn partition_shares(
        &self,
    ) -> Result<crate::admission::PartitionShares, crate::admission::AdmissionConfigError> {
        crate::admission::PartitionShares::new(self.partitions.default, self.partitions.sheddable)
    }

    /// The adaptive limit bounds. `ceiling` is the static ceiling, if any.
    ///
    /// When `max_limit` is unset, the ceiling is the maximum. A ceiling
    /// below `min_limit` (for example a small capacity contract) lowers the
    /// minimum to the ceiling.
    ///
    /// # Errors
    ///
    /// Returns an error unless `1 <= min_limit <= max_limit`.
    pub fn limit_bounds(
        &self,
        ceiling: Option<usize>,
    ) -> Result<crate::admission::LimitBounds, crate::admission::AdmissionConfigError> {
        let (min, max) = match (self.max_limit, ceiling) {
            (Some(max), _) => (self.min_limit, max),
            (None, Some(ceiling)) if ceiling > 0 => (self.min_limit.min(ceiling), ceiling),
            (None, _) => (self.min_limit, DEFAULT_ADMISSION_MAX_LIMIT),
        };
        crate::admission::LimitBounds::new(min, max, self.initial_limit)
    }

    /// Check the settings.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Validation`] for bad shares or limit bounds.
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.partition_shares()
            .map_err(|e| ConfigError::Validation(e.to_string()))?;
        // The static ceiling is not known here; check the explicit bounds.
        let max = self.max_limit.unwrap_or(usize::MAX);
        crate::admission::LimitBounds::new(self.min_limit, max, self.initial_limit)
            .map_err(|e| ConfigError::Validation(e.to_string()))?;
        Ok(())
    }
}
