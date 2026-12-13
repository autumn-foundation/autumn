//! Deprecated config keys and their detection.

use super::env::{Env, deep_merge, profile_defaults_as_toml};

/// A configuration key (or its corresponding `AUTUMN_*` env var) that is
/// deprecated but still honored for the current minor-release line.
///
/// Register entries in [`DEPRECATED_CONFIG_KEYS`]. The config loader emits a
/// structured `WARN` for each entry whose key is present in the resolved config,
/// and `autumn doctor` surfaces them as ⚠️ checks.
///
/// # Env-var contract
///
/// A registered `path` MUST correspond to the mechanical env-var name produced
/// by [`deprecated_env_var_name`] (`a.b.c` → `AUTUMN_A__B__C`), which is the
/// same name the loader's `apply_*_env_overrides` reads to honor the value. If
/// a key's loader override uses a non-mechanical env-var name, env-var detection
/// here would diverge from what the loader actually applies. The integration
/// tests in `crates/autumn-web/tests/config_deprecation.rs` lock this for every entry by
/// loading config with each key set via its env var and asserting the value is
/// honored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeprecatedKey {
    /// Dotted config path, e.g. `"security.rate_limit.trusted_proxies"`.
    pub path: &'static str,
    /// The replacement key path, or `None` meaning "remove it; no replacement".
    pub replacement: Option<&'static str>,
    /// Version the deprecation was introduced (e.g. `"0.5.0"`).
    pub since: &'static str,
    /// Version the key is scheduled for removal (e.g. `"1.0.0"`).
    pub remove_in: &'static str,
}

/// The canonical registry of deprecated config keys.
///
/// Add entries here when retiring a key; never silently delete a schema field
/// without first registering it here. The schema-snapshot CI guard
/// (`crates/autumn-web/tests/schema_drift_guard.rs`) enforces this rule.
pub static DEPRECATED_CONFIG_KEYS: &[DeprecatedKey] = &[
    DeprecatedKey {
        path: "security.rate_limit.trusted_proxies",
        replacement: Some("security.trusted_proxies.ranges"),
        since: "0.5.0",
        remove_in: "1.0.0",
    },
    DeprecatedKey {
        path: "security.rate_limit.trust_forwarded_headers",
        replacement: Some("security.trusted_proxies.trust_forwarded_headers"),
        since: "0.5.0",
        remove_in: "1.0.0",
    },
];

/// Returns the full registry of deprecated config keys.
#[must_use]
pub fn deprecated_config_keys() -> &'static [DeprecatedKey] {
    DEPRECATED_CONFIG_KEYS
}

/// Converts a dotted config key path to its `AUTUMN_*` env var name.
///
/// # Examples
/// ```
/// # use autumn_web::config::deprecated_env_var_name;
/// assert_eq!(
///     deprecated_env_var_name("security.rate_limit.trusted_proxies"),
///     "AUTUMN_SECURITY__RATE_LIMIT__TRUSTED_PROXIES"
/// );
/// ```
#[must_use]
pub fn deprecated_env_var_name(path: &str) -> String {
    format!("AUTUMN_{}", path.to_uppercase().replace('.', "__"))
}

/// Where a deprecated key was detected: TOML only, env-var only, or both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeprecationSource {
    Toml,
    Env,
    Both,
}

/// One detected use of a deprecated config key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeprecationFinding {
    pub path: String,
    pub replacement: Option<String>,
    pub since: String,
    pub remove_in: String,
    pub source: DeprecationSource,
}

/// Tests whether a dotted key path is present in a TOML table (any value type).
///
/// Non-table mid-segments are treated as absent (no panic).
pub(super) fn toml_path_present(table: &toml::Table, path: &str) -> bool {
    let mut current_table = table;
    let mut segments = path.split('.').peekable();

    while let Some(segment) = segments.next() {
        if segments.peek().is_none() {
            return current_table.contains_key(segment);
        }
        match current_table.get(segment) {
            Some(toml::Value::Table(next)) => current_table = next,
            _ => return false,
        }
    }
    false
}

/// Scans the merged config table and env for any registered deprecated key.
///
/// Returns at most one [`DeprecationFinding`] per registry entry (even if the key
/// is set in both TOML and env, the two sources are collapsed into [`DeprecationSource::Both`]).
/// Registry order is preserved for deterministic output.
#[must_use]
pub fn detect_deprecated_keys(
    merged: &toml::Table,
    env: &dyn Env,
    registry: &[DeprecatedKey],
) -> Vec<DeprecationFinding> {
    let mut findings = Vec::new();
    for entry in registry {
        let in_toml = toml_path_present(merged, entry.path);
        let env_name = deprecated_env_var_name(entry.path);
        let in_env = env.var(&env_name).is_ok();

        let source = match (in_toml, in_env) {
            (false, false) => continue,
            (true, false) => DeprecationSource::Toml,
            (false, true) => DeprecationSource::Env,
            (true, true) => DeprecationSource::Both,
        };

        findings.push(DeprecationFinding {
            path: entry.path.to_owned(),
            replacement: entry.replacement.map(str::to_owned),
            since: entry.since.to_owned(),
            remove_in: entry.remove_in.to_owned(),
            source,
        });
    }
    findings
}

/// Detects deprecated keys the way
/// [`AutumnConfig::load_with_env`](super::AutumnConfig::load_with_env) would,
/// given a profile and a file-merged TOML table a tool has already built.
///
/// Seeds `profile_defaults_as_toml` as the base layer and deep-merges
/// `file_table` on top before running [`detect_deprecated_keys`], so external
/// tools (e.g. `autumn doctor`) evaluate the *same* layered config the runtime
/// loader does — a key set only in a profile default is still detected.
#[must_use]
pub fn detect_deprecated_keys_for(
    profile: &str,
    file_table: &toml::Table,
    env: &dyn Env,
    registry: &[DeprecatedKey],
) -> Vec<DeprecationFinding> {
    let mut merged = profile_defaults_as_toml(profile);
    deep_merge(&mut merged, toml::Value::Table(file_table.clone()));
    let empty_table = toml::Table::new();
    let merged_table = merged.as_table().unwrap_or(&empty_table);
    detect_deprecated_keys(merged_table, env, registry)
}
