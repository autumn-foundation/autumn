//! Default values of config fields.

use std::path::PathBuf;

use super::database::{DatabaseConfig, ReadYourWrites, ReplicaFallback};
use super::loader::default_slow_query_threshold;
use super::server::{
    AdmissionConfig, HttpServerConfig, RequestTimeoutsConfig, ServerConfig, UpgradeConfig,
};
use super::telemetry::{
    HealthConfig, LogConfig, LogFormat, TelemetryConfig, TelemetryProtocol,
    default_health_cache_ttl_ms, default_health_db_readiness, default_health_ping_timeout_ms,
    default_telemetry_sample_ratio,
};
use super::tls::Http3Config;

// ── Default functions ──────────────────────────────────────────────

pub(super) const fn default_port() -> u16 {
    3000
}

pub(super) fn default_host() -> String {
    "127.0.0.1".to_owned()
}

pub(super) const fn default_shutdown_timeout() -> u64 {
    30
}

pub(super) const fn default_prestop_grace() -> u64 {
    5
}

pub(super) const fn default_pool_size() -> usize {
    10
}

pub(super) const fn default_migration_lock_timeout() -> std::time::Duration {
    std::time::Duration::from_secs(5)
}

pub(super) const fn default_migration_lock_retries() -> u32 {
    5
}

/// Admitted requests per primary pool connection in the `prod` load-shedding
/// ceiling (#3057). The ceiling is `primary pool size × this value`, and at
/// least [`PROD_MIN_ADMISSION_LIMIT`].
///
/// Requests above the pool size wait for a connection, and a long queue only
/// adds latency before the `connect_timeout_secs` failure. 32 waiters per
/// connection is a high, safe ceiling. Tune it with
/// `server.max_concurrent_requests` or a capacity contract.
pub const PROD_REQUESTS_PER_POOL_CONNECTION: usize = 32;

/// The lowest `prod` load-shedding ceiling (#3057). A small primary pool (a
/// sharded app, or an app that does not use its database much) must not shed
/// normal traffic.
pub const PROD_MIN_ADMISSION_LIMIT: usize = 256;

pub(super) const fn default_max_connections_warn_threshold() -> usize {
    100
}

pub(super) const fn default_connect_timeout() -> u64 {
    5
}

pub(super) const fn default_pin_after_write_secs() -> u64 {
    5
}

pub(super) fn default_log_level() -> String {
    "info".to_owned()
}

pub(super) const fn default_log_buffered() -> bool {
    true
}

pub(super) const fn default_access_log() -> bool {
    true
}

pub(super) fn default_access_log_exclude() -> Vec<String> {
    vec![
        "/health".to_owned(),
        "/live".to_owned(),
        "/ready".to_owned(),
        "/startup".to_owned(),
        "/actuator".to_owned(),
        "/static".to_owned(),
    ]
}

pub(super) fn default_telemetry_service_name() -> String {
    "autumn-app".to_owned()
}

pub(super) fn default_telemetry_service_version() -> String {
    "unknown".to_owned()
}

pub(super) fn default_telemetry_environment() -> String {
    "development".to_owned()
}

/// Default `[server.tls]` cert/key reload poll interval, in seconds.
///
/// Kept in lockstep with `crate::tls::DEFAULT_RELOAD_INTERVAL_SECS` (the
/// serving path's constant); a literal is used here because this default must
/// compile even when the `tls` feature — and thus `crate::tls` — is off.
pub(super) const fn default_tls_reload_interval_secs() -> u64 {
    60
}

/// Default `[server.tls]` inbound-handshake timeout, in seconds.
///
/// Bounds a single TLS handshake so a client that opens TCP but never sends a
/// `ClientHello` cannot park the accept loop. 10s is generous for a real
/// handshake while still shedding a stalled connection promptly.
pub(super) const fn default_tls_handshake_timeout_secs() -> u64 {
    10
}

/// Default SSH user for `[deploy]`.
pub(super) fn default_deploy_user() -> String {
    "root".to_owned()
}

/// Default SSH port for `[deploy]`.
pub(super) const fn default_deploy_ssh_port() -> u16 {
    22
}

/// Default readiness window (seconds) before an `autumn deploy` rolls back.
pub(super) const fn default_deploy_readiness_timeout_secs() -> u64 {
    60
}

/// Default number of prior releases retained on the host for rollback.
pub(super) const fn default_deploy_keep_releases() -> u32 {
    3
}

/// Default profile the deployed app runs under. Defaults to the production
/// profile so an `autumn deploy` never silently boots under the `dev` profile.
pub(super) fn default_deploy_profile() -> String {
    "prod".to_owned()
}

/// Default directory for the ACME account key and issued certificates
/// (`[server.tls.acme] cache_dir`).
pub(super) fn default_acme_cache_dir() -> PathBuf {
    PathBuf::from("config/acme")
}

/// Default HTTP-01 challenge / redirect port (`[server.tls.acme]
/// http_challenge_port`). The ACME CA always validates HTTP-01 over port 80.
pub(super) const fn default_acme_http_challenge_port() -> u16 {
    80
}

/// Default renew-before window in days (`[server.tls.acme] renew_before_days`).
/// Let's Encrypt certificates are valid for 90 days; renewing with 30 days left
/// leaves ample slack for retries.
pub(super) const fn default_acme_renew_before_days() -> u32 {
    30
}

/// Default custom-domain registry directory.
pub(super) fn default_custom_domains_dir() -> PathBuf {
    PathBuf::from("config/acme/domains")
}

/// Default cap on registered tenant domains.
pub(super) const fn default_custom_domains_max() -> usize {
    1000
}

/// Default number of per-domain certificates held in memory.
pub(super) const fn default_custom_domains_cert_cache() -> usize {
    256
}

/// Default per-domain daily ACME order budget.
pub(super) const fn default_custom_domains_per_domain_per_day() -> u32 {
    5
}

/// Default deployment-wide hourly ACME order budget.
pub(super) const fn default_custom_domains_global_per_hour() -> u32 {
    50
}

/// Default first retry delay after a custom-domain failure.
pub(super) const fn default_custom_domains_base_backoff() -> u64 {
    300
}

/// Default cap on the custom-domain retry backoff.
pub(super) const fn default_custom_domains_max_backoff() -> u64 {
    86_400
}

/// Default custom-domain orchestrator poll interval.
pub(super) const fn default_custom_domains_poll_secs() -> u64 {
    60
}

/// Default credentials-store key holding the DNS provider credential
/// (`[server.tls.acme.dns] credential`).
pub(super) fn default_acme_dns_credential() -> String {
    "acme_dns".to_owned()
}

/// Default bound on the DNS-01 TXT propagation wait, in seconds
/// (`[server.tls.acme.dns] propagation_timeout_secs`). Five minutes covers the
/// slow tail of public-resolver caches without parking a renewal indefinitely.
pub(super) const fn default_acme_dns_propagation_timeout_secs() -> u64 {
    300
}

/// Default gap between propagation probes, in seconds
/// (`[server.tls.acme.dns] poll_interval_secs`).
pub(super) const fn default_acme_dns_poll_interval_secs() -> u64 {
    5
}

/// Upper bound on `[server.tls.acme.dns] propagation_timeout_secs`.
///
/// The wait is computed as `Instant::now() + Duration::from_secs(timeout)`, which
/// **panics** on overflow — inside the spawned renewal task, where the panic
/// silently kills the loop and leaves the self-signed placeholder served
/// forever. An hour is far past any real provider's propagation time.
pub(super) const MAX_ACME_DNS_PROPAGATION_TIMEOUT_SECS: u64 = 3600;

/// Default public resolvers the propagation wait queries
/// (`[server.tls.acme.dns] resolvers`). Two independent operators, so one
/// operator's stale cache cannot alone declare a record propagated.
pub(super) fn default_acme_dns_resolvers() -> Vec<String> {
    vec!["1.1.1.1:53".to_owned(), "8.8.8.8:53".to_owned()]
}

pub(super) const fn default_health_enabled() -> bool {
    true
}

pub(super) fn default_health_path() -> String {
    "/health".to_owned()
}

pub(super) fn default_live_path() -> String {
    "/live".to_owned()
}

pub(super) const fn default_warn_on_pooler() -> bool {
    true
}

pub(super) const fn default_upgrade_enabled() -> bool {
    true
}

pub(super) const fn default_upgrade_ready_timeout() -> u64 {
    30
}

impl Default for UpgradeConfig {
    fn default() -> Self {
        Self {
            enabled: default_upgrade_enabled(),
            ready_timeout_secs: default_upgrade_ready_timeout(),
        }
    }
}

pub(super) fn default_ready_path() -> String {
    "/ready".to_owned()
}

pub(super) fn default_startup_path() -> String {
    "/startup".to_owned()
}

/// Seconds of drain window above the request timeout (issue #3058).
///
/// A request that starts just before shutdown can run for the full request
/// timeout. The drain window must be longer, or the watchdog stops it.
pub const DRAIN_MARGIN_SECS: u64 = 5;

impl ServerConfig {
    /// A warning when `shutdown_timeout_secs` is shorter than the global
    /// request timeout plus [`DRAIN_MARGIN_SECS`]. `None` when the drain
    /// window is safe or no global request timeout is set. A per-route
    /// `timeout_ms` is not checked.
    #[must_use]
    pub fn drain_window_warning(&self) -> Option<String> {
        let timeout_ms = self.timeouts.request_timeout_ms.filter(|ms| *ms > 0)?;
        let safe_secs = timeout_ms.div_ceil(1_000).saturating_add(DRAIN_MARGIN_SECS);
        (self.shutdown_timeout_secs < safe_secs).then(|| {
            format!(
                "server.shutdown_timeout_secs ({}) is too short for \
                 server.timeouts.request_timeout_ms ({timeout_ms}): a request that starts \
                 just before shutdown can be stopped. Set shutdown_timeout_secs to {safe_secs} \
                 or more.",
                self.shutdown_timeout_secs
            )
        })
    }
}

// ── Default trait impls ────────────────────────────────────────────

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            port: default_port(),
            host: default_host(),
            strict_config: false,
            strict_config_enforce_all: false,
            shutdown_timeout_secs: default_shutdown_timeout(),
            prestop_grace_secs: default_prestop_grace(),
            upgrade: UpgradeConfig::default(),
            timeouts: RequestTimeoutsConfig::default(),
            http: HttpServerConfig::default(),
            unix_socket: None,
            max_concurrent_requests: None,
            capacity_contract: None,
            tls: None,
            http3: Http3Config::default(),
            admission: AdmissionConfig::default(),
        }
    }
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self {
            url: None,
            primary_url: None,
            replica_url: None,
            pool_size: default_pool_size(),
            primary_pool_size: None,
            replica_pool_size: None,
            replica_fallback: ReplicaFallback::default(),
            read_your_writes: ReadYourWrites::default(),
            pin_after_write_secs: default_pin_after_write_secs(),
            replica_max_lag_ms: None,
            warn_on_pooler: true,
            connect_timeout_secs: default_connect_timeout(),
            startup_wait_secs: 0,
            auto_migrate: None,
            auto_migrate_in_production: false,
            statement_timeout: None,
            idle_in_transaction_timeout: None,
            migration_lock_timeout: default_migration_lock_timeout(),
            migration_lock_retries: default_migration_lock_retries(),
            slow_query_threshold: default_slow_query_threshold(),
            shards: Vec::new(),
            directory_shard_router: false,
            max_connections_warn_threshold: default_max_connections_warn_threshold(),
            mmap_size: 0,
            cache_size_kib: 0,
            fleet: None,
            roles: std::collections::BTreeMap::new(),
        }
    }
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            level: default_log_level(),
            format: LogFormat::default(),
            filter_parameters: Vec::new(),
            unfilter_parameters: Vec::new(),
            access_log: default_access_log(),
            access_log_exclude: default_access_log_exclude(),
            buffered: default_log_buffered(),
            capture: crate::log::capture::LogCaptureConfig::default(),
        }
    }
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            service_name: default_telemetry_service_name(),
            service_namespace: None,
            service_version: default_telemetry_service_version(),
            environment: default_telemetry_environment(),
            otlp_endpoint: None,
            protocol: TelemetryProtocol::default(),
            strict: false,
            sample_ratio: default_telemetry_sample_ratio(),
        }
    }
}

impl Default for HealthConfig {
    fn default() -> Self {
        Self {
            enabled: default_health_enabled(),
            path: default_health_path(),
            live_path: default_live_path(),
            ready_path: default_ready_path(),
            startup_path: default_startup_path(),
            detailed: false,
            cache_ttl_ms: default_health_cache_ttl_ms(),
            ping_timeout_ms: default_health_ping_timeout_ms(),
            db_readiness: default_health_db_readiness(),
            redis_readiness: false,
        }
    }
}

// ── ConfigLoader: replaceable boot-time config loading ─────────────────────
