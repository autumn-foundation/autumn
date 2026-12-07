//! The environment seam, profile resolution and TOML layer merging.

use std::path::{Path, PathBuf};

use super::defaults::{default_prestop_grace, default_shutdown_timeout};
use super::error::ConfigError;
use super::{MACRO_IS_DEBUG, MACRO_MANIFEST_DIR};

/// Trait for environment variable reading to allow testing overrides.
///
/// This abstracts the OS environment (`std::env::var`) so that
/// configuration loading logic can be unit-tested deterministically
/// by supplying a mock environment.
pub trait Env {
    /// Read an environment variable.
    ///
    /// # Examples
    ///
    /// ```
    /// use autumn_web::config::{Env, OsEnv};
    /// let env = OsEnv;
    /// let val = env.var("NON_EXISTENT_VAR");
    /// assert!(val.is_err());
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`std::env::VarError`] if the variable is not present or is not valid Unicode.
    fn var(&self, key: &str) -> Result<String, std::env::VarError>;
}

/// Production implementation of `Env` that reads from the OS environment.
#[derive(Clone, Default)]
pub struct OsEnv;

impl Env for OsEnv {
    fn var(&self, key: &str) -> Result<String, std::env::VarError> {
        if key == "AUTUMN_MANIFEST_DIR" {
            // Process env takes priority over the compile-time baked-in path so
            // installed apps (e.g. Tauri sidecars) can redirect config loading to
            // their bundled resource dir by setting AUTUMN_MANIFEST_DIR at launch.
            if let Ok(override_val) = std::env::var(key) {
                return Ok(override_val);
            }
            if let Some(dir) = MACRO_MANIFEST_DIR.get() {
                return Ok(dir.clone());
            }
        } else if key == "AUTUMN_IS_DEBUG"
            && let Some(is_debug) = MACRO_IS_DEBUG.get()
        {
            return Ok(if *is_debug {
                "1".to_string()
            } else {
                "0".to_string()
            });
        }
        std::env::var(key)
    }
}

/// Mock implementation of `Env` for testing.
#[derive(Clone, Default)]
pub struct MockEnv {
    vars: std::collections::HashMap<String, String>,
}

impl MockEnv {
    /// Create a new, empty `MockEnv`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            vars: std::collections::HashMap::new(),
        }
    }

    /// Set an environment variable in the mock.
    #[must_use]
    pub fn with(mut self, key: &str, value: &str) -> Self {
        self.vars.insert(key.to_owned(), value.to_owned());
        self
    }

    /// Remove an environment variable from the mock.
    #[must_use]
    pub fn without(mut self, key: &str) -> Self {
        self.vars.remove(key);
        self
    }
}

impl Env for MockEnv {
    fn var(&self, key: &str) -> Result<String, std::env::VarError> {
        self.vars
            .get(key)
            .cloned()
            .ok_or(std::env::VarError::NotPresent)
    }
}

/// Locate a config file by checking the app's crate directory first, then CWD.
pub(super) fn find_config_file_named(filename: &str, env: &dyn Env) -> PathBuf {
    if let Ok(manifest_dir) = env.var("AUTUMN_MANIFEST_DIR") {
        let candidate = PathBuf::from(manifest_dir).join(filename);
        if candidate.exists() {
            return candidate;
        }
    }
    PathBuf::from(filename)
}

/// Load a TOML file as a raw `toml::Value` table.
/// Returns `Ok(None)` if the file doesn't exist.
pub(super) fn load_raw_toml(path: &Path) -> Result<Option<toml::Value>, ConfigError> {
    match std::fs::read_to_string(path) {
        Ok(contents) => {
            let table = toml::from_str::<toml::Table>(&contents)?;
            Ok(Some(toml::Value::Table(table)))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(ConfigError::Io(e)),
    }
}

/// Resolve the active profile using the precedence chain.
///
/// 1. `AUTUMN_ENV` env var (highest priority)
/// 2. `AUTUMN_PROFILE` env var (legacy alias)
/// 3. `--profile <name>` CLI flag
/// 4. Auto-detect from build mode (`AUTUMN_IS_DEBUG` set by `#[autumn_web::main]`)
/// 5. Fallback to `dev`
pub fn resolve_profile(env: &dyn Env) -> String {
    let selected_profile_input = resolve_profile_input(env);
    normalize_profile_name(&selected_profile_input).unwrap_or_else(|| "dev".to_owned())
}

/// Resolve the raw profile selector value (before normalization).
///
/// The env-var keys consulted here (`AUTUMN_ENV`, `AUTUMN_PROFILE`,
/// `AUTUMN_IS_DEBUG`) are the profile *selectors*; they are deliberately
/// excluded from the `.env` overlay (see [`crate::dotenv`]'s
/// `PROFILE_SELECTOR_KEYS`) so a `.env` file cannot switch the active profile.
/// Keep the two lists in sync.
pub(super) fn resolve_profile_input(env: &dyn Env) -> String {
    if let Ok(profile) = env.var("AUTUMN_ENV") {
        let trimmed = profile.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }

    if let Ok(profile) = env.var("AUTUMN_PROFILE") {
        let trimmed = profile.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }

    let args: Vec<String> = std::env::args().collect();
    for (i, arg) in args.iter().enumerate() {
        if arg == "--profile"
            && let Some(profile) = args.get(i + 1)
        {
            let trimmed = profile.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
        if let Some(profile) = arg.strip_prefix("--profile=") {
            let trimmed = profile.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }

    if env.var("AUTUMN_IS_DEBUG").ok().as_deref() == Some("0") {
        return "prod".to_owned();
    }
    "dev".to_owned()
}

/// Normalize profile aliases and trim whitespace.
///
/// Supported aliases:
/// - `production` -> `prod`
/// - `development` -> `dev`
/// - `prod`/`PROD` -> `prod`
/// - `dev`/`DEV` -> `dev`
///
/// `pub` so the deploy CLI (`autumn-cli`) can mirror the runtime's profile
/// normalization exactly when picking which local `autumn-<profile>.toml` to
/// upload — a single source of truth prevents deploy/runtime drift (#1952).
#[must_use]
pub fn normalize_profile_name(profile: &str) -> Option<String> {
    let trimmed = profile.trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.eq_ignore_ascii_case("production") {
        return Some("prod".to_owned());
    }
    if trimmed.eq_ignore_ascii_case("development") {
        return Some("dev".to_owned());
    }
    if trimmed.eq_ignore_ascii_case("prod") {
        return Some("prod".to_owned());
    }
    if trimmed.eq_ignore_ascii_case("dev") {
        return Some("dev".to_owned());
    }

    // Preserve user-specified case for custom profile names.
    Some(trimmed.to_owned())
}

/// The single source of truth for "is this profile dev-like?", used by every
/// dev-only surface (the request inspector, the HTML dev error overlay, …).
///
/// Fails closed: an unset profile (`None`) is NOT dev. A [`ConfigLoader`]
/// other than the default [`TomlEnvConfigLoader`] is free to build an
/// [`AutumnConfig`] however it wants (see `docs/guide/custom-subsystems.md`),
/// and nothing requires it to populate `profile` — `resolve_profile` (which
/// always resolves to a concrete profile, defaulting to `"dev"`) only runs
/// inside `TomlEnvConfigLoader`. A dev-only surface must never treat that
/// absence as an invitation to guess `cfg!(debug_assertions)` instead: a
/// production deployment running a debug build (forgetting `--release`, or a
/// misconfigured Docker multi-stage build, is an easy operational mistake)
/// would otherwise get the dev error overlay — internal error messages,
/// headers, cookies, and SQL query text — on every 5xx, even though the app
/// author never opted into `profile = "dev"`.
///
/// [`ConfigLoader`]: crate::config::ConfigLoader
#[must_use]
pub fn profile_is_dev(profile: Option<&str>) -> bool {
    matches!(profile, Some("dev" | "development"))
}

/// Profile names to check for inline/file overrides.
///
/// For canonical profiles, include legacy aliases for compatibility so
/// `production` and `development` profile sources are still loaded.
pub(super) fn profile_lookup_names(profile: &str) -> Vec<&str> {
    match profile {
        "prod" => vec!["production", "prod"],
        "dev" => vec!["development", "dev"],
        other => vec![other],
    }
}

/// Ordered file lookup names for profile override file compatibility.
///
/// Only one profile override file is loaded: the first existing file in this
/// ordered list. The order prefers the explicitly-selected spelling.
///
/// `pub` so the deploy CLI (`autumn-cli`) can mirror the runtime's
/// override-file lookup exactly when picking which local `autumn-<profile>.toml`
/// to upload — a single source of truth prevents deploy/runtime drift (#1952).
#[must_use]
pub fn profile_override_file_lookup_names(
    profile: &str,
    selected_profile_input: &str,
) -> Vec<String> {
    match profile {
        "prod" if selected_profile_input.eq_ignore_ascii_case("production") => {
            vec!["production".to_owned(), "prod".to_owned()]
        }
        "prod" => vec!["prod".to_owned(), "production".to_owned()],
        "dev" if selected_profile_input.eq_ignore_ascii_case("development") => {
            vec!["development".to_owned(), "dev".to_owned()]
        }
        "dev" => vec!["dev".to_owned(), "development".to_owned()],
        other => vec![other.to_owned()],
    }
}

/// Extract `[profile.<name>]` table from a parsed `autumn.toml`.
pub(super) fn profile_section_from_base_toml(
    base: &toml::Value,
    profile: &str,
) -> Option<toml::Value> {
    base.get("profile")
        .and_then(toml::Value::as_table)
        .and_then(|profiles| profiles.get(profile))
        .and_then(toml::Value::as_table)
        .map(|table| toml::Value::Table(table.clone()))
}

/// `(prestop_grace_secs, shutdown_timeout_secs)` the runtime uses for `profile`
/// when no config file or environment variable overrides them.
///
/// Read from the same table the loader uses. A profile without smart defaults
/// gets the struct defaults.
#[must_use]
pub fn profile_shutdown_defaults(profile: &str) -> (u64, u64) {
    let name = normalize_profile_name(profile).unwrap_or_else(|| profile.trim().to_owned());
    let defaults = profile_defaults_as_toml(&name);
    let read = |key: &str, fallback: u64| {
        defaults
            .get("server")
            .and_then(|server| server.get(key))
            .and_then(toml::Value::as_integer)
            .and_then(|value| u64::try_from(value).ok())
            .unwrap_or(fallback)
    };
    (
        read("prestop_grace_secs", default_prestop_grace()),
        read("shutdown_timeout_secs", default_shutdown_timeout()),
    )
}

/// Profile-specific smart defaults as a TOML table.
///
/// Only `dev` and `prod` have smart defaults. Custom profiles
/// (staging, test, etc.) get no smart defaults — they rely on
/// their profile TOML file and env overrides.
pub(super) fn profile_defaults_as_toml(profile: &str) -> toml::Value {
    match profile {
        "dev" => toml::from_str::<toml::Value>(
            r#"
[log]
level = "debug"
format = "Pretty"

[telemetry]
environment = "development"

[server]
host = "127.0.0.1"
shutdown_timeout_secs = 1
# Zero-out the prestop grace in dev: there is no load balancer to
# deregister, so the 5-second default would add unnecessary latency
# on every Ctrl-C.
prestop_grace_secs = 0

[health]
detailed = true

[actuator]
sensitive = true

[cors]
allowed_origins = ["*"]

# Dev: enable the local-disk blob store rooted at
# `target/blobs/` automatically when the `storage` feature
# is on. `prod` deliberately leaves `backend = "disabled"`
# so the operator has to opt into either `local` (with
# `allow_local_in_production = true`) or `s3`.
[storage]
backend = "local"

# Dev: plain http on localhost. Most clients do not return a `Secure`
# cookie over http, so session sign-in would fail.
[session]
secure = false

[security.trusted_proxies]
# Dev: trust X-Forwarded-* from loopback only so local reverse
# proxies (nginx, caddy, etc. on 127.0.0.1/::1) work out of the box.
trust_forwarded_headers = true
ranges = ["127.0.0.0/8", "::1/128"]
# Dev: CSRF disabled (default), HSTS off (default)
"#,
        )
        .expect("valid dev toml"),
        "prod" => {
            #[cfg_attr(
                feature = "sqlite",
                allow(unused_mut, reason = "only the Postgres build adds to it")
            )]
            let mut prod = toml::from_str::<toml::Value>(
                r#"
[log]
level = "info"
format = "Json"

[telemetry]
environment = "production"

[server]
host = "0.0.0.0"
# Request timeout + 5 s margin (issue #3058).
shutdown_timeout_secs = 35
# Prod: a misspelled key fails the boot (#3057).
strict_config = true

[server.timeouts]
request_timeout_ms = 30_000

# Prod: bound slow and idle clients (issue #3065).
[server.http]
header_read_timeout_ms = 10_000
keep_alive_timeout_ms = 75_000
max_header_bytes = 65_536
http2_max_concurrent_streams = 100
max_connections = 10_000

[realtime]
max_message_bytes = 1_048_576
ping_interval_ms = 30_000
idle_timeout_ms = 120_000

[health]
detailed = false

# Prod: strict security -- HSTS on, CSRF enabled, secure cookies
[security.headers]
strict_transport_security = true

[security.csrf]
enabled = true

[session]
secure = true
"#,
            )
            .expect("valid prod toml");
            // SQLite cannot enforce these, and it refuses to boot with a
            // `statement_timeout` set, so they are Postgres-only defaults.
            #[cfg(not(feature = "sqlite"))]
            deep_merge(
                &mut prod,
                toml::from_str::<toml::Value>(
                    r#"
[database]
statement_timeout = "30s"
idle_in_transaction_timeout = "60s"
"#,
                )
                .expect("valid prod database toml"),
            );
            prod
        }
        _ => toml::Value::Table(toml::map::Map::new()), // Custom profiles get no smart defaults
    }
}

#[cfg(feature = "mail")]
pub(super) fn has_mail_transport_source(merged: &toml::Value, env: &dyn Env) -> bool {
    merged
        .get("mail")
        .and_then(toml::Value::as_table)
        .is_some_and(|mail| mail.contains_key("transport"))
        || env
            .var("AUTUMN_MAIL__TRANSPORT")
            .ok()
            .as_deref()
            .is_some_and(|value| crate::mail::Transport::from_env_value(value).is_some())
}

/// Maximum recursion depth for merging TOML tables.
pub(super) const MAX_MERGE_DEPTH: usize = 16;

/// Deep-merge two TOML values. Tables are merged recursively;
/// non-table values in `overlay` replace those in `base`.
pub(super) fn deep_merge(base: &mut toml::Value, overlay: toml::Value) {
    deep_merge_with_depth(base, overlay, 0);
}

pub(super) fn deep_merge_with_depth(base: &mut toml::Value, overlay: toml::Value, depth: usize) {
    if depth > MAX_MERGE_DEPTH {
        eprintln!(
            "Warning: Configuration merge exceeded max depth ({MAX_MERGE_DEPTH}), ignoring deeper values."
        );
        return;
    }

    let toml::Value::Table(overlay_table) = overlay else {
        return;
    };
    let Some(base_table) = base.as_table_mut() else {
        return;
    };

    for (key, overlay_val) in overlay_table {
        let is_recursive_merge =
            overlay_val.is_table() && base_table.get(&key).is_some_and(toml::Value::is_table);

        if is_recursive_merge {
            if let Some(base_val) = base_table.get_mut(&key) {
                deep_merge_with_depth(base_val, overlay_val, depth + 1);
            }
        } else {
            base_table.insert(key, overlay_val);
        }
    }
}

/// Suggest a close match for a custom profile name.
///
/// Returns `Some(name)` when a known profile is within edit distance 2.
pub(super) fn suggest_profile(profile: &str) -> Option<&'static str> {
    let known = ["dev", "prod"];
    let mut suggestions: Vec<(&str, usize)> = known
        .iter()
        .map(|k| (*k, levenshtein(profile, k)))
        .filter(|(_, d)| *d <= 2)
        .collect();
    suggestions.sort_by_key(|(_, d)| *d);
    suggestions.first().map(|(name, _)| *name)
}

/// Warn when a custom profile has no TOML file, suggesting close matches.
pub(super) fn warn_profile_typo(profile: &str) {
    if let Some(suggestion) = suggest_profile(profile) {
        eprintln!(
            "Warning: profile \"{profile}\" has no config file (autumn-{profile}.toml) \
             and no smart defaults. Did you mean \"{suggestion}\"?"
        );
    }
}

pub(super) fn should_warn_missing_profile_file(
    profile: &str,
    has_inline_profile_section: bool,
) -> bool {
    profile != "dev" && profile != "prod" && !has_inline_profile_section
}

/// Levenshtein edit distance between two strings.
///
/// ⚡ Bolt Optimization:
/// Reduces memory allocations by using a single `Vec` instead of two and
/// iterating directly over `Chars` to avoid `Vec<char>` allocations.
#[must_use]
pub fn levenshtein(a: &str, b: &str) -> usize {
    let n = b.chars().count();
    let mut prev: Vec<usize> = (0..=n).collect();
    for (i, a_ch) in a.chars().enumerate() {
        let mut prev_diag = prev[0];
        prev[0] = i + 1;
        for (j, b_ch) in b.chars().enumerate() {
            let old_prev = prev[j + 1];
            let cost = usize::from(a_ch != b_ch);
            prev[j + 1] = (prev[j + 1] + 1).min(prev[j] + 1).min(prev_diag + cost);
            prev_diag = old_prev;
        }
    }
    prev[n]
}

// ── Deprecation channel ───────────────────────────────────────────────────────
