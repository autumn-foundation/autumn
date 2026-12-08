//! The `ConfigLoader` seam and duration parsing.

use std::collections::BTreeSet;

use super::AutumnConfig;
use super::env::{OsEnv, resolve_profile};
use super::error::ConfigError;

/// Pluggable boot-time configuration loader.
///
/// Replace the default TOML + env loader with a custom strategy (e.g. AWS
/// Secrets Manager, Consul, a JSON file, an HTTP fetch) by implementing this
/// trait and installing it on the [`AppBuilder`](crate::app::AppBuilder) via
/// [`with_config_loader`](crate::app::AppBuilder::with_config_loader).
///
/// The trait's return type uses `impl Future + Send` so implementations can
/// freely use `async fn` in their bodies while the framework can still spawn
/// the load on any executor.
///
/// # Example
///
/// ```rust,no_run
/// use autumn_web::config::{AutumnConfig, ConfigError, ConfigLoader};
///
/// pub struct JsonFileConfigLoader { path: std::path::PathBuf }
///
/// impl ConfigLoader for JsonFileConfigLoader {
///     async fn load(&self) -> Result<AutumnConfig, ConfigError> {
///         let bytes = std::fs::read(&self.path).map_err(ConfigError::Io)?;
///         serde_json::from_slice(&bytes)
///             .map_err(|e| ConfigError::Validation(e.to_string()))
///     }
/// }
/// ```
pub trait ConfigLoader: Send + Sync + 'static {
    /// Load and return a fully-resolved [`AutumnConfig`].
    ///
    /// Implementations are responsible for any layering, profile resolution,
    /// and validation they care to apply. The default implementation
    /// ([`TomlEnvConfigLoader`]) preserves Autumn's five-layer load
    /// (framework defaults → profile defaults → `autumn.toml` →
    /// `autumn-{profile}.toml` → `AUTUMN_*` env vars).
    fn load(&self) -> impl std::future::Future<Output = Result<AutumnConfig, ConfigError>> + Send;
}

/// Default [`ConfigLoader`] — Autumn's five-layer TOML + env load strategy.
///
/// Delegates to [`AutumnConfig::load_with_env`] using [`OsEnv`] for environment
/// variable reads. This is the loader used when no override is installed via
/// [`with_config_loader`](crate::app::AppBuilder::with_config_loader).
#[derive(Debug, Default, Clone)]
pub struct TomlEnvConfigLoader {
    /// Top-level config roots declared by plugins via
    /// [`AppBuilder::config_section`](crate::app::AppBuilder::config_section).
    /// Each is treated as known-and-opaque under `server.strict_config`. Empty
    /// by default, so a bare `TomlEnvConfigLoader::new()` behaves exactly as
    /// before the plugin config-section seam.
    allowed_plugin_roots: BTreeSet<String>,
}

impl TomlEnvConfigLoader {
    /// Construct a new default loader with no declared plugin config roots.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            allowed_plugin_roots: BTreeSet::new(),
        }
    }

    /// Declare the plugin-owned top-level config roots this loader should treat
    /// as known-and-opaque under `server.strict_config`.
    ///
    /// Wired by [`AppBuilder::run`](crate::app::AppBuilder::run) from the roots
    /// registered through
    /// [`config_section`](crate::app::AppBuilder::config_section), so a
    /// plugin-enabled app boots under strict config while genuinely-unknown
    /// roots still hard-fail. See
    /// [`load_with_env_and_plugin_roots`](AutumnConfig::load_with_env_and_plugin_roots).
    #[must_use]
    pub fn with_plugin_config_roots(mut self, roots: BTreeSet<String>) -> Self {
        self.allowed_plugin_roots = roots;
        self
    }
}

impl ConfigLoader for TomlEnvConfigLoader {
    async fn load(&self) -> Result<AutumnConfig, ConfigError> {
        // Layer `.env` under the real environment through an overlay `Env`: mutating the process
        // environment is unsound on a multi-threaded runtime, and a real env var must win. A
        // malformed `.env` fails the load.
        let base = OsEnv;
        let profile = resolve_profile(&base);
        // Read `.env` from the directory `autumn.toml` is found in (AUTUMN_MANIFEST_DIR, else the
        // CWD), so a binary launched elsewhere still finds the `.env` next to its config.
        let dir = crate::dotenv::dotenv_base_dir(&base);
        let vars = crate::dotenv::resolve_dotenv_vars(&dir, &profile, &base)
            .map_err(|e| ConfigError::Dotenv(e.to_string()))?;
        let env = crate::dotenv::DotenvEnv::new(&base, vars);
        AutumnConfig::load_with_env_and_plugin_roots(&env, &self.allowed_plugin_roots)
    }
}

pub(super) const fn default_slow_query_threshold() -> std::time::Duration {
    std::time::Duration::from_millis(500)
}

/// Parses a duration string like "500ms", "5s", "2m", "1h", "30d",
/// or a plain integer representing milliseconds.
///
/// # Errors
/// Returns a `String` describing the parse failure when the input is empty,
/// has an unrecognised suffix, or contains a non-numeric value.
pub fn parse_duration_str(s: &str) -> Result<std::time::Duration, String> {
    if s.is_empty() {
        return Err("duration string is empty".to_owned());
    }

    // A bare integer is milliseconds.
    if let Ok(ms) = s.parse::<u64>() {
        return Ok(std::time::Duration::from_millis(ms));
    }

    if let Some(val_str) = s.strip_suffix("ms") {
        let val = val_str
            .parse::<u64>()
            .map_err(|e| format!("invalid duration integer: {e}"))?;
        return Ok(std::time::Duration::from_millis(val));
    }

    if let Some(val_str) = s.strip_suffix('s') {
        let val = val_str
            .parse::<u64>()
            .map_err(|e| format!("invalid duration integer: {e}"))?;
        return Ok(std::time::Duration::from_secs(val));
    }

    if let Some(val_str) = s.strip_suffix('m') {
        let val = val_str
            .parse::<u64>()
            .map_err(|e| format!("invalid duration integer: {e}"))?;
        let secs = val.checked_mul(60).ok_or_else(|| {
            format!("duration overflow: '{s}' exceeds maximum representable value")
        })?;
        return Ok(std::time::Duration::from_secs(secs));
    }

    if let Some(val_str) = s.strip_suffix('h') {
        let val = val_str
            .parse::<u64>()
            .map_err(|e| format!("invalid duration integer: {e}"))?;
        let secs = val.checked_mul(3600).ok_or_else(|| {
            format!("duration overflow: '{s}' exceeds maximum representable value")
        })?;
        return Ok(std::time::Duration::from_secs(secs));
    }

    if let Some(val_str) = s.strip_suffix('d') {
        let val = val_str
            .parse::<u64>()
            .map_err(|e| format!("invalid duration integer: {e}"))?;
        let secs = val.checked_mul(86_400).ok_or_else(|| {
            format!("duration overflow: '{s}' exceeds maximum representable value")
        })?;
        return Ok(std::time::Duration::from_secs(secs));
    }

    Err(format!("invalid duration format: '{s}'"))
}

/// Deserialises a TOML/JSON value into a [`std::time::Duration`].
///
/// Accepts either a string (`"500ms"`, `"5s"`, `"2m"`, `"1h"`) or a bare
/// integer (interpreted as milliseconds).
///
/// # Errors
/// Returns a deserialisation error if the value is not a valid duration.
pub fn deserialize_duration<'de, D>(deserializer: D) -> Result<std::time::Duration, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::Deserialize;

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum DurationOrStr {
        String(String),
        Integer(u64),
    }

    match DurationOrStr::deserialize(deserializer)? {
        DurationOrStr::String(s) => parse_duration_str(&s).map_err(serde::de::Error::custom),
        DurationOrStr::Integer(i) => Ok(std::time::Duration::from_millis(i)),
    }
}

/// Deserialises an optional TOML/JSON value into <code>Option&lt;[std::time::Duration]&gt;</code>.
///
/// Accepts either a string (`"500ms"`, `"5s"`, `"2m"`, `"1h"`), a bare
/// integer (milliseconds), or `null`/absent to mean no timeout.
///
/// # Errors
/// Returns a deserialisation error if the value is present but invalid.
pub fn deserialize_option_duration<'de, D>(
    deserializer: D,
) -> Result<Option<std::time::Duration>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Wrapper(#[serde(deserialize_with = "deserialize_duration")] std::time::Duration);

    Option::<Wrapper>::deserialize(deserializer).map(|opt| opt.map(|w| w.0))
}
