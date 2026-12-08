//! Strict-config key policy, inert sections and missing-feature messages.

#[cfg(not(feature = "push"))]
use serde::Deserialize;

/// Parent config paths whose child keys were already covered by strict
/// validation BEFORE the #1890 schema-walk fix. Captured verbatim from
/// `get_schema_keys()` on the pre-fix code (the walk aborted at
/// `database.statement_timeout`, so only these parents were reachable). Used by
/// the warn-first rollout: an unknown key whose PARENT is in this set hard-fails
/// under `strict_config` exactly as before; every key the #1890 fix newly
/// reveals is warned about instead (until `strict_config_enforce_all` promotes
/// it). Transitional — removed when enforcement becomes the default.
pub(super) const PRE_1890_STRICT_PARENTS: &[&str] = &[
    "",
    "database",
    "deploy",
    "server",
    "server.timeouts",
    "server.tls",
    "server.tls.acme",
];

/// Whether an unknown-key error whose (profile-stripped, segment-derived) schema
/// parent is `schema_parent` was already hard-failing before #1890. Malformed
/// top-level profile entries surface with parent `"profile"` (always fatal
/// structural errors); everything else keys off the pre-#1890 parent set.
pub(super) fn unknown_key_was_previously_strict(schema_parent: &str) -> bool {
    schema_parent == "profile" || PRE_1890_STRICT_PARENTS.contains(&schema_parent)
}

/// Policy for how the strict unknown-key check treats a genuinely-unknown
/// TOP-LEVEL config root — an unknown key whose schema parent is the document
/// root `""` (e.g. a plugin-owned `[media]` section that no core-schema key
/// covers).
///
/// App boot uses [`Strict`](UnknownRootPolicy::Strict): an unknown top-level
/// root is a hard error, exactly as before. Tooling that structurally cannot
/// know the application's plugin set — the deploy CLI, which has no
/// `AppBuilder`, no plugin list, and no plugin-crate dependency — uses
/// [`LenientWarn`](UnknownRootPolicy::LenientWarn): unknown top-level roots are
/// accepted as opaque with a single doctor-style warning, because app boot
/// (which DOES know the plugin set via the `config_section` seam / #2061 /
/// #1974) remains the authoritative strict gate for plugin-owned roots (#2063).
///
/// The leniency is scoped to top-level roots ONLY: unknown keys INSIDE a known
/// section (schema parent != `""`, e.g. a `[database] primry_url` typo) keep
/// their normal (hard) classification under both policies, and malformed TOML
/// still fails everywhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnknownRootPolicy {
    /// Unknown top-level roots hard-fail (the app-boot path).
    Strict,
    /// Unknown top-level roots are accepted as opaque with one warning (the
    /// deploy-CLI config-load path).
    LenientWarn,
}

/// Child schema keys for config sections whose `Deserialize` is OPAQUE to the
/// schema walker and must be declared by hand.
///
/// `#[serde(untagged)]` "scalar shorthand OR table" enums (e.g. `TimeZoneConfig`:
/// `time_zone = "UTC"` or `[time_zone] identifier = ...`) deserialize by first
/// buffering into serde's `Content` and then matching variants against that
/// buffer — so the table variant's fields are read from the buffer, never from
/// `SchemaDeserializer`. The walker therefore cannot see them, and the section
/// would otherwise be a childless leaf that strict validation skips (accepting
/// typos even under `strict_config_enforce_all`). Register such sections here so
/// `validate_toml` descends into them.
///
/// KEEP IN SYNC with the corresponding type's table fields (serialized names).
/// The guard test `manual_schema_sections_are_registered` pins the behavior.
pub(super) const MANUAL_SCHEMA_SECTIONS: &[(&str, &[&str])] = &[
    // `crate::time_zone::TimeZoneConfig` — untagged Scalar|Table.
    ("time_zone", &["identifier", "sources"]),
];

/// A config table kept in a build without the feature that reads it.
///
/// It parses, so a config file that is valid with the feature stays valid
/// without it, but nothing reads it. `Debug` prints only the key names: a
/// table such as `[push]` holds a private key.
///
/// The inner value is a `toml::Value`, as `[alerts]` is without its feature,
/// so strict config validation treats the table as one opaque leaf.
#[cfg(not(feature = "push"))]
#[derive(Clone, Deserialize)]
#[serde(transparent)]
pub struct InertSection(toml::Value);

#[cfg(not(feature = "push"))]
impl Default for InertSection {
    fn default() -> Self {
        Self(toml::Value::Table(toml::Table::new()))
    }
}

#[cfg(not(feature = "push"))]
impl InertSection {
    /// The keys set in the table, from the file or from the environment.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.0
            .as_table()
            .into_iter()
            .flat_map(|table| table.keys().map(String::as_str))
    }

    pub(super) fn insert(&mut self, key: &str, value: toml::Value) {
        if let toml::Value::Table(table) = &mut self.0 {
            table.insert(key.to_owned(), value);
        }
    }
}

#[cfg(not(feature = "push"))]
impl std::fmt::Debug for InertSection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InertSection")
            .field("keys", &self.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// The boot error for `[push]` in a build without the `push` feature.
#[cfg(not(feature = "push"))]
pub const PUSH_FEATURE_MISSING: &str = "[push] is configured but this binary was built \
     without the `push` feature; rebuild with `--features push`, or remove [push] and the \
     AUTUMN_PUSH__* variables";

/// The `AUTUMN_PUSH__*` variables and the `[push]` keys they set.
#[cfg(not(feature = "push"))]
pub(super) const PUSH_ENV_KEYS: &[(&str, &str)] = &[
    ("AUTUMN_PUSH__PRIVATE_KEY", "private_key"),
    ("AUTUMN_PUSH__PUBLIC_KEY", "public_key"),
    ("AUTUMN_PUSH__SUBJECT", "subject"),
    ("AUTUMN_PUSH__TTL_SECS", "ttl_secs"),
];

/// The error for `tenancy.source = "jwt"` in a build without the `jwt`
/// feature. The boot reports it, and so does tenant resolution on a router
/// built without `run`.
#[cfg(not(feature = "jwt"))]
pub const JWT_FEATURE_MISSING: &str = "tenancy.source = \"jwt\" but this binary was built \
     without the `jwt` feature; rebuild with `--features jwt`, or choose another tenancy source";

/// The error for `tenancy.source = "header"` with no `tenancy.header_trust`.
/// The boot reports it, and so does tenant resolution on a router built
/// without `run`.
pub const TENANT_HEADER_TRUST_MISSING: &str = "tenancy.source = \"header\" lets the \
     client select its tenant. Set tenancy.header_trust to \"trusted_proxy\" or \"any_client\" \
     (unsafe). Or use source = \"session\" or \"jwt\".";

/// The error for `tenancy.header_trust = "trusted_proxy"` when no proxy range
/// is trusted.
pub const TENANT_HEADER_PROXY_UNTRUSTED: &str = "tenancy.header_trust = \
     \"trusted_proxy\" needs a trusted proxy. Set \
     security.trusted_proxies.trust_forwarded_headers = true and a valid range in \
     security.trusted_proxies.ranges. trusted_hops does not count.";
