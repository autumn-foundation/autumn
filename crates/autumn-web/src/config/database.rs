//! The `[database]` section, its fleet and its shards.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::defaults::{
    default_connect_timeout, default_max_connections_warn_threshold,
    default_migration_lock_retries, default_migration_lock_timeout, default_pin_after_write_secs,
    default_pool_size, default_warn_on_pooler,
};
use super::error::ConfigError;
use super::loader::{
    default_slow_query_threshold, deserialize_duration, deserialize_option_duration,
};
use super::route_groups::is_in_memory_sqlite_target;

/// Behavior when a configured read replica is unavailable or stale.
#[derive(Debug, Clone, Copy, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ReplicaFallback {
    /// Readiness should fail when the configured replica cannot safely serve reads.
    #[default]
    FailReadiness,
    /// Read paths may use the primary when the replica is unavailable or stale.
    Primary,
}

impl std::str::FromStr for ReplicaFallback {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "fail_readiness" | "fail-readiness" | "fail" => Ok(Self::FailReadiness),
            "primary" | "fallback_to_primary" | "fallback-to-primary" => Ok(Self::Primary),
            _ => Err(()),
        }
    }
}

/// Strategy for routing reads that follow a write within the same request or
/// client session.
///
/// Replication is asynchronous: a read immediately after a write can land on a
/// lagging replica and return stale data (the read-your-own-writes anomaly).
/// This setting lets Autumn pin such reads to the primary.
///
/// Configured via `database.read_your_writes` in `autumn.toml` or
/// `AUTUMN_DATABASE__READ_YOUR_WRITES` in the environment.
///
/// Default: `off` (preserves today's behavior — no post-write pinning).
#[derive(Debug, Clone, Copy, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ReadYourWrites {
    /// No post-write read pinning. Replica reads are always served from the
    /// replica. This is the default and preserves existing behavior exactly.
    #[default]
    Off,
    /// Once the current request checks out a **primary** connection (via `Db`
    /// or a generated mutating repository method), all subsequent
    /// replica-eligible reads within the same request are redirected to the
    /// primary. Analogous to Laravel's "sticky" behavior.
    Request,
    /// Like `request`, and additionally pins a client's reads to the primary
    /// for [`pin_after_write_secs`](DatabaseConfig::pin_after_write_secs)
    /// seconds after a write, via a signed `autumn.ryw` cookie. Reads within
    /// that window are served from the primary even if the request itself
    /// performed no write. Analogous to Rails' automatic role switching.
    Session,
}

impl std::str::FromStr for ReadYourWrites {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" => Ok(Self::Off),
            "request" => Ok(Self::Request),
            "session" => Ok(Self::Session),
            _ => Err(()),
        }
    }
}

/// A logical slot assignment entry in a shard's `slots` list.
///
/// Accepts a single slot index (`5`) or an inclusive range written as a
/// string (`"0-31"`). A string holding a single number (`"5"`) is also
/// accepted so environment-variable overrides can pass everything as text.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum SlotSpec {
    /// A single slot index.
    Index(u16),
    /// `"A-B"` inclusive range, or `"N"` single index.
    Range(String),
}

impl SlotSpec {
    /// Expand into concrete slot indices.
    ///
    /// # Errors
    ///
    /// Returns a human-readable message when a range string is malformed
    /// or inverted (`"31-0"`).
    pub fn expand(&self) -> Result<Vec<u16>, String> {
        match self {
            Self::Index(slot) => Ok(vec![*slot]),
            Self::Range(spec) => {
                let spec = spec.trim();
                let parse = |s: &str| {
                    s.trim()
                        .parse::<u16>()
                        .map_err(|_| format!("invalid slot {s:?} in {spec:?}"))
                };
                match spec.split_once('-') {
                    None => Ok(vec![parse(spec)?]),
                    Some((start, end)) => {
                        let (start, end) = (parse(start)?, parse(end)?);
                        if start > end {
                            return Err(format!("inverted slot range {spec:?}"));
                        }
                        Ok((start..=end).collect())
                    }
                }
            }
        }
    }
}

/// One horizontal shard of the application's data, declared via
/// `[[database.shards]]` in `autumn.toml`.
///
/// Each shard is a full primary/replica topology of its own, so the
/// replica story composes with sharding: any shard may have a read
/// replica, role-specific pool sizes, and its own fallback behavior.
/// Fields left unset fall back to the corresponding `[database]` value.
///
/// # Routing: keys → logical slots → shards
///
/// Routing keys hash onto a fixed set of [`SLOT_COUNT`] (16384) **logical
/// slots**, and each slot maps to one shard. The key→slot hash is a
/// permanent contract; the slot→shard map is plain configuration. Growing
/// from two shards to three means moving whole slots — copy a slot's rows
/// to the new shard, flip its `slots` entry, deploy — without rehashing
/// any keys.
///
/// When **every** shard declares [`slots`](Self::slots), declaration
/// order is meaningless and entries can be reordered, renamed, or
/// removed freely (as long as the map still covers every slot exactly
/// once). When **no** shard declares `slots`, the framework auto-splits
/// the slot space into contiguous even ranges **by declaration order**
/// — convenient to start with, but reordering entries then moves data.
/// Pin explicit `slots` before making any topology change.
///
/// # Example
///
/// ```toml
/// [database]
/// primary_url = "postgres://db-control/app"   # control role: jobs, sessions, flags
///
/// [[database.shards]]
/// name = "shard0"
/// primary_url = "postgres://db-shard0/app"
/// slots = ["0-8191"]
///
/// [[database.shards]]
/// name = "shard1"
/// primary_url = "postgres://db-shard1/app"
/// slots = ["8192-16383"]
/// replica_url = "postgres://db-shard1-ro/app"
/// replica_fallback = "primary"
/// ```
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ShardConfig {
    /// Stable shard identity used in logs, metric tags, health component
    /// names (`db:shard:<name>`), and `autumn migrate --shard <name>`.
    ///
    /// Must be non-empty, unique across shards, and restricted to
    /// `[a-z0-9_-]` so it can be embedded in metric/health keys.
    pub name: String,

    /// Postgres URL for this shard's primary/write role. Required.
    pub primary_url: String,

    /// Logical slots this shard owns, as indices and/or `"A-B"` inclusive
    /// ranges (e.g. `slots = ["0-8191", 16000, "16382-16383"]`).
    ///
    /// All-or-none across shards: either every shard declares `slots`
    /// (explicit map covering `0..16384` exactly once; an empty list
    /// marks a drained shard being decommissioned) or none does
    /// (contiguous auto-split by declaration order).
    #[serde(default)]
    pub slots: Option<Vec<SlotSpec>>,

    /// Optional Postgres URL for this shard's read-replica role.
    #[serde(default)]
    pub replica_url: Option<String>,

    /// Optional primary pool size override. Falls back to
    /// `database.primary_pool_size`, then `database.pool_size`.
    #[serde(default)]
    pub primary_pool_size: Option<usize>,

    /// Optional replica pool size override. Falls back to
    /// `database.replica_pool_size`, then `database.pool_size`.
    #[serde(default)]
    pub replica_pool_size: Option<usize>,

    /// Optional replica fallback override. Falls back to
    /// `database.replica_fallback`.
    #[serde(default)]
    pub replica_fallback: Option<ReplicaFallback>,
}

impl ShardConfig {
    /// Resolved primary pool size for this shard.
    #[must_use]
    pub fn effective_primary_pool_size(&self, defaults: &DatabaseConfig) -> usize {
        self.primary_pool_size
            .unwrap_or_else(|| defaults.effective_primary_pool_size())
    }

    /// Resolved replica pool size for this shard.
    #[must_use]
    pub fn effective_replica_pool_size(&self, defaults: &DatabaseConfig) -> usize {
        self.replica_pool_size
            .unwrap_or_else(|| defaults.effective_replica_pool_size())
    }

    /// Resolved replica fallback behavior for this shard.
    #[must_use]
    pub fn effective_replica_fallback(&self, defaults: &DatabaseConfig) -> ReplicaFallback {
        self.replica_fallback.unwrap_or(defaults.replica_fallback)
    }
}

/// Which database engine a configured connection target names.
///
/// Autumn recognizes two backends. Postgres is the default runtime; `SQLite`
/// (issue #1614) is served by the runtime built with the crate's `sqlite`
/// cargo feature. Detection here is backend-neutral and always compiled, so a
/// `SQLite` target validates on either build; a build that cannot serve the
/// detected backend refuses at pool construction with a message naming the
/// feature (see [`create_pool`](crate::db::create_pool)).
///
/// # Detection rules
///
/// [`DatabaseBackend::detect`] classifies a target string by its scheme:
///
/// - `postgres://` / `postgresql://` URLs, and libpq keyword/value strings
///   (`host=db user=app sslmode=require`), are [`Postgres`](Self::Postgres) —
///   exactly the shapes the connection pool already accepts.
/// - `sqlite://<path>`, `sqlite:<path>`, and `file:<path>` targets are
///   [`Sqlite`](Self::Sqlite). `sqlite://` is the canonical, unambiguous form
///   and should be preferred.
/// - Anything else (including a **bare filesystem path** like
///   `/var/lib/app.db`) is deliberately *not* recognized and returns `None`.
///   A bare path is ambiguous — it carries no scheme distinguishing it from a
///   typo'd URL — so callers must spell `SQLite` targets with an explicit
///   `sqlite://` (or `sqlite:` / `file:`) scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatabaseBackend {
    /// `PostgreSQL` — the default runtime backend.
    Postgres,
    /// `SQLite` — served by a build compiled with the `sqlite` feature
    /// (issue #1614); refused at pool construction by any other build.
    Sqlite,
}

impl DatabaseBackend {
    /// Detect the backend named by a database target string, or `None` when the
    /// target matches no recognized shape. See the [type docs](Self) for the
    /// full rule table, including why a bare filesystem path is not recognized.
    #[must_use]
    pub fn detect(target: &str) -> Option<Self> {
        // Check the SQLite schemes first: they are unambiguous prefixes and
        // never overlap with a Postgres URL or keyword/value string.
        if is_sqlite_target(target) {
            Some(Self::Sqlite)
        } else if is_pg_connection_string(target) {
            Some(Self::Postgres)
        } else {
            None
        }
    }

    /// Lowercase name used in boot-time error messages.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Postgres => "postgres",
            Self::Sqlite => "sqlite",
        }
    }
}

impl std::fmt::Display for DatabaseBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether `s` names a `SQLite` target: the canonical `sqlite://<path>` URL, the
/// shorter `sqlite:<path>` form, or a `file:<path>` target. A bare filesystem
/// path is intentionally excluded (see [`DatabaseBackend`]).
pub(super) fn is_sqlite_target(s: &str) -> bool {
    // `sqlite://` is subsumed by the `sqlite:` prefix; both are accepted.
    s.starts_with("sqlite:") || s.starts_with("file:")
}

/// Database connection configuration.
///
/// When `url` is `None` (the default), the application runs without a
/// database -- useful for static-site or API-gateway use cases. Set a
/// Postgres URL to enable the connection pool and the [`Db`](crate::Db)
/// extractor.
///
/// # Defaults
///
/// | Field | Default |
/// |-------|---------|
/// | `url` | `None` |
/// | `primary_url` | `None` |
/// | `replica_url` | `None` |
/// | `pool_size` | `10` |
/// | `primary_pool_size` | `None` |
/// | `replica_pool_size` | `None` |
/// | `replica_fallback` | `fail_readiness` |
/// | `connect_timeout_secs` | `5` |
/// | `auto_migrate` | `None` |
/// | `auto_migrate_in_production` | `false` |
/// | `shards` | `[]` |
///
/// # Examples
///
/// ```rust
/// use autumn_web::config::DatabaseConfig;
///
/// let db = DatabaseConfig::default();
/// assert!(db.url.is_none());
/// assert_eq!(db.pool_size, 10);
/// ```
#[derive(Debug, Clone, Deserialize)]
pub struct DatabaseConfig {
    /// Postgres connection URL. `None` means no database is configured.
    ///
    /// Compatibility alias for the primary/write role. New multi-role
    /// deployments should prefer [`primary_url`](Self::primary_url).
    ///
    /// When present, must start with `postgres://` or `postgresql://`, or be
    /// a libpq-style keyword/value connection string
    /// (`host=db user=app dbname=app sslmode=require`).
    #[serde(default)]
    pub url: Option<String>,

    /// Postgres URL for the primary/write role.
    ///
    /// All writes, transactions, advisory locks, and migrations use this role.
    /// When unset, [`url`](Self::url) remains the single-primary fallback.
    #[serde(default)]
    pub primary_url: Option<String>,

    /// Optional Postgres URL for the read/replica role.
    ///
    /// Read-only paths may use this pool when configured. If omitted, read
    /// paths use the primary role.
    #[serde(default)]
    pub replica_url: Option<String>,

    /// Maximum number of connections in the pool. Default: `10`.
    ///
    /// Compatibility/default pool size used for both roles unless a
    /// role-specific size is set.
    #[serde(default = "default_pool_size")]
    pub pool_size: usize,

    /// Optional primary/write role pool size.
    #[serde(default)]
    pub primary_pool_size: Option<usize>,

    /// Optional read/replica role pool size.
    #[serde(default)]
    pub replica_pool_size: Option<usize>,

    /// Deterministic behavior for configured replicas that cannot safely serve
    /// reads. Default: fail readiness.
    #[serde(default)]
    pub replica_fallback: ReplicaFallback,

    /// Post-write read pinning strategy. Default: `off` (no pinning).
    ///
    /// Set to `request` to pin reads to the primary for the remainder of the
    /// request after the first write. Set to `session` to additionally pin
    /// reads across requests via a signed cookie.
    ///
    /// Override via `AUTUMN_DATABASE__READ_YOUR_WRITES`.
    #[serde(default)]
    pub read_your_writes: ReadYourWrites,

    /// Duration (seconds) for cross-request session pins.
    ///
    /// Only used when `read_your_writes = "session"`. A signed `autumn.ryw`
    /// cookie pins the client's reads to the primary for this many seconds
    /// after a write. Default: `5`.
    ///
    /// Override via `AUTUMN_DATABASE__PIN_AFTER_WRITE_SECS`.
    #[serde(default = "default_pin_after_write_secs")]
    pub pin_after_write_secs: u64,

    /// Maximum replica lag, in milliseconds (issue #3065).
    ///
    /// When set, the app measures the replica lag in the background, and
    /// `/ready` reports the last sample. While the lag is over the limit, or
    /// not known, reads go to
    /// the primary. Lag alone does not fail readiness. `None` or `0` turns
    /// the check off. Override via `AUTUMN_DATABASE__REPLICA_MAX_LAG_MS`.
    #[serde(default)]
    pub replica_max_lag_ms: Option<u64>,

    /// Log a warning at boot when a database URL looks like a connection
    /// pooler (`PgBouncer`, RDS Proxy, Supavisor, Neon). Default: `true`.
    /// See `docs/guide/connection-poolers.md`. Override via
    /// `AUTUMN_DATABASE__WARN_ON_POOLER`.
    #[serde(default = "default_warn_on_pooler")]
    pub warn_on_pooler: bool,

    /// Seconds to wait while acquiring a pooled connection, including
    /// creating a new connection when the pool grows.
    /// Default: `5`.
    #[serde(default = "default_connect_timeout")]
    pub connect_timeout_secs: u64,

    /// Bounded startup wait (seconds) for the database to become reachable
    /// before the migrator fails. `0` (the default) disables the wait and
    /// preserves the current fail-fast behaviour — a single connection attempt,
    /// no retry.  Set a non-zero value (e.g. `60`) to have `autumn migrate`
    /// retry with capped exponential backoff until either the database accepts
    /// connections or the window elapses.
    ///
    /// Override via `AUTUMN_DATABASE__STARTUP_WAIT_SECS`.
    #[serde(default)]
    pub startup_wait_secs: u64,

    /// Profile-agnostic explicit override for startup migration auto-apply
    /// (issue #1903). `None` (the default, when the key is absent) leaves the
    /// decision to convention: `dev`/`development` auto-apply, every other
    /// profile (`prod`/`production` **and** custom names like `fly`/`staging`)
    /// is opt-in. `Some(true)` / `Some(false)` overrides that convention on
    /// **any** profile.
    ///
    /// This supersedes [`Self::auto_migrate_in_production`], which is retained
    /// as a back-compat alias: when `auto_migrate` is unset but
    /// `auto_migrate_in_production = true`, auto-apply is enabled on any
    /// non-`dev` profile (so a custom-profile operator's existing config finally
    /// takes effect). `auto_migrate` wins when both are set.
    ///
    /// Override via `AUTUMN_DATABASE__AUTO_MIGRATE`.
    #[serde(default)]
    pub auto_migrate: Option<bool>,

    /// Back-compat alias for [`Self::auto_migrate`] (issue #1903). When `true`,
    /// permits automatic migration application on any non-`dev` profile (not
    /// just `prod`/`production` — the old name-gated behavior silently skipped
    /// custom profiles). Default: `false`. Prefer setting `auto_migrate`
    /// directly; this key is honored only when `auto_migrate` is unset.
    ///
    /// Keep this disabled for multi-replica production fleets and use an
    /// explicit migration job (`autumn migrate`) instead.
    #[serde(default)]
    pub auto_migrate_in_production: bool,

    /// Optional database statement timeout. `"0s"` disables it. Unset keeps
    /// the timeout of the database role (`ALTER ROLE ... SET`), if it has one.
    ///
    /// Set as a session `SET` on checkout, and again as `SET LOCAL` at the
    /// start of each framework transaction, so a transaction pooler such as
    /// `PgBouncer` cannot drop it. The `prod` profile sets `30s` (#3057).
    ///
    /// Override via `AUTUMN_DATABASE__STATEMENT_TIMEOUT`.
    #[serde(deserialize_with = "deserialize_option_duration", default)]
    pub statement_timeout: Option<std::time::Duration>,

    /// Optional `idle_in_transaction_session_timeout`. `"0s"` disables it.
    ///
    /// Set as `SET LOCAL` at the start of each framework transaction. Postgres
    /// ends a session that stays idle in an open transaction for longer than
    /// this. The `prod` profile sets `60s` (#3057).
    ///
    /// Override via `AUTUMN_DATABASE__IDLE_IN_TRANSACTION_TIMEOUT`.
    #[serde(deserialize_with = "deserialize_option_duration", default)]
    pub idle_in_transaction_timeout: Option<std::time::Duration>,

    /// Postgres `lock_timeout` for the migration session. Default: `5s`.
    /// `"0s"` disables it.
    ///
    /// A migration that waits longer than this for a table lock fails, and
    /// the migrator retries it (see [`Self::migration_lock_retries`]). This
    /// stops a DDL statement that queues behind a long transaction from
    /// blocking all traffic on that table (#3057).
    ///
    /// Override via `AUTUMN_DATABASE__MIGRATION_LOCK_TIMEOUT`.
    #[serde(
        deserialize_with = "deserialize_duration",
        default = "default_migration_lock_timeout"
    )]
    pub migration_lock_timeout: std::time::Duration,

    /// Retries after a migration fails on `migration_lock_timeout`.
    /// Default: `5`. `0` disables the retry. Each retry waits a jittered,
    /// exponential delay.
    ///
    /// Override via `AUTUMN_DATABASE__MIGRATION_LOCK_RETRIES`.
    #[serde(default = "default_migration_lock_retries")]
    pub migration_lock_retries: u32,

    /// Slow query threshold. Default: `500ms`.
    ///
    /// Two warnings use it. `slow database query`: one instrumented
    /// statement took this long. `database connection held past
    /// slow_query_threshold`: a handler held a `Db` this long. A hold covers
    /// all work in that time, not one statement.
    #[serde(
        deserialize_with = "deserialize_duration",
        default = "default_slow_query_threshold"
    )]
    pub slow_query_threshold: std::time::Duration,

    /// Horizontal shards, declared as `[[database.shards]]` entries.
    ///
    /// Empty (the default) means the application is unsharded and only the
    /// `url`/`primary_url`/`replica_url` roles above apply. When non-empty,
    /// those top-level roles become the **control** topology — framework
    /// state (jobs, scheduler locks, sessions, feature flags) lives there
    /// while tenant data is routed across the shards. See [`ShardConfig`].
    #[serde(default)]
    pub shards: Vec<ShardConfig>,

    /// Route tenants through the control-plane `_autumn_shard_directory` table
    /// (a [`DirectoryShardRouter`](crate::sharding::DirectoryShardRouter))
    /// instead of pure slot-hash routing. Default: `false`.
    ///
    /// Tenants with a directory row are pinned to the named shard; everyone
    /// else falls back to the hash router. Usually set via
    /// [`AppBuilder::with_directory_shard_router`](crate::app::AppBuilder::with_directory_shard_router).
    /// Ignored when no shards are configured or an explicit
    /// [`with_shard_router`](crate::app::AppBuilder::with_shard_router) is set.
    #[serde(default)]
    pub directory_shard_router: bool,

    /// Emit a startup warning when the aggregate maximum connection count
    /// across the control topology and every shard pool reaches this value.
    /// Default: `100`.
    ///
    /// Pool sizes multiply across shards: an N-shard fleet with a pool size
    /// of 20 opens up to `20 * N` connections, which can exhaust Postgres's
    /// `max_connections` (default 100) long before the app looks busy. This
    /// threshold surfaces that footgun at boot. Set to `0` to disable.
    #[serde(default = "default_max_connections_warn_threshold")]
    pub max_connections_warn_threshold: usize,

    /// `SQLite` only: `PRAGMA mmap_size` for each pooled connection, in bytes.
    /// Default: `0` (off).
    ///
    /// Memory-mapped reads can be about two times faster on a large database
    /// that the app reads often. An I/O error on a mapped file stops the
    /// process with `SIGBUS`. Read `docs/guide/sqlite-in-production.md`
    /// before you set it. It does not apply to [`fleet`](Self::fleet).
    ///
    /// Override via `AUTUMN_DATABASE__MMAP_SIZE`.
    #[serde(default)]
    pub mmap_size: u64,

    /// `SQLite` only: the page cache of each pooled connection, in KiB, set
    /// as `PRAGMA cache_size = -N`. Default: `0` (the `SQLite` default, about
    /// 2 MiB). It does not apply to [`fleet`](Self::fleet).
    ///
    /// Override via `AUTUMN_DATABASE__CACHE_SIZE_KIB`.
    #[serde(default)]
    pub cache_size_kib: u64,

    /// A fleet of `SQLite` databases: one file per tenant or one per routing
    /// slot (ADR 0019). `None` (the default) means no fleet.
    ///
    /// With a fleet, the top-level `url` is the **control** database (sessions,
    /// jobs, flags) and tenant data is routed by [`ShardedDb`](crate::sharding::ShardedDb),
    /// [`Shards`](crate::sharding::Shards) and `#[repository(sharded)]` to a
    /// database file opened on first use. Requires the `sqlite` feature and a
    /// `sqlite:` control database; mutually exclusive with
    /// [`shards`](Self::shards). See [`DatabaseFleetConfig`].
    #[serde(default)]
    pub fleet: Option<DatabaseFleetConfig>,

    /// One connection role per boundary, as `[database.roles.<boundary>]`.
    /// Empty (the default) means one role for the whole app. See
    /// [`DatabaseRoleConfig`](crate::db_roles::DatabaseRoleConfig).
    #[serde(default)]
    pub roles: std::collections::BTreeMap<String, crate::db_roles::DatabaseRoleConfig>,
}

/// What an open does when the fleet already holds `max_open` databases.
///
/// The fleet does not close a database that is in use or that was used within
/// [`min_residency`](DatabaseFleetConfig::min_residency). The cap applies to
/// opens for requests. A background open never passes it, with any policy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FleetMaxOpenPolicy {
    /// Open anyway. `max_open` is a soft limit that a burst can pass. The
    /// sweeper closes the extra databases after the burst. This is the default.
    #[default]
    Soft,
    /// Wait for a free slot, for at most `connect_timeout_secs`. Then answer
    /// `503`. The count of open and closing databases never passes `max_open`.
    Wait,
    /// Answer `503` with `Retry-After` at once when no idle database can
    /// close. If one can close, wait for that close, for at most
    /// `connect_timeout_secs`. The count of open and closing databases never
    /// passes `max_open`.
    Refuse,
}

impl FleetMaxOpenPolicy {
    /// The name used in `autumn.toml` and in the environment.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Soft => "soft",
            Self::Wait => "wait",
            Self::Refuse => "refuse",
        }
    }
}

impl std::fmt::Display for FleetMaxOpenPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for FleetMaxOpenPolicy {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "soft" => Ok(Self::Soft),
            "wait" => Ok(Self::Wait),
            "refuse" => Ok(Self::Refuse),
            other => Err(format!(
                "expected `soft`, `wait` or `refuse`, got {other:?}"
            )),
        }
    }
}

/// `[database.fleet]`: one `SQLite` database per tenant or per routing slot.
///
/// ```toml
/// [database]
/// url = "sqlite:///var/lib/app/control.db"
///
/// [database.fleet]
/// mode = "tenant"                  # or "slot"
/// root = "/var/lib/app/fleet"
/// # path = "{bucket}/{tenant}.db"  # the default for mode = "tenant"
/// max_open = 256
/// ```
///
/// See [`crate::fleet_layout`] for the path template rules and ADR 0019 for
/// the design.
#[derive(Debug, Clone, Deserialize)]
pub struct DatabaseFleetConfig {
    /// What one database holds: a tenant, or a routing slot.
    pub mode: crate::fleet_layout::FleetMode,

    /// Directory that holds the fleet. Created at boot when missing. Must be
    /// on local storage (`SQLite` file locking is not safe on network file
    /// systems).
    pub root: String,

    /// Path template under [`root`](Self::root). Default:
    /// [`FleetMode::default_path`](crate::fleet_layout::FleetMode::default_path).
    #[serde(default)]
    pub path: Option<String>,

    /// Databases kept open at once, as a soft limit. Default: `256`.
    ///
    /// Past this, the sweeper closes the least recently used idle database.
    /// It does not close a database that is in use or that was used within
    /// [`min_residency`](Self::min_residency). With `max_open_policy = "soft"`,
    /// an open never waits for room. Thus a burst across many keys can open
    /// more databases than this value. The count decreases when the burst
    /// stops. See [`max_open_policy`](Self::max_open_policy) for a hard limit.
    ///
    /// Each open database holds up to [`pool_size`](Self::pool_size)
    /// connections, and about `2 × pool_size + 1` file descriptors (the
    /// database and `-wal` per connection, one `-shm`). With the `"soft"`
    /// policy, set the open-file limit (`ulimit -n`) for the peak count, not
    /// for this value.
    #[serde(default = "default_fleet_max_open")]
    pub max_open: usize,

    /// What an open does when the fleet already holds
    /// [`max_open`](Self::max_open) databases. Default: `"soft"`.
    ///
    /// - `"soft"`: open anyway (see `max_open`).
    /// - `"wait"`: wait for a free slot, for at most `connect_timeout_secs`,
    ///   then answer `503`.
    /// - `"refuse"`: answer `503` with `Retry-After` at once when no idle
    ///   database can close. If one can close, wait for that close, for at
    ///   most `connect_timeout_secs`.
    ///
    /// With `"wait"` or `"refuse"`, the count of open and closing databases
    /// never passes `max_open`. The fleet databases then hold at most
    /// `max_open × (2 × pool_size + 1)` file descriptors. Replicas, the
    /// control database and sockets use more.
    ///
    /// The fleet keeps a database open while it is in use or was used within
    /// [`min_residency`](Self::min_residency). A burst of new keys gets `503`
    /// until that time ends. `Retry-After` is `min_residency` rounded up to
    /// whole seconds (from 1 to 30).
    ///
    /// The cap counts a request for any key, also one that does not exist.
    /// Check the tenant id before you open its database. With `"wait"`, set a
    /// request limit too: a parked request holds its task for the timeout.
    ///
    /// This policy does not apply to
    /// [`max_resident_bytes`](Self::max_resident_bytes). With `"wait"` and
    /// `"refuse"`, a database that is too large stays open.
    #[serde(default)]
    pub max_open_policy: FleetMaxOpenPolicy,

    /// A soft limit, in bytes, on the memory of the open databases. Default:
    /// `0` (no limit).
    ///
    /// Each engine reports the memory of one open database. The `SQLite`
    /// engine counts about 2 MB of page cache for each connection. Above the
    /// limit, the fleet closes the least recently used idle database. The
    /// rules are the same as for [`max_open`](Self::max_open) with the
    /// `"soft"` policy. The fleet keeps one database open, also when it alone is above the limit.
    /// While the budget is full, a background open gets no room.
    #[serde(default)]
    pub max_resident_bytes: u64,

    /// How long a database stays open after its last use before the
    /// [`max_open`](Self::max_open) sweep can close it. Default: `"2s"`.
    ///
    /// The grace covers a request between the time it gets its database and
    /// the time it gets a connection. A lower value keeps the open count
    /// nearer to `max_open` during a burst, but a request can then reopen a
    /// database that it used a moment before. Use a duration string
    /// (`"500ms"`, `"2s"`). A bare number is milliseconds.
    #[serde(
        default = "default_fleet_min_residency",
        deserialize_with = "deserialize_duration"
    )]
    pub min_residency: std::time::Duration,

    /// Connections per open database. Default: `2`. `SQLite` has one writer
    /// per database, so a large pool only adds lock contention.
    #[serde(default = "default_fleet_pool_size")]
    pub pool_size: usize,

    /// Create a database that does not exist yet on first use. Default:
    /// `true` for `mode = "slot"`, `false` for `mode = "tenant"` — tenant ids
    /// come from requests, so a tenant database is provisioned explicitly
    /// (`DatabaseFleet::provision`, in `autumn_web::db::fleet`)
    /// unless the app opts in here.
    #[serde(default)]
    pub create_on_demand: Option<bool>,

    /// Close a database that has not been used for this long. Default: `300`.
    /// `0` closes databases only when [`max_open`](Self::max_open) is reached.
    #[serde(default = "default_fleet_idle_close_secs")]
    pub idle_close_secs: u64,

    /// With `[replication]` on, rebuild a database whose file is missing from
    /// its replica before opening it. Default: `false`.
    ///
    /// This is how a host with a fresh volume takes over a slot range or a
    /// tenant: the first request restores the database from object storage.
    /// Turn on [`ownership`](Self::ownership) too, so the old owner is fenced
    /// first (ADR 0019 §7).
    ///
    /// The restored database holds what the old owner shipped. After a crash,
    /// up to `[replication] rpo_secs` of its committed writes are missing,
    /// including writes whose requests already returned success.
    #[serde(default)]
    pub restore_missing: bool,

    /// Slot ownership with epochs and fencing (issue #3233). `None`: this
    /// host serves every slot and nothing fences it.
    #[serde(default)]
    pub ownership: Option<FleetOwnershipConfig>,

    /// With `[replication]` on, keep a deleted database's replica this long,
    /// then purge it (issue #3235). Default: `0`, purge at once. Use it as an
    /// undo window: until the retention ends, `DatabaseFleet::restore` and
    /// `autumn fleet restore` bring the database back. Use a duration string
    /// (`"30d"`, `"12h"`). A bare number is milliseconds, and a value under
    /// one minute is refused.
    #[serde(default, deserialize_with = "deserialize_duration")]
    pub replica_retention_after_delete: std::time::Duration,

    /// With `[replication]` on, each worker-role process restores this many
    /// random databases into a scratch directory every `[replication]
    /// verify_interval_secs`, and checks `PRAGMA integrity_check` and the
    /// identity row. The first check runs one interval after start.
    /// `/actuator/health` reports the result under `replication:fleet`.
    /// Default: `1`. `0`, or `verify_interval_secs = 0`, turns the check off.
    #[serde(default = "default_fleet_restore_check_sample")]
    pub restore_check_sample: usize,

    /// With `[replication]` on, the number of threads that ship the fleet
    /// databases. Default: `4`. Range: `1` to `64`. The RPO holds while one
    /// pass over the open databases fits in `sync_interval_secs`. Increase
    /// this value when `last_pass_ms` in `replication:fleet` is near that
    /// interval.
    #[serde(default = "default_fleet_replication_workers")]
    pub replication_workers: usize,

    /// The replica key template of each database. It applies only when
    /// `[replication]` is on. Default: `"{base}/fleet/tenant/{tenant}"`
    /// (`"{base}/fleet/slot/{slot}"` for `mode = "slot"`).
    ///
    /// Use it to keep the key of a replica that the app shipped before it
    /// moved to the fleet. `{base}` is the replication root of the fleet.
    /// Every key of the database is under the rendered root. See
    /// [`ReplicaKeyTemplate`](crate::fleet_layout::ReplicaKeyTemplate) for
    /// the rules.
    #[serde(default)]
    pub replica_key: Option<String>,

    /// `PRAGMA mmap_size` for each fleet database connection, in bytes.
    /// Default: `0` (off). Separate from `database.mmap_size`.
    ///
    /// A fleet file is usually small, and mmap gives it no gain. Each open
    /// database maps its file once per connection, so the worst case is
    /// `mmap_size × max_open × pool_size`.
    #[serde(default)]
    pub mmap_size: u64,

    /// The page cache of each fleet database connection, in KiB. Default:
    /// `0` (the `SQLite` default). Separate from `database.cache_size_kib`.
    #[serde(default)]
    pub cache_size_kib: u64,
}

/// `[database.fleet.ownership]`: the slot ranges this host claims on the
/// ownership table of the control database (ADR 0019 §7).
///
/// ```toml
/// [database.fleet.ownership]
/// owner = "host-a"       # unique per volume
/// slots = ["0-8191"]     # default: every slot
/// lease_secs = 30
/// ```
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct FleetOwnershipConfig {
    /// This host's id in the ownership table. The processes on one volume
    /// (one fleet root) use the same id and the same `slots`. Two volumes
    /// must never share one.
    pub owner: String,

    /// The slot ranges to claim, each `"A-B"` or `N`. Each entry is one claim.
    /// Default: every slot, as one range.
    #[serde(default)]
    pub slots: Vec<SlotSpec>,

    /// The lease, in seconds. The host renews every third of it. Default:
    /// `30`. From `3` to `3600`. Clock skew plus the longest request must be
    /// less than a third of it.
    ///
    /// The lease also sets the takeover time. After a crash, another host
    /// serves the range at most `lease_secs + lease_secs / 3` after the last
    /// renew. A long lease gives a long outage.
    #[serde(default = "default_fleet_lease_secs")]
    pub lease_secs: u64,
}

impl FleetOwnershipConfig {
    /// The ranges as inclusive `(start, end)` pairs, in order.
    ///
    /// # Errors
    ///
    /// A message for a malformed, inverted, out-of-range or overlapping range.
    pub fn ranges(&self) -> Result<Vec<(u16, u16)>, String> {
        if self.slots.is_empty() {
            return Ok(vec![(0, SLOT_COUNT - 1)]);
        }
        let mut ranges = Vec::with_capacity(self.slots.len());
        for spec in &self.slots {
            let range = match spec {
                SlotSpec::Index(slot) => (*slot, *slot),
                SlotSpec::Range(text) => {
                    let slots = spec.expand()?;
                    match (slots.first(), slots.last()) {
                        (Some(start), Some(end)) => (*start, *end),
                        _ => return Err(format!("empty slot range {text:?}")),
                    }
                }
            };
            if range.1 >= SLOT_COUNT {
                return Err(format!(
                    "slot {} is out of range (0-{})",
                    range.1,
                    SLOT_COUNT - 1
                ));
            }
            ranges.push(range);
        }
        ranges.sort_unstable();
        if let Some(pair) = ranges.windows(2).find(|pair| pair[0].1 >= pair[1].0) {
            return Err(format!(
                "slot ranges {}-{} and {}-{} overlap",
                pair[0].0, pair[0].1, pair[1].0, pair[1].1
            ));
        }
        Ok(ranges)
    }

    /// Check the section.
    ///
    /// # Errors
    ///
    /// A [`ConfigError::Validation`] naming the field.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let owner = &self.owner;
        if owner.is_empty()
            || owner.len() > 128
            || owner.chars().any(char::is_control)
            || owner.trim() != owner
        {
            return Err(ConfigError::Validation(
                "database.fleet.ownership.owner must be 1 to 128 bytes, with no control \
                 characters and no white space at the start or end"
                    .to_owned(),
            ));
        }
        self.ranges()
            .map_err(|e| ConfigError::Validation(format!("database.fleet.ownership.slots: {e}")))?;
        if !(3..=3600).contains(&self.lease_secs) {
            return Err(ConfigError::Validation(
                "database.fleet.ownership.lease_secs must be 3 to 3600".to_owned(),
            ));
        }
        Ok(())
    }
}

pub(super) const fn default_fleet_lease_secs() -> u64 {
    30
}

impl DatabaseFleetConfig {
    /// The path template, defaulted by mode.
    #[must_use]
    pub fn path_template(&self) -> &str {
        self.path
            .as_deref()
            .unwrap_or_else(|| self.mode.default_path())
    }

    /// The read tuning of each fleet database connection.
    pub(crate) const fn sqlite_tuning(&self) -> SqliteTuning {
        SqliteTuning {
            mmap_size: self.mmap_size,
            cache_size_kib: self.cache_size_kib,
        }
    }

    /// The most fleet connections that can have a map at the same time, at
    /// `max_open`: `max_open × pool_size`. A burst can open more.
    pub(crate) const fn sqlite_mmap_connections(&self) -> usize {
        self.max_open.saturating_mul(self.pool_size)
    }

    /// The parsed [`replica_key`](Self::replica_key). `None` when it is not
    /// set.
    ///
    /// # Errors
    ///
    /// A [`ConfigError::Validation`] for a template that breaks a rule.
    pub fn replica_key_template(
        &self,
    ) -> Result<Option<crate::fleet_layout::ReplicaKeyTemplate>, ConfigError> {
        self.replica_key
            .as_deref()
            .map(|raw| crate::fleet_layout::ReplicaKeyTemplate::parse(raw, self.mode))
            .transpose()
            .map_err(|e| ConfigError::Validation(e.to_string()))
    }

    /// Whether a missing database is created on first use.
    #[must_use]
    pub fn effective_create_on_demand(&self) -> bool {
        self.create_on_demand
            .unwrap_or_else(|| self.mode.default_create_on_demand())
    }

    /// Check the fleet section on its own (the cross-section rules live in
    /// [`DatabaseConfig::validate`]).
    ///
    /// # Errors
    ///
    /// A [`ConfigError::Validation`] naming the field.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.root.trim().is_empty() {
            return Err(ConfigError::Validation(
                "database.fleet.root must name a directory".to_owned(),
            ));
        }
        if self.root.starts_with("sqlite:") || self.root.starts_with("file:") {
            return Err(ConfigError::Validation(format!(
                "database.fleet.root {:?} is a directory, not a database URL",
                self.root
            )));
        }
        crate::fleet_layout::FleetPathTemplate::parse(self.path_template(), self.mode)
            .map_err(|e| ConfigError::Validation(e.to_string()))?;
        if self.max_open == 0 {
            return Err(ConfigError::Validation(
                "database.fleet.max_open must be at least 1".to_owned(),
            ));
        }
        if self.pool_size == 0 {
            return Err(ConfigError::Validation(
                "database.fleet.pool_size must be at least 1".to_owned(),
            ));
        }
        if !(1..=64).contains(&self.replication_workers) {
            return Err(ConfigError::Validation(
                "database.fleet.replication_workers must be 1 to 64".to_owned(),
            ));
        }
        self.replica_key_template()?;
        check_sqlite_tuning(
            "database.fleet",
            self.sqlite_tuning(),
            self.sqlite_mmap_connections(),
        )?;
        if let Some(ownership) = &self.ownership {
            ownership.validate()?;
        }
        // A bare number is milliseconds: `30` is not 30 days.
        let retention = self.replica_retention_after_delete;
        if !retention.is_zero() && retention < std::time::Duration::from_secs(60) {
            return Err(ConfigError::Validation(format!(
                "database.fleet.replica_retention_after_delete is {retention:?}; use at least \
                 one minute with a unit (\"30d\", \"12h\"), or 0 to purge at once"
            )));
        }
        Ok(())
    }
}

/// A `[database.fleet]` section with every default, made from the env when
/// TOML has none.
pub(super) const fn default_fleet_section(
    mode: crate::fleet_layout::FleetMode,
    root: String,
) -> DatabaseFleetConfig {
    DatabaseFleetConfig {
        mode,
        root,
        path: None,
        max_open: default_fleet_max_open(),
        max_resident_bytes: 0,
        min_residency: default_fleet_min_residency(),
        max_open_policy: FleetMaxOpenPolicy::Soft,
        pool_size: default_fleet_pool_size(),
        create_on_demand: None,
        idle_close_secs: default_fleet_idle_close_secs(),
        restore_missing: false,
        ownership: None,
        replica_retention_after_delete: std::time::Duration::ZERO,
        restore_check_sample: default_fleet_restore_check_sample(),
        replication_workers: default_fleet_replication_workers(),
        replica_key: None,
        mmap_size: 0,
        cache_size_kib: 0,
    }
}

pub(super) const fn default_fleet_max_open() -> usize {
    256
}

/// Optional `SQLite` read tuning for each pooled connection. `0` turns a
/// setting off. See `docs/guide/sqlite-in-production.md`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SqliteTuning {
    /// `PRAGMA mmap_size`, in bytes.
    pub mmap_size: u64,
    /// `PRAGMA cache_size = -N`, in KiB.
    pub cache_size_kib: u64,
}

impl SqliteTuning {
    /// No tuning: `SQLite`'s own defaults.
    #[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
    pub(crate) const OFF: Self = Self {
        mmap_size: 0,
        cache_size_kib: 0,
    };
}

/// The largest `mmap_size` the bundled `SQLite` uses (`SQLITE_MAX_MMAP_SIZE`).
/// `SQLite` uses this value in place of a larger value. It does not return an
/// error.
pub(super) const SQLITE_MAX_MMAP_SIZE: u64 = 0x7fff_0000;

/// The address space that `SQLite` memory maps can use on a 32-bit target.
pub(super) const MMAP_ADDRESS_BUDGET_32_BIT: u64 = 1 << 30;

/// Check `<prefix>.mmap_size` and `<prefix>.cache_size_kib`. `connections` is
/// the most connections that can map the file at once.
pub(super) fn check_sqlite_tuning(
    prefix: &str,
    tuning: SqliteTuning,
    connections: usize,
) -> Result<(), ConfigError> {
    // SQLite reads `mmap_size` as a signed 64-bit integer.
    if tuning.mmap_size > i64::MAX.unsigned_abs() {
        return Err(ConfigError::Validation(format!(
            "{prefix}.mmap_size is {}; the maximum is {}",
            tuning.mmap_size,
            i64::MAX
        )));
    }
    // SQLite reads `cache_size` as a signed 32-bit integer.
    if tuning.cache_size_kib > u64::from(i32::MAX.unsigned_abs()) {
        return Err(ConfigError::Validation(format!(
            "{prefix}.cache_size_kib is {}; the maximum is {}",
            tuning.cache_size_kib,
            i32::MAX
        )));
    }
    check_mmap_address_space(
        &format!("{prefix}.mmap_size"),
        mmap_reservation(tuning.mmap_size, connections),
        usize::BITS,
    )
}

/// The address space that `connections` maps of up to `mmap_size` bytes each
/// can use. `SQLite` caps each map at [`SQLITE_MAX_MMAP_SIZE`].
pub(super) fn mmap_reservation(mmap_size: u64, connections: usize) -> u64 {
    let connections = u64::try_from(connections).unwrap_or(u64::MAX);
    mmap_size
        .min(SQLITE_MAX_MMAP_SIZE)
        .saturating_mul(connections)
}

/// On a target with `pointer_width` of 32 or less, refuse memory maps that
/// can use more than [`MMAP_ADDRESS_BUDGET_32_BIT`] in total. A 64-bit target
/// has address space for any value.
pub(super) fn check_mmap_address_space(
    field: &str,
    reserved: u64,
    pointer_width: u32,
) -> Result<(), ConfigError> {
    if pointer_width > 32 || reserved <= MMAP_ADDRESS_BUDGET_32_BIT {
        return Ok(());
    }
    Err(ConfigError::Validation(format!(
        "{field} can map up to {reserved} bytes; on a 32-bit target the total must be \
         at most {MMAP_ADDRESS_BUDGET_32_BIT} bytes (1 GiB). Decrease the mmap size or \
         the pool sizes"
    )))
}

pub(super) const fn default_fleet_min_residency() -> std::time::Duration {
    std::time::Duration::from_secs(2)
}

pub(super) const fn default_fleet_pool_size() -> usize {
    2
}

pub(super) const fn default_fleet_idle_close_secs() -> u64 {
    300
}

pub(super) const fn default_fleet_restore_check_sample() -> usize {
    1
}

pub(super) const fn default_fleet_replication_workers() -> usize {
    4
}

/// The backend that selects the advice in the boot connection warning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionBackend {
    /// Postgres: the budget is each server's `max_connections`.
    Postgres,
    /// `SQLite`: the budget is the open-file limit of the process.
    Sqlite {
        /// The database files that the pools open: one per pool, and
        /// `max_open` for a fleet.
        databases: usize,
    },
}

/// The files that `SQLite` keeps open: the database and its `-wal` for each
/// connection, and one `-shm` for each database.
pub const fn sqlite_open_files(connections: usize, databases: usize) -> usize {
    connections.saturating_mul(2).saturating_add(databases)
}

/// The boot warning for a high connection count, or `None` below the
/// threshold.
pub fn total_connections_warning(
    total: usize,
    threshold: usize,
    backend: ConnectionBackend,
) -> Option<String> {
    if !should_warn_total_connections(total, threshold) {
        return None;
    }
    let advice = match backend {
        ConnectionBackend::Sqlite { databases } => format!(
            "These connections keep about {files} files open on SQLite (the \
             database and its -wal for each connection, one -shm for each \
             database). database.fleet.max_open is a soft limit: a burst opens \
             more. Set the open-file limit of the process (ulimit -n) above the \
             peak. Or decrease database.fleet.max_open, database.fleet.pool_size or \
             database.pool_size.",
            files = sqlite_open_files(total, databases),
        ),
        ConnectionBackend::Postgres => "Ensure each Postgres server's max_connections \
             (plus headroom for migrations and psql) exceeds the pools that target \
             it, or lower database.pool_size."
            .to_owned(),
    };
    Some(format!(
        "Aggregate database connection count is high: the control topology and \
         all shard pools together may open {total} connections (warn threshold \
         {threshold}). {advice} Set database.max_connections_warn_threshold = 0 \
         to silence."
    ))
}

/// The boot warning for `SQLite` open files near the process limit, or
/// `None`. It fires at 80 % of `limit`, because the process also needs files
/// for sockets and logs. A `threshold` of `0` silences it, as it silences
/// [`total_connections_warning`].
pub fn open_files_warning(files: usize, limit: Option<u64>, threshold: usize) -> Option<String> {
    let limit = limit?;
    let files_wide = u128::try_from(files).unwrap_or(u128::MAX);
    if threshold == 0 || files_wide.saturating_mul(5) < u128::from(limit).saturating_mul(4) {
        return None;
    }
    Some(format!(
        "SQLite may keep about {files} files open at database.fleet.max_open, near \
         the open-file limit of {limit} (ulimit -n). The process also needs files \
         for sockets and logs. With max_open_policy = \"soft\", \
         database.fleet.max_open is a soft limit: a burst opens more. Use \
         \"wait\" or \"refuse\" to bound the count. Increase ulimit -n. Or \
         decrease database.fleet.max_open, database.fleet.pool_size or \
         database.pool_size. Set \
         database.max_connections_warn_threshold = 0 to silence."
    ))
}

/// The soft open-file limit of the process (`RLIMIT_NOFILE`), or `None` when
/// it is unlimited or the platform has no such limit.
#[cfg_attr(
    not(unix),
    allow(
        clippy::unnecessary_wraps,
        clippy::missing_const_for_fn,
        reason = "the unix build reads the limit; other platforms have none"
    )
)]
pub fn open_file_limit() -> Option<u64> {
    #[cfg(unix)]
    {
        use nix::sys::resource::{RLIM_INFINITY, Resource, getrlimit};
        let (soft, _hard) = getrlimit(Resource::RLIMIT_NOFILE).ok()?;
        (soft != RLIM_INFINITY).then_some(soft)
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Decide whether the aggregate connection count warrants a startup warning.
///
/// Pure so the boundary condition is unit-testable without booting an app.
/// A `threshold` of `0` disables the warning entirely.
pub const fn should_warn_total_connections(total: usize, threshold: usize) -> bool {
    threshold != 0 && total >= threshold
}

/// Render a sorted slot list as compact `A-B` ranges for error messages
/// (a gap in a 16384-slot map would otherwise print thousands of indices).
pub(super) fn format_slot_ranges(slots: &[usize]) -> String {
    fn render(start: usize, end: usize) -> String {
        if start == end {
            start.to_string()
        } else {
            format!("{start}-{end}")
        }
    }
    let mut ranges: Vec<String> = Vec::new();
    let mut iter = slots.iter().copied();
    let Some(mut start) = iter.next() else {
        return String::new();
    };
    let mut end = start;
    for slot in iter {
        if slot != end + 1 {
            ranges.push(render(start, end));
            start = slot;
        }
        end = slot;
    }
    ranges.push(render(start, end));
    ranges.join(", ")
}

/// Number of logical routing slots shared across all shards. Fixed,
/// not configurable — the same constant for every Autumn deployment,
/// matching Redis Cluster and Valkey.
///
/// Keys hash onto `0..SLOT_COUNT` and each slot maps to one shard, so
/// resharding means moving whole slots between shards rather than
/// rehashing keys. Slots are pure routing-table entries (no pools, no
/// per-slot resources), so the fixed count costs almost nothing while
/// removing the classic "chose too few partitions on day one"
/// failure mode: there is no value to pick and nothing to outgrow
/// short of 16384 physical shards.
pub const SLOT_COUNT: u16 = 16384;

/// The resolved slot assignment for a single shard, expressed as a name and a
/// compact range string (e.g. `"0-8191"` or `"0-5460, 10923-16383"`).
///
/// Used by the boot-time shard-map guard to compare the freshly-computed
/// auto-split against the map stored on first boot. An empty `ranges` string
/// represents a drained shard (all slots moved away); that only arises in
/// explicit-slot mode, where the guard is inert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardSlotAssignment {
    pub name: String,
    pub ranges: String,
}

/// Guard: compare the freshly-computed slot map against the stored map.
///
/// Returns `Ok(())` — no action required — when:
/// - `auto_split` is `false` (explicit-slot mode: operator-managed, no guard),
/// - `stored` is `None` (first boot: nothing to compare against), or
/// - the computed and stored maps are identical (order-insensitive).
///
/// Returns `Err` with a human-readable message when auto-split is active, a
/// stored map exists, and the maps differ.
///
/// Pure and sync so it can be unit-tested without a database.
///
/// # Errors
///
/// Returns a `String` description when the auto-split map differs from the
/// stored map.
pub fn check_stored_slot_map(
    auto_split: bool,
    computed: &[ShardSlotAssignment],
    stored: Option<&[ShardSlotAssignment]>,
) -> Result<(), String> {
    fn to_map(assignments: &[ShardSlotAssignment]) -> std::collections::BTreeMap<&str, &str> {
        assignments
            .iter()
            .map(|a| (a.name.as_str(), a.ranges.as_str()))
            .collect()
    }
    if !auto_split {
        return Ok(());
    }
    let Some(stored) = stored else {
        return Ok(());
    };
    if to_map(computed) == to_map(stored) {
        return Ok(());
    }
    let computed_names: Vec<&str> = computed.iter().map(|a| a.name.as_str()).collect();
    let stored_names: Vec<&str> = stored.iter().map(|a| a.name.as_str()).collect();
    Err(format!(
        "shard slot map mismatch — auto-split with {} shards ({}) produces a different \
         map than the stored map ({} shards: {}). Set explicit [[database.shards]] slot \
         ranges matching the stored map, then move data between shards deliberately \
         before changing the topology.",
        computed.len(),
        computed_names.join(", "),
        stored.len(),
        stored_names.join(", "),
    ))
}

/// The cross-backend consistency rule, as a single source of truth.
///
/// Shared by boot-time validation ([`DatabaseConfig::validate`], via
/// `DatabaseConfig::validate_backend_consistency`) and out-of-process callers
/// such as `autumn doctor`, so both agree for *every* role/backend mismatch
/// without re-deriving the rule.
///
/// The roles map to the config fields: `url` is the legacy `database.url`,
/// `primary_url` is `database.primary_url`, `replica_url` is
/// `database.replica_url`, and `has_shards` is whether any `[[database.shards]]`
/// are configured. The effective primary backend is `primary_url` if set, else
/// the legacy `url` (mirroring [`DatabaseConfig::effective_primary_url`]).
///
/// `SQLite` is a valid *target* but a narrower runtime than Postgres, so several
/// Postgres-only topologies (read replicas, horizontal shards, mixed backends)
/// are refused up front with actionable messages. The Postgres path is
/// behaviourally unchanged: a Postgres primary with Postgres roles and no
/// `SQLite` anywhere hits none of these branches and returns `Ok(())`.
///
/// This is the single source of truth for the rule; do not re-implement it.
///
/// # Errors
///
/// Returns `Err(message)` describing the first offending role when the topology
/// mixes backends or pairs a `SQLite` primary with a Postgres-only feature. The
/// message is byte-identical to what boot-time validation reports.
pub fn database_backend_consistency(
    url: Option<&str>,
    primary_url: Option<&str>,
    replica_url: Option<&str>,
    has_shards: bool,
) -> Result<(), String> {
    let Some(primary_backend) = primary_url.or(url).and_then(DatabaseBackend::detect) else {
        return Ok(());
    };

    if primary_backend == DatabaseBackend::Sqlite {
        if replica_url.is_some() {
            return Err(
                "database.replica_url is set but the primary target is SQLite; \
                 read replicas require the postgres backend"
                    .to_owned(),
            );
        }
        if has_shards {
            return Err(
                "database.shards are configured but the primary target is SQLite; \
                 database shards require the postgres backend"
                    .to_owned(),
            );
        }
    }

    // Every connection role must name the same backend.
    for (field, url) in [("database.url", url), ("database.replica_url", replica_url)] {
        if let Some(url) = url
            && DatabaseBackend::detect(url) != Some(primary_backend)
        {
            return Err(format!(
                "{field} does not match the primary database backend \
                 ({primary_backend}); every configured database role must use \
                 the same backend"
            ));
        }
    }

    Ok(())
}

impl DatabaseConfig {
    /// The read tuning of each pooled `SQLite` connection. Not the fleet's.
    pub(crate) const fn sqlite_tuning(&self) -> SqliteTuning {
        SqliteTuning {
            mmap_size: self.mmap_size,
            cache_size_kib: self.cache_size_kib,
        }
    }

    /// The address space that the `SQLite` maps of the control database and
    /// the fleet can use together.
    pub(crate) fn sqlite_mmap_reservation(&self) -> u64 {
        let fleet = self.fleet.as_ref().map_or(0, |fleet| {
            mmap_reservation(fleet.mmap_size, fleet.sqlite_mmap_connections())
        });
        mmap_reservation(self.mmap_size, self.sqlite_mmap_connections()).saturating_add(fleet)
    }

    /// The most pooled connections that can map the database at once: the
    /// primary pool, and the replica pool when `replica_url` is set.
    pub(crate) fn sqlite_mmap_connections(&self) -> usize {
        let replica = if self.replica_url.is_some() {
            self.effective_replica_pool_size()
        } else {
            0
        };
        self.effective_primary_pool_size().saturating_add(replica)
    }

    /// Resolved primary/write database URL.
    #[must_use]
    pub fn effective_primary_url(&self) -> Option<&str> {
        self.primary_url.as_deref().or(self.url.as_deref())
    }

    /// Resolved primary/write database URL, but only when it names Postgres.
    ///
    /// Autumn ships subsystems that are Postgres-only by construction — the
    /// `PgFlagStore`, `PgExperimentStore` and `PgConfigStore` open a
    /// `diesel::PgConnection` and issue `pg_notify` / `pg_advisory_xact_lock` /
    /// `jsonb` SQL. Handing one a `SQLite` target builds a store that fails on
    /// first use with a connection error naming a driver the operator never
    /// chose. This accessor is what those constructors screen on, so an
    /// unsupported target yields "no store" at construction instead.
    ///
    /// Fails closed: a target [`DatabaseBackend::detect`] cannot classify is
    /// refused too, rather than handed to a Postgres driver on the chance that
    /// it might work.
    #[must_use]
    pub fn effective_primary_postgres_url(&self) -> Option<&str> {
        self.effective_primary_url()
            .filter(|url| DatabaseBackend::detect(url) == Some(DatabaseBackend::Postgres))
    }

    /// Resolved primary/write role pool size.
    #[must_use]
    pub fn effective_primary_pool_size(&self) -> usize {
        self.primary_pool_size.unwrap_or(self.pool_size)
    }

    /// Resolved read/replica role pool size.
    #[must_use]
    pub fn effective_replica_pool_size(&self) -> usize {
        self.replica_pool_size.unwrap_or(self.pool_size)
    }

    /// Whether any `[[database.shards]]` entries are configured.
    #[must_use]
    pub const fn has_shards(&self) -> bool {
        !self.shards.is_empty()
    }

    /// Resolve the slot→shard map: element `s` is the index (into
    /// [`shards`](Self::shards)) of the shard that owns slot `s`.
    ///
    /// This is the single source of truth for slot assignment, used by both
    /// configuration validation and runtime
    /// [`ShardSet`](crate::sharding::ShardSet) construction:
    ///
    /// - When **no** shard declares `slots`, the slot space is auto-split
    ///   into contiguous even ranges by declaration order.
    /// - When **every** shard declares `slots`, the explicit assignments are
    ///   used and must cover <code>0..[SLOT_COUNT]</code> exactly once.
    /// - Mixing declared and undeclared `slots` is an error.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Validation`] for mixed declarations,
    /// malformed/out-of-range/duplicate slots, or incomplete coverage.
    pub fn resolved_slot_map(&self) -> Result<Vec<usize>, ConfigError> {
        let slot_count = usize::from(SLOT_COUNT);

        if self.shards.is_empty() {
            return Ok(Vec::new());
        }

        let declared = self.shards.iter().filter(|s| s.slots.is_some()).count();
        if declared != 0 && declared != self.shards.len() {
            return Err(ConfigError::Validation(
                "database.shards: either every shard must declare `slots` or none may \
                 (mixing explicit and auto-assigned slots is ambiguous)"
                    .to_owned(),
            ));
        }

        if declared == 0 {
            // Contiguous even auto-split by declaration order.
            if self.shards.len() > slot_count {
                return Err(ConfigError::Validation(format!(
                    "database.shards: at most {slot_count} shards are supported \
                     (one per logical slot), got {}",
                    self.shards.len()
                )));
            }
            let n = self.shards.len();
            return Ok((0..slot_count).map(|slot| slot * n / slot_count).collect());
        }

        let mut map: Vec<Option<usize>> = vec![None; slot_count];
        for (idx, shard) in self.shards.iter().enumerate() {
            let specs = shard.slots.as_deref().unwrap_or_default();
            for spec in specs {
                let slots = spec.expand().map_err(|e| {
                    ConfigError::Validation(format!("database.shards[{idx}].slots: {e}"))
                })?;
                for slot in slots {
                    if usize::from(slot) >= slot_count {
                        return Err(ConfigError::Validation(format!(
                            "database.shards[{idx}].slots: slot {slot} is out of range \
                             (slots are 0..{slot_count})"
                        )));
                    }
                    if let Some(owner) = map[usize::from(slot)] {
                        return Err(ConfigError::Validation(format!(
                            "database.shards[{idx}].slots: slot {slot} is already owned \
                             by shard {:?}",
                            self.shards[owner].name
                        )));
                    }
                    map[usize::from(slot)] = Some(idx);
                }
            }
        }
        let unassigned: Vec<usize> = map
            .iter()
            .enumerate()
            .filter_map(|(slot, owner)| owner.is_none().then_some(slot))
            .collect();
        if !unassigned.is_empty() {
            return Err(ConfigError::Validation(format!(
                "database.shards: slot map must cover every slot in 0..{slot_count}; \
                 unassigned slots: {}",
                format_slot_ranges(&unassigned)
            )));
        }
        // Coverage was just verified, so flatten cannot drop entries.
        Ok(map.into_iter().flatten().collect())
    }

    /// Whether all shards are using auto-split (no shard declares `slots`).
    ///
    /// Returns `false` when no shards are configured or any shard has an
    /// explicit `slots` declaration. Mixed declarations already error in
    /// [`resolved_slot_map`](Self::resolved_slot_map), so this is a simple
    /// all-or-none check.
    #[must_use]
    pub fn shards_auto_split(&self) -> bool {
        self.has_shards() && self.shards.iter().all(|s| s.slots.is_none())
    }

    /// Resolve the per-shard slot assignment as compact range strings.
    ///
    /// Inverts [`resolved_slot_map`](Self::resolved_slot_map) (slot→shard-index)
    /// into per-shard slot lists rendered via the same compact range notation
    /// used in slot-map error messages. Agrees with runtime routing by
    /// construction: the output derives from the same slot map that builds the
    /// live [`ShardSet`](crate::sharding::ShardSet).
    ///
    /// # Errors
    ///
    /// Propagates any [`ConfigError`] from `resolved_slot_map`.
    pub fn resolved_shard_assignments(&self) -> Result<Vec<ShardSlotAssignment>, ConfigError> {
        let slot_map = self.resolved_slot_map()?;
        let n = self.shards.len();
        let mut per_shard: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (slot, &owner) in slot_map.iter().enumerate() {
            per_shard[owner].push(slot);
        }
        Ok(self
            .shards
            .iter()
            .enumerate()
            .map(|(idx, shard)| ShardSlotAssignment {
                name: shard.name.clone(),
                ranges: format_slot_ranges(&per_shard[idx]),
            })
            .collect())
    }

    /// Cross-backend consistency checks (issue #1614).
    ///
    /// `SQLite` is a valid *target* but a narrower runtime than Postgres, so
    /// several Postgres-only knobs are refused at boot (not at first query)
    /// with actionable messages. The Postgres path is behaviourally unchanged:
    /// a Postgres primary with Postgres roles and no `SQLite` anywhere hits none
    /// of these branches.
    fn validate_backend_consistency(&self) -> Result<(), ConfigError> {
        // Shared with out-of-process callers (`autumn doctor`) so both agree.
        database_backend_consistency(
            self.url.as_deref(),
            self.primary_url.as_deref(),
            self.replica_url.as_deref(),
            !self.shards.is_empty(),
        )
        .map_err(ConfigError::Validation)
    }

    /// Validate database configuration.
    ///
    /// # Errors
    ///
    /// Returns a validation error if a connection string is malformed or a
    /// shard declaration is malformed.
    pub fn validate(&self) -> Result<(), ConfigError> {
        for (field, url) in [
            ("database.url", self.url.as_deref()),
            ("database.primary_url", self.primary_url.as_deref()),
            ("database.replica_url", self.replica_url.as_deref()),
        ] {
            // Diagnostics match the message text up to "got"; keep that part stable.
            if let Some(url) = url
                && DatabaseBackend::detect(url).is_none()
            {
                let label = if field == "database.url" {
                    "database URL"
                } else {
                    field
                };
                // Redacted: this error reaches `tracing::error!` at boot, and a target that cannot
                // be classified has no known shape to mask secrets in.
                let target = crate::db_url::redact_target(url);
                return Err(ConfigError::Validation(format!(
                    "Invalid {label}: must start with postgres:// or postgresql://, or be a \
                     keyword/value connection string \
                     (e.g. \"host=db user=app dbname=app sslmode=require\"), got {target:?}"
                )));
            }
        }

        if self.replica_url.is_some() && self.effective_primary_url().is_none() {
            return Err(ConfigError::Validation(
                "database.replica_url requires database.primary_url or database.url".to_owned(),
            ));
        }

        self.validate_backend_consistency()?;

        crate::db_roles::validate(&self.roles, self.effective_primary_url())
            .map_err(ConfigError::Validation)?;

        let mut seen_names = std::collections::HashSet::new();
        for (idx, shard) in self.shards.iter().enumerate() {
            if shard.name.is_empty() {
                return Err(ConfigError::Validation(format!(
                    "database.shards[{idx}].name must not be empty"
                )));
            }
            if !shard
                .name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
            {
                return Err(ConfigError::Validation(format!(
                    "database.shards[{idx}].name {:?} is invalid: shard names are used in \
                     metric tags and health component names and must match [a-z0-9_-]",
                    shard.name
                )));
            }
            if !seen_names.insert(shard.name.as_str()) {
                return Err(ConfigError::Validation(format!(
                    "database.shards[{idx}].name {:?} is declared more than once; \
                     shard names must be unique",
                    shard.name
                )));
            }
            for (field, url) in [
                ("primary_url", Some(shard.primary_url.as_str())),
                ("replica_url", shard.replica_url.as_deref()),
            ] {
                if let Some(url) = url
                    && !is_pg_connection_string(url)
                {
                    let target = crate::db_url::redact_target(url);
                    return Err(ConfigError::Validation(format!(
                        "Invalid database.shards[{idx}].{field}: must start with \
                         postgres:// or postgresql://, or be a keyword/value \
                         connection string \
                         (e.g. \"host=db user=app dbname=app sslmode=require\"), got {target:?}"
                    )));
                }
            }
        }
        self.resolved_slot_map()?;
        check_sqlite_tuning(
            "database",
            self.sqlite_tuning(),
            self.sqlite_mmap_connections(),
        )?;
        self.validate_fleet()?;
        check_mmap_address_space(
            "database.mmap_size with database.fleet.mmap_size",
            self.sqlite_mmap_reservation(),
            usize::BITS,
        )?;
        Ok(())
    }

    /// Cross-section rules for `[database.fleet]` (ADR 0019).
    pub(super) fn validate_fleet(&self) -> Result<(), ConfigError> {
        let Some(fleet) = &self.fleet else {
            return Ok(());
        };
        fleet.validate()?;
        if self.has_shards() {
            return Err(ConfigError::Validation(
                "database.fleet and [[database.shards]] are both configured; a fleet routes \
                 tenant data to its own SQLite files, so declare one or the other"
                    .to_owned(),
            ));
        }
        if self.directory_shard_router {
            return Err(ConfigError::Validation(
                "database.directory_shard_router is set with database.fleet; the directory \
                 router is a Postgres control table, and a fleet routes by its mode"
                    .to_owned(),
            ));
        }
        let control = self.effective_primary_url();
        if control.and_then(DatabaseBackend::detect) != Some(DatabaseBackend::Sqlite)
            || control.is_some_and(is_in_memory_sqlite_target)
        {
            return Err(ConfigError::Validation(
                "database.fleet needs a file-backed sqlite: control database in database.url; \
                 framework state (sessions, jobs, flags) lives there while tenant data lives \
                 in the fleet"
                    .to_owned(),
            ));
        }
        if let Some(control_file) = control.and_then(sqlite_url_file) {
            let root = lexical_absolute(Path::new(&fleet.root));
            if control_file.starts_with(&root) {
                return Err(ConfigError::Validation(format!(
                    "the control database {} is inside database.fleet.root {}; a tenant or \
                     slot path could resolve to it and migrate it as a tenant. Put the \
                     control database outside the fleet root",
                    control_file.display(),
                    root.display()
                )));
            }
        }
        Ok(())
    }
}

/// The file a file-backed `sqlite:` URL names, made absolute without touching
/// the file system. `None` for an in-memory target. Mirrors how the pool
/// normalizes a target (`sqlite://`, `sqlite:` or `file:`, query dropped).
pub fn sqlite_url_file(url: &str) -> Option<PathBuf> {
    if is_in_memory_sqlite_target(url) {
        return None;
    }
    let rest = url
        .strip_prefix("sqlite://")
        .or_else(|| url.strip_prefix("sqlite:"))
        .unwrap_or(url);
    // A URI path ends at `?` or `#`, and `SQLite` percent-decodes it
    // (`%66leet` is `fleet`). After `//` comes an authority: empty
    // (`file:///abs`) or `localhost` names this host; `SQLite` refuses any
    // other, so there is no local file to compare.
    // Any other spelling reaches `sqlite3_open` as a literal path: `?` and `#`
    // are filename characters there, not a query.
    let path = rest.strip_prefix("file:").map_or_else(
        || rest.to_owned(),
        |uri| {
            let uri = uri.strip_prefix("//").map_or(uri, |authority_and_path| {
                let (authority, path) = authority_and_path.split_at(
                    authority_and_path
                        .find('/')
                        .unwrap_or(authority_and_path.len()),
                );
                if authority.is_empty() || authority.eq_ignore_ascii_case("localhost") {
                    path
                } else {
                    ""
                }
            });
            percent_decode_uri_path(uri.split(['?', '#']).next().unwrap_or_default())
        },
    );
    (!path.is_empty()).then(|| lexical_absolute(Path::new(&path)))
}

/// `SQLite`'s percent-decoding of a URI path: `%XX` becomes that byte, a `%`
/// not followed by two hex digits stays literal, and a decoded NUL ends the
/// path. Mirrors `crate::db::percent_decode`, which is `sqlite`-gated while
/// config validation is not.
pub(super) fn percent_decode_uri_path(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let decoded = (bytes[i] == b'%')
            .then(|| bytes.get(i + 1..i + 3))
            .flatten()
            .filter(|hex| hex.iter().all(u8::is_ascii_hexdigit))
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match decoded {
            Some(0) => break,
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `path` made absolute against the working directory, with `.` and `..`
/// resolved lexically (no symlink resolution, no file system access).
pub(super) fn lexical_absolute(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| path.to_path_buf(), |cwd| cwd.join(path))
    };
    let mut out = PathBuf::new();
    for part in joined.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// Whether `s` is an acceptable Postgres connection string: a
/// `postgres://`/`postgresql://` URL, or a libpq-style keyword/value string
/// (`host=db user=app sslmode=require`) — recognized with the SAME parser
/// the pool's TLS module uses ([`crate::pg_conn_str`]), so every string the
/// pool supports also passes config validation (issue #1585 review: the
/// keyword form was rejected here before ever reaching the pool).
pub(super) fn is_pg_connection_string(s: &str) -> bool {
    crate::pg_conn_str::is_url(s) || crate::pg_conn_str::is_keyword_value(s)
}
