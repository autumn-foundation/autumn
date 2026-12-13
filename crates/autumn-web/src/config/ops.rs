//! The cost, observability, SEO, reporting, failure-capture, dev and HTTP sections.

use serde::Deserialize;

use super::AutumnConfig;
use super::FeatureBuild;
use super::error::ConfigError;
#[cfg(feature = "http-client")]
use super::http_client::HttpClientConfig;

/// Cost accounting settings (`[cost]` section in `autumn.toml`, issue #1720).
///
/// `enabled` turns on per-request metering. `defer_threshold` turns on
/// deferral: deferrable jobs and tasks wait while the
/// [`CostSignal`](crate::cost::CostSignal) is above it. The two settings are
/// independent.
///
/// ```toml
/// [cost]
/// enabled = true
/// defer_threshold = 400.0   # g/kWh, or your price unit
/// defer_recheck_secs = 30
/// max_tenants = 1000
/// signal_refresh_secs = 5
/// ```
#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct CostConfig {
    /// Meter CPU time, allocated bytes and DB queries for each request.
    /// Default: `false`.
    #[serde(default)]
    pub enabled: bool,
    /// Deferrable work waits while the cost signal is above this value.
    /// Default: unset, so work never waits.
    #[serde(default)]
    pub defer_threshold: Option<f64>,
    /// Seconds between two checks of the signal while work waits.
    /// Default: `30`.
    #[serde(default = "default_cost_defer_recheck_secs")]
    pub defer_recheck_secs: u64,
    /// Most tenant keys that the accountant keeps. More tenants go into the
    /// `_other` key. Default: `1000`.
    #[serde(default = "default_cost_max_tenants")]
    pub max_tenants: usize,
    /// Seconds between two reads of the `autumn_cost_signal` runtime-config
    /// key. Default: `5`.
    #[serde(default = "default_cost_signal_refresh_secs")]
    pub signal_refresh_secs: u64,
}

impl CostConfig {
    /// Check the values.
    ///
    /// # Errors
    ///
    /// Returns a message that names the bad key.
    pub fn validate(&self) -> Result<(), String> {
        if self.defer_recheck_secs == 0 {
            return Err("cost.defer_recheck_secs must be at least 1".to_owned());
        }
        if self.signal_refresh_secs == 0 {
            return Err("cost.signal_refresh_secs must be at least 1".to_owned());
        }
        if let Some(threshold) = self.defer_threshold
            && !(threshold.is_finite() && threshold >= 0.0)
        {
            return Err(format!(
                "cost.defer_threshold must be a finite number >= 0, got {threshold}"
            ));
        }
        Ok(())
    }
}

impl Default for CostConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            defer_threshold: None,
            defer_recheck_secs: default_cost_defer_recheck_secs(),
            max_tenants: default_cost_max_tenants(),
            signal_refresh_secs: default_cost_signal_refresh_secs(),
        }
    }
}

pub(super) const fn default_cost_defer_recheck_secs() -> u64 {
    30
}

pub(super) const fn default_cost_max_tenants() -> usize {
    1000
}

pub(super) const fn default_cost_signal_refresh_secs() -> u64 {
    5
}

/// Observability configuration (`[observability]` section in `autumn.toml`).
///
/// Controls opt-in telemetry that supplements the default access log.
///
/// # Server-Timing header
///
/// When `server_timing = true`, Autumn emits a W3C-conformant
/// [`Server-Timing`](https://www.w3.org/TR/server-timing/) header on every
/// non-streaming response with at minimum a `total` metric (whole-request
/// wall time, matching the access-log `duration_ms`) and a `db` metric
/// summarising cumulative query time plus a query count (`db;dur=…;desc="N queries"`)
/// when at least one query ran during the request.
///
/// The default is **off in production** and **on in the `dev` profile**;
/// leave the field unset for that behavior, or pin it to `true` / `false`
/// explicitly. Requires opt-in in prod because timings can leak
/// infrastructure detail to anonymous clients.
///
/// # Example
///
/// ```toml
/// # Force on in a staging profile where dev-team browsers inspect timings.
/// [observability]
/// server_timing = true
/// ```
///
/// ```toml
/// # Force off during a dev-profile perf comparison against production.
/// [observability]
/// server_timing = false
/// ```
#[derive(Debug, Clone, Default, Deserialize, serde::Serialize)]
pub struct ObservabilityConfig {
    /// Emit the `Server-Timing` response header on served requests.
    ///
    /// `None` (unset) means the effective value follows the profile default:
    /// on in `dev`/`development`, off everywhere else. `Some(true)` or
    /// `Some(false)` pin the choice explicitly.
    #[serde(default)]
    pub server_timing: Option<bool>,
}

/// Resolve the effective value of `[observability] server_timing` for a
/// given [`AutumnConfig`].
///
/// The rules are:
/// - Explicit `Some(true)` / `Some(false)` in config or env → returned as-is.
/// - `None` (unset) → `true` iff the active profile is `"dev"` or
///   `"development"`, otherwise `false`. This keeps production off by
///   default so timings never leak to anonymous clients without opt-in.
pub fn server_timing_enabled(cfg: &AutumnConfig) -> bool {
    if let Some(explicit) = cfg.observability.server_timing {
        return explicit;
    }
    matches!(cfg.profile.as_deref(), Some("dev" | "development"))
}

/// SEO configuration (`[seo]` section in `autumn.toml`).
///
/// # Example
///
/// ```toml
/// [seo]
/// base_url = "https://example.com"
///
/// [seo.robots]
/// additional_rules = ["Disallow: /admin"]
/// ```
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SeoConfig {
    /// Base URL used for canonical URL computation and sitemap auto-injection.
    ///
    /// E.g. `"https://example.com"`. When set, the `Sitemap:` directive is
    /// automatically injected into `robots.txt`.
    pub base_url: Option<String>,

    /// Robots.txt overrides.
    #[serde(default)]
    pub robots: RobotsConfig,
}

/// Per-profile `robots.txt` overrides (`[seo.robots]` in `autumn.toml`).
///
/// The framework default behavior (dev/test → disallow all; prod → allow all)
/// can be overridden here.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RobotsConfig {
    /// Override the profile-driven allow/disallow default.
    ///
    /// `None` means: use the profile default (dev → disallow, prod → allow).
    /// `Some(true)` forces `Allow: /`; `Some(false)` forces `Disallow: /`.
    pub allow_all: Option<bool>,

    /// Additional directives appended after the main `User-agent` block.
    ///
    /// Example: `["Disallow: /admin", "Crawl-delay: 5"]`
    #[serde(default)]
    pub additional_rules: Vec<String>,

    /// Explicit `Sitemap:` URL.
    ///
    /// When `None`, the URL is auto-computed from `[seo] base_url` if set.
    pub sitemap_url: Option<String>,
}

/// Error-reporting settings (`[reporting]` section in `autumn.toml`).
///
/// # Example `autumn.toml`
///
/// ```toml
/// [reporting]
/// enabled = true      # deliver events to reporters (default: true)
/// sample_rate = 0.25  # report ~25% of events (default: 1.0 = all)
/// ```
///
/// Note: `enabled = false` only suppresses *delivery* to reporters. Handler
/// panics are still caught and converted to a clean 500 response regardless of
/// this setting.
#[cfg(feature = "error-reporting")]
#[derive(Debug, Clone, Deserialize)]
pub struct ReportingConfig {
    /// Whether error events are delivered to registered reporters.
    ///
    /// Defaults to `true`. When `false`, panics are still caught and turned
    /// into clean 500 responses, but no [`ErrorEvent`](crate::reporting::ErrorEvent)
    /// is dispatched.
    #[serde(default = "default_reporting_enabled")]
    pub enabled: bool,
    /// Fraction of events to deliver, in `[0.0, 1.0]`.
    ///
    /// `1.0` (the default) reports every event; `0.0` reports none. Values
    /// outside the range are clamped at the extremes.
    #[serde(default = "default_reporting_sample_rate")]
    pub sample_rate: f64,
}

#[cfg(feature = "error-reporting")]
impl Default for ReportingConfig {
    fn default() -> Self {
        Self {
            enabled: default_reporting_enabled(),
            sample_rate: default_reporting_sample_rate(),
        }
    }
}

#[cfg(feature = "error-reporting")]
pub(super) const fn default_reporting_enabled() -> bool {
    true
}

#[cfg(feature = "error-reporting")]
pub(super) const fn default_reporting_sample_rate() -> f64 {
    1.0
}

/// Deterministic replay capsule settings (`[failure_capture]` section in
/// `autumn.toml`, issue #1598).
///
/// # Example `autumn.toml`
///
/// ```toml
/// [failure_capture]
/// enabled = true                  # record capsules for failing requests (default: false)
/// dir = "tmp/autumn-capsules"     # where capsules are written (project-relative)
/// max_body_bytes = 65536          # largest request body copied into a capsule
/// max_capsule_bytes = 1048576     # effect budget before a capsule is marked truncated
/// max_capsules = 50               # retained capsules; oldest are pruned
/// ```
///
/// **A capsule holds real production request data and real database rows.**
/// Sensitive headers, query parameters and structured body fields are masked
/// through `[log] filter_parameters`, but unstructured bodies, URL paths and
/// result rows are not. Read `docs/guide/failure-capsules.md` before enabling
/// this outside development.
///
/// The section parses in every build. `enabled = true` needs the `reporting`
/// feature: without it, boot fails.
#[derive(Debug, Clone, Deserialize)]
pub struct FailureCaptureConfig {
    /// Whether failing requests are recorded as capsules.
    ///
    /// Defaults to `false` — capture costs a teed request body and a
    /// teed database stream on every request, and the artifacts contain
    /// production data.
    #[serde(default = "default_failure_capture_enabled")]
    pub enabled: bool,

    /// Directory capsules are written to, project-relative by default
    /// (mirroring `tmp/autumn-maintenance.json`).
    #[serde(default = "default_failure_capture_dir")]
    pub dir: String,

    /// Largest request body copied into a capsule, in bytes.
    ///
    /// A body larger than this is never consumed at all — the handler still
    /// receives it intact and the capsule records it as skipped.
    #[serde(default = "default_failure_capture_max_body_bytes")]
    pub max_body_bytes: usize,

    /// Budget for recorded effects before a capsule is marked truncated.
    ///
    /// Recording stops at the ceiling; the capsule is still written (so the
    /// failure is not lost) but replay refuses it.
    #[serde(default = "default_failure_capture_max_capsule_bytes")]
    pub max_capsule_bytes: usize,

    /// How many capsules to retain in `dir`; the oldest beyond this are
    /// pruned after each write so an error storm cannot fill a disk.
    #[serde(default = "default_failure_capture_max_capsules")]
    pub max_capsules: usize,
}

impl Default for FailureCaptureConfig {
    fn default() -> Self {
        Self {
            enabled: default_failure_capture_enabled(),
            dir: default_failure_capture_dir(),
            max_body_bytes: default_failure_capture_max_body_bytes(),
            max_capsule_bytes: default_failure_capture_max_capsule_bytes(),
            max_capsules: default_failure_capture_max_capsules(),
        }
    }
}

impl FailureCaptureConfig {
    /// Refuse `enabled = true` in a build without the `reporting` feature.
    ///
    /// That build cannot write a capsule. An operator who turns capture on
    /// expects one after a failure, so boot fails. Only boot calls this.
    /// `validate` does not, because the CLI reads the config of an app that
    /// it does not run.
    pub(crate) fn check_build(&self) -> Result<(), ConfigError> {
        Self::check_feature(
            self.enabled,
            FeatureBuild::present_if(cfg!(feature = "reporting")),
        )
    }

    /// [`check_build`](Self::check_build) for a build with or without the
    /// feature.
    pub(crate) fn check_feature(enabled: bool, build: FeatureBuild) -> Result<(), ConfigError> {
        if enabled && build == FeatureBuild::Absent {
            return Err(ConfigError::Validation(
                "failure_capture.enabled is true, but this build does not have the \
                 `reporting` feature. Turn on the feature, or set \
                 failure_capture.enabled = false"
                    .to_owned(),
            ));
        }
        Ok(())
    }
}

pub(super) const fn default_failure_capture_enabled() -> bool {
    false
}

pub(super) fn default_failure_capture_dir() -> String {
    "tmp/autumn-capsules".to_owned()
}

pub(super) const fn default_failure_capture_max_body_bytes() -> usize {
    65_536
}

pub(super) const fn default_failure_capture_max_capsule_bytes() -> usize {
    1_048_576
}

pub(super) const fn default_failure_capture_max_capsules() -> usize {
    50
}

/// Developer-experience settings (`[dev]` section in `autumn.toml`).
///
/// All fields are ignored outside the `dev` profile.
///
/// # Example `autumn.toml`
///
/// ```toml
/// [dev]
/// inspector_path = "/_autumn/inspect"
/// inspector_capacity = 200
/// inspector_n_plus_one_threshold = 3
/// devtools = true
/// ```
#[derive(Debug, Clone, Deserialize)]
pub struct DevConfig {
    /// Mount path for the request inspector UI.
    ///
    /// Default: `"/_autumn/inspect"`. Only active in the `dev` profile;
    /// ignored everywhere else.
    #[serde(default = "default_inspector_path")]
    pub inspector_path: String,

    /// Maximum number of requests retained in the in-memory ring buffer.
    ///
    /// Default: `100`. Set to `0` to disable recording without removing
    /// the middleware.
    #[serde(default = "default_inspector_capacity")]
    pub inspector_capacity: usize,

    /// Minimum number of structurally identical SQL statements in a single
    /// request before an N+1 warning is emitted.
    ///
    /// Default: `5`. Set to `0` to disable N+1 detection.
    #[serde(default = "default_inspector_n_plus_one_threshold")]
    pub inspector_n_plus_one_threshold: usize,

    /// Serve the Autumn devtools protocol at `/_autumn/devtools`, which the
    /// Chrome devtools extension reads.
    ///
    /// Default: `false`. Takes effect only in the `dev` profile of a debug
    /// build; a release build never mounts it. See `docs/guide/devtools.md`.
    #[serde(default)]
    pub devtools: bool,

    /// Whether SQL bind values leave the server in devtools records.
    ///
    /// Default: `"hide"`. A bind value has no key name the parameter filter
    /// could match, so a password in an `INSERT` would reach the panel. Set
    /// `"show"` to see them.
    #[serde(default)]
    pub devtools_sql_params: crate::devtools::SqlParams,

    /// Host names, besides the local defaults (`localhost`, `127.0.0.1`,
    /// `[::1]`, `*.localhost`, `*.test`), that may read the devtools protocol.
    ///
    /// Default: empty.
    #[serde(default)]
    pub devtools_allowed_hosts: Vec<String>,

    /// Chrome extension ids allowed to read the devtools protocol.
    ///
    /// Default: empty, which allows any extension the developer installed
    /// with access to the page's origin. List ids to pin the extension.
    #[serde(default)]
    pub devtools_extension_ids: Vec<String>,
}

impl Default for DevConfig {
    fn default() -> Self {
        Self {
            inspector_path: default_inspector_path(),
            inspector_capacity: default_inspector_capacity(),
            inspector_n_plus_one_threshold: default_inspector_n_plus_one_threshold(),
            devtools: false,
            devtools_sql_params: crate::devtools::SqlParams::default(),
            devtools_allowed_hosts: Vec::new(),
            devtools_extension_ids: Vec::new(),
        }
    }
}

pub(super) fn default_inspector_path() -> String {
    "/_autumn/inspect".to_owned()
}

pub(super) const fn default_inspector_capacity() -> usize {
    100
}

pub(super) const fn default_inspector_n_plus_one_threshold() -> usize {
    crate::inspector::DEFAULT_N_PLUS_ONE_THRESHOLD
}

/// Top-level `[http]` configuration section.
#[cfg(feature = "http-client")]
#[derive(Debug, Clone, Default, Deserialize)]
pub struct HttpConfig {
    /// Outbound HTTP client settings (`[http.client]`).
    #[serde(default)]
    pub client: HttpClientConfig,
}
