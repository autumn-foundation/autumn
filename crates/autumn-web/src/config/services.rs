//! The scheduler, idempotency, `OpenAPI` and outbox sections.

use std::collections::BTreeMap;

use serde::Deserialize;

use super::cache::SchedulerBackend;
use super::env::Env;
use super::error::ConfigError;
use super::roles::Role;

/// Scheduled task coordination runtime configuration.
#[derive(Debug, Clone, Deserialize)]
pub struct SchedulerConfig {
    /// Runtime backend selection.
    #[serde(default)]
    pub backend: SchedulerBackend,
    /// Lease duration used by distributed backends for run visibility and timeout guidance.
    #[serde(default = "default_scheduler_lease_ttl_secs")]
    pub lease_ttl_secs: u64,
    /// Stable replica identifier surfaced in actuator metadata.
    #[serde(default)]
    pub replica_id: Option<String>,
    /// Prefix included when deriving Postgres advisory lock keys.
    #[serde(default = "default_scheduler_key_prefix")]
    pub key_prefix: String,
}

impl SchedulerConfig {
    /// Resolve a stable-ish replica identifier for actuator metadata and lock ownership.
    #[must_use]
    pub fn resolved_replica_id(&self) -> String {
        self.replica_id
            .as_ref()
            .filter(|id| !id.trim().is_empty())
            .cloned()
            .or_else(|| std::env::var("FLY_MACHINE_ID").ok())
            .or_else(|| std::env::var("HOSTNAME").ok())
            .unwrap_or_else(|| format!("pid-{}", std::process::id()))
    }

    /// [`resolved_replica_id`](Self::resolved_replica_id) for a process with
    /// `role`. When `replica_id` is unset, a preset role prefixes the default
    /// with its name: `critical-<host>`. A built-in role keeps the default.
    #[must_use]
    pub fn resolved_replica_id_for(&self, role: &Role) -> String {
        let id = self.resolved_replica_id();
        let explicit = self
            .replica_id
            .as_ref()
            .is_some_and(|id| !id.trim().is_empty());
        if role.is_preset() && !explicit {
            format!("{}-{id}", role.name())
        } else {
            id
        }
    }

    /// Validate scheduler-specific config shape.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Validation`] when values are syntactically valid TOML
    /// but cannot be used by the runtime.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.lease_ttl_secs == 0 {
            return Err(ConfigError::Validation(
                "scheduler.lease_ttl_secs must be greater than zero".to_owned(),
            ));
        }
        if self.key_prefix.trim().is_empty() {
            return Err(ConfigError::Validation(
                "scheduler.key_prefix must not be empty".to_owned(),
            ));
        }
        Ok(())
    }
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            backend: SchedulerBackend::default(),
            lease_ttl_secs: default_scheduler_lease_ttl_secs(),
            replica_id: None,
            key_prefix: default_scheduler_key_prefix(),
        }
    }
}

pub(super) const fn default_scheduler_lease_ttl_secs() -> u64 {
    300
}

pub(super) fn default_scheduler_key_prefix() -> String {
    "autumn:scheduler".to_owned()
}

/// Storage backend selection for HTTP idempotency keys.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum IdempotencyBackend {
    /// In-process store. One replica only.
    #[default]
    Memory,
    /// Redis store. Shared by replicas; the record is written after the handler.
    Redis,
    /// App-database store. A handler can commit the record with its mutation.
    Database,
}

impl IdempotencyBackend {
    /// Parse an environment variable value for idempotency backend selection.
    #[must_use]
    pub fn from_env_value(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "memory" | "mem" => Some(Self::Memory),
            "redis" => Some(Self::Redis),
            "database" | "db" => Some(Self::Database),
            _ => None,
        }
    }
}

/// Redis connection settings for the idempotency backend.
#[derive(Debug, Clone, Deserialize)]
pub struct IdempotencyRedisConfig {
    /// Redis connection URL (e.g. `redis://localhost:6379`).
    pub url: Option<String>,
    /// Key prefix for all idempotency entries and locks stored in Redis.
    #[serde(default = "default_idempotency_redis_key_prefix")]
    pub key_prefix: String,
}

impl Default for IdempotencyRedisConfig {
    fn default() -> Self {
        Self {
            url: None,
            key_prefix: default_idempotency_redis_key_prefix(),
        }
    }
}

pub(super) fn default_idempotency_redis_key_prefix() -> String {
    "autumn:idempotency".to_owned()
}

/// HTTP idempotency-key middleware settings.
#[derive(Debug, Clone, Deserialize)]
pub struct IdempotencyConfig {
    /// Enable the idempotency-key middleware.
    ///
    /// When `true`, mutating requests that carry an `Idempotency-Key` header
    /// are deduplicated using the configured backend.
    ///
    /// `None` means the field was absent from the config file; the
    /// `AppBuilder::idempotent()` builder flag may still enable it.
    /// `Some(false)` is an explicit operator opt-out that overrides the builder.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Storage backend for idempotency records.
    #[serde(default)]
    pub backend: IdempotencyBackend,
    /// Time-to-live in seconds for stored idempotency records.
    #[serde(default = "default_idempotency_ttl_secs")]
    pub ttl_secs: u64,
    /// Maximum lifetime of an in-flight lock, in seconds. Default: 60.
    ///
    /// The lock is released when the handler finishes. This expiry applies
    /// only after a crash, a cancelled request, or a failed record write; it
    /// sets how long a retry gets `409`. Keep it longer than your slowest
    /// mutating request. It is separate from `ttl_secs`, the response
    /// retention.
    #[serde(default = "default_idempotency_in_flight_ttl_secs")]
    pub in_flight_ttl_secs: u64,
    /// Allow the in-memory backend in production environments.
    #[serde(default)]
    pub allow_memory_in_production: bool,
    /// Redis connection settings (used when `backend = "redis"`).
    #[serde(default)]
    pub redis: IdempotencyRedisConfig,
}

impl Default for IdempotencyConfig {
    fn default() -> Self {
        Self {
            enabled: None,
            backend: IdempotencyBackend::default(),
            ttl_secs: default_idempotency_ttl_secs(),
            in_flight_ttl_secs: default_idempotency_in_flight_ttl_secs(),
            allow_memory_in_production: false,
            redis: IdempotencyRedisConfig::default(),
        }
    }
}

pub(super) const fn default_idempotency_ttl_secs() -> u64 {
    86_400
}

/// Seconds an idempotency lock lives before a retry may take it.
pub const DEFAULT_IDEMPOTENCY_IN_FLIGHT_TTL_SECS: u64 = 60;

pub(super) const fn default_idempotency_in_flight_ttl_secs() -> u64 {
    DEFAULT_IDEMPOTENCY_IN_FLIGHT_TTL_SECS
}

/// `OpenAPI` spec runtime exposure settings.
///
/// Populated from the `[openapi]` block in `autumn.toml`. When
/// `AppBuilder::openapi(...)` is called and `enabled = true`, the framework
/// mounts the spec at `path`. Set `enabled = false` in a production profile
/// to prevent exposing the spec publicly.
///
/// # `autumn.toml` example
///
/// ```toml
/// [openapi]
/// enabled = false   # disable in prod
/// path = "/openapi.json"
/// ```
#[derive(Debug, Clone, Deserialize)]
pub struct OpenApiRuntimeConfig {
    /// Whether the `OpenAPI` spec endpoint is served.
    ///
    /// Defaults to `true` so new projects get the spec immediately.
    /// Set to `false` in production profiles to suppress the endpoint.
    #[serde(default = "default_openapi_enabled")]
    pub enabled: bool,
    /// URL path at which `openapi.json` is served.
    ///
    /// Defaults to `/openapi.json`.
    #[serde(default = "default_openapi_path")]
    pub path: String,
}

impl Default for OpenApiRuntimeConfig {
    fn default() -> Self {
        Self {
            enabled: default_openapi_enabled(),
            path: default_openapi_path(),
        }
    }
}

pub(super) const fn default_openapi_enabled() -> bool {
    true
}

pub(super) fn default_openapi_path() -> String {
    "/openapi.json".to_owned()
}

/// Transactional outbox relay configuration (issue #3062).
///
/// See `docs/guide/outbox.md`. The relay runs only when `enabled` is `true`
/// and the app has a database.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct OutboxConfig {
    /// Start the relay, create the tables at boot, and send `deliver_later`
    /// mail through the outbox. Default `false`.
    pub enabled: bool,
    /// Wait between relay polls when no message is ready. Default `500`.
    pub poll_interval_ms: u64,
    /// Messages one relay claims per poll. Default `100`.
    pub batch_size: usize,
    /// Attempts before a message goes to the dead letters. Default `10`.
    pub max_attempts: u32,
    /// First retry delay. Each retry doubles it, with jitter. Default `1000`.
    pub initial_backoff_ms: u64,
    /// Upper limit of the retry delay. Default `300000` (5 minutes).
    pub max_backoff_ms: u64,
    /// How long a claim stays valid. After a crash, the message is sent again
    /// when the claim expires. Default `60000`.
    pub lease_ms: u64,
    /// Age after which the relay deletes sent messages and inbox entries.
    /// Default `604800000` (7 days).
    pub retention_ms: u64,
    /// Other services that get the messages of some topics, by name. The
    /// relay POSTs each message to the inbox of the service.
    pub destinations: BTreeMap<String, OutboxDestinationConfig>,
    /// The inbox endpoint that takes messages from other services.
    pub inbox: OutboxInboxConfig,
}

/// One remote outbox destination: `[outbox.destinations.<name>]`.
///
/// The relay POSTs each message of `topics` to `url`, signed with
/// `signing_secret`. See `docs/guide/outbox.md`.
#[derive(Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct OutboxDestinationConfig {
    /// The inbox URL of the other service, for example
    /// `https://marketing.internal/_autumn/inbox`.
    pub url: String,
    /// The HMAC key. Write `"${NAME}"` to read it from the environment
    /// variable `NAME`.
    pub signing_secret: Option<String>,
    /// The topics that go to this destination. Each one is the topic of an
    /// `#[event(name = "...")]`.
    pub topics: Vec<String>,
}

impl std::fmt::Debug for OutboxDestinationConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutboxDestinationConfig")
            .field("url", &self.url)
            .field("signing_secret", &redacted(self.signing_secret.as_ref()))
            .field("topics", &self.topics)
            .finish()
    }
}

/// The inbox endpoint: `[outbox.inbox]`.
///
/// When `enabled`, the app serves `POST /_autumn/inbox`. It takes messages
/// that the relay of another service sends. See `docs/guide/outbox.md`.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct OutboxInboxConfig {
    /// Serve the endpoint. Default `false`. Needs `outbox.enabled = true`.
    pub enabled: bool,
    /// The HMAC key. Write `"${NAME}"` to read it from the environment.
    pub signing_secret: Option<String>,
    /// Old keys that still verify during a rotation.
    pub previous_signing_secrets: Vec<String>,
    /// Largest difference between the signature time and now, in seconds.
    /// Default `300`.
    pub timestamp_tolerance_secs: u64,
    /// Largest request body. Default `1048576` (1 MiB).
    pub max_body_bytes: usize,
}

impl Default for OutboxInboxConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            signing_secret: None,
            previous_signing_secrets: Vec::new(),
            timestamp_tolerance_secs: 300,
            max_body_bytes: 1024 * 1024,
        }
    }
}

impl std::fmt::Debug for OutboxInboxConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutboxInboxConfig")
            .field("enabled", &self.enabled)
            .field("signing_secret", &redacted(self.signing_secret.as_ref()))
            .field(
                "previous_signing_secrets",
                &self.previous_signing_secrets.len(),
            )
            .field("timestamp_tolerance_secs", &self.timestamp_tolerance_secs)
            .field("max_body_bytes", &self.max_body_bytes)
            .finish()
    }
}

/// The `Debug` text of a secret: never its value.
pub(super) const fn redacted(secret: Option<&String>) -> &'static str {
    match secret {
        Some(_) => "<redacted>",
        None => "<none>",
    }
}

/// The variable name of a `"${NAME}"` reference, else `None`.
pub(super) fn secret_reference(value: &str) -> Option<&str> {
    value
        .strip_prefix("${")
        .and_then(|rest| rest.strip_suffix('}'))
        .filter(|name| !name.is_empty())
}

/// Replace a `"${NAME}"` reference with the value of `NAME`. An unset
/// variable leaves the reference, so validation names it.
pub(super) fn resolve_secret_reference(env: &dyn Env, value: &mut String) {
    if let Some(name) = secret_reference(value)
        && let Ok(resolved) = env.var(name)
    {
        *value = resolved;
    }
}

impl OutboxConfig {
    /// Check the values the relay needs.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Validation`] when `batch_size`, `max_attempts`
    /// or `lease_ms` is zero, or `max_backoff_ms` is smaller than
    /// `initial_backoff_ms`. With a zero lease, a claim ends at once and the
    /// relay sends nothing.
    pub fn validate(&self) -> Result<(), ConfigError> {
        for (key, value) in [
            (
                "batch_size",
                u64::try_from(self.batch_size).unwrap_or(u64::MAX),
            ),
            ("max_attempts", u64::from(self.max_attempts)),
            ("lease_ms", self.lease_ms),
        ] {
            if value == 0 {
                return Err(ConfigError::Validation(format!(
                    "outbox.{key} must be greater than zero"
                )));
            }
        }
        if self.max_backoff_ms < self.initial_backoff_ms {
            return Err(ConfigError::Validation(
                "outbox.max_backoff_ms must not be smaller than outbox.initial_backoff_ms"
                    .to_owned(),
            ));
        }
        self.validate_destinations()?;
        self.validate_inbox()
    }

    /// Whether the app serves the inbox endpoint: `enabled` and
    /// `inbox.enabled` are both `true`.
    #[must_use]
    pub const fn serves_inbox(&self) -> bool {
        self.enabled && self.inbox.enabled
    }

    fn validate_destinations(&self) -> Result<(), ConfigError> {
        let mut owners: BTreeMap<&str, &str> = BTreeMap::new();
        for (name, destination) in &self.destinations {
            let key = format!("outbox.destinations.{name}");
            let uri = destination.url.parse::<http::Uri>().ok();
            let web_url = uri.as_ref().is_some_and(|uri| {
                matches!(uri.scheme_str(), Some("http" | "https")) && uri.host().is_some()
            });
            if !web_url {
                return Err(ConfigError::Validation(format!(
                    "{key}.url must be an http:// or https:// URL"
                )));
            }
            if destination.topics.is_empty() {
                return Err(ConfigError::Validation(format!(
                    "{key}.topics must name at least one topic"
                )));
            }
            for topic in &destination.topics {
                if topic.starts_with(OUTBOX_RESERVED_TOPIC_PREFIX) {
                    return Err(ConfigError::Validation(format!(
                        "{key}: topic {topic:?} uses the reserved prefix \
                         `{OUTBOX_RESERVED_TOPIC_PREFIX}`"
                    )));
                }
                if !is_valid_outbox_topic(topic) {
                    return Err(ConfigError::Validation(format!(
                        "{key}: topic {topic:?} must use only A-Z a-z 0-9 . _ : -"
                    )));
                }
                if let Some(other) = owners.insert(topic, name) {
                    return Err(ConfigError::Validation(format!(
                        "outbox topic {topic:?} is in more than one destination \
                         ({other:?} and {name:?})"
                    )));
                }
            }
            check_secret(
                &format!("{key}.signing_secret"),
                destination.signing_secret.as_ref(),
            )?;
        }
        Ok(())
    }

    fn validate_inbox(&self) -> Result<(), ConfigError> {
        if !self.inbox.enabled {
            return Ok(());
        }
        if !self.enabled {
            return Err(ConfigError::Validation(
                "outbox.inbox.enabled needs outbox.enabled = true: the inbox hands each \
                 message to the relay"
                    .to_owned(),
            ));
        }
        // A copy is dropped only while its inbox row exists. The purge deletes
        // rows after `retention_ms`, so a signature must expire before that. A
        // time ahead of the receiver clock stays valid for up to two
        // tolerances after the inbox takes it.
        if self.inbox.timestamp_tolerance_secs.saturating_mul(2_000) >= self.retention_ms {
            return Err(ConfigError::Validation(
                "outbox.retention_ms must be longer than two times \
                 outbox.inbox.timestamp_tolerance_secs: else a copy can arrive after the purge"
                    .to_owned(),
            ));
        }
        check_secret(
            "outbox.inbox.signing_secret",
            self.inbox.signing_secret.as_ref(),
        )?;
        for (index, previous) in self.inbox.previous_signing_secrets.iter().enumerate() {
            check_secret(
                &format!("outbox.inbox.previous_signing_secrets[{index}]"),
                Some(previous),
            )?;
        }
        Ok(())
    }

    /// Check the strength of each signing secret. In production a weak or
    /// template secret is an error, as for signed webhooks.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Validation`] that names the weak secret.
    pub fn validate_signing_secrets(&self, is_production: bool) -> Result<(), ConfigError> {
        let mut secrets: Vec<(String, &String)> = Vec::new();
        for (name, destination) in &self.destinations {
            if let Some(secret) = &destination.signing_secret {
                secrets.push((format!("outbox.destinations.{name}.signing_secret"), secret));
            }
        }
        if self.inbox.enabled {
            if let Some(secret) = &self.inbox.signing_secret {
                secrets.push(("outbox.inbox.signing_secret".to_owned(), secret));
            }
            for (index, secret) in self.inbox.previous_signing_secrets.iter().enumerate() {
                secrets.push((
                    format!("outbox.inbox.previous_signing_secrets[{index}]"),
                    secret,
                ));
            }
        }
        for (key, secret) in secrets {
            crate::security::config::validate_signing_secret(Some(secret), is_production)
                .map_err(|reason| ConfigError::Validation(format!("{key}: {reason}")))?;
        }
        Ok(())
    }

    /// Resolve each `"${NAME}"` secret reference from `env`.
    pub(super) fn resolve_secret_references(&mut self, env: &dyn Env) {
        for destination in self.destinations.values_mut() {
            if let Some(secret) = destination.signing_secret.as_mut() {
                resolve_secret_reference(env, secret);
            }
        }
        if let Some(secret) = self.inbox.signing_secret.as_mut() {
            resolve_secret_reference(env, secret);
        }
        for secret in &mut self.inbox.previous_signing_secrets {
            resolve_secret_reference(env, secret);
        }
    }
}

/// Outbox topics that start with this prefix belong to the framework.
pub const OUTBOX_RESERVED_TOPIC_PREFIX: &str = "autumn.";

/// `true` when `topic` uses only `A-Z a-z 0-9 . _ : -`. The relay puts
/// topics in its SQL text, so no other character is allowed.
pub fn is_valid_outbox_topic(topic: &str) -> bool {
    !topic.is_empty()
        && topic
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

/// A signing secret must be set, must not be empty, and must not be an
/// unresolved `"${NAME}"` reference.
pub(super) fn check_secret(key: &str, secret: Option<&String>) -> Result<(), ConfigError> {
    let Some(secret) = secret.filter(|secret| !secret.is_empty()) else {
        return Err(ConfigError::Validation(format!("{key} is required")));
    };
    if let Some(name) = secret_reference(secret) {
        return Err(ConfigError::Validation(format!(
            "{key} reads the environment variable {name}, which is not set"
        )));
    }
    Ok(())
}

impl Default for OutboxConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            poll_interval_ms: 500,
            batch_size: 100,
            max_attempts: 10,
            initial_backoff_ms: 1_000,
            max_backoff_ms: 300_000,
            lease_ms: 60_000,
            retention_ms: 604_800_000,
            destinations: BTreeMap::new(),
            inbox: OutboxInboxConfig::default(),
        }
    }
}
