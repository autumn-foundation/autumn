//! Loading, validation and the schema-key walk of `AutumnConfig`.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use std::collections::{BTreeSet, HashMap, HashSet};

use super::backup::{OffsiteBackupConfig, ReplicationConfig, ReplicationS3Config};
use super::cache::{CacheBackend, SchedulerBackend};
use super::database::{
    FleetOwnershipConfig, ShardConfig, SlotSpec, default_fleet_lease_secs,
    default_fleet_min_residency, default_fleet_section,
};
use super::defaults::{PROD_MIN_ADMISSION_LIMIT, PROD_REQUESTS_PER_POOL_CONNECTION};
use super::deprecation::{DEPRECATED_CONFIG_KEYS, detect_deprecated_keys};
#[cfg(feature = "mail")]
use super::env::has_mail_transport_source;
use super::env::{
    Env, OsEnv, deep_merge, find_config_file_named, levenshtein, load_raw_toml,
    normalize_profile_name, profile_defaults_as_toml, profile_lookup_names,
    profile_override_file_lookup_names, profile_section_from_base_toml, resolve_profile,
    resolve_profile_input, should_warn_missing_profile_file, warn_profile_typo,
};
use super::env_overrides::{
    EnvOverrides, apply_deploy_env_overrides, apply_fleet_replica_env_overrides, parse_env,
    parse_env_bool, parse_env_choice, parse_env_csv, parse_env_csv_allow_list,
    parse_env_job_backend, parse_env_option, parse_env_option_bool, parse_env_option_duration,
    parse_env_option_secret, parse_env_option_string, parse_env_string,
};
use super::error::ConfigError;
use super::realtime::{ChannelBackend, ClusterTransport};
use super::roles::{Role, RoleError, RoleName, resolve_role, validate_role_presets};
use super::schema::{AnyProbe, SchemaDeserializer};
use super::services::IdempotencyBackend;
#[cfg(not(feature = "jwt"))]
use super::strict::JWT_FEATURE_MISSING;
#[cfg(not(feature = "push"))]
use super::strict::{InertSection, PUSH_ENV_KEYS, PUSH_FEATURE_MISSING};
use super::strict::{
    MANUAL_SCHEMA_SECTIONS, TENANT_HEADER_PROXY_UNTRUSTED, TENANT_HEADER_TRUST_MISSING,
    UnknownRootPolicy, unknown_key_was_previously_strict,
};
use super::telemetry::{LogFormat, TelemetryProtocol};
use super::tenancy::TenantHeaderTrust;
use super::tls::TlsConfig;
use super::{AutumnConfig, value_de};

/// Merge the config files of one profile, and return the canonical profile
/// name with the merged table.
///
/// Lowest precedence first: profile defaults, `autumn.toml`, its
/// `[profile.<name>]` sections, then `autumn-<profile>.toml`. The caller
/// applies env vars, which win over all of them.
///
/// `selected_profile_input` is the profile as the user spelled it: the
/// spelling picks the override file when both aliases exist.
pub fn merge_config_files(
    env: &dyn Env,
    selected_profile_input: &str,
) -> Result<(String, toml::Value), ConfigError> {
    let profile =
        normalize_profile_name(selected_profile_input).unwrap_or_else(|| "dev".to_owned());
    let mut has_inline_profile_section = false;
    let mut merged = profile_defaults_as_toml(&profile);

    if let Some(base) = load_raw_toml(&find_config_file_named("autumn.toml", env))? {
        deep_merge(&mut merged, base.clone());

        for profile_name in profile_lookup_names(&profile) {
            if let Some(inline_profile) = profile_section_from_base_toml(&base, profile_name) {
                deep_merge(&mut merged, inline_profile);
                has_inline_profile_section = true;
            }
        }
    }

    let mut has_profile_file = false;
    for profile_name in profile_override_file_lookup_names(&profile, selected_profile_input) {
        let profile_path = find_config_file_named(&format!("autumn-{profile_name}.toml"), env);
        if let Some(profile_toml) = load_raw_toml(&profile_path)? {
            deep_merge(&mut merged, profile_toml);
            has_profile_file = true;
            break;
        }
    }
    if !has_profile_file && should_warn_missing_profile_file(&profile, has_inline_profile_section) {
        warn_profile_typo(&profile);
    }

    Ok((profile, merged))
}

impl AutumnConfig {
    /// Resolve [`role`](Self::role) against [`roles`](Self::roles).
    ///
    /// # Errors
    ///
    /// Returns [`RoleError`] when `role` names no declared preset, or when the
    /// selected preset is invalid. The loaders reject both.
    pub fn resolve_role(&self) -> Result<Role, RoleError> {
        resolve_role(&self.role, &self.roles)
    }

    /// Check every preset, then resolve the role. `source` names the origin of
    /// the role value in the error.
    fn check_role(&self, source: &str) -> Result<(), ConfigError> {
        validate_role_presets(&self.roles)
            .map_err(|err| ConfigError::Validation(err.to_string()))?;
        self.resolve_role()
            .map(drop)
            .map_err(|err| ConfigError::Validation(format!("{source}: {err}")))
    }

    /// Log a warning for each section whose feature is off.
    ///
    /// The file still parses, but the section does nothing.
    #[allow(clippy::unused_self, clippy::missing_const_for_fn)]
    pub(crate) fn warn_on_inert_sections(&self) {
        #[cfg(not(feature = "alerts"))]
        if self.alerts.is_some() {
            tracing::warn!("[alerts] is set, but this build lacks the `alerts` feature");
        }
        #[cfg(not(feature = "slo"))]
        if !self.slo.is_empty() {
            tracing::warn!("[[slo]] is set, but this build lacks the `slo` feature");
        }
    }

    /// Validate the `[push]` block, as `AppBuilder::run` does before binding.
    ///
    /// Factored out of the boot path so the rule it enforces — a VAPID key
    /// that is present but unusable is a hard failure, never a quiet fallback
    /// to "push disabled" — is reachable from a test. `run` calls exactly this
    /// and exits on `Err`.
    ///
    /// # Errors
    ///
    /// See [`crate::push::PushConfig::load_vapid_key`].
    #[cfg(feature = "push")]
    pub fn validate_push(&self) -> Result<(), crate::push::PushError> {
        self.push.load_vapid_key().map(|_| ())
    }

    /// Validate the `[push]` block in a build without the `push` feature, as
    /// `AppBuilder::run` does before binding.
    ///
    /// Push cannot run in this build, so any `[push]` table or
    /// `AUTUMN_PUSH__*` variable is a hard failure rather than a section that
    /// is quietly ignored.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Validation`] when `[push]` or an `AUTUMN_PUSH__*`
    /// variable is set.
    #[cfg(not(feature = "push"))]
    pub fn validate_push(&self) -> Result<(), ConfigError> {
        if self.push.is_some() {
            return Err(ConfigError::Validation(PUSH_FEATURE_MISSING.to_owned()));
        }
        Ok(())
    }

    /// Check that this build can resolve the configured tenancy source.
    ///
    /// The app's boot runs it after the config loads, so `AppBuilder::run`
    /// stops before it binds. A plain config load does not run it: a tool
    /// built with other features, such as the CLI, still reads the app's
    /// config.
    ///
    /// `tenancy.source = "jwt"` verifies a token with `jsonwebtoken`, which is
    /// behind the `jwt` feature. Without it, every request would fail tenant
    /// resolution, so the boot fails instead.
    ///
    /// `tenancy.source = "header"` lets the sender select the tenant, so it
    /// needs `tenancy.header_trust`. `"trusted_proxy"` also needs a trusted
    /// proxy range, or every request fails.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Validation`] when tenancy is enabled and:
    /// - `source = "jwt"` and the `jwt` feature is off;
    /// - `source = "header"` and `header_trust` is not set;
    /// - `header_trust = "trusted_proxy"` and no proxy range is trusted;
    /// - `source` is not the name of a source.
    pub fn validate_tenancy_source(&self) -> Result<(), ConfigError> {
        if !self.tenancy.enabled {
            return Ok(());
        }
        #[cfg(not(feature = "jwt"))]
        if self.tenancy.source == "jwt" {
            return Err(ConfigError::Validation(JWT_FEATURE_MISSING.to_owned()));
        }
        if self.tenancy.source == "header" {
            match self.tenancy.header_trust {
                None => {
                    return Err(ConfigError::Validation(
                        TENANT_HEADER_TRUST_MISSING.to_owned(),
                    ));
                }
                Some(TenantHeaderTrust::TrustedProxy) if !self.has_tenant_header_proxy() => {
                    return Err(ConfigError::Validation(
                        TENANT_HEADER_PROXY_UNTRUSTED.to_owned(),
                    ));
                }
                Some(_) => {}
            }
        }
        // Tenant resolution answers 500 to every request for any other name.
        let source = self.tenancy.source.as_str();
        if !matches!(source, "session" | "jwt" | "subdomain" | "header") {
            return Err(ConfigError::Validation(format!(
                "tenancy.source = {source:?} is not known. Use \"session\", \"jwt\", \
                 \"subdomain\" or \"header\"."
            )));
        }
        Ok(())
    }

    /// True when `[security.trusted_proxies]` names a proxy that can set the
    /// tenant header: forwarding trust is on and a range is valid.
    fn has_tenant_header_proxy(&self) -> bool {
        let proxies = &self.security.trusted_proxies;
        proxies.trust_forwarded_headers
            && proxies
                .ranges
                .iter()
                .any(|range| crate::security::trusted_proxies::CidrRange::parse(range).is_some())
    }

    /// The load-shedding ceiling the profile supplies when
    /// `server.max_concurrent_requests` is unset and no capacity contract
    /// applies (#3057).
    ///
    /// `prod` returns the primary pool size times
    /// [`PROD_REQUESTS_PER_POOL_CONNECTION`], and at least
    /// [`PROD_MIN_ADMISSION_LIMIT`]. Other profiles return `None` (no
    /// ceiling). Set `server.max_concurrent_requests = 0` to turn shedding off.
    #[must_use]
    pub fn profile_admission_default(&self) -> Option<usize> {
        matches!(self.profile.as_deref(), Some("prod" | "production")).then(|| {
            self.database
                .effective_primary_pool_size()
                .saturating_mul(PROD_REQUESTS_PER_POOL_CONNECTION)
                .max(PROD_MIN_ADMISSION_LIMIT)
        })
    }
}

impl AutumnConfig {
    /// Recursively extracts all valid configuration schema keys and nested fields.
    #[must_use]
    #[allow(clippy::significant_drop_tightening)]
    pub fn get_schema_keys() -> HashMap<String, HashSet<String>> {
        // Multi-pass walk (#1890). `deserialize_any` probes with a scalar; a path whose visitor
        // rejects it (a seq/map-only type such as `JobQueuesConfig`) is retried with a map, then a
        // seq probe, on the next pass, so later sections are still enumerated. Each path only
        // advances Str→Map→Seq, so the loop terminates; two passes suffice today.
        const MAX_PASSES: usize = 8;
        // Leaves that read a scalar or a list, and refuse the scalar probe.
        // A list probe from the start keeps the walk at two passes.
        const SEQ_PROBE_LEAVES: &[&str] = &["iroh.relay"];
        let de = SchemaDeserializer::new();
        {
            let mut probes = de
                .any_probe
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for leaf in SEQ_PROBE_LEAVES {
                probes.insert((*leaf).to_owned(), AnyProbe::Seq);
            }
        }
        let mut prev_rejected: Vec<String> = Vec::new();
        for _ in 0..MAX_PASSES {
            de.rejected
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
            let _ = Self::deserialize(value_de::ConfigDe::Schema(de.clone()));
            let mut rejected: Vec<String> = std::mem::take(
                &mut de
                    .rejected
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            rejected.sort();
            rejected.dedup();
            if rejected.is_empty() {
                break;
            }
            let mut advanced = false;
            {
                let mut probes = de
                    .any_probe
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for p in &rejected {
                    let cur = probes.get(p).copied().unwrap_or(AnyProbe::Str);
                    let next = match cur {
                        AnyProbe::Str => AnyProbe::Map,
                        AnyProbe::Map | AnyProbe::Seq => AnyProbe::Seq,
                    };
                    if next != cur {
                        advanced = true;
                    }
                    probes.insert(p.clone(), next);
                }
            }
            // No path could be escalated further and the rejected set is stable:
            // any remaining aborter accepts none of str/map/seq — stop (leaf it).
            if !advanced && rejected == prev_rejected {
                break;
            }
            prev_rejected = rejected;
        }
        // Register walker-opaque sections (untagged scalar-or-table types whose
        // table fields buffer through serde `Content` and are invisible to the
        // walk). See MANUAL_SCHEMA_SECTIONS.
        {
            let mut schema = de
                .schema
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (section, keys) in MANUAL_SCHEMA_SECTIONS {
                let entry = schema.entry((*section).to_owned()).or_default();
                for k in *keys {
                    entry.insert((*k).to_owned());
                }
            }
        }
        de.into_schema()
    }

    /// Returns a sorted set of all schema leaf key paths (e.g. `"server.port"`).
    ///
    /// Used by the schema-snapshot CI guard (`crates/autumn-web/tests/schema_drift_guard.rs`)
    /// to detect when a config key disappears without a registered deprecation entry.
    /// Regenerate the snapshot with:
    /// ```text
    /// UPDATE_SCHEMA_SNAPSHOT=1 cargo test -p autumn-web schema_keys_snapshot_guard
    /// ```
    ///
    /// **Note:** Always run the guard under a consistent feature set (e.g. `--all-features`)
    /// in CI, since feature-gated fields only appear when their feature is enabled.
    #[must_use]
    pub fn schema_leaf_paths() -> std::collections::BTreeSet<String> {
        let schema = Self::get_schema_keys();
        let mut leaves = std::collections::BTreeSet::new();
        for (parent, fields) in &schema {
            for field in fields {
                let leaf = if parent.is_empty() {
                    field.clone()
                } else {
                    format!("{parent}.{field}")
                };
                leaves.insert(leaf);
            }
        }
        leaves
    }

    /// Recursively validates TOML content against the derived schema.
    /// Returns a list of errors: (`dotted_path`, `option_suggestion`)
    #[must_use]
    pub fn validate_toml(
        content: &str,
        schema: &HashMap<String, HashSet<String>>,
    ) -> Vec<(String, Option<String>)> {
        Self::validate_toml_detailed(content, schema, &BTreeSet::new())
            .into_iter()
            .map(|(path, sug, _parent, _is_table, _is_top_level)| (path, sug))
            .collect()
    }

    /// Like [`validate_toml`](Self::validate_toml), but also returns each error's
    /// profile-stripped schema parent path (computed from path SEGMENTS, so it is
    /// correct even for quoted dotted profile names like
    /// `[profile."prod.eu".server]`) AND whether the offending TOML value was
    /// itself a table (`is_table`), AND whether the offending key sat at the
    /// STRUCTURAL document top level (`is_top_level`, i.e. its parent path was
    /// empty at push time). Used by strict-config classification; `validate_toml`
    /// maps this down to `(path, suggestion)`.
    ///
    /// The `is_table` flag lets the deploy-CLI leniency (#2067) demote ONLY a
    /// true top-level TABLE root, mirroring the app-boot `config_section` seam
    /// (#2061) which exempts a registered plugin root only when `val.is_table()`.
    ///
    /// The `is_top_level` flag carries the same STRUCTURAL top-level signal the
    /// app-boot exemption uses (`path.is_empty()`), so deploy leniency can tell a
    /// genuine top-level root from a profile-prefixed one WITHOUT inspecting the
    /// rendered dotted `path` string — which is ambiguous, since a quoted top-level
    /// key like `["my.plugin"]` and a 2-level path both render `my.plugin`.
    ///
    /// `plugin_config_roots` lists top-level roots a plugin has declared via
    /// [`config_section`](crate::app::AppBuilder::config_section): each is
    /// treated as a known, opaque table — accepted at the root and never
    /// descended into. An empty set restores the pre-seam behavior.
    #[must_use]
    pub(crate) fn validate_toml_detailed(
        content: &str,
        schema: &HashMap<String, HashSet<String>>,
        plugin_config_roots: &BTreeSet<String>,
    ) -> Vec<(String, Option<String>, String, bool, bool)> {
        let Ok(table) = toml::from_str::<toml::Table>(content) else {
            return Vec::new();
        };

        let mut errors = Vec::new();
        let mut path = Vec::new();
        Self::validate_toml_table(&table, &mut path, schema, plugin_config_roots, &mut errors);
        errors
    }

    #[allow(clippy::too_many_lines)]
    fn validate_toml_table(
        table: &toml::Table,
        path: &mut Vec<String>,
        schema: &HashMap<String, HashSet<String>>,
        plugin_config_roots: &BTreeSet<String>,
        errors: &mut Vec<(String, Option<String>, String, bool, bool)>,
    ) {
        let mut schema_path_parts = Vec::new();
        if path.len() >= 2 && path[0] == "profile" {
            schema_path_parts.extend(path[2..].iter().cloned());
        } else {
            schema_path_parts.extend(path.iter().cloned());
        }
        let schema_path = schema_path_parts.join(".");

        if let Some(valid_keys) = schema.get(&schema_path) {
            for (k, val) in table {
                if path.is_empty() && k == "profile" {
                    path.push(k.clone());
                    match val {
                        toml::Value::Table(t) => {
                            Self::validate_toml_table(t, path, schema, plugin_config_roots, errors);
                        }
                        toml::Value::Array(arr) => {
                            for item in arr {
                                if let toml::Value::Table(t) = item {
                                    Self::validate_toml_table(
                                        t,
                                        path,
                                        schema,
                                        plugin_config_roots,
                                        errors,
                                    );
                                }
                            }
                        }
                        _ => {}
                    }
                    path.pop();
                    continue;
                }

                if valid_keys.contains(k) {
                    path.push(k.clone());
                    match val {
                        toml::Value::Table(t) => {
                            Self::validate_toml_table(t, path, schema, plugin_config_roots, errors);
                        }
                        toml::Value::Array(arr) => {
                            for item in arr {
                                if let toml::Value::Table(t) = item {
                                    Self::validate_toml_table(
                                        t,
                                        path,
                                        schema,
                                        plugin_config_roots,
                                        errors,
                                    );
                                }
                            }
                        }
                        _ => {}
                    }
                    path.pop();
                } else if path.is_empty() && plugin_config_roots.contains(k) && val.is_table() {
                    // A root a plugin declared via `AppBuilder::config_section` is known and
                    // opaque: the plugin validates its subtree, so do not descend (adding it to
                    // `valid_keys` would recurse and flag every child). Only a true top-level table
                    // is exempt:
                    // - a profile-prefixed `[profile.<env>.media]` falls through to the rejection
                    //   below: the plugin reads only top-level `root.media`, without the profile
                    //   merge, so the app would boot silently on defaults.
                    // - a scalar or array (`media = "enabled"`) is malformed; nothing would
                    //   deserialize it.
                } else {
                    let mut full_path_parts = path.clone();
                    full_path_parts.push(k.clone());
                    let full_path = full_path_parts.join(".");

                    let mut closest: Option<&str> = None;
                    let mut min_dist = usize::MAX;
                    for valid_key in valid_keys {
                        let dist = levenshtein(k, valid_key);
                        if dist <= 2 && dist < min_dist {
                            min_dist = dist;
                            closest = Some(valid_key);
                        }
                    }

                    let suggestion = closest.map(|c| {
                        let mut sug_parts = path.clone();
                        sug_parts.push(c.to_string());
                        sug_parts.join(".")
                    });

                    errors.push((
                        full_path,
                        suggestion,
                        schema_path.clone(),
                        val.is_table(),
                        path.is_empty(),
                    ));
                }
            }
        } else if path.len() == 1 && path[0] == "profile" {
            for (k, val) in table {
                if let toml::Value::Table(t) = val {
                    path.push(k.clone());
                    Self::validate_toml_table(t, path, schema, plugin_config_roots, errors);
                    path.pop();
                } else {
                    let mut full_path_parts = path.clone();
                    full_path_parts.push(k.clone());
                    errors.push((
                        full_path_parts.join("."),
                        None,
                        schema_path.clone(),
                        val.is_table(),
                        path.is_empty(),
                    ));
                }
            }
        } else if path.is_empty() {
            let root_keys = schema.get("").cloned().unwrap_or_default();
            for (k, val) in table {
                if k == "profile" || root_keys.contains(k) {
                    path.push(k.clone());
                    match val {
                        toml::Value::Table(t) => {
                            Self::validate_toml_table(t, path, schema, plugin_config_roots, errors);
                        }
                        toml::Value::Array(arr) => {
                            for item in arr {
                                if let toml::Value::Table(t) = item {
                                    Self::validate_toml_table(
                                        t,
                                        path,
                                        schema,
                                        plugin_config_roots,
                                        errors,
                                    );
                                }
                            }
                        }
                        _ => {}
                    }
                    path.pop();
                } else if plugin_config_roots.contains(k) && val.is_table() {
                    // A plugin-declared root (`AppBuilder::config_section`) is known and opaque: do
                    // not descend, and do not add it to `root_keys`, which would flag every child.
                    // A scalar or array value is malformed and falls through to the unknown-root
                    // rejection below.
                } else {
                    let mut closest: Option<&str> = None;
                    let mut min_dist = usize::MAX;
                    for valid_key in &root_keys {
                        let dist = levenshtein(k, valid_key);
                        if dist <= 2 && dist < min_dist {
                            min_dist = dist;
                            closest = Some(valid_key);
                        }
                    }
                    errors.push((
                        k.clone(),
                        closest.map(String::from),
                        schema_path.clone(),
                        val.is_table(),
                        path.is_empty(),
                    ));
                }
            }
        }
    }

    /// Access the decrypted credentials store.
    ///
    /// Returns an empty store when no credentials file was found (the feature is opt-in).
    /// Use `config.credentials().get::<String>("stripe_key")` to access values.
    #[must_use]
    pub const fn credentials(&self) -> &crate::credentials::CredentialsStore {
        &self.credentials
    }

    /// Load configuration with profile-aware layering.
    ///
    /// Applies the six-layer configuration system:
    /// 1. Framework defaults
    /// 2. Profile smart defaults (dev/prod)
    /// 3. `autumn.toml` (base config)
    /// 4. `[profile.{name}]` section in `autumn.toml`
    /// 5. `autumn-{profile}.toml` (legacy profile overrides)
    /// 6. `AUTUMN_*` environment variables
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Io`] if a config file cannot be read,
    /// [`ConfigError::Parse`] if a file contains invalid TOML, or
    /// [`ConfigError::Validation`] if a value is invalid.
    ///
    /// # Panics
    ///
    /// Panics if the internally-built TOML table fails to re-serialize
    /// (should never happen with well-formed profile defaults).
    pub fn load() -> Result<Self, ConfigError> {
        Self::load_policy(UnknownRootPolicy::Strict)
    }

    /// Like [`load`](Self::load), but accepts unknown TOP-LEVEL config roots as
    /// opaque-with-a-warning instead of hard-failing.
    ///
    /// For tooling that cannot know the application's plugin set (e.g. the
    /// deploy CLI). Keeps STRICT validation of every known/core section
    /// `AutumnConfig` owns (`[server]`, `[database]`, `[deploy]`, …) — including
    /// child-key typos inside them — and still fails on malformed TOML; only a
    /// genuinely-unknown top-level root (very likely a plugin-owned table such
    /// as `[media]`) is spared, with a single doctor-style warning. App boot
    /// remains the authoritative strict gate for plugin-owned roots (see the
    /// `config_section` seam / #2061 / #1974 / #2063).
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Io`] if a config file cannot be read,
    /// [`ConfigError::Parse`] if a file contains invalid TOML, or
    /// [`ConfigError::Validation`] if a value is invalid (including an unknown
    /// key inside a known section under `strict_config`).
    ///
    /// # Panics
    ///
    /// Panics if the internally-built TOML table fails to re-serialize.
    pub fn load_lenient_unknown_roots() -> Result<Self, ConfigError> {
        Self::load_policy(UnknownRootPolicy::LenientWarn)
    }

    fn load_policy(root_policy: UnknownRootPolicy) -> Result<Self, ConfigError> {
        // Layer `.env` under the real environment through an overlay `Env` rather than mutating the
        // process environment, so a real env var always wins. A malformed `.env` fails the load.
        let base = OsEnv;
        let profile = resolve_profile(&base);
        // Read `.env` from the directory `autumn.toml` is found in (AUTUMN_MANIFEST_DIR, else the
        // CWD), so a binary launched elsewhere still finds the `.env` next to its config.
        let dir = crate::dotenv::dotenv_base_dir(&base);
        let vars = crate::dotenv::resolve_dotenv_vars(&dir, &profile, &base)
            .map_err(|e| ConfigError::Dotenv(e.to_string()))?;
        let env = crate::dotenv::DotenvEnv::new(&base, vars);
        // The zero-arg loaders have no `AppBuilder`, so no plugin-declared config roots.
        Self::load_with_env_and_plugin_roots_policy(&env, &BTreeSet::new(), root_policy)
    }

    /// Load configuration with profile-aware layering, using a provided
    /// environment abstraction instead of the OS environment. Useful for testing.
    ///
    /// # Errors
    /// Returns [`ConfigError::Io`] if a config file cannot be read,
    /// [`ConfigError::Parse`] if a file contains invalid TOML, or
    /// [`ConfigError::Validation`] if a value is invalid.
    ///
    /// # Panics
    /// Panics if the internally-built TOML table fails to re-serialize.
    pub fn load_with_env(env: &dyn Env) -> Result<Self, ConfigError> {
        Self::load_with_env_and_plugin_roots_policy(
            env,
            &BTreeSet::new(),
            UnknownRootPolicy::Strict,
        )
    }

    /// Like [`load_with_env`](Self::load_with_env), but treats each top-level
    /// root in `plugin_config_roots` as a **known, opaque** config table under
    /// `server.strict_config`.
    ///
    /// A plugin owns a top-level `[root]` table (e.g. `[media]`) that core's
    /// closed [`AutumnConfig`] schema knows nothing about. Without a
    /// registration seam, the strict unknown-key check hard-rejects that root as
    /// an unknown key and a plugin-enabled app cannot boot under
    /// `strict_config = true`. Passing the plugin's declared roots here exempts
    /// exactly those roots from the check: each listed root is accepted and its
    /// subtree is **not** descended into (the plugin, not core, validates its own
    /// section). Every other unknown root still hard-fails — the seam is
    /// fail-closed, never a blanket "allow unknown roots" escape hatch.
    ///
    /// This is the roots-aware path the [`AppBuilder`](crate::app::AppBuilder)
    /// wires up from [`config_section`](crate::app::AppBuilder::config_section)
    /// declarations; the plain [`load_with_env`](Self::load_with_env) delegates
    /// here with an empty set, so all existing callers are unaffected.
    ///
    /// # Errors
    /// Returns [`ConfigError::Io`] if a config file cannot be read,
    /// [`ConfigError::Parse`] if a file contains invalid TOML, or
    /// [`ConfigError::Validation`] if a value is invalid.
    ///
    /// # Panics
    /// Panics if the internally-built TOML table fails to re-serialize.
    pub fn load_with_env_and_plugin_roots(
        env: &dyn Env,
        plugin_config_roots: &BTreeSet<String>,
    ) -> Result<Self, ConfigError> {
        Self::load_with_env_and_plugin_roots_policy(
            env,
            plugin_config_roots,
            UnknownRootPolicy::Strict,
        )
    }

    /// Like [`load_with_env`](Self::load_with_env), but accepts unknown
    /// TOP-LEVEL config roots as opaque-with-a-warning instead of hard-failing.
    ///
    /// For tooling that cannot know the application's plugin set (e.g. the
    /// deploy CLI). Keeps STRICT validation of every known/core section — and
    /// of child-key typos inside them — and still fails on malformed TOML; only
    /// a genuinely-unknown top-level root (very likely a plugin-owned table such
    /// as `[media]`) is spared, with a single doctor-style warning. App boot
    /// remains the authoritative strict gate for plugin-owned roots (see the
    /// `config_section` seam / #2061 / #1974 / #2063).
    ///
    /// # Errors
    /// Returns [`ConfigError::Io`] if a config file cannot be read,
    /// [`ConfigError::Parse`] if a file contains invalid TOML, or
    /// [`ConfigError::Validation`] if a value is invalid (including an unknown
    /// key inside a known section under `strict_config`).
    ///
    /// # Panics
    /// Panics if the internally-built TOML table fails to re-serialize.
    pub fn load_with_env_lenient_unknown_roots(env: &dyn Env) -> Result<Self, ConfigError> {
        Self::load_with_env_and_plugin_roots_policy(
            env,
            &BTreeSet::new(),
            UnknownRootPolicy::LenientWarn,
        )
    }

    /// Shared config-loading worker threading BOTH the plugin-declared config
    /// roots (#2061) AND the unknown-top-level-root policy (#2063).
    ///
    /// The two knobs are orthogonal: `plugin_config_roots` exempts SPECIFIC
    /// declared table roots (they produce no error to classify), while
    /// `root_policy` decides whether the REMAINING unknown top-level roots
    /// hard-fail ([`Strict`](UnknownRootPolicy::Strict), app boot) or are
    /// accepted opaque-with-a-warning
    /// ([`LenientWarn`](UnknownRootPolicy::LenientWarn), the deploy CLI).
    fn load_with_env_and_plugin_roots_policy(
        env: &dyn Env,
        plugin_config_roots: &BTreeSet<String>,
        root_policy: UnknownRootPolicy,
    ) -> Result<Self, ConfigError> {
        let (profile, merged) = merge_config_files(env, &resolve_profile_input(env))?;
        let mut config: Self = value_de::from_value(merged.clone())?;
        config.profile = Some(profile);

        // A malformed `AUTUMN_ROLE` fails the load like a bad TOML `role` instead of booting as
        // `combined` (#3541). Checked before the overrides so the error comes without their
        // warning; an undeclared preset name fails after them.
        let role_from_env = Self::role_env_override(env)?.is_some();
        // A bad TOML `role` fails even when `AUTUMN_ROLE` is valid (#3541).
        // An undeclared preset name in the file is a bad role too (#3543).
        config.check_role("role")?;

        // A bad value for a security key fails the load, as it does in the
        // file (#4065).
        let overrides = EnvOverrides::new(env);
        config.apply_overrides(&overrides);
        overrides.finish()?;

        // An undeclared role name fails the load (#3543).
        config.check_role(if role_from_env { "AUTUMN_ROLE" } else { "role" })?;

        // Env overrides already applied `AUTUMN_SERVER__STRICT_CONFIG`.
        if config.server.strict_config {
            let enforce_all = config.server.strict_config_enforce_all
                || env
                    .var("AUTUMN_SERVER__STRICT_CONFIG_ENFORCE_ALL")
                    .is_ok_and(|v| v == "true" || v == "1");
            let toml_str = toml::to_string(&merged)
                .expect("internal error: failed to serialize merged config");
            Self::run_strict_unknown_key_check(
                &toml_str,
                enforce_all,
                plugin_config_roots,
                root_policy,
            )?;
        }

        // Deprecation warnings: one per deprecated key set via TOML or env. Observation only; the
        // old value is already honored above.
        let empty_table = toml::Table::new();
        let merged_table = merged.as_table().unwrap_or(&empty_table);
        for f in detect_deprecated_keys(merged_table, env, DEPRECATED_CONFIG_KEYS) {
            // `eprintln!` because config loads before the tracing subscriber is installed;
            // `tracing::warn!` still reaches apps that install their own subscriber first.
            eprintln!(
                "Warning: deprecated configuration key `{}` is still honored but will be removed \
                 in {}; deprecated since {} (replacement: {}; source: {:?})",
                f.path,
                f.remove_in,
                f.since,
                f.replacement.as_deref().unwrap_or("none — remove this key"),
                f.source,
            );
            tracing::warn!(
                deprecated_key = f.path.as_str(),
                replacement = f.replacement.as_deref().unwrap_or("none; remove this key"),
                since = f.since.as_str(),
                remove_in = f.remove_in.as_str(),
                source = ?f.source,
                "deprecated configuration key in use; it is still honored but scheduled for removal"
            );
        }

        #[cfg(feature = "mail")]
        if config.profile.as_deref() == Some("dev") && !has_mail_transport_source(&merged, env) {
            config.mail.transport = crate::mail::Transport::Log;
        }

        config.validate()?;

        let base_dir: PathBuf = env
            .var("AUTUMN_MANIFEST_DIR")
            .map_or_else(|_| PathBuf::from("."), PathBuf::from);
        let cred_profile = config.profile.as_deref().unwrap_or("dev");
        let master_key_override = env.var("AUTUMN_MASTER_KEY").ok();
        config.credentials = crate::credentials::load_credentials_with_key_override(
            cred_profile,
            &base_dir,
            master_key_override.as_deref(),
        )
        .map_err(|e| ConfigError::Credentials(e.to_string()))?;

        #[cfg(feature = "oauth2")]
        {
            config.expand_oauth2_providers();
        }

        Ok(config)
    }

    /// Runs the strict unknown-key check against the merged `toml_str`.
    ///
    /// Unknown keys are partitioned by [`unknown_key_was_previously_strict`]:
    /// keys whose section was already strictly validated before the #1890
    /// schema-walk fix (or all keys when `enforce_all` is set) hard-fail; keys
    /// in sections that only became covered by the fix are warned about but
    /// tolerated for one release (warn-first rollout).
    fn run_strict_unknown_key_check(
        toml_str: &str,
        enforce_all: bool,
        plugin_config_roots: &BTreeSet<String>,
        root_policy: UnknownRootPolicy,
    ) -> Result<(), ConfigError> {
        let schema = Self::get_schema_keys();
        let errors = Self::validate_toml_detailed(toml_str, &schema, plugin_config_roots);

        let mut hard_errors = Vec::new();
        let mut warn_only = Vec::new();
        let mut opaque_roots = Vec::new();
        for (path, sug, schema_parent, is_table, is_top_level) in errors {
            // Deploy-CLI leniency (#2063): the CLI cannot know plugin-owned tables such as
            // `[media]`, so an unknown top-level table is accepted as opaque; app boot remains the
            // strict gate. Accept exactly what app boot exempts in `validate_toml_table`
            // (`path.is_empty()` and a table):
            // - `is_top_level`, not the rendered path: a quoted `["my.plugin"]` and a two-level
            //   path both render `my.plugin`.
            // - not `schema_parent` alone: `[profile.prod.media]` also has an empty schema parent,
            //   but boot rejects it.
            // - `is_table`: boot rejects a scalar or array root such as `media = "enabled"`.
            // Anything else, including a typo inside a known section, falls through to the hard
            // classification below.
            if root_policy == UnknownRootPolicy::LenientWarn
                && schema_parent.is_empty()
                && is_top_level
                && is_table
            {
                opaque_roots.push(path);
                continue;
            }
            if enforce_all || unknown_key_was_previously_strict(&schema_parent) {
                hard_errors.push((path, sug));
            } else {
                warn_only.push((path, sug));
            }
        }

        // One non-fatal line for accepted opaque roots (#2063), so a typo'd root is visible here;
        // app boot rejects it authoritatively.
        if !opaque_roots.is_empty() {
            let roots = opaque_roots.join(", ");
            let count = opaque_roots.len();
            eprintln!(
                "deploy config: accepting {count} unknown top-level config section(s) as \
                 opaque — the deployed app runs the authoritative strict check, so each must \
                 be a section the app declares (e.g. a plugin config table) or the app will \
                 reject it at boot: {roots}. A typo here will make the app fail to start."
            );
            tracing::warn!(
                unknown_top_level_roots = roots.as_str(),
                count,
                "deploy config: accepting unknown top-level config section(s) as opaque; the \
                 deployed app runs the authoritative strict check, so each must be a section \
                 the app declares (e.g. a plugin config table) or it will reject it at boot — \
                 a typo here will make the app fail to start (#2063)"
            );
        }

        // Warn-first rollout (#1890): unknown keys in sections the schema-walk fix newly validates
        // warn instead of failing. `server.strict_config_enforce_all = true` (or
        // `AUTUMN_SERVER__STRICT_CONFIG_ENFORCE_ALL=1`) makes them errors.
        for (path, sug) in &warn_only {
            let hint = sug
                .as_deref()
                .map_or_else(String::new, |s| format!(" — did you mean \"{s}\"?"));
            eprintln!(
                "Warning: unknown configuration key \"{path}\"{hint}. It is ignored and \
                 falls back to defaults. This will become a hard error in a future \
                 release; set server.strict_config_enforce_all = true to enforce now."
            );
            tracing::warn!(
                unknown_key = path.as_str(),
                suggestion = sug.as_deref().unwrap_or(""),
                "unknown configuration key in a section newly covered by strict \
                 validation; ignored for now (warn-first rollout, #1890), will hard-fail \
                 once enforcement is promoted"
            );
        }

        if !hard_errors.is_empty() {
            let err_messages: Vec<String> = hard_errors
                .into_iter()
                .map(|(path, sug)| {
                    sug.map_or_else(
                        || format!("unknown key \"{path}\""),
                        |s| format!("unknown key \"{path}\" — did you mean \"{s}\"?"),
                    )
                })
                .collect();
            return Err(ConfigError::Validation(format!(
                "Strict config check failed. Unknown keys in configuration: {}",
                err_messages.join(", ")
            )));
        }
        Ok(())
    }

    /// Helper method to expand `OAuth2` preset configurations and resolve credentials-backed values.
    #[cfg(feature = "oauth2")]
    fn expand_oauth2_providers(&mut self) {
        let provider_names: Vec<String> = self.auth.oauth2.providers.keys().cloned().collect();
        for name in provider_names {
            if let (Some(preset), Some(p)) = (
                crate::auth::provider_preset(&name),
                self.auth.oauth2.providers.get_mut(&name),
            ) {
                if p.authorize_url.is_empty() {
                    p.authorize_url = preset.authorize_url;
                }
                if p.token_url.is_empty() {
                    p.token_url = preset.token_url;
                }
                if p.userinfo_url.is_none() {
                    p.userinfo_url = preset.userinfo_url;
                }
                if p.scope.is_empty() || p.scope == "default" {
                    p.scope = preset.scope;
                }
                if p.issuer.is_none() {
                    p.issuer = preset.issuer;
                }
                if p.jwks_url.is_none() {
                    p.jwks_url = preset.jwks_url;
                }
                if p.discovery_url.is_none() {
                    p.discovery_url = preset.discovery_url;
                }
            }

            if let Some(p) = self.auth.oauth2.providers.get_mut(&name) {
                let normalized_name = name
                    .chars()
                    .map(|c| if c.is_alphanumeric() { c } else { '_' })
                    .collect::<String>()
                    .to_lowercase();

                let id_key = format!("oauth2_{normalized_name}_client_id");
                if p.client_id.is_empty() {
                    if let Some(id) = self.credentials.get::<String>(&id_key) {
                        p.client_id = id;
                    } else if let Some(id) = self
                        .credentials
                        .get::<String>(&format!("oauth2_{name}_client_id"))
                    {
                        p.client_id = id;
                    }
                }
                let secret_key = format!("oauth2_{normalized_name}_client_secret");
                if p.client_secret.is_empty() {
                    if let Some(secret) = self.credentials.get::<String>(&secret_key) {
                        p.client_secret = secret;
                    } else if let Some(secret) = self
                        .credentials
                        .get::<String>(&format!("oauth2_{name}_client_secret"))
                    {
                        p.client_secret = secret;
                    }
                }
            }
        }
    }

    /// Load configuration from a specific TOML file path.
    ///
    /// Used internally and for testing. Does **not** apply profile
    /// layering or environment overrides. Prefer [`load()`](Self::load)
    /// in application code.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Io`] if the file cannot be read, or
    /// [`ConfigError::Parse`] if the file contains invalid TOML.
    pub fn load_from(path: &Path) -> Result<Self, ConfigError> {
        match std::fs::read_to_string(path) {
            Ok(contents) => {
                let table = toml::from_str::<toml::Table>(&contents)?;
                let config: Self = value_de::from_value(toml::Value::Table(table))?;
                config.validate()?;
                Ok(config)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(ConfigError::Io(e)),
        }
    }

    /// Validate the resolved configuration for semantic errors.
    ///
    /// # Errors
    /// Returns [`ConfigError::Validation`] when a field combination is
    /// syntactically well-formed TOML but semantically invalid.
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.check_role("role")?;
        self.database.validate()?;
        self.server.http.validate()?;
        self.server.http3.validate(self.server.tls.as_ref())?;
        self.realtime.validate()?;
        self.cors.validate()?;
        self.server.admission.validate()?;
        #[cfg(feature = "http-client")]
        self.http.client.adaptive_throttle.validate()?;
        #[cfg(feature = "http-client")]
        self.http.client.retry_budget.validate()?;
        self.scheduler.validate()?;
        self.jobs.validate_backend()?;
        self.outbox.validate()?;
        self.outbox.validate_signing_secrets(matches!(
            self.profile.as_deref(),
            Some("prod" | "production")
        ))?;
        // Reject a bad retention window at boot (#1605): a policy the operator believes is
        // enforced but is not is worse than none.
        self.retention.validate()?;
        self.validate_retention_against_replay_protection()?;
        // Framework state (autumn_jobs, the scheduler tick table) lives on
        // the control topology and is never sharded. Sharded apps that use a
        // Postgres-backed jobs or scheduler backend therefore need a control
        // role alongside their shards.
        if self.database.has_shards()
            && self.database.effective_primary_url().is_none()
            && (self.scheduler.backend == SchedulerBackend::Postgres
                || self.jobs.backend == "postgres")
        {
            return Err(ConfigError::Validation(
                "jobs/scheduler require a control database: set database.primary_url (or \
                 database.url) alongside [[database.shards]] — framework state such as \
                 autumn_jobs and scheduler locks is not sharded (see docs/guide/sharding.md)"
                    .to_owned(),
            ));
        }
        // Shard-local jobs (#3072) run on the Postgres backend, one job table
        // for each shard.
        if self.jobs.postgres.shard_local
            && (self.jobs.backend != "postgres" || !self.database.has_shards())
        {
            return Err(ConfigError::Validation(
                "jobs.postgres.shard_local = true needs jobs.backend = \"postgres\" and \
                 [[database.shards]] (see docs/guide/cell-isolation.md)"
                    .to_owned(),
            ));
        }
        let is_production = matches!(self.profile.as_deref(), Some("prod" | "production"));
        self.security
            .webhooks
            .validate(is_production)
            .map_err(|error| ConfigError::Validation(error.to_string()))?;
        #[cfg(feature = "mail")]
        self.mail.validate(self.profile.as_deref())?;
        self.time_zone.validate()?;
        // A `[shadow]` block that is switched on but cannot be honoured (no
        // target, an unusable URL, an out-of-range sample rate) must fail boot
        // rather than start a replica that silently mirrors nothing.
        self.shadow.validate().map_err(ConfigError::Validation)?;
        // Faults in prod need an explicit `allow_in_production = true`.
        self.fault_injection
            .validate(self.profile.as_deref())
            .map_err(ConfigError::Validation)?;
        // Fail fast on an insecure or flapping [cluster] section: a node that
        // would boot without a shared secret must not boot at all.
        self.cluster.validate()?;
        self.iroh.validate()?;
        if self.cluster.enabled
            && self.cluster.transport == ClusterTransport::Iroh
            && !self.iroh.enabled
        {
            return Err(ConfigError::Validation(
                "cluster.transport = \"iroh\" needs [iroh] enabled = true: the cluster uses \
                 the [iroh] endpoint"
                    .to_owned(),
            ));
        }
        // A zero or absurd `[metrics]` cap is refused here rather than clamped
        // at apply time, so `autumn check` names the key. A cap of 0 would
        // silently drop every labeled sample the app records.
        self.metrics.validate()?;
        // A zero ping limit fails every ping, so `/ready` is never `200`.
        self.health.validate()?;
        // A zero recheck would spin; a negative threshold keeps deferrable work
        // waiting for ever, because the runtime-config signal is never below 0.
        self.cost.validate().map_err(ConfigError::Validation)?;
        // An x402 route that can never match serves its handler free.
        self.aeo.validate().map_err(ConfigError::Validation)?;
        // Checked here (#1628) so `autumn check` and `autumn doctor` catch a `[replication]` block
        // that cannot ship, not only app boot.
        if let Some(replication) = &self.replication {
            let errors = replication.validation_errors();
            if !errors.is_empty() {
                return Err(ConfigError::Validation(format!(
                    "invalid [replication] configuration:\n  - {}",
                    errors.join("\n  - ")
                )));
            }
        }
        // Session backend is validated in `crate::session::build_session_layer`, not here: a custom
        // `SessionStore` makes `session.backend` irrelevant, and failing here would exit before it
        // applies. The prod + memory backend warning lives there too.
        Ok(())
    }

    /// Reject a `retention.webhook_replay` window shorter than any configured
    /// endpoint's replay-rejection window (issue #1605).
    ///
    /// A retention window is a *compliance* knob. Letting it silently shorten
    /// the lifetime of a replay marker would weaken a *security* control
    /// through a door nobody would think to look behind: once the marker is
    /// gone, a captured request replayed after that point is accepted again.
    /// Fail closed and name the knob to lower instead
    /// (`replay_window_secs`), rather than quietly reducing replay
    /// protection.
    ///
    /// Endpoints registered in code rather than in `autumn.toml` are not
    /// visible here; `docs/guide/data-retention.md` states the same rule for
    /// them.
    fn validate_retention_against_replay_protection(&self) -> Result<(), ConfigError> {
        let Some(window) = self.retention.window("webhook_replay") else {
            return Ok(());
        };
        for endpoint in &self.security.webhooks.endpoints {
            if !endpoint.replay_protection {
                continue;
            }
            let replay = std::time::Duration::from_secs(endpoint.replay_window_secs);
            if window < replay {
                return Err(ConfigError::Validation(format!(
                    "retention.webhook_replay ({window_secs}s) is shorter than the \
                     replay_window_secs ({replay_secs}s) of webhook endpoint {name:?}: \
                     expiring replay markers early would silently weaken replay \
                     protection. Lower that endpoint's replay_window_secs instead, or \
                     widen retention.webhook_replay (see \
                     docs/guide/data-retention.md).",
                    window_secs = window.as_secs(),
                    replay_secs = endpoint.replay_window_secs,
                    name = endpoint.name,
                )));
            }
        }
        Ok(())
    }

    /// Tighten the TTL-native subsystem knobs to their `[retention]` window
    /// (issue #1605).
    ///
    /// The `idempotency` and `sessions` datasets are expired by their own
    /// storage rather than by a sweep, so their retention window is enforced
    /// by writing records with a shorter lifetime. Applying the cap once, to
    /// the loaded config, means every derived lifetime inherits it: the
    /// idempotency layer's TTL, and the session cookie's `Max-Age` together
    /// with the Redis session TTL.
    ///
    /// Note that capping `sessions` shortens how long a signed-in user stays
    /// signed in — see `docs/guide/data-retention.md`.
    ///
    /// **`job_tracking` is deliberately not capped here.** It is
    /// sweep-enforced, and the sweep honours a GDPR legal hold on
    /// `autumn_job_tracking` while `job.rs`'s independent `expires_at`
    /// cleanup cannot — capping `jobs.tracking.ttl_secs` would let that
    /// cleanup delete, on exactly the retention schedule, the very rows the
    /// retention report says are being preserved under hold.
    ///
    /// Always a `min`, so this can only ever *shorten* a lifetime — there is
    /// no configuration in which declaring `[retention]` causes data to be
    /// kept longer than it is today — and it is idempotent, so calling it
    /// twice is harmless.
    ///
    /// Called on the loaded config during boot; apps do not call this
    /// directly.
    pub fn apply_retention_caps(&mut self) {
        // Cap `job_tracking` only off the Postgres backend. On Postgres the sweep enforces the
        // window and honors legal holds; a capped TTL would let the runner's `expires_at` cleanup
        // delete held rows. Elsewhere the TTL is the only bound.
        let cap_job_tracking = self.jobs.backend != "postgres";
        let caps: [(&str, &mut u64); 3] = [
            ("idempotency", &mut self.idempotency.ttl_secs),
            ("sessions", &mut self.session.max_age_secs),
            ("job_tracking", &mut self.jobs.tracking.ttl_secs),
        ];
        for (key, target) in caps {
            if key == "job_tracking" && !cap_job_tracking {
                continue;
            }
            if let Some(window) = self.retention.window(key) {
                *target = (*target).min(window.as_secs());
            }
        }
    }

    /// Apply environment variable overrides to the loaded config.
    ///
    /// All fields can be overridden via `AUTUMN_SECTION__FIELD` environment
    /// variables. Double underscore `__` separates nested config sections.
    ///
    /// # Server
    /// - `AUTUMN_SERVER__PORT` → `server.port` (u16)
    /// - `AUTUMN_SERVER__HOST` → `server.host` (String)
    /// - `AUTUMN_SERVER__SHUTDOWN_TIMEOUT_SECS` → `server.shutdown_timeout_secs` (u64)
    /// - `AUTUMN_SERVER__PRESTOP_GRACE_SECS` → `server.prestop_grace_secs` (u64)
    /// - `AUTUMN_SERVER__UPGRADE__ENABLED` → `server.upgrade.enabled` (bool)
    /// - `AUTUMN_SERVER__UPGRADE__READY_TIMEOUT_SECS` →
    ///   `server.upgrade.ready_timeout_secs` (u64)
    /// - `AUTUMN_SERVER__HTTP__HEADER_READ_TIMEOUT_MS`,
    ///   `AUTUMN_SERVER__HTTP__KEEP_ALIVE_TIMEOUT_MS`,
    ///   `AUTUMN_SERVER__HTTP__MAX_HEADER_BYTES`,
    ///   `AUTUMN_SERVER__HTTP__HTTP2_MAX_CONCURRENT_STREAMS`,
    ///   `AUTUMN_SERVER__HTTP__MAX_CONNECTIONS` → `server.http.*`
    ///
    /// # Database
    /// - `AUTUMN_DATABASE__PRIMARY_URL` -> `database.primary_url` (String)
    /// - `AUTUMN_DATABASE__REPLICA_URL` -> `database.replica_url` (String)
    /// - `AUTUMN_DATABASE__PRIMARY_POOL_SIZE` -> `database.primary_pool_size` (usize)
    /// - `AUTUMN_DATABASE__REPLICA_POOL_SIZE` -> `database.replica_pool_size` (usize)
    /// - `AUTUMN_DATABASE__REPLICA_FALLBACK` -> `database.replica_fallback` (`fail_readiness` | `primary`)
    /// - `AUTUMN_DATABASE__REPLICA_MAX_LAG_MS` -> `database.replica_max_lag_ms` (u64)
    /// - `AUTUMN_DATABASE__WARN_ON_POOLER` -> `database.warn_on_pooler` (bool)
    /// - `AUTUMN_DATABASE__URL` → `database.url` (String)
    /// - `AUTUMN_DATABASE__POOL_SIZE` → `database.pool_size` (usize)
    /// - `AUTUMN_DATABASE__CONNECT_TIMEOUT_SECS` → `database.connect_timeout_secs` (u64)
    /// - `AUTUMN_DATABASE__STARTUP_WAIT_SECS` → `database.startup_wait_secs` (u64)
    /// - `AUTUMN_DATABASE__AUTO_MIGRATE` -> `database.auto_migrate` (`Option<bool>`)
    /// - `AUTUMN_DATABASE__AUTO_MIGRATE_IN_PRODUCTION` -> `database.auto_migrate_in_production` (bool)
    /// - `AUTUMN_DATABASE__MMAP_SIZE` -> `database.mmap_size` (u64)
    /// - `AUTUMN_DATABASE__CACHE_SIZE_KIB` -> `database.cache_size_kib` (u64)
    ///
    /// # Log
    /// - `AUTUMN_LOG__LEVEL` → `log.level` (String, tracing filter directive)
    /// - `AUTUMN_LOG__FORMAT` → `log.format` (Auto | Pretty | Json)
    /// - `AUTUMN_LOG__BUFFERED` → `log.buffered` (bool)
    ///
    /// # Telemetry
    /// - `AUTUMN_TELEMETRY__ENABLED` -> `telemetry.enabled` (bool)
    /// - `AUTUMN_TELEMETRY__SERVICE_NAME` -> `telemetry.service_name` (String)
    /// - `AUTUMN_TELEMETRY__SERVICE_NAMESPACE` -> `telemetry.service_namespace` (String)
    /// - `AUTUMN_TELEMETRY__SERVICE_VERSION` -> `telemetry.service_version` (String)
    /// - `AUTUMN_TELEMETRY__ENVIRONMENT` -> `telemetry.environment` (String)
    /// - `AUTUMN_TELEMETRY__OTLP_ENDPOINT` -> `telemetry.otlp_endpoint` (String)
    /// - `AUTUMN_TELEMETRY__PROTOCOL` -> `telemetry.protocol` (`Grpc` | `HttpProtobuf`)
    /// - `AUTUMN_TELEMETRY__STRICT` -> `telemetry.strict` (bool)
    /// - `AUTUMN_TELEMETRY__SAMPLE_RATIO` -> `telemetry.sample_ratio` (f64)
    ///
    /// # Health / Probes
    /// - `AUTUMN_HEALTH__PATH` → `health.path` (String)
    /// - `AUTUMN_HEALTH__LIVE_PATH` → `health.live_path` (String)
    /// - `AUTUMN_HEALTH__READY_PATH` → `health.ready_path` (String)
    /// - `AUTUMN_HEALTH__STARTUP_PATH` → `health.startup_path` (String)
    /// - `AUTUMN_HEALTH__DETAILED` → `health.detailed` (bool)
    /// - `AUTUMN_HEALTH__ENABLED` → `health.enabled` (bool)
    /// - `AUTUMN_HEALTH__CACHE_TTL_MS` → `health.cache_ttl_ms` (u64)
    /// - `AUTUMN_HEALTH__PING_TIMEOUT_MS` → `health.ping_timeout_ms` (u64)
    /// - `AUTUMN_HEALTH__REDIS_READINESS` → `health.redis_readiness` (bool)
    /// - `AUTUMN_HEALTH__DB_READINESS` → `health.db_readiness` (bool)
    ///
    /// # Jobs
    /// - `AUTUMN_JOBS__BACKEND` → `jobs.backend` (`local` / `postgres` / `redis` / `sqlite`)
    /// - `AUTUMN_JOBS__WORKERS` → `jobs.workers` (`usize`)
    /// - `AUTUMN_JOBS__PIN` → `jobs.pin` (comma-separated queue names)
    /// - `AUTUMN_JOBS__MAX_ATTEMPTS` → `jobs.max_attempts` (`u32`)
    /// - `AUTUMN_JOBS__INITIAL_BACKOFF_MS` → `jobs.initial_backoff_ms` (`u64`)
    /// - `AUTUMN_JOBS__MAX_BACKOFF_MS` → `jobs.max_backoff_ms` (`u64`)
    /// - `AUTUMN_JOBS__DEFAULT_TIMEOUT_MS` → `jobs.default_timeout_ms` (`u64`)
    /// - `AUTUMN_JOBS__REDIS__URL` → `jobs.redis.url` (`String`)
    /// - `AUTUMN_JOBS__REDIS__KEY_PREFIX` → `jobs.redis.key_prefix` (`String`)
    /// - `AUTUMN_JOBS__REDIS__VISIBILITY_TIMEOUT_MS` → `jobs.redis.visibility_timeout_ms` (`u64`)
    /// - `AUTUMN_JOBS__REDIS__DEAD_LETTER_LIMIT` → `jobs.redis.dead_letter_limit` (`usize`, `0` = unbounded)
    /// - `AUTUMN_JOBS__TRACKING__TTL_SECS` → `jobs.tracking.ttl_secs` (`u64`)
    /// - `AUTUMN_JOBS__TRACKING__ROUTE_ENABLED` → `jobs.tracking.route_enabled` (`bool`)
    ///
    /// # Outbox (issue #3062)
    /// - `AUTUMN_OUTBOX__ENABLED` → `outbox.enabled` (`bool`)
    /// - `AUTUMN_OUTBOX__POLL_INTERVAL_MS` → `outbox.poll_interval_ms` (`u64`)
    /// - `AUTUMN_OUTBOX__BATCH_SIZE` → `outbox.batch_size` (`usize`)
    /// - `AUTUMN_OUTBOX__MAX_ATTEMPTS` → `outbox.max_attempts` (`u32`)
    /// - `AUTUMN_OUTBOX__INITIAL_BACKOFF_MS` → `outbox.initial_backoff_ms` (`u64`)
    /// - `AUTUMN_OUTBOX__MAX_BACKOFF_MS` → `outbox.max_backoff_ms` (`u64`)
    /// - `AUTUMN_OUTBOX__LEASE_MS` → `outbox.lease_ms` (`u64`)
    /// - `AUTUMN_OUTBOX__RETENTION_MS` → `outbox.retention_ms` (`u64`)
    ///
    /// # Retention (issue #1605)
    /// - `AUTUMN_RETENTION__SWEEP_INTERVAL` → `retention.sweep_interval` (duration `String`)
    /// - `AUTUMN_RETENTION__JOB_HISTORY` → `retention.job_history` (duration `String`)
    /// - `AUTUMN_RETENTION__COMMIT_HOOKS` → `retention.commit_hooks` (duration `String`)
    /// - `AUTUMN_RETENTION__JOB_TRACKING` → `retention.job_tracking` (duration `String`)
    /// - `AUTUMN_RETENTION__IDEMPOTENCY` → `retention.idempotency` (duration `String`)
    /// - `AUTUMN_RETENTION__EXPERIMENT_ASSIGNMENTS` → `retention.experiment_assignments` (duration `String`)
    /// - `AUTUMN_RETENTION__WEBHOOK_REPLAY` → `retention.webhook_replay` (duration `String`)
    /// - `AUTUMN_RETENTION__SESSIONS` → `retention.sessions` (duration `String`)
    /// - `AUTUMN_RETENTION__AUDIT_ARCHIVES` → `retention.audit_archives` (duration `String`)
    /// - `AUTUMN_RETENTION__CUSTOM_DOMAINS` → `retention.custom_domains` (duration `String`)
    ///
    /// # Signed webhooks
    /// - `AUTUMN_SECURITY__WEBHOOKS__REPLAY__BACKEND` -> `security.webhooks.replay.backend` (`memory` / `redis`)
    /// - `AUTUMN_SECURITY__WEBHOOKS__REPLAY__REDIS__URL` -> `security.webhooks.replay.redis.url` (`String`)
    /// - `AUTUMN_SECURITY__WEBHOOKS__REPLAY__REDIS__KEY_PREFIX` -> `security.webhooks.replay.redis.key_prefix` (`String`)
    /// - `AUTUMN_SECURITY__WEBHOOKS__REPLAY__ALLOW_MEMORY_IN_PRODUCTION` -> `security.webhooks.replay.allow_memory_in_production` (`bool`)
    ///
    /// # Cluster
    /// - `AUTUMN_CLUSTER__ENABLED` → `cluster.enabled` (`bool`)
    /// - `AUTUMN_CLUSTER__SECRET` → `cluster.secret` (`SecretString`)
    /// - `AUTUMN_CLUSTER__CLUSTER_NAME` → `cluster.cluster_name` (`String`)
    /// - `AUTUMN_CLUSTER__BIND_ADDR` → `cluster.bind_addr` (`String`)
    /// - `AUTUMN_CLUSTER__ADVERTISE_ADDR` → `cluster.advertise_addr` (`String`)
    /// - `AUTUMN_CLUSTER__SEED_PEERS` → `cluster.seed_peers` (comma-separated addresses)
    /// - `AUTUMN_CLUSTER__NODE_ID` → `cluster.node_id` (`String`)
    /// - `AUTUMN_CLUSTER__PUSH_INTERVAL_MS` → `cluster.push_interval_ms` (`u64`)
    /// - `AUTUMN_CLUSTER__SUSPICION_TIMEOUT_MS` → `cluster.suspicion_timeout_ms` (`u64`)
    /// - `AUTUMN_SHADOW__ENABLED` → `shadow.enabled` (`bool`)
    /// - `AUTUMN_SHADOW__TARGET` → `shadow.target` (`String`)
    /// - `AUTUMN_SHADOW__SAMPLE_RATE` → `shadow.sample_rate` (`f64`)
    /// - `AUTUMN_SHADOW__ROUTES` → `shadow.routes` (comma-separated patterns)
    /// - `AUTUMN_SHADOW__TIMEOUT_MS` → `shadow.timeout_ms` (`u64`)
    /// - `AUTUMN_SHADOW__MAX_IN_FLIGHT` → `shadow.max_in_flight` (`usize`)
    /// - `AUTUMN_SHADOW__MAX_BODY_BYTES` → `shadow.max_body_bytes` (`usize`)
    /// - `AUTUMN_SHADOW__MAX_RECORDS` → `shadow.max_records` (`usize`)
    /// - `AUTUMN_SHADOW__MAX_SAMPLE_BYTES` → `shadow.max_sample_bytes` (`usize`)
    /// - `AUTUMN_FAULT_INJECTION__ENABLED` → `fault_injection.enabled` (`bool`)
    pub fn apply_env_overrides(&mut self) {
        self.apply_env_overrides_with_env(&OsEnv);
    }

    /// Apply environment overrides using the provided env abstraction.
    ///
    /// This does not fail. A value that does not parse leaves the setting as it
    /// is and prints a warning. The loaders, such as
    /// [`load_with_env`](Self::load_with_env), reject such a value for a
    /// security setting (#4065). An `AUTUMN_ROLE` that is not a role name
    /// leaves `role` as it is and prints a warning. A valid preset name is applied
    /// without a check that it is declared. The loaders, such as
    /// [`load_with_env`](Self::load_with_env), reject both. The boot also
    /// stops on a role that does not resolve.
    pub fn apply_env_overrides_with_env(&mut self, env: &dyn Env) {
        let overrides = EnvOverrides::new(env);
        self.apply_overrides(&overrides);
        overrides.finish_with_warnings();
    }

    fn apply_overrides(&mut self, env: &EnvOverrides) {
        self.apply_server_env_overrides_with_env(env);
        self.apply_deploy_env_overrides_with_env(env);
        self.apply_database_env_overrides_with_env(env);
        self.apply_log_env_overrides_with_env(env);
        self.apply_telemetry_env_overrides_with_env(env);
        self.apply_health_env_overrides_with_env(env);
        self.apply_cors_env_overrides_with_env(env);
        self.apply_session_env_overrides_with_env(env);
        self.apply_cache_env_overrides_with_env(env);
        self.apply_channels_env_overrides_with_env(env);
        self.apply_realtime_env_overrides_with_env(env);
        self.apply_jobs_env_overrides_with_env(env);
        self.apply_outbox_env_overrides_with_env(env);
        self.apply_scheduler_env_overrides_with_env(env);
        self.apply_retention_env_overrides_with_env(env);
        self.apply_role_env_overrides_with_env(env);
        self.apply_auth_env_overrides_with_env(env);
        self.apply_security_env_overrides_with_env(env);
        self.apply_bot_protection_env_overrides_with_env(env);
        self.apply_idempotency_env_overrides_with_env(env);
        self.apply_dev_env_overrides_with_env(env);
        self.apply_observability_env_overrides_with_env(env);
        self.apply_cost_env_overrides_with_env(env);
        self.apply_compression_env_overrides_with_env(env);
        self.apply_actuator_env_overrides_with_env(env);
        self.apply_metrics_env_overrides_with_env(env);
        #[cfg(feature = "error-reporting")]
        self.apply_reporting_env_overrides_with_env(env);
        self.apply_failure_capture_env_overrides_with_env(env);
        #[cfg(feature = "storage")]
        self.apply_storage_env_overrides_with_env(env);
        self.apply_backup_env_overrides_with_env(env);
        self.apply_replication_env_overrides_with_env(env);
        #[cfg(feature = "mail")]
        self.apply_mail_env_overrides_with_env(env);
        #[cfg(feature = "maud")]
        self.apply_stories_env_overrides_with_env(env);
        self.apply_resilience_env_overrides_with_env(env);
        self.apply_time_zone_env_overrides_with_env(env);
        #[cfg(feature = "alerts")]
        self.apply_alerts_env_overrides_with_env(env);
        self.apply_tenancy_env_overrides_with_env(env);
        self.apply_cluster_env_overrides_with_env(env);
        self.apply_iroh_env_overrides_with_env(env);
        self.apply_push_env_overrides_with_env(env);
        self.apply_shadow_env_overrides_with_env(env);
        // Only the switch. `allow_in_production` stays in the file, so an
        // environment variable alone cannot turn on faults in prod.
        parse_env_bool(
            env,
            "AUTUMN_FAULT_INJECTION__ENABLED",
            &mut self.fault_injection.enabled,
        );
    }

    /// Web Push (`[push]`) environment overrides.
    ///
    /// The private key is the reason this exists: it is a credential, so the
    /// guide and `PushConfig`'s own docs tell operators to supply it through
    /// `AUTUMN_PUSH__PRIVATE_KEY` rather than commit it. Overrides are applied
    /// only through the explicit per-section methods above, so without this one
    /// that documented deployment path silently leaves push unconfigured —
    /// every send failing `NotConfigured` and the public-key endpoint serving
    /// `503`, with the operator looking at a variable they did set.
    #[cfg(feature = "push")]
    fn apply_push_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        // Not `parse_env_option_secret`, which clears the setting on a blank value. A blank key is
        // usually a secret that failed to interpolate; clearing it would silently disable push and
        // erase the TOML key. Keep it so `load_vapid_key` rejects it at boot, naming the variable.
        if let Ok(value) = env.var("AUTUMN_PUSH__PRIVATE_KEY") {
            self.push.private_key = Some(secrecy::SecretString::from(value));
        }
        parse_env_option_string(env, "AUTUMN_PUSH__PUBLIC_KEY", &mut self.push.public_key);
        parse_env_option_string(env, "AUTUMN_PUSH__SUBJECT", &mut self.push.subject);
        parse_env_option(env, "AUTUMN_PUSH__TTL_SECS", &mut self.push.ttl_secs);
    }

    /// Without the `push` feature, record each `AUTUMN_PUSH__*` variable in
    /// the kept `[push]` table, so [`validate_push`](Self::validate_push)
    /// refuses the boot. A variable the operator set must not be dropped
    /// without a word. The value is not kept: the table records only which
    /// variable set the key, so a private key never reaches the config.
    #[cfg(not(feature = "push"))]
    fn apply_push_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        for (var, key) in PUSH_ENV_KEYS {
            if env.var(var).is_ok() {
                self.push
                    .get_or_insert_with(InertSection::default)
                    .insert(key, toml::Value::String((*var).to_owned()));
            }
        }
    }

    fn apply_shadow_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_bool(env, "AUTUMN_SHADOW__ENABLED", &mut self.shadow.enabled);
        parse_env_option_string(env, "AUTUMN_SHADOW__TARGET", &mut self.shadow.target);
        parse_env(
            env,
            "AUTUMN_SHADOW__SAMPLE_RATE",
            &mut self.shadow.sample_rate,
        );
        // `_non_empty`: an unfilled `AUTUMN_SHADOW__ROUTES=` must not become a one-element
        // allowlist of the empty pattern, which matches no path and silently mirrors nothing.
        parse_env_csv(env, "AUTUMN_SHADOW__ROUTES", &mut self.shadow.routes);
        parse_env(
            env,
            "AUTUMN_SHADOW__TIMEOUT_MS",
            &mut self.shadow.timeout_ms,
        );
        parse_env(
            env,
            "AUTUMN_SHADOW__MAX_IN_FLIGHT",
            &mut self.shadow.max_in_flight,
        );
        parse_env(
            env,
            "AUTUMN_SHADOW__MAX_BODY_BYTES",
            &mut self.shadow.max_body_bytes,
        );
        parse_env(
            env,
            "AUTUMN_SHADOW__MAX_RECORDS",
            &mut self.shadow.max_records,
        );
        parse_env(
            env,
            "AUTUMN_SHADOW__MAX_SAMPLE_BYTES",
            &mut self.shadow.max_sample_bytes,
        );
    }

    fn apply_cluster_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_bool(env, "AUTUMN_CLUSTER__ENABLED", &mut self.cluster.enabled);
        parse_env_option_secret(env, "AUTUMN_CLUSTER__SECRET", &mut self.cluster.secret);
        parse_env_string(
            env,
            "AUTUMN_CLUSTER__CLUSTER_NAME",
            &mut self.cluster.cluster_name,
        );
        parse_env_string(
            env,
            "AUTUMN_CLUSTER__BIND_ADDR",
            &mut self.cluster.bind_addr,
        );
        parse_env_option_string(
            env,
            "AUTUMN_CLUSTER__ADVERTISE_ADDR",
            &mut self.cluster.advertise_addr,
        );
        parse_env_csv(
            env,
            "AUTUMN_CLUSTER__SEED_PEERS",
            &mut self.cluster.seed_peers,
        );
        parse_env_option_string(env, "AUTUMN_CLUSTER__NODE_ID", &mut self.cluster.node_id);
        parse_env(
            env,
            "AUTUMN_CLUSTER__PUSH_INTERVAL_MS",
            &mut self.cluster.push_interval_ms,
        );
        parse_env(
            env,
            "AUTUMN_CLUSTER__SUSPICION_TIMEOUT_MS",
            &mut self.cluster.suspicion_timeout_ms,
        );
        parse_env_choice(
            env,
            "AUTUMN_CLUSTER__TRANSPORT",
            &mut self.cluster.transport,
        );
        parse_env_bool(
            env,
            "AUTUMN_CLUSTER__ACCEPT_ANY_IROH_PEER",
            &mut self.cluster.accept_any_iroh_peer,
        );
    }

    fn apply_iroh_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_bool(env, "AUTUMN_IROH__ENABLED", &mut self.iroh.enabled);
        parse_env(
            env,
            "AUTUMN_IROH__SECRET_KEY_PATH",
            &mut self.iroh.secret_key_path,
        );
        parse_env_string(env, "AUTUMN_IROH__BIND_ADDR", &mut self.iroh.bind_addr);
        // A mode or comma-separated URLs. A mode other than `custom` drops
        // the URLs, so the env can switch a TOML relay list to `n0`.
        if let Ok(value) = env.var("AUTUMN_IROH__RELAY") {
            match super::realtime::read_iroh_relay(&value) {
                Ok((mode, urls)) => {
                    self.iroh.relay = mode;
                    if !urls.is_empty() || mode != super::realtime::IrohRelayMode::Custom {
                        self.iroh.relay_urls = urls;
                    }
                }
                Err(e) => env.invalid("AUTUMN_IROH__RELAY", &value, e),
            }
        }
        parse_env_csv(env, "AUTUMN_IROH__RELAY_URLS", &mut self.iroh.relay_urls);
        parse_env_choice(
            env,
            "AUTUMN_IROH__ADDRESS_LOOKUP",
            &mut self.iroh.address_lookup,
        );
        parse_env_csv(
            env,
            "AUTUMN_IROH__ALLOWED_PEERS",
            &mut self.iroh.allowed_peers,
        );
        parse_env_bool(
            env,
            "AUTUMN_IROH__ALLOW_READABLE_SECRET_KEY",
            &mut self.iroh.allow_readable_secret_key,
        );
        parse_env_bool(
            env,
            "AUTUMN_IROH__ALLOW_HTTP_RELAY",
            &mut self.iroh.allow_http_relay,
        );
        parse_env_bool(env, "AUTUMN_IROH__SERVE_APP", &mut self.iroh.serve_app);
        parse_env_bool(
            env,
            "AUTUMN_IROH__SERVE_APP_TO_ANY_PEER",
            &mut self.iroh.serve_app_to_any_peer,
        );
    }

    fn apply_tenancy_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_bool(env, "AUTUMN_TENANCY__ENABLED", &mut self.tenancy.enabled);
        parse_env_string(env, "AUTUMN_TENANCY__SOURCE", &mut self.tenancy.source);
        parse_env_string(
            env,
            "AUTUMN_TENANCY__HEADER_NAME",
            &mut self.tenancy.header_name,
        );
        if let Ok(val) = env.var("AUTUMN_TENANCY__HEADER_TRUST") {
            if val.is_empty() {
                self.tenancy.header_trust = None;
            } else {
                match val.parse() {
                    Ok(trust) => self.tenancy.header_trust = Some(trust),
                    Err(()) => env.invalid(
                        "AUTUMN_TENANCY__HEADER_TRUST",
                        &val,
                        "expected trusted_proxy or any_client",
                    ),
                }
            }
        }
        parse_env_string(
            env,
            "AUTUMN_TENANCY__SESSION_KEY",
            &mut self.tenancy.session_key,
        );
        parse_env_string(
            env,
            "AUTUMN_TENANCY__JWT_CLAIM",
            &mut self.tenancy.jwt_claim,
        );
        parse_env_option_secret(
            env,
            "AUTUMN_TENANCY__JWT_SECRET",
            &mut self.tenancy.jwt_secret,
        );
        parse_env_option_string(
            env,
            "AUTUMN_TENANCY__JWT_ISSUER",
            &mut self.tenancy.jwt_issuer,
        );
        parse_env_option_string(
            env,
            "AUTUMN_TENANCY__JWT_AUDIENCE",
            &mut self.tenancy.jwt_audience,
        );
        parse_env_option_string(
            env,
            "AUTUMN_TENANCY__BASE_DOMAIN",
            &mut self.tenancy.base_domain,
        );
        parse_env_option_string(
            env,
            "AUTUMN_TENANCY__LOGIN_REDIRECT",
            &mut self.tenancy.login_redirect,
        );
        parse_env_csv(
            env,
            "AUTUMN_TENANCY__PUBLIC_PATHS",
            &mut self.tenancy.public_paths,
        );
        parse_env(
            env,
            "AUTUMN_TENANCY__QUOTA_BYTES",
            &mut self.tenancy.quota_bytes,
        );
        parse_env(
            env,
            "AUTUMN_TENANCY__MAX_CELLS",
            &mut self.tenancy.max_cells,
        );
        parse_env(
            env,
            "AUTUMN_TENANCY__IDLE_TTL_SECS",
            &mut self.tenancy.idle_ttl_secs,
        );
        parse_env(
            env,
            "AUTUMN_TENANCY__MAX_CONCURRENT_REQUESTS",
            &mut self.tenancy.max_concurrent_requests,
        );
        parse_env(
            env,
            "AUTUMN_TENANCY__MAX_DB_CONNECTIONS",
            &mut self.tenancy.max_db_connections,
        );
    }

    #[cfg(feature = "alerts")]
    fn apply_alerts_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_bool(env, "AUTUMN_ALERTS__ENABLED", &mut self.alerts.enabled);
        parse_env_option_string(env, "AUTUMN_ALERTS__EMAIL", &mut self.alerts.email);
        parse_env_option_string(
            env,
            "AUTUMN_ALERTS__WEBHOOK_URL",
            &mut self.alerts.webhook_url,
        );
        parse_env_option_string(
            env,
            "AUTUMN_ALERTS__WEBHOOK_SECRET",
            &mut self.alerts.webhook_secret,
        );
        parse_env_option_string(
            env,
            "AUTUMN_ALERTS__PAGERDUTY_ROUTING_KEY",
            &mut self.alerts.pagerduty_routing_key,
        );
        parse_env_option_string(
            env,
            "AUTUMN_ALERTS__PAGERDUTY_URL",
            &mut self.alerts.pagerduty_url,
        );
        parse_env_option_string(
            env,
            "AUTUMN_ALERTS__SLACK_WEBHOOK_URL",
            &mut self.alerts.slack_webhook_url,
        );
        parse_env_option_string(
            env,
            "AUTUMN_ALERTS__DISCORD_WEBHOOK_URL",
            &mut self.alerts.discord_webhook_url,
        );
        // Per-channel severity routing: `all` or `critical`.
        parse_env(
            env,
            "AUTUMN_ALERTS__PAGERDUTY_SEVERITIES",
            &mut self.alerts.pagerduty_severities,
        );
        parse_env(
            env,
            "AUTUMN_ALERTS__SLACK_SEVERITIES",
            &mut self.alerts.slack_severities,
        );
        parse_env(
            env,
            "AUTUMN_ALERTS__DISCORD_SEVERITIES",
            &mut self.alerts.discord_severities,
        );
        parse_env_bool(
            env,
            "AUTUMN_ALERTS__CUSTOM_CHANNEL",
            &mut self.alerts.custom_channel,
        );
        parse_env(
            env,
            "AUTUMN_ALERTS__DEDUP_WINDOW_SECS",
            &mut self.alerts.dedup_window_secs,
        );
        parse_env(
            env,
            "AUTUMN_ALERTS__HEALTH_GRACE_SECS",
            &mut self.alerts.health_grace_secs,
        );
        parse_env(
            env,
            "AUTUMN_ALERTS__ERROR_RATE_THRESHOLD",
            &mut self.alerts.error_rate_threshold,
        );
        parse_env(
            env,
            "AUTUMN_ALERTS__ERROR_RATE_MIN_REQUESTS",
            &mut self.alerts.error_rate_min_requests,
        );
        parse_env(
            env,
            "AUTUMN_ALERTS__EVAL_INTERVAL_SECS",
            &mut self.alerts.eval_interval_secs,
        );
    }

    fn apply_time_zone_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_string(
            env,
            "AUTUMN_TIME_ZONE__IDENTIFIER",
            &mut self.time_zone.identifier,
        );
    }

    #[cfg(feature = "error-reporting")]
    fn apply_reporting_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_bool(
            env,
            "AUTUMN_REPORTING__ENABLED",
            &mut self.reporting.enabled,
        );
        parse_env(
            env,
            "AUTUMN_REPORTING__SAMPLE_RATE",
            &mut self.reporting.sample_rate,
        );
    }

    fn apply_failure_capture_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_bool(
            env,
            "AUTUMN_FAILURE_CAPTURE__ENABLED",
            &mut self.failure_capture.enabled,
        );
        parse_env_string(
            env,
            "AUTUMN_FAILURE_CAPTURE__DIR",
            &mut self.failure_capture.dir,
        );
        parse_env(
            env,
            "AUTUMN_FAILURE_CAPTURE__MAX_BODY_BYTES",
            &mut self.failure_capture.max_body_bytes,
        );
        parse_env(
            env,
            "AUTUMN_FAILURE_CAPTURE__MAX_CAPSULE_BYTES",
            &mut self.failure_capture.max_capsule_bytes,
        );
        parse_env(
            env,
            "AUTUMN_FAILURE_CAPTURE__MAX_CAPSULES",
            &mut self.failure_capture.max_capsules,
        );
    }

    fn apply_dev_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_string(
            env,
            "AUTUMN_DEV__INSPECTOR_PATH",
            &mut self.dev.inspector_path,
        );
        parse_env(
            env,
            "AUTUMN_DEV__INSPECTOR_CAPACITY",
            &mut self.dev.inspector_capacity,
        );
        parse_env(
            env,
            "AUTUMN_DEV__INSPECTOR_N_PLUS_ONE_THRESHOLD",
            &mut self.dev.inspector_n_plus_one_threshold,
        );
        parse_env_bool(env, "AUTUMN_DEV__DEVTOOLS", &mut self.dev.devtools);
        parse_env(
            env,
            "AUTUMN_DEV__DEVTOOLS_SQL_PARAMS",
            &mut self.dev.devtools_sql_params,
        );
        parse_env_csv(
            env,
            "AUTUMN_DEV__DEVTOOLS_ALLOWED_HOSTS",
            &mut self.dev.devtools_allowed_hosts,
        );
        parse_env_csv_allow_list(
            env,
            "AUTUMN_DEV__DEVTOOLS_EXTENSION_IDS",
            &mut self.dev.devtools_extension_ids,
        );
    }

    fn apply_compression_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_bool(
            env,
            "AUTUMN_COMPRESSION__ENABLED",
            &mut self.compression.enabled,
        );
    }

    fn apply_cost_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_bool(env, "AUTUMN_COST__ENABLED", &mut self.cost.enabled);
        parse_env_option(
            env,
            "AUTUMN_COST__DEFER_THRESHOLD",
            &mut self.cost.defer_threshold,
        );
        parse_env(
            env,
            "AUTUMN_COST__DEFER_RECHECK_SECS",
            &mut self.cost.defer_recheck_secs,
        );
        parse_env(env, "AUTUMN_COST__MAX_TENANTS", &mut self.cost.max_tenants);
        parse_env(
            env,
            "AUTUMN_COST__SIGNAL_REFRESH_SECS",
            &mut self.cost.signal_refresh_secs,
        );
    }

    fn apply_observability_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_option_bool(
            env,
            "AUTUMN_OBSERVABILITY__SERVER_TIMING",
            &mut self.observability.server_timing,
        );
    }

    #[cfg(feature = "maud")]
    fn apply_stories_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_bool(env, "AUTUMN_STORIES__ENABLED", &mut self.stories.enabled);
    }

    fn apply_actuator_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_string(env, "AUTUMN_ACTUATOR__PREFIX", &mut self.actuator.prefix);
        parse_env_bool(
            env,
            "AUTUMN_ACTUATOR__SENSITIVE",
            &mut self.actuator.sensitive,
        );
        parse_env_bool(
            env,
            "AUTUMN_ACTUATOR__PROMETHEUS",
            &mut self.actuator.prometheus,
        );
    }

    fn apply_metrics_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env(
            env,
            "AUTUMN_METRICS__MAX_SERIES_PER_METRIC",
            &mut self.metrics.max_series_per_metric,
        );
        parse_env(
            env,
            "AUTUMN_METRICS__MAX_INSTRUMENTS",
            &mut self.metrics.max_instruments,
        );
        parse_env(
            env,
            "AUTUMN_METRICS__MAX_LABELS_PER_SERIES",
            &mut self.metrics.max_labels_per_series,
        );
    }

    fn apply_idempotency_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_option_bool(
            env,
            "AUTUMN_IDEMPOTENCY__ENABLED",
            &mut self.idempotency.enabled,
        );
        if let Ok(val) = env.var("AUTUMN_IDEMPOTENCY__BACKEND") {
            match IdempotencyBackend::from_env_value(&val) {
                Some(backend) => self.idempotency.backend = backend,
                None => eprintln!(
                    "Warning: unrecognised AUTUMN_IDEMPOTENCY__BACKEND value {val:?}; ignoring"
                ),
            }
        }
        parse_env(
            env,
            "AUTUMN_IDEMPOTENCY__TTL_SECS",
            &mut self.idempotency.ttl_secs,
        );
        parse_env(
            env,
            "AUTUMN_IDEMPOTENCY__IN_FLIGHT_TTL_SECS",
            &mut self.idempotency.in_flight_ttl_secs,
        );
        parse_env_bool(
            env,
            "AUTUMN_IDEMPOTENCY__ALLOW_MEMORY_IN_PRODUCTION",
            &mut self.idempotency.allow_memory_in_production,
        );
        parse_env_string(
            env,
            "AUTUMN_IDEMPOTENCY__REDIS__URL",
            self.idempotency.redis.url.get_or_insert_with(String::new),
        );
        parse_env_string(
            env,
            "AUTUMN_IDEMPOTENCY__REDIS__KEY_PREFIX",
            &mut self.idempotency.redis.key_prefix,
        );
    }

    /// `[server.admission]` env overrides (issue #3068).
    fn apply_admission_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        let admission = &mut self.server.admission;
        parse_env(env, "AUTUMN_SERVER__ADMISSION__MODE", &mut admission.mode);
        parse_env(
            env,
            "AUTUMN_SERVER__ADMISSION__ALGORITHM",
            &mut admission.algorithm,
        );
        parse_env(
            env,
            "AUTUMN_SERVER__ADMISSION__MIN_LIMIT",
            &mut admission.min_limit,
        );
        parse_env_option(
            env,
            "AUTUMN_SERVER__ADMISSION__MAX_LIMIT",
            &mut admission.max_limit,
        );
        parse_env(
            env,
            "AUTUMN_SERVER__ADMISSION__INITIAL_LIMIT",
            &mut admission.initial_limit,
        );
        parse_env(
            env,
            "AUTUMN_SERVER__ADMISSION__LATENCY_THRESHOLD_MS",
            &mut admission.latency_threshold_ms,
        );
        parse_env_bool(
            env,
            "AUTUMN_SERVER__ADMISSION__TRUST_CRITICALITY_HEADER",
            &mut admission.trust_criticality_header,
        );
        parse_env(
            env,
            "AUTUMN_SERVER__ADMISSION__PARTITIONS__DEFAULT",
            &mut admission.partitions.default,
        );
        parse_env(
            env,
            "AUTUMN_SERVER__ADMISSION__PARTITIONS__SHEDDABLE",
            &mut admission.partitions.sheddable,
        );
    }

    /// `[server.http]` connection limits (issue #3065).
    fn apply_server_http_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        let http = &mut self.server.http;
        parse_env_option(
            env,
            "AUTUMN_SERVER__HTTP__HEADER_READ_TIMEOUT_MS",
            &mut http.header_read_timeout_ms,
        );
        parse_env_option(
            env,
            "AUTUMN_SERVER__HTTP__KEEP_ALIVE_TIMEOUT_MS",
            &mut http.keep_alive_timeout_ms,
        );
        parse_env_option(
            env,
            "AUTUMN_SERVER__HTTP__MAX_HEADER_BYTES",
            &mut http.max_header_bytes,
        );
        parse_env_option(
            env,
            "AUTUMN_SERVER__HTTP__HTTP2_MAX_CONCURRENT_STREAMS",
            &mut http.http2_max_concurrent_streams,
        );
        parse_env_option(
            env,
            "AUTUMN_SERVER__HTTP__MAX_CONNECTIONS",
            &mut http.max_connections,
        );
    }

    fn apply_server_http3_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        let h3 = &mut self.server.http3;
        parse_env_bool(env, "AUTUMN_SERVER__HTTP3__ENABLED", &mut h3.enabled);
        parse_env_option(env, "AUTUMN_SERVER__HTTP3__PORT", &mut h3.port);
        parse_env(
            env,
            "AUTUMN_SERVER__HTTP3__MAX_IDLE_TIMEOUT_SECS",
            &mut h3.max_idle_timeout_secs,
        );
        parse_env(
            env,
            "AUTUMN_SERVER__HTTP3__MAX_CONCURRENT_BIDI_STREAMS",
            &mut h3.max_concurrent_bidi_streams,
        );
        parse_env(
            env,
            "AUTUMN_SERVER__HTTP3__ALT_SVC_MAX_AGE",
            &mut h3.alt_svc_max_age,
        );
    }

    pub(super) fn apply_server_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env(env, "AUTUMN_SERVER__PORT", &mut self.server.port);
        self.apply_server_http_env_overrides_with_env(env);
        parse_env_string(env, "AUTUMN_SERVER__HOST", &mut self.server.host);
        parse_env(
            env,
            "AUTUMN_SERVER__SHUTDOWN_TIMEOUT_SECS",
            &mut self.server.shutdown_timeout_secs,
        );
        parse_env(
            env,
            "AUTUMN_SERVER__PRESTOP_GRACE_SECS",
            &mut self.server.prestop_grace_secs,
        );
        parse_env(
            env,
            "AUTUMN_SERVER__UPGRADE__ENABLED",
            &mut self.server.upgrade.enabled,
        );
        parse_env(
            env,
            "AUTUMN_SERVER__UPGRADE__READY_TIMEOUT_SECS",
            &mut self.server.upgrade.ready_timeout_secs,
        );
        parse_env_option(
            env,
            "AUTUMN_SERVER__TIMEOUTS__REQUEST_TIMEOUT_MS",
            &mut self.server.timeouts.request_timeout_ms,
        );
        parse_env_bool(
            env,
            "AUTUMN_SERVER__TIMEOUTS__ACCEPT_DEADLINE_HEADER",
            &mut self.server.timeouts.accept_deadline_header,
        );
        parse_env_option_string(
            env,
            "AUTUMN_SERVER__UNIX_SOCKET",
            &mut self.server.unix_socket,
        );
        parse_env_option(
            env,
            "AUTUMN_SERVER__MAX_CONCURRENT_REQUESTS",
            &mut self.server.max_concurrent_requests,
        );
        parse_env_bool(
            env,
            "AUTUMN_SERVER__STRICT_CONFIG",
            &mut self.server.strict_config,
        );
        parse_env_option_string(
            env,
            "AUTUMN_SERVER__CAPACITY_CONTRACT",
            &mut self.server.capacity_contract,
        );
        self.apply_admission_env_overrides_with_env(env);
        self.apply_server_http3_env_overrides_with_env(env);

        // Materialize `[server.tls]` when any of its env keys is set, so an env-only deployment can
        // enable HTTPS. A half-set cert/key pair is caught by startup validation.
        let tls_cert = env.var("AUTUMN_SERVER__TLS__CERT_PATH").ok();
        let tls_key = env.var("AUTUMN_SERVER__TLS__KEY_PATH").ok();
        let tls_reload = env.var("AUTUMN_SERVER__TLS__RELOAD_INTERVAL_SECS").ok();
        let tls_handshake = env.var("AUTUMN_SERVER__TLS__HANDSHAKE_TIMEOUT_SECS").ok();
        let tls_key_exchange = env.var("AUTUMN_SERVER__TLS__KEY_EXCHANGE").is_ok();
        if tls_cert.is_some()
            || tls_key.is_some()
            || tls_reload.is_some()
            || tls_handshake.is_some()
            || tls_key_exchange
        {
            let tls = self.server.tls.get_or_insert_with(TlsConfig::empty_for_env);
            if let Some(cert) = tls_cert {
                tls.cert_path = Some(PathBuf::from(cert));
            }
            if let Some(key) = tls_key {
                tls.key_path = Some(PathBuf::from(key));
            }
            if let Some(reload) = tls_reload {
                match reload.trim().parse() {
                    Ok(secs) => tls.reload_interval_secs = secs,
                    Err(e) => env.invalid("AUTUMN_SERVER__TLS__RELOAD_INTERVAL_SECS", &reload, e),
                }
            }
            if let Some(handshake) = tls_handshake {
                match handshake.trim().parse() {
                    Ok(secs) => tls.handshake_timeout_secs = secs,
                    Err(e) => {
                        env.invalid("AUTUMN_SERVER__TLS__HANDSHAKE_TIMEOUT_SECS", &handshake, e);
                    }
                }
            }
            parse_env_choice(
                env,
                "AUTUMN_SERVER__TLS__KEY_EXCHANGE",
                &mut tls.key_exchange,
            );
        }
    }

    fn apply_deploy_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        apply_deploy_env_overrides(&mut self.deploy, env);
    }

    /// `database.mmap_size` and `database.cache_size_kib`.
    fn apply_sqlite_tuning_env_overrides(&mut self, env: &EnvOverrides) {
        parse_env(
            env,
            "AUTUMN_DATABASE__MMAP_SIZE",
            &mut self.database.mmap_size,
        );
        parse_env(
            env,
            "AUTUMN_DATABASE__CACHE_SIZE_KIB",
            &mut self.database.cache_size_kib,
        );
    }

    /// `database.replica_max_lag_ms` and `database.warn_on_pooler` (issue #3065).
    fn apply_replica_lag_and_pooler_env_overrides(&mut self, env: &EnvOverrides) {
        parse_env_option(
            env,
            "AUTUMN_DATABASE__REPLICA_MAX_LAG_MS",
            &mut self.database.replica_max_lag_ms,
        );
        parse_env_bool(
            env,
            "AUTUMN_DATABASE__WARN_ON_POOLER",
            &mut self.database.warn_on_pooler,
        );
    }

    fn apply_database_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        if let Ok(val) = env.var("AUTUMN_DATABASE__URL") {
            self.database.url = Some(val);
            self.database.primary_url = None;
        }
        parse_env_option_string(
            env,
            "AUTUMN_DATABASE__PRIMARY_URL",
            &mut self.database.primary_url,
        );
        parse_env_option_string(
            env,
            "AUTUMN_DATABASE__REPLICA_URL",
            &mut self.database.replica_url,
        );
        parse_env(
            env,
            "AUTUMN_DATABASE__POOL_SIZE",
            &mut self.database.pool_size,
        );
        parse_env_option(
            env,
            "AUTUMN_DATABASE__PRIMARY_POOL_SIZE",
            &mut self.database.primary_pool_size,
        );
        parse_env_option(
            env,
            "AUTUMN_DATABASE__REPLICA_POOL_SIZE",
            &mut self.database.replica_pool_size,
        );
        parse_env(
            env,
            "AUTUMN_DATABASE__REPLICA_FALLBACK",
            &mut self.database.replica_fallback,
        );
        parse_env(
            env,
            "AUTUMN_DATABASE__READ_YOUR_WRITES",
            &mut self.database.read_your_writes,
        );
        parse_env(
            env,
            "AUTUMN_DATABASE__PIN_AFTER_WRITE_SECS",
            &mut self.database.pin_after_write_secs,
        );
        self.apply_replica_lag_and_pooler_env_overrides(env);
        self.apply_sqlite_tuning_env_overrides(env);
        parse_env(
            env,
            "AUTUMN_DATABASE__CONNECT_TIMEOUT_SECS",
            &mut self.database.connect_timeout_secs,
        );
        parse_env(
            env,
            "AUTUMN_DATABASE__STARTUP_WAIT_SECS",
            &mut self.database.startup_wait_secs,
        );
        parse_env_option_bool(
            env,
            "AUTUMN_DATABASE__AUTO_MIGRATE",
            &mut self.database.auto_migrate,
        );
        parse_env_bool(
            env,
            "AUTUMN_DATABASE__AUTO_MIGRATE_IN_PRODUCTION",
            &mut self.database.auto_migrate_in_production,
        );
        parse_env_bool(
            env,
            "AUTUMN_DATABASE__DIRECTORY_SHARD_ROUTER",
            &mut self.database.directory_shard_router,
        );
        parse_env_option_duration(
            env,
            "AUTUMN_DATABASE__STATEMENT_TIMEOUT",
            &mut self.database.statement_timeout,
        );
        parse_env_option_duration(
            env,
            "AUTUMN_DATABASE__IDLE_IN_TRANSACTION_TIMEOUT",
            &mut self.database.idle_in_transaction_timeout,
        );
        // An empty value is ignored here, as `autumn migrate` ignores it.
        let mut lock_timeout = Some(self.database.migration_lock_timeout);
        parse_env_option_duration(
            env,
            "AUTUMN_DATABASE__MIGRATION_LOCK_TIMEOUT",
            &mut lock_timeout,
        );
        if let Some(timeout) = lock_timeout {
            self.database.migration_lock_timeout = timeout;
        }
        parse_env(
            env,
            "AUTUMN_DATABASE__MIGRATION_LOCK_RETRIES",
            &mut self.database.migration_lock_retries,
        );
        self.apply_shard_env_overrides(env);
        crate::db_roles::apply_env_overrides(&mut self.database.roles, env);
        self.apply_fleet_env_overrides(env);
    }

    /// Apply `AUTUMN_DATABASE__FLEET__*` overrides (ADR 0019).
    ///
    /// With no `[database.fleet]` in TOML, setting both `..._MODE` and
    /// `..._ROOT` creates one; the other keys then adjust it.
    fn apply_fleet_env_overrides(&mut self, env: &EnvOverrides) {
        if self.database.fleet.is_none() {
            let mode = env.var("AUTUMN_DATABASE__FLEET__MODE").ok();
            let root = env.var("AUTUMN_DATABASE__FLEET__ROOT").ok();
            let (Some(mode), Some(root)) = (mode, root) else {
                return;
            };
            let Ok(mode) = mode.parse::<crate::fleet_layout::FleetMode>() else {
                eprintln!("Warning: AUTUMN_DATABASE__FLEET__MODE={mode:?} is not valid, ignoring");
                return;
            };
            self.database.fleet = Some(default_fleet_section(mode, root));
        }
        let Some(fleet) = self.database.fleet.as_mut() else {
            return;
        };
        parse_env(env, "AUTUMN_DATABASE__FLEET__MODE", &mut fleet.mode);
        parse_env(env, "AUTUMN_DATABASE__FLEET__ROOT", &mut fleet.root);
        parse_env_option_string(env, "AUTUMN_DATABASE__FLEET__PATH", &mut fleet.path);
        parse_env(env, "AUTUMN_DATABASE__FLEET__MAX_OPEN", &mut fleet.max_open);
        parse_env(
            env,
            "AUTUMN_DATABASE__FLEET__MAX_OPEN_POLICY",
            &mut fleet.max_open_policy,
        );
        let budget = &mut fleet.max_resident_bytes;
        parse_env(env, "AUTUMN_DATABASE__FLEET__MAX_RESIDENT_BYTES", budget);
        let mut residency = Some(fleet.min_residency);
        parse_env_option_duration(env, "AUTUMN_DATABASE__FLEET__MIN_RESIDENCY", &mut residency);
        fleet.min_residency = residency.unwrap_or_else(default_fleet_min_residency);
        parse_env(
            env,
            "AUTUMN_DATABASE__FLEET__POOL_SIZE",
            &mut fleet.pool_size,
        );
        parse_env_option_bool(
            env,
            "AUTUMN_DATABASE__FLEET__CREATE_ON_DEMAND",
            &mut fleet.create_on_demand,
        );
        parse_env(
            env,
            "AUTUMN_DATABASE__FLEET__IDLE_CLOSE_SECS",
            &mut fleet.idle_close_secs,
        );
        parse_env_bool(
            env,
            "AUTUMN_DATABASE__FLEET__RESTORE_MISSING",
            &mut fleet.restore_missing,
        );
        apply_fleet_replica_env_overrides(fleet, env);
        // Setting `..._OWNER` creates the ownership section.
        if fleet.ownership.is_none() {
            if let Ok(owner) = env.var("AUTUMN_DATABASE__FLEET__OWNERSHIP__OWNER") {
                fleet.ownership = Some(FleetOwnershipConfig {
                    owner,
                    slots: Vec::new(),
                    lease_secs: default_fleet_lease_secs(),
                });
            } else if env.var("AUTUMN_DATABASE__FLEET__OWNERSHIP__SLOTS").is_ok()
                || env
                    .var("AUTUMN_DATABASE__FLEET__OWNERSHIP__LEASE_SECS")
                    .is_ok()
            {
                eprintln!(
                    "Warning: AUTUMN_DATABASE__FLEET__OWNERSHIP__* is set without \
                     AUTUMN_DATABASE__FLEET__OWNERSHIP__OWNER or a [database.fleet.ownership] \
                     section, ignoring"
                );
            }
        }
        let Some(ownership) = fleet.ownership.as_mut() else {
            return;
        };
        parse_env_string(
            env,
            "AUTUMN_DATABASE__FLEET__OWNERSHIP__OWNER",
            &mut ownership.owner,
        );
        // Comma-separated `N` and `A-B` entries, e.g. "0-8191,9000".
        if let Ok(slots) = env.var("AUTUMN_DATABASE__FLEET__OWNERSHIP__SLOTS") {
            ownership.slots = slots
                .split(',')
                .map(str::trim)
                .filter(|token| !token.is_empty())
                .map(|token| SlotSpec::Range(token.to_owned()))
                .collect();
        }
        parse_env(
            env,
            "AUTUMN_DATABASE__FLEET__OWNERSHIP__LEASE_SECS",
            &mut ownership.lease_secs,
        );
    }

    /// Apply `AUTUMN_DATABASE__SHARDS__{i}__*` environment overrides.
    ///
    /// The [`Env`] abstraction can only probe known keys, so shard entries
    /// are addressed positionally: index `i` corresponds to the i-th
    /// `[[database.shards]]` entry in declaration order. Existing entries
    /// can have individual fields overridden; a brand-new entry is appended
    /// when both `__NAME` and `__PRIMARY_URL` are provided for the next
    /// free index. Probing stops at the first index that neither exists in
    /// TOML nor defines a complete new shard (bounded at 64).
    fn apply_shard_env_overrides(&mut self, env: &EnvOverrides) {
        const MAX_ENV_SHARDS: usize = 64;
        for i in 0..MAX_ENV_SHARDS {
            let key = |field: &str| format!("AUTUMN_DATABASE__SHARDS__{i}__{field}");
            if i >= self.database.shards.len() {
                let (Ok(name), Ok(primary_url)) =
                    (env.var(&key("NAME")), env.var(&key("PRIMARY_URL")))
                else {
                    break;
                };
                self.database.shards.push(ShardConfig {
                    name,
                    primary_url,
                    slots: None,
                    replica_url: None,
                    primary_pool_size: None,
                    replica_pool_size: None,
                    replica_fallback: None,
                });
            }
            let shard = &mut self.database.shards[i];
            parse_env_string(env, &key("NAME"), &mut shard.name);
            parse_env_string(env, &key("PRIMARY_URL"), &mut shard.primary_url);
            // Comma-separated indices and/or "A-B" ranges, e.g. "0-15,40,62-63".
            if let Ok(val) = env.var(&key("SLOTS")) {
                shard.slots = Some(
                    val.split(',')
                        .map(|token| SlotSpec::Range(token.trim().to_owned()))
                        .collect(),
                );
            }
            parse_env_option_string(env, &key("REPLICA_URL"), &mut shard.replica_url);
            parse_env_option(env, &key("PRIMARY_POOL_SIZE"), &mut shard.primary_pool_size);
            parse_env_option(env, &key("REPLICA_POOL_SIZE"), &mut shard.replica_pool_size);
            parse_env_option(env, &key("REPLICA_FALLBACK"), &mut shard.replica_fallback);
        }
    }

    fn apply_log_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_string(env, "AUTUMN_LOG__LEVEL", &mut self.log.level);
        parse_env_bool(env, "AUTUMN_LOG__ACCESS_LOG", &mut self.log.access_log);
        parse_env_csv(
            env,
            "AUTUMN_LOG__ACCESS_LOG_EXCLUDE",
            &mut self.log.access_log_exclude,
        );
        parse_env_bool(env, "AUTUMN_LOG__BUFFERED", &mut self.log.buffered);
        if let Ok(val) = env.var("AUTUMN_LOG__FORMAT") {
            match val.as_str() {
                "Auto" => self.log.format = LogFormat::Auto,
                "Pretty" => self.log.format = LogFormat::Pretty,
                "Json" => self.log.format = LogFormat::Json,
                _ => env.invalid("AUTUMN_LOG__FORMAT", &val, "expected Auto, Pretty, or Json"),
            }
        }
    }

    fn apply_telemetry_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_bool(
            env,
            "AUTUMN_TELEMETRY__ENABLED",
            &mut self.telemetry.enabled,
        );
        parse_env_string(
            env,
            "AUTUMN_TELEMETRY__SERVICE_NAME",
            &mut self.telemetry.service_name,
        );
        parse_env_option_string(
            env,
            "AUTUMN_TELEMETRY__SERVICE_NAMESPACE",
            &mut self.telemetry.service_namespace,
        );
        parse_env_string(
            env,
            "AUTUMN_TELEMETRY__SERVICE_VERSION",
            &mut self.telemetry.service_version,
        );
        parse_env_string(
            env,
            "AUTUMN_TELEMETRY__ENVIRONMENT",
            &mut self.telemetry.environment,
        );
        parse_env_option_string(
            env,
            "AUTUMN_TELEMETRY__OTLP_ENDPOINT",
            &mut self.telemetry.otlp_endpoint,
        );
        if let Ok(val) = env.var("AUTUMN_TELEMETRY__PROTOCOL") {
            match TelemetryProtocol::from_env_value(&val) {
                Some(protocol) => self.telemetry.protocol = protocol,
                None => env.invalid(
                    "AUTUMN_TELEMETRY__PROTOCOL",
                    &val,
                    "expected Grpc or HttpProtobuf",
                ),
            }
        }
        parse_env_bool(env, "AUTUMN_TELEMETRY__STRICT", &mut self.telemetry.strict);
        if let Ok(val) = env.var("AUTUMN_TELEMETRY__SAMPLE_RATIO") {
            match val.trim().parse::<f64>() {
                Ok(ratio) => self.telemetry.sample_ratio = ratio,
                Err(_) => eprintln!(
                    "Warning: AUTUMN_TELEMETRY__SAMPLE_RATIO={val:?} is not a number, ignoring"
                ),
            }
        }
    }

    fn apply_health_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_string(env, "AUTUMN_HEALTH__PATH", &mut self.health.path);
        parse_env_string(env, "AUTUMN_HEALTH__LIVE_PATH", &mut self.health.live_path);
        parse_env_string(
            env,
            "AUTUMN_HEALTH__READY_PATH",
            &mut self.health.ready_path,
        );
        parse_env_string(
            env,
            "AUTUMN_HEALTH__STARTUP_PATH",
            &mut self.health.startup_path,
        );
        parse_env_bool(env, "AUTUMN_HEALTH__DETAILED", &mut self.health.detailed);
        parse_env_bool(env, "AUTUMN_HEALTH__ENABLED", &mut self.health.enabled);
        parse_env(
            env,
            "AUTUMN_HEALTH__CACHE_TTL_MS",
            &mut self.health.cache_ttl_ms,
        );
        parse_env(
            env,
            "AUTUMN_HEALTH__PING_TIMEOUT_MS",
            &mut self.health.ping_timeout_ms,
        );
        parse_env_bool(
            env,
            "AUTUMN_HEALTH__REDIS_READINESS",
            &mut self.health.redis_readiness,
        );
        parse_env_bool(
            env,
            "AUTUMN_HEALTH__DB_READINESS",
            &mut self.health.db_readiness,
        );
    }

    fn apply_cors_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_csv(
            env,
            "AUTUMN_CORS__ALLOWED_ORIGINS",
            &mut self.cors.allowed_origins,
        );
        parse_env_csv(
            env,
            "AUTUMN_CORS__ALLOWED_METHODS",
            &mut self.cors.allowed_methods,
        );
        parse_env_csv(
            env,
            "AUTUMN_CORS__ALLOWED_HEADERS",
            &mut self.cors.allowed_headers,
        );
        parse_env_bool(
            env,
            "AUTUMN_CORS__ALLOW_CREDENTIALS",
            &mut self.cors.allow_credentials,
        );
        parse_env(
            env,
            "AUTUMN_CORS__MAX_AGE_SECS",
            &mut self.cors.max_age_secs,
        );
    }

    fn apply_session_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_string(
            env,
            "AUTUMN_SESSION__COOKIE_NAME",
            &mut self.session.cookie_name,
        );
        if let Ok(val) = env.var("AUTUMN_SESSION__BACKEND") {
            match crate::session::SessionBackend::from_env_value(&val) {
                Some(backend) => self.session.backend = backend,
                None => env.invalid("AUTUMN_SESSION__BACKEND", &val, "expected memory or redis"),
            }
        }
        parse_env(
            env,
            "AUTUMN_SESSION__MAX_AGE_SECS",
            &mut self.session.max_age_secs,
        );
        parse_env_bool(env, "AUTUMN_SESSION__SECURE", &mut self.session.secure);
        parse_env_string(
            env,
            "AUTUMN_SESSION__SAME_SITE",
            &mut self.session.same_site,
        );
        parse_env_bool(
            env,
            "AUTUMN_SESSION__HTTP_ONLY",
            &mut self.session.http_only,
        );
        parse_env_string(env, "AUTUMN_SESSION__PATH", &mut self.session.path);
        parse_env_bool(
            env,
            "AUTUMN_SESSION__ALLOW_MEMORY_IN_PRODUCTION",
            &mut self.session.allow_memory_in_production,
        );
        parse_env_option_string(
            env,
            "AUTUMN_SESSION__REDIS__URL",
            &mut self.session.redis.url,
        );
        parse_env_string(
            env,
            "AUTUMN_SESSION__REDIS__KEY_PREFIX",
            &mut self.session.redis.key_prefix,
        );
    }

    fn apply_cache_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        if let Ok(val) = env.var("AUTUMN_CACHE__BACKEND") {
            match CacheBackend::from_env_value(&val) {
                Some(backend) => self.cache.backend = backend,
                None => env.invalid("AUTUMN_CACHE__BACKEND", &val, "expected memory or redis"),
            }
        }
        parse_env_option_string(env, "AUTUMN_CACHE__REDIS__URL", &mut self.cache.redis.url);
        parse_env_string(
            env,
            "AUTUMN_CACHE__REDIS__KEY_PREFIX",
            &mut self.cache.redis.key_prefix,
        );
    }

    pub(super) fn apply_realtime_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        let realtime = &mut self.realtime;
        parse_env_option(
            env,
            "AUTUMN_REALTIME__MAX_CONNECTIONS",
            &mut realtime.max_connections,
        );
        parse_env_option(
            env,
            "AUTUMN_REALTIME__MAX_MESSAGE_BYTES",
            &mut realtime.max_message_bytes,
        );
        parse_env_option(
            env,
            "AUTUMN_REALTIME__PING_INTERVAL_MS",
            &mut realtime.ping_interval_ms,
        );
        parse_env_option(
            env,
            "AUTUMN_REALTIME__IDLE_TIMEOUT_MS",
            &mut realtime.idle_timeout_ms,
        );
    }

    fn apply_channels_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        if let Ok(val) = env.var("AUTUMN_CHANNELS__BACKEND") {
            match ChannelBackend::from_env_value(&val) {
                Some(backend) => self.channels.backend = backend,
                None => env.invalid(
                    "AUTUMN_CHANNELS__BACKEND",
                    &val,
                    "expected in_process or redis",
                ),
            }
        }
        parse_env(
            env,
            "AUTUMN_CHANNELS__CAPACITY",
            &mut self.channels.capacity,
        );
        parse_env(
            env,
            "AUTUMN_CHANNELS__REPLAY_BUFFER",
            &mut self.channels.replay_buffer,
        );
        parse_env_option_string(
            env,
            "AUTUMN_CHANNELS__REDIS__URL",
            &mut self.channels.redis.url,
        );
        parse_env_string(
            env,
            "AUTUMN_CHANNELS__REDIS__KEY_PREFIX",
            &mut self.channels.redis.key_prefix,
        );
    }

    pub(super) fn apply_jobs_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_job_backend(env, &mut self.jobs.backend);
        parse_env(env, "AUTUMN_JOBS__WORKERS", &mut self.jobs.workers);
        if let Ok(val) = env.var("AUTUMN_JOBS__PIN") {
            self.jobs.pin = val
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
        }
        parse_env(
            env,
            "AUTUMN_JOBS__MAX_ATTEMPTS",
            &mut self.jobs.max_attempts,
        );
        parse_env(
            env,
            "AUTUMN_JOBS__INITIAL_BACKOFF_MS",
            &mut self.jobs.initial_backoff_ms,
        );
        parse_env(
            env,
            "AUTUMN_JOBS__MAX_BACKOFF_MS",
            &mut self.jobs.max_backoff_ms,
        );
        parse_env(
            env,
            "AUTUMN_JOBS__DEFAULT_TIMEOUT_MS",
            &mut self.jobs.default_timeout_ms,
        );
        parse_env_option_string(env, "AUTUMN_JOBS__REDIS__URL", &mut self.jobs.redis.url);
        parse_env_string(
            env,
            "AUTUMN_JOBS__REDIS__KEY_PREFIX",
            &mut self.jobs.redis.key_prefix,
        );
        parse_env(
            env,
            "AUTUMN_JOBS__REDIS__VISIBILITY_TIMEOUT_MS",
            &mut self.jobs.redis.visibility_timeout_ms,
        );
        parse_env(
            env,
            "AUTUMN_JOBS__REDIS__DEAD_LETTER_LIMIT",
            &mut self.jobs.redis.dead_letter_limit,
        );
        parse_env(
            env,
            "AUTUMN_JOBS__POSTGRES__VISIBILITY_TIMEOUT_MS",
            &mut self.jobs.postgres.visibility_timeout_ms,
        );
        parse_env_bool(
            env,
            "AUTUMN_JOBS__POSTGRES__SHARD_LOCAL",
            &mut self.jobs.postgres.shard_local,
        );
        parse_env(
            env,
            "AUTUMN_JOBS__TENANTS__MAX_CONCURRENT",
            &mut self.jobs.tenants.max_concurrent,
        );
        parse_env(
            env,
            "AUTUMN_JOBS__TENANTS__LANES",
            &mut self.jobs.tenants.lanes,
        );
        parse_env(
            env,
            "AUTUMN_JOBS__TENANTS__LANES_PER_TENANT",
            &mut self.jobs.tenants.lanes_per_tenant,
        );
        parse_env(
            env,
            "AUTUMN_JOBS__SQLITE__VISIBILITY_TIMEOUT_MS",
            &mut self.jobs.sqlite.visibility_timeout_ms,
        );
        parse_env(
            env,
            "AUTUMN_JOBS__SQLITE__POLL_INTERVAL_MS",
            &mut self.jobs.sqlite.poll_interval_ms,
        );
        parse_env(
            env,
            "AUTUMN_JOBS__TRACKING__TTL_SECS",
            &mut self.jobs.tracking.ttl_secs,
        );
        parse_env_bool(
            env,
            "AUTUMN_JOBS__TRACKING__ROUTE_ENABLED",
            &mut self.jobs.tracking.route_enabled,
        );
    }

    fn apply_outbox_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_bool(env, "AUTUMN_OUTBOX__ENABLED", &mut self.outbox.enabled);
        parse_env(
            env,
            "AUTUMN_OUTBOX__POLL_INTERVAL_MS",
            &mut self.outbox.poll_interval_ms,
        );
        parse_env(
            env,
            "AUTUMN_OUTBOX__BATCH_SIZE",
            &mut self.outbox.batch_size,
        );
        parse_env(
            env,
            "AUTUMN_OUTBOX__MAX_ATTEMPTS",
            &mut self.outbox.max_attempts,
        );
        parse_env(
            env,
            "AUTUMN_OUTBOX__INITIAL_BACKOFF_MS",
            &mut self.outbox.initial_backoff_ms,
        );
        parse_env(
            env,
            "AUTUMN_OUTBOX__MAX_BACKOFF_MS",
            &mut self.outbox.max_backoff_ms,
        );
        parse_env(env, "AUTUMN_OUTBOX__LEASE_MS", &mut self.outbox.lease_ms);
        parse_env(
            env,
            "AUTUMN_OUTBOX__RETENTION_MS",
            &mut self.outbox.retention_ms,
        );
        self.outbox.resolve_secret_references(env);
    }

    /// Set `role` from `AUTUMN_ROLE`. A blank value leaves it. A value that is
    /// not a role name leaves it and prints a warning. The loaders reject that
    /// value before they get here.
    fn apply_role_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        match Self::role_env_override(env) {
            Ok(Some(role)) => self.role = role,
            Ok(None) => {}
            Err(err) => eprintln!("Warning: {err}; role not changed"),
        }
    }

    /// Read `AUTUMN_ROLE` (#3541). `Ok(None)` when it is absent or blank.
    /// A preset name is accepted here. The loader checks that it is declared.
    fn role_env_override(env: &dyn Env) -> Result<Option<RoleName>, ConfigError> {
        env.var("AUTUMN_ROLE").map_or(Ok(None), |value| {
            RoleName::parse_env_override(&value)
                .map_err(|err| ConfigError::Validation(format!("AUTUMN_ROLE: {err}")))
        })
    }

    /// `AUTUMN_RETENTION__*` overrides for the unified retention policy
    /// (issue #1605).
    ///
    /// Each window uses [`parse_env_option_string`], so an empty value is the
    /// documented way to *clear* a window `autumn.toml` declared — restoring
    /// today's behavior for that one dataset without editing the file.
    fn apply_retention_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_string(
            env,
            "AUTUMN_RETENTION__SWEEP_INTERVAL",
            &mut self.retention.sweep_interval,
        );
        parse_env_option_string(
            env,
            "AUTUMN_RETENTION__JOB_HISTORY",
            &mut self.retention.job_history,
        );
        parse_env_option_string(
            env,
            "AUTUMN_RETENTION__COMMIT_HOOKS",
            &mut self.retention.commit_hooks,
        );
        parse_env_option_string(
            env,
            "AUTUMN_RETENTION__JOB_TRACKING",
            &mut self.retention.job_tracking,
        );
        parse_env_option_string(
            env,
            "AUTUMN_RETENTION__IDEMPOTENCY",
            &mut self.retention.idempotency,
        );
        parse_env_option_string(
            env,
            "AUTUMN_RETENTION__EXPERIMENT_ASSIGNMENTS",
            &mut self.retention.experiment_assignments,
        );
        parse_env_option_string(
            env,
            "AUTUMN_RETENTION__WEBHOOK_REPLAY",
            &mut self.retention.webhook_replay,
        );
        parse_env_option_string(
            env,
            "AUTUMN_RETENTION__SESSIONS",
            &mut self.retention.sessions,
        );
        parse_env_option_string(
            env,
            "AUTUMN_RETENTION__AUDIT_ARCHIVES",
            &mut self.retention.audit_archives,
        );
        parse_env_option_string(
            env,
            "AUTUMN_RETENTION__CUSTOM_DOMAINS",
            &mut self.retention.custom_domains,
        );
    }

    fn apply_scheduler_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        if let Ok(val) = env.var("AUTUMN_SCHEDULER__BACKEND") {
            match SchedulerBackend::from_env_value(&val) {
                Some(backend) => self.scheduler.backend = backend,
                None => env.invalid(
                    "AUTUMN_SCHEDULER__BACKEND",
                    &val,
                    "expected in_process, postgres or sqlite",
                ),
            }
        }
        parse_env(
            env,
            "AUTUMN_SCHEDULER__LEASE_TTL_SECS",
            &mut self.scheduler.lease_ttl_secs,
        );
        parse_env_option_string(
            env,
            "AUTUMN_SCHEDULER__REPLICA_ID",
            &mut self.scheduler.replica_id,
        );
        parse_env_string(
            env,
            "AUTUMN_SCHEDULER__KEY_PREFIX",
            &mut self.scheduler.key_prefix,
        );
    }

    fn apply_auth_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env(env, "AUTUMN_AUTH__BCRYPT_COST", &mut self.auth.bcrypt_cost);
        parse_env_string(env, "AUTUMN_AUTH__SESSION_KEY", &mut self.auth.session_key);
        parse_env_bool(
            env,
            "AUTUMN_AUTH__LOCKOUT__ENABLED",
            &mut self.auth.lockout.enabled,
        );
        parse_env(
            env,
            "AUTUMN_AUTH__LOCKOUT__THRESHOLD",
            &mut self.auth.lockout.threshold,
        );
        parse_env(
            env,
            "AUTUMN_AUTH__LOCKOUT__WINDOW_SECS",
            &mut self.auth.lockout.window_secs,
        );
        parse_env(
            env,
            "AUTUMN_AUTH__LOCKOUT__COOLOFF_SECS",
            &mut self.auth.lockout.cooloff_secs,
        );
        parse_env(
            env,
            "AUTUMN_AUTH__PASSWORD__MIN_LENGTH",
            &mut self.auth.password.min_length,
        );
        parse_env_bool(
            env,
            "AUTUMN_AUTH__PASSWORD__REJECT_COMMON",
            &mut self.auth.password.reject_common,
        );
        if let Ok(val) = env.var("AUTUMN_AUTH__PASSWORD__BREACH_CHECK") {
            match val.as_str() {
                "off" => self.auth.password.breach_check = crate::auth::BreachCheck::Off,
                "fail_open" => self.auth.password.breach_check = crate::auth::BreachCheck::FailOpen,
                "fail_closed" => {
                    self.auth.password.breach_check = crate::auth::BreachCheck::FailClosed;
                }
                other => env.invalid(
                    "AUTUMN_AUTH__PASSWORD__BREACH_CHECK",
                    other,
                    "expected off, fail_open, or fail_closed",
                ),
            }
        }
        parse_env_bool(
            env,
            "AUTUMN_AUTH__REMEMBER__ENABLED",
            &mut self.auth.remember.enabled,
        );
        parse_env(
            env,
            "AUTUMN_AUTH__REMEMBER__DURATION_SECS",
            &mut self.auth.remember.duration_secs,
        );
        parse_env_string(
            env,
            "AUTUMN_AUTH__REMEMBER__COOKIE_NAME",
            &mut self.auth.remember.cookie_name,
        );
        parse_env(
            env,
            "AUTUMN_AUTH__MAGIC_LINK__TTL_MINUTES",
            &mut self.auth.magic_link.ttl_minutes,
        );
        parse_env(
            env,
            "AUTUMN_AUTH__MAGIC_LINK__EMAIL_COOLDOWN_SECS",
            &mut self.auth.magic_link.email_cooldown_secs,
        );
        #[cfg(feature = "oauth2")]
        {
            let provider_names: Vec<String> = self.auth.oauth2.providers.keys().cloned().collect();
            for name in provider_names {
                let upper = name
                    .chars()
                    .map(|c| if c.is_alphanumeric() { c } else { '_' })
                    .collect::<String>()
                    .to_uppercase();

                let client_id_var = format!("AUTUMN_AUTH__OAUTH2__{upper}__CLIENT_ID");
                if let Ok(id) = env.var(&client_id_var)
                    && !id.is_empty()
                    && let Some(p) = self.auth.oauth2.providers.get_mut(&name)
                {
                    p.client_id = id;
                }

                let client_secret_var = format!("AUTUMN_AUTH__OAUTH2__{upper}__CLIENT_SECRET");
                if let Ok(secret) = env.var(&client_secret_var)
                    && !secret.is_empty()
                    && let Some(p) = self.auth.oauth2.providers.get_mut(&name)
                {
                    p.client_secret = secret;
                }
            }
        }
    }

    /// Apply `AUTUMN_SECURITY__*` environment variable overrides.
    #[allow(clippy::too_many_lines)]
    fn apply_security_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_string(
            env,
            "AUTUMN_SECURITY__HEADERS__X_FRAME_OPTIONS",
            &mut self.security.headers.x_frame_options,
        );
        parse_env_bool(
            env,
            "AUTUMN_SECURITY__HEADERS__X_CONTENT_TYPE_OPTIONS",
            &mut self.security.headers.x_content_type_options,
        );
        parse_env_bool(
            env,
            "AUTUMN_SECURITY__HEADERS__STRICT_TRANSPORT_SECURITY",
            &mut self.security.headers.strict_transport_security,
        );
        parse_env(
            env,
            "AUTUMN_SECURITY__HEADERS__HSTS_MAX_AGE_SECS",
            &mut self.security.headers.hsts_max_age_secs,
        );
        parse_env_string(
            env,
            "AUTUMN_SECURITY__HEADERS__CONTENT_SECURITY_POLICY",
            &mut self.security.headers.content_security_policy,
        );
        parse_env_string(
            env,
            "AUTUMN_SECURITY__HEADERS__REFERRER_POLICY",
            &mut self.security.headers.referrer_policy,
        );
        parse_env_string(
            env,
            "AUTUMN_SECURITY__HEADERS__PERMISSIONS_POLICY",
            &mut self.security.headers.permissions_policy,
        );

        // CSRF
        parse_env_bool(
            env,
            "AUTUMN_SECURITY__CSRF__ENABLED",
            &mut self.security.csrf.enabled,
        );
        parse_env_string(
            env,
            "AUTUMN_SECURITY__CSRF__TOKEN_HEADER",
            &mut self.security.csrf.token_header,
        );
        parse_env_string(
            env,
            "AUTUMN_SECURITY__CSRF__COOKIE_NAME",
            &mut self.security.csrf.cookie_name,
        );
        parse_env(
            env,
            "AUTUMN_SECURITY__CSRF__TOKEN_SCAN_BYTES",
            &mut self.security.csrf.token_scan_bytes,
        );

        self.apply_rate_limit_env_overrides_with_env(env);

        // Multipart uploads
        parse_env(
            env,
            "AUTUMN_SECURITY__UPLOAD__MAX_REQUEST_SIZE_BYTES",
            &mut self.security.upload.max_request_size_bytes,
        );
        parse_env(
            env,
            "AUTUMN_SECURITY__UPLOAD__MAX_FILE_SIZE_BYTES",
            &mut self.security.upload.max_file_size_bytes,
        );
        parse_env_csv_allow_list(
            env,
            "AUTUMN_SECURITY__UPLOAD__ALLOWED_MIME_TYPES",
            &mut self.security.upload.allowed_mime_types,
        );
        parse_env_bool(
            env,
            "AUTUMN_SECURITY__UPLOAD__REJECT_ON_CONTENT_TYPE_MISMATCH",
            &mut self.security.upload.reject_on_content_type_mismatch,
        );

        // Authorization deny shape + repository-API escape hatch.
        if let Ok(value) = env.var("AUTUMN_SECURITY__FORBIDDEN_RESPONSE") {
            match value.parse::<crate::authorization::ForbiddenResponse>() {
                Ok(parsed) => self.security.forbidden_response = parsed,
                Err(e) => env.invalid("AUTUMN_SECURITY__FORBIDDEN_RESPONSE", &value, e),
            }
        }
        parse_env_bool(
            env,
            "AUTUMN_SECURITY__ALLOW_UNAUTHORIZED_REPOSITORY_API",
            &mut self.security.allow_unauthorized_repository_api,
        );

        parse_env_option_string(
            env,
            "AUTUMN_SECURITY__SIGNING_SECRET",
            &mut self.security.signing_secret.secret,
        );
        parse_env_csv(
            env,
            "AUTUMN_SECURITY__TRUSTED_HOSTS__HOSTS",
            &mut self.security.trusted_hosts.hosts,
        );

        // Top-level trusted-proxy policy
        parse_env_csv_allow_list(
            env,
            "AUTUMN_SECURITY__TRUSTED_PROXIES__RANGES",
            &mut self.security.trusted_proxies.ranges,
        );
        parse_env_bool(
            env,
            "AUTUMN_SECURITY__TRUSTED_PROXIES__TRUST_FORWARDED_HEADERS",
            &mut self.security.trusted_proxies.trust_forwarded_headers,
        );
        if let Ok(val) = env.var("AUTUMN_SECURITY__TRUSTED_PROXIES__TRUSTED_HOPS") {
            match val.trim().parse::<u32>() {
                Ok(hops) => self.security.trusted_proxies.trusted_hops = Some(hops),
                Err(_) => env.invalid(
                    "AUTUMN_SECURITY__TRUSTED_PROXIES__TRUSTED_HOPS",
                    &val,
                    "expected a non-negative integer",
                ),
            }
        }

        self.security.webhooks.apply_env_overrides_with_env(env);
    }

    fn apply_bot_protection_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_bool(
            env,
            "AUTUMN_BOT_PROTECTION__ENABLED",
            &mut self.bot_protection.enabled,
        );
        parse_env_bool(
            env,
            "AUTUMN_BOT_PROTECTION__DEV_BYPASS",
            &mut self.bot_protection.dev_bypass,
        );
        if let Ok(val) = env.var("AUTUMN_BOT_PROTECTION__PROVIDER") {
            match val.to_lowercase().as_str() {
                "turnstile" => {
                    self.bot_protection.provider =
                        crate::security::captcha::CaptchaProviderKind::Turnstile;
                }
                "hcaptcha" => {
                    self.bot_protection.provider =
                        crate::security::captcha::CaptchaProviderKind::HCaptcha;
                }
                _ => env.invalid(
                    "AUTUMN_BOT_PROTECTION__PROVIDER",
                    &val,
                    "expected turnstile or hcaptcha",
                ),
            }
        }
        parse_env_option_string(
            env,
            "AUTUMN_BOT_PROTECTION__SITE_KEY",
            &mut self.bot_protection.site_key,
        );
        parse_env_option_string(
            env,
            "AUTUMN_BOT_PROTECTION__SECRET_KEY",
            &mut self.bot_protection.secret_key,
        );
        parse_env_option_string(
            env,
            "AUTUMN_BOT_PROTECTION__FORM_FIELD",
            &mut self.bot_protection.form_field,
        );
    }

    fn apply_rate_limit_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        parse_env_bool(
            env,
            "AUTUMN_SECURITY__RATE_LIMIT__ENABLED",
            &mut self.security.rate_limit.enabled,
        );
        parse_env(
            env,
            "AUTUMN_SECURITY__RATE_LIMIT__REQUESTS_PER_SECOND",
            &mut self.security.rate_limit.requests_per_second,
        );
        parse_env(
            env,
            "AUTUMN_SECURITY__RATE_LIMIT__BURST",
            &mut self.security.rate_limit.burst,
        );
        parse_env_bool(
            env,
            "AUTUMN_SECURITY__RATE_LIMIT__TRUST_FORWARDED_HEADERS",
            &mut self.security.rate_limit.trust_forwarded_headers,
        );
        parse_env_csv_allow_list(
            env,
            "AUTUMN_SECURITY__RATE_LIMIT__TRUSTED_PROXIES",
            &mut self.security.rate_limit.trusted_proxies,
        );
        if let Ok(val) = env.var("AUTUMN_SECURITY__RATE_LIMIT__KEY_STRATEGY") {
            match crate::security::config::KeyStrategy::from_env_value(&val) {
                Some(strategy) => self.security.rate_limit.key_strategy = strategy,
                None => env.invalid(
                    "AUTUMN_SECURITY__RATE_LIMIT__KEY_STRATEGY",
                    &val,
                    "expected ip, api_token, or authenticated_principal",
                ),
            }
        }
        // BACKEND is always parsed so misconfiguration is surfaced even without
        // the redis feature (build_backend will warn and fall back to memory).
        if let Ok(val) = env.var("AUTUMN_SECURITY__RATE_LIMIT__BACKEND") {
            match crate::security::config::RateLimitBackend::from_env_value(&val) {
                Some(backend) => self.security.rate_limit.backend = backend,
                None => env.invalid(
                    "AUTUMN_SECURITY__RATE_LIMIT__BACKEND",
                    &val,
                    "expected memory or redis",
                ),
            }
        }
        #[cfg(feature = "redis")]
        {
            use crate::security::config::RateLimitBackendFailure;
            if let Ok(val) = env.var("AUTUMN_SECURITY__RATE_LIMIT__ON_BACKEND_FAILURE") {
                match RateLimitBackendFailure::from_env_value(&val) {
                    Some(mode) => self.security.rate_limit.on_backend_failure = mode,
                    None => env.invalid(
                        "AUTUMN_SECURITY__RATE_LIMIT__ON_BACKEND_FAILURE",
                        &val,
                        "expected fail_open or fail_closed",
                    ),
                }
            }
            parse_env_option_string(
                env,
                "AUTUMN_SECURITY__RATE_LIMIT__REDIS__URL",
                &mut self.security.rate_limit.redis.url,
            );
            parse_env_string(
                env,
                "AUTUMN_SECURITY__RATE_LIMIT__REDIS__KEY_PREFIX",
                &mut self.security.rate_limit.redis.key_prefix,
            );
        }
    }

    #[cfg(feature = "storage")]
    fn apply_storage_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        if let Ok(val) = env.var("AUTUMN_STORAGE__BACKEND") {
            match crate::storage::StorageBackend::from_env_value(&val) {
                Some(backend) => self.storage.backend = backend,
                None => env.invalid(
                    "AUTUMN_STORAGE__BACKEND",
                    &val,
                    "expected disabled, local, or s3",
                ),
            }
        }
        parse_env_string(
            env,
            "AUTUMN_STORAGE__DEFAULT_PROVIDER",
            &mut self.storage.default_provider,
        );
        parse_env_bool(
            env,
            "AUTUMN_STORAGE__ALLOW_LOCAL_IN_PRODUCTION",
            &mut self.storage.allow_local_in_production,
        );
        if let Ok(val) = env.var("AUTUMN_STORAGE__LOCAL__ROOT") {
            self.storage.local.root = PathBuf::from(val);
        }
        parse_env_string(
            env,
            "AUTUMN_STORAGE__LOCAL__MOUNT_PATH",
            &mut self.storage.local.mount_path,
        );
        parse_env(
            env,
            "AUTUMN_STORAGE__LOCAL__DEFAULT_URL_EXPIRY_SECS",
            &mut self.storage.local.default_url_expiry_secs,
        );
        parse_env_option_string(
            env,
            "AUTUMN_STORAGE__LOCAL__SIGNING_KEY",
            &mut self.storage.local.signing_key,
        );
        parse_env_option_string(
            env,
            "AUTUMN_STORAGE__S3__BUCKET",
            &mut self.storage.s3.bucket,
        );
        parse_env_option_string(
            env,
            "AUTUMN_STORAGE__S3__REGION",
            &mut self.storage.s3.region,
        );
        parse_env_option_string(
            env,
            "AUTUMN_STORAGE__S3__ENDPOINT",
            &mut self.storage.s3.endpoint,
        );
        parse_env_option_string(
            env,
            "AUTUMN_STORAGE__S3__PUBLIC_BASE_URL",
            &mut self.storage.s3.public_base_url,
        );
        parse_env_option_string(
            env,
            "AUTUMN_STORAGE__S3__ACCESS_KEY_ID_ENV",
            &mut self.storage.s3.access_key_id_env,
        );
        parse_env_option_string(
            env,
            "AUTUMN_STORAGE__S3__SECRET_ACCESS_KEY_ENV",
            &mut self.storage.s3.secret_access_key_env,
        );
        parse_env_bool(
            env,
            "AUTUMN_STORAGE__S3__FORCE_PATH_STYLE",
            &mut self.storage.s3.force_path_style,
        );
        parse_env(
            env,
            "AUTUMN_STORAGE__S3__DEFAULT_URL_EXPIRY_SECS",
            &mut self.storage.s3.default_url_expiry_secs,
        );
        parse_env(
            env,
            "AUTUMN_STORAGE__VARIANTS__MAX_SOURCE_BYTES",
            &mut self.storage.variants.max_source_bytes,
        );
        parse_env(
            env,
            "AUTUMN_STORAGE__VARIANTS__MAX_SOURCE_WIDTH",
            &mut self.storage.variants.max_source_width,
        );
        parse_env(
            env,
            "AUTUMN_STORAGE__VARIANTS__MAX_SOURCE_HEIGHT",
            &mut self.storage.variants.max_source_height,
        );
    }

    /// Apply `AUTUMN_BACKUP__OFFSITE__*` overrides to the `[backup.offsite]`
    /// section (issue #1619). Mirrors the storage overrides so the offsite
    /// destination honors the same `AUTUMN_*` env convention. When no offsite
    /// section exists in TOML, a default one is materialized only if at least
    /// one offsite env var is present, so an all-env deployment still works.
    fn apply_backup_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        // Only keys a working upload requires (a bucket, or the credential key-env names)
        // materialize `[backup.offsite]` (#1791). Optional keys (`region`, `endpoint`, ...) and the
        // opt-out toggles alone must not create a section that then fails validation; they still
        // apply once it exists. A truthy `AUTO_UPLOAD` does materialize: it needs a destination.
        const OFFSITE_DEST_KEYS: &[&str] = &[
            "AUTUMN_BACKUP__OFFSITE__S3__BUCKET",
            "AUTUMN_BACKUP__OFFSITE__S3__ACCESS_KEY_ID_ENV",
            "AUTUMN_BACKUP__OFFSITE__S3__SECRET_ACCESS_KEY_ENV",
        ];
        let has_dest_key = OFFSITE_DEST_KEYS.iter().any(|k| env.var(k).is_ok());
        let auto_upload_truthy = env
            .var("AUTUMN_BACKUP__OFFSITE__AUTO_UPLOAD")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true"));
        if self.backup.offsite.is_none() && !has_dest_key && !auto_upload_truthy {
            return;
        }
        let offsite = self
            .backup
            .offsite
            .get_or_insert_with(|| Box::new(OffsiteBackupConfig::default()));
        parse_env_option_string(
            env,
            "AUTUMN_BACKUP__OFFSITE__S3__BUCKET",
            &mut offsite.s3.bucket,
        );
        parse_env_option_string(
            env,
            "AUTUMN_BACKUP__OFFSITE__S3__REGION",
            &mut offsite.s3.region,
        );
        parse_env_option_string(
            env,
            "AUTUMN_BACKUP__OFFSITE__S3__ENDPOINT",
            &mut offsite.s3.endpoint,
        );
        parse_env_option_string(
            env,
            "AUTUMN_BACKUP__OFFSITE__S3__ACCESS_KEY_ID_ENV",
            &mut offsite.s3.access_key_id_env,
        );
        parse_env_option_string(
            env,
            "AUTUMN_BACKUP__OFFSITE__S3__SECRET_ACCESS_KEY_ENV",
            &mut offsite.s3.secret_access_key_env,
        );
        parse_env_bool(
            env,
            "AUTUMN_BACKUP__OFFSITE__S3__FORCE_PATH_STYLE",
            &mut offsite.s3.force_path_style,
        );
        parse_env_option_string(env, "AUTUMN_BACKUP__OFFSITE__PREFIX", &mut offsite.prefix);
        parse_env_option(env, "AUTUMN_BACKUP__OFFSITE__KEEP", &mut offsite.keep);
        parse_env_bool(
            env,
            "AUTUMN_BACKUP__OFFSITE__AUTO_UPLOAD",
            &mut offsite.auto_upload,
        );
        parse_env_bool(
            env,
            "AUTUMN_BACKUP__OFFSITE__ALLOW_SHARED_BUCKET",
            &mut offsite.allow_shared_bucket,
        );
    }

    /// Apply `AUTUMN_REPLICATION__*` overrides to the `[replication]` section
    /// (issue #1628). Mirrors the `[backup.offsite]` convention: a *destination*
    /// key materializes the section for an all-env deployment, while
    /// optional-only keys never conjure a section that would then fail
    /// validation.
    fn apply_replication_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        // Keys that name a destination. A lone region/endpoint/prefix cannot replicate anywhere, so
        // it does not materialize the section; `ENABLED=true` does, so validation reports the
        // missing destination.
        const DEST_KEYS: &[&str] = &[
            "AUTUMN_REPLICATION__S3__BUCKET",
            "AUTUMN_REPLICATION__S3__ACCESS_KEY_ID_ENV",
            "AUTUMN_REPLICATION__S3__SECRET_ACCESS_KEY_ENV",
            "AUTUMN_REPLICATION__PATH",
        ];
        // Only a required S3 key materializes `[replication.s3]`: a stray `S3__REGION` next to a
        // `path` destination would otherwise configure both s3 and path and fail boot. Optional
        // keys still apply once the sub-section exists.
        const S3_KEYS: &[&str] = &[
            "AUTUMN_REPLICATION__S3__BUCKET",
            "AUTUMN_REPLICATION__S3__ACCESS_KEY_ID_ENV",
            "AUTUMN_REPLICATION__S3__SECRET_ACCESS_KEY_ENV",
        ];
        let has_dest_key = DEST_KEYS.iter().any(|k| env.var(k).is_ok());
        let enabled_truthy = env
            .var("AUTUMN_REPLICATION__ENABLED")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true"));
        if self.replication.is_none() && !has_dest_key && !enabled_truthy {
            return;
        }
        let replication = self
            .replication
            .get_or_insert_with(|| Box::new(ReplicationConfig::default()));

        parse_env_bool(env, "AUTUMN_REPLICATION__ENABLED", &mut replication.enabled);
        parse_env(
            env,
            "AUTUMN_REPLICATION__RPO_SECS",
            &mut replication.rpo_secs,
        );
        parse_env_option(
            env,
            "AUTUMN_REPLICATION__SYNC_INTERVAL_SECS",
            &mut replication.sync_interval_secs,
        );
        parse_env(
            env,
            "AUTUMN_REPLICATION__SNAPSHOT_INTERVAL_SECS",
            &mut replication.snapshot_interval_secs,
        );
        parse_env(
            env,
            "AUTUMN_REPLICATION__MAX_WAL_BYTES",
            &mut replication.max_wal_bytes,
        );
        parse_env(
            env,
            "AUTUMN_REPLICATION__RETENTION_HOURS",
            &mut replication.retention_hours,
        );
        parse_env(
            env,
            "AUTUMN_REPLICATION__VERIFY_INTERVAL_SECS",
            &mut replication.verify_interval_secs,
        );
        parse_env_option_string(env, "AUTUMN_REPLICATION__PREFIX", &mut replication.prefix);
        parse_env_option_string(env, "AUTUMN_REPLICATION__PATH", &mut replication.path);
        parse_env_bool(
            env,
            "AUTUMN_REPLICATION__ALLOW_SHARED_BUCKET",
            &mut replication.allow_shared_bucket,
        );

        if replication.s3.is_none() && !S3_KEYS.iter().any(|k| env.var(k).is_ok()) {
            return;
        }
        let s3 = replication
            .s3
            .get_or_insert_with(ReplicationS3Config::default);
        parse_env_option_string(env, "AUTUMN_REPLICATION__S3__BUCKET", &mut s3.bucket);
        parse_env_option_string(env, "AUTUMN_REPLICATION__S3__REGION", &mut s3.region);
        parse_env_option_string(env, "AUTUMN_REPLICATION__S3__ENDPOINT", &mut s3.endpoint);
        parse_env_option_string(
            env,
            "AUTUMN_REPLICATION__S3__ACCESS_KEY_ID_ENV",
            &mut s3.access_key_id_env,
        );
        parse_env_option_string(
            env,
            "AUTUMN_REPLICATION__S3__SECRET_ACCESS_KEY_ENV",
            &mut s3.secret_access_key_env,
        );
        parse_env_bool(
            env,
            "AUTUMN_REPLICATION__S3__FORCE_PATH_STYLE",
            &mut s3.force_path_style,
        );
    }

    #[cfg(feature = "mail")]
    pub(super) fn apply_mail_env_overrides_with_env(&mut self, env: &EnvOverrides) {
        if let Ok(val) = env.var("AUTUMN_MAIL__TRANSPORT") {
            match crate::mail::Transport::from_env_value(&val) {
                Some(transport) => self.mail.transport = transport,
                None => env.invalid(
                    "AUTUMN_MAIL__TRANSPORT",
                    &val,
                    "expected log, file, smtp, or disabled",
                ),
            }
        }
        parse_env_option_string(env, "AUTUMN_MAIL__FROM", &mut self.mail.from);
        parse_env_option_string(env, "AUTUMN_MAIL__REPLY_TO", &mut self.mail.reply_to);
        parse_env_bool(
            env,
            "AUTUMN_MAIL__ALLOW_LOG_IN_PRODUCTION",
            &mut self.mail.allow_log_in_production,
        );
        parse_env_bool(
            env,
            "AUTUMN_MAIL__ALLOW_IN_PROCESS_DELIVER_LATER_IN_PRODUCTION",
            &mut self.mail.allow_in_process_deliver_later_in_production,
        );
        parse_env_bool(env, "AUTUMN_MAIL__PREVIEW", &mut self.mail.preview);
        parse_env_option_string(
            env,
            "AUTUMN_MAIL__UNSUBSCRIBE_BASE_URL",
            &mut self.mail.unsubscribe_base_url,
        );
        parse_env_option_string(
            env,
            "AUTUMN_MAIL__UNSUBSCRIBE_MAILTO",
            &mut self.mail.unsubscribe_mailto,
        );
        if let Ok(val) = env.var("AUTUMN_MAIL__UNSUBSCRIBE_TOKEN_TTL_DAYS") {
            match val.parse::<i64>() {
                Ok(days) => self.mail.unsubscribe_token_ttl_days = days,
                Err(_) => eprintln!(
                    "Warning: AUTUMN_MAIL__UNSUBSCRIBE_TOKEN_TTL_DAYS={val:?} is not a valid integer, ignoring"
                ),
            }
        }
        parse_env_bool(
            env,
            "AUTUMN_MAIL__MOUNT_UNSUBSCRIBE_ENDPOINT",
            &mut self.mail.mount_unsubscribe_endpoint,
        );
        parse_env_bool(env, "AUTUMN_MAIL__INLINE_CSS", &mut self.mail.inline_css);
        if let Ok(val) = env.var("AUTUMN_MAIL__FILE_DIR") {
            self.mail.file_dir = PathBuf::from(val);
        }
        parse_env_option_string(env, "AUTUMN_MAIL__SMTP__HOST", &mut self.mail.smtp.host);
        if let Ok(val) = env.var("AUTUMN_MAIL__SMTP__PORT") {
            match val.parse::<u16>() {
                Ok(port) => self.mail.smtp.port = Some(port),
                Err(_) => {
                    eprintln!("Warning: AUTUMN_MAIL__SMTP__PORT={val:?} is not valid, ignoring");
                }
            }
        }
        parse_env_option_string(
            env,
            "AUTUMN_MAIL__SMTP__USERNAME",
            &mut self.mail.smtp.username,
        );
        parse_env_option_string(
            env,
            "AUTUMN_MAIL__SMTP__PASSWORD_ENV",
            &mut self.mail.smtp.password_env,
        );
        if let Ok(val) = env.var("AUTUMN_MAIL__SMTP__TLS") {
            match crate::mail::TlsMode::from_env_value(&val) {
                Some(tls) => self.mail.smtp.tls = tls,
                None => env.invalid(
                    "AUTUMN_MAIL__SMTP__TLS",
                    &val,
                    "expected disabled, starttls, or tls",
                ),
            }
        }
    }

    /// Returns the active profile name, if any.
    #[must_use]
    pub fn profile_name(&self) -> Option<&str> {
        self.profile.as_deref()
    }
}
