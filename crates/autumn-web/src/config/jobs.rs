//! The `[jobs]` section.

use serde::Deserialize;
use serde::de::IntoDeserializer;

use super::ConfigError;

/// Every name `jobs.backend` accepts. The match is exact.
///
/// An enum, not a list of names: the walk that collects the known config keys
/// can answer an enum, and it stops at a string that a parser refuses.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum JobBackendName {
    Local,
    Postgres,
    Redis,
    Sqlite,
}

impl JobBackendName {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Postgres => "postgres",
            Self::Redis => "redis",
            Self::Sqlite => "sqlite",
        }
    }

    fn parse(name: &str) -> Result<Self, serde::de::value::Error> {
        Self::deserialize(name.into_deserializer())
    }
}

/// Background job runtime configuration.
#[derive(Debug, Clone, Deserialize)]
pub struct JobConfig {
    /// Runtime backend selection.
    ///
    /// - `local` (default): in-process Tokio queue
    /// - `postgres`: Postgres-backed durable queue (requires `db` feature)
    /// - `redis`: Redis-backed durable queue (requires `redis` feature)
    /// - `sqlite`: durable queue in the app's own `SQLite` file (requires the
    ///   `sqlite` feature)
    ///
    /// Any other name stops the boot: the in-process queue loses its jobs at
    /// a restart, so it never stands in for a misspelt durable one (#4199).
    #[serde(
        default = "default_job_backend",
        deserialize_with = "deserialize_job_backend"
    )]
    pub backend: String,
    /// Number of concurrent worker loops to spawn.
    #[serde(default = "default_job_workers")]
    pub workers: usize,
    /// Default max attempts when `#[job(max_attempts = ...)]` is not set.
    #[serde(default = "default_job_max_attempts")]
    pub max_attempts: u32,
    /// Default initial retry backoff in milliseconds.
    #[serde(default = "default_job_backoff_ms")]
    pub initial_backoff_ms: u64,
    /// Cap on the retry backoff in milliseconds, for every backend.
    /// Default: 3 600 000 (1 hour). See [`crate::backoff`].
    #[serde(default = "default_job_max_backoff_ms")]
    pub max_backoff_ms: u64,
    /// Maximum time in milliseconds for one run of a job that has no
    /// `#[job(timeout)]` (issue #3051). A slower run fails and retries. `0`
    /// (the default) sets no limit.
    #[serde(default)]
    pub default_timeout_ms: u64,
    /// Ordered/weighted list of queues workers drain, highest priority first.
    ///
    /// Unset = a single `default` queue (today's behavior). A TOML array such as
    /// `queues = ["critical", "default", "low"]` is **strict priority**; a table
    /// such as `[jobs.queues] critical = 4` / `default = 1` is **weighted**
    /// (probabilistic fair draining that never starves lower queues).
    #[serde(default)]
    pub queues: JobQueuesConfig,
    /// Queues this process is pinned to. Empty (default) = claim every
    /// configured/declared queue (today's behavior). When non-empty, this
    /// worker process only ever claims jobs from queues in this set — on every
    /// backend — so a worker tier can be dedicated to a subset of queues
    /// (issue #1623, AC3). Names outside the configured/declared topology are
    /// ignored. Set from `AUTUMN_JOBS__PIN` (comma-separated) too.
    #[serde(default)]
    pub pin: Vec<String>,
    /// Declared worker-fleet topology, read by `autumn doctor` to prove
    /// topology-wide queue coverage (issue #1623, AC6). Purely declarative: the
    /// running process never acts on it — it describes the *other* tiers, which
    /// a single process cannot observe.
    #[serde(default)]
    pub fleet: JobFleetConfig,
    /// Redis backend options.
    #[serde(default)]
    pub redis: JobRedisConfig,
    /// Postgres backend options.
    #[serde(default)]
    pub postgres: JobPostgresConfig,
    /// `SQLite` backend options.
    #[serde(default)]
    pub sqlite: JobSqliteConfig,
    /// Tracked-job progress/result store options (`enqueue_tracked`, the
    /// built-in `GET /_autumn/jobs/{token}` status route).
    #[serde(default)]
    pub tracking: JobTrackingConfig,
    /// Per-tenant worker slots and shuffle-shard lanes (issue #3072).
    #[serde(default)]
    pub tenants: JobTenantsConfig,
}

/// Tenant isolation for job workers (issue #3072).
///
/// Applies to the `local` backend. A job's tenant is the tenant of the
/// request that enqueued it. Jobs without a tenant are not limited.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct JobTenantsConfig {
    /// The most jobs of one tenant that run at the same time. `0` (the
    /// default) sets no limit.
    #[serde(default)]
    pub max_concurrent: usize,
    /// The number of shuffle-shard lanes. Worker `i` serves lane
    /// `i % lanes`. `0` (the default) turns lanes off. The runtime uses at
    /// most `jobs.workers` lanes.
    #[serde(default)]
    pub lanes: u16,
    /// The number of lanes that serve each tenant. `0` means 1.
    #[serde(default)]
    pub lanes_per_tenant: u16,
}

impl JobConfig {
    /// Refuse a `backend` that names no job backend.
    ///
    /// A bad name in `autumn.toml` already fails to parse. This covers
    /// `AUTUMN_JOBS__BACKEND` and a config built in code.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Validation`] that names the value and the valid names.
    pub(crate) fn validate_backend(&self) -> Result<(), ConfigError> {
        JobBackendName::parse(&self.backend)
            .map(|_| ())
            .map_err(|error| {
                ConfigError::Validation(format!("jobs.backend (AUTUMN_JOBS__BACKEND): {error}"))
            })
    }
}

impl Default for JobConfig {
    fn default() -> Self {
        Self {
            backend: default_job_backend(),
            workers: default_job_workers(),
            max_attempts: default_job_max_attempts(),
            initial_backoff_ms: default_job_backoff_ms(),
            max_backoff_ms: default_job_max_backoff_ms(),
            default_timeout_ms: 0,
            queues: JobQueuesConfig::default(),
            pin: Vec::new(),
            fleet: JobFleetConfig::default(),
            redis: JobRedisConfig::default(),
            postgres: JobPostgresConfig::default(),
            sqlite: JobSqliteConfig::default(),
            tracking: JobTrackingConfig::default(),
            tenants: JobTenantsConfig::default(),
        }
    }
}

/// A single named queue and its draining weight, plus optional per-queue
/// worker-pool controls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobQueue {
    /// Queue name, as declared by `#[job(queue = "...")]`.
    pub name: String,
    /// Relative draining weight (used only for weighted draining; `1` for the
    /// strict-priority list form).
    pub weight: u32,
    /// Optional hard cap on how many of the process's worker slots this queue
    /// may occupy at once. `None` = uncapped (may use the whole shared pool).
    /// Lets a bulk queue never exceed its configured share (issue #1623, AC2).
    pub concurrency: Option<usize>,
    /// Optional number of worker slots dedicated to this queue that no other
    /// queue may consume. `None`/`0` = no reservation. Guarantees a queue keeps
    /// making progress even while another queue floods (issue #1623, AC1).
    pub reserved: Option<usize>,
}

impl JobQueue {
    /// A weight-only queue (no per-queue caps or reservations).
    #[must_use]
    pub fn new(name: impl Into<String>, weight: u32) -> Self {
        Self {
            name: name.into(),
            weight,
            concurrency: None,
            reserved: None,
        }
    }
}

/// Worker queue drain configuration parsed from `[jobs] queues`.
///
/// Accepts **either** a TOML array (strict priority, in order) **or** a TOML
/// table of `name = weight` (weighted, fair). Empty or unset falls back to a
/// single `default` queue so an app that doesn't opt in behaves exactly as today.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobQueuesConfig {
    /// Configured queues, highest priority first.
    pub queues: Vec<JobQueue>,
    /// `true` for the ordered-list form (strict priority); `false` for the
    /// weighted-table form (deficit weighted round-robin).
    pub strict: bool,
}

impl Default for JobQueuesConfig {
    fn default() -> Self {
        Self::single_default()
    }
}

impl JobQueuesConfig {
    /// The zero-config default: one strict `default` queue.
    #[must_use]
    pub fn single_default() -> Self {
        Self {
            queues: vec![JobQueue::new("default", 1)],
            strict: true,
        }
    }

    /// Build a strict-priority schedule from an ordered list of queue names.
    #[must_use]
    pub fn strict_list<I, S>(names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let queues: Vec<JobQueue> = names
            .into_iter()
            .map(|name| JobQueue::new(name, 1))
            .collect();
        if queues.is_empty() {
            Self::single_default()
        } else {
            Self {
                queues,
                strict: true,
            }
        }
    }

    /// Build a weighted schedule from `(name, weight)` pairs. Weights are
    /// clamped to a minimum of `1` so every configured queue makes progress.
    #[must_use]
    pub fn weighted<I, S>(entries: I) -> Self
    where
        I: IntoIterator<Item = (S, u32)>,
        S: Into<String>,
    {
        let queues: Vec<JobQueue> = entries
            .into_iter()
            .map(|(name, weight)| JobQueue::new(name, weight.max(1)))
            .collect();
        if queues.is_empty() {
            Self::single_default()
        } else {
            Self {
                queues,
                strict: false,
            }
        }
    }

    /// Build a weighted schedule from fully-specified [`JobQueue`] entries
    /// (weight plus optional per-queue `concurrency` cap and `reserved` slots).
    /// Weights are clamped to a minimum of `1`. Empty input falls back to the
    /// zero-config single `default` queue.
    #[must_use]
    pub fn weighted_specs(queues: Vec<JobQueue>) -> Self {
        if queues.is_empty() {
            Self::single_default()
        } else {
            Self {
                queues: queues
                    .into_iter()
                    .map(|mut q| {
                        q.weight = q.weight.max(1);
                        q
                    })
                    .collect(),
                strict: false,
            }
        }
    }
}

/// One value in the `[jobs.queues]` weight table: either a bare integer weight
/// (`critical = 4`) or a table with per-queue pool controls
/// (`critical = { weight = 4, concurrency = 8, reserved = 2 }`).
#[derive(Debug, Clone)]
pub(super) enum JobQueueValue {
    Weight(u32),
    Spec {
        weight: Option<u32>,
        concurrency: Option<usize>,
        reserved: Option<usize>,
    },
}

impl<'de> serde::Deserialize<'de> for JobQueueValue {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::{MapAccess, Visitor};
        use std::fmt;

        struct ValueVisitor;

        impl<'de> Visitor<'de> for ValueVisitor {
            type Value = JobQueueValue;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str(
                    "a queue weight (e.g. critical = 4) or a queue table \
                     (e.g. critical = { weight = 4, concurrency = 8, reserved = 2 })",
                )
            }

            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(JobQueueValue::Weight(
                    u32::try_from(v).map_err(|_| E::custom("queue weight is too large"))?,
                ))
            }

            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
                if v < 0 {
                    return Err(E::custom("queue weight must not be negative"));
                }
                self.visit_u64(u64::try_from(v).unwrap_or(0))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut weight = None;
                let mut concurrency = None;
                let mut reserved = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "weight" => weight = Some(map.next_value::<u32>()?),
                        "concurrency" => concurrency = Some(map.next_value::<usize>()?),
                        "reserved" => reserved = Some(map.next_value::<usize>()?),
                        other => {
                            return Err(serde::de::Error::custom(format!(
                                "unknown queue setting '{other}' (expected weight, concurrency, \
                                 or reserved)"
                            )));
                        }
                    }
                }
                Ok(JobQueueValue::Spec {
                    weight,
                    concurrency,
                    reserved,
                })
            }
        }

        d.deserialize_any(ValueVisitor)
    }
}

impl<'de> serde::Deserialize<'de> for JobQueuesConfig {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::{MapAccess, SeqAccess, Visitor};
        use std::fmt;

        struct JobQueuesVisitor;

        impl<'de> Visitor<'de> for JobQueuesVisitor {
            type Value = JobQueuesConfig;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str(
                    "an ordered list of queue names (e.g. queues = [\"critical\", \"default\"]) \
                     or a weight table (e.g. [jobs.queues] critical = 4, default = 1)",
                )
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut names = Vec::new();
                let mut seen = std::collections::HashSet::new();
                while let Some(name) = seq.next_element::<String>()? {
                    if !seen.insert(name.clone()) {
                        return Err(serde::de::Error::custom(format!(
                            "duplicate queue name '{name}' in queues list"
                        )));
                    }
                    names.push(name);
                }
                Ok(JobQueuesConfig::strict_list(names))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut queues: Vec<JobQueue> = Vec::new();
                while let Some((k, value)) = map.next_entry::<String, JobQueueValue>()? {
                    let (weight, concurrency, reserved) = match value {
                        JobQueueValue::Weight(w) => (w, None, None),
                        JobQueueValue::Spec {
                            weight,
                            concurrency,
                            reserved,
                        } => (weight.unwrap_or(1), concurrency, reserved),
                    };
                    if weight == 0 {
                        return Err(serde::de::Error::custom(format!(
                            "queue '{k}' weight must be at least 1 (got 0); \
                             to disable a queue remove it from the list"
                        )));
                    }
                    queues.push(JobQueue {
                        name: k,
                        weight,
                        concurrency,
                        reserved,
                    });
                }
                Ok(JobQueuesConfig::weighted_specs(queues))
            }
        }

        d.deserialize_any(JobQueuesVisitor)
    }
}

/// Declared worker-fleet topology (`[jobs.fleet]` in `autumn.toml`).
///
/// A single process can see its own `jobs.pin` but not its siblings', so it can
/// never tell a valid multi-tier split (one tier drains `critical`, another
/// drains `bulk`) from a real coverage gap. Declaring every tier's pin here is
/// what lets `autumn doctor --strict` *prove* that some queue is drained by no
/// tier anywhere and hard-fail on it (issue #1623, AC6) instead of only
/// reporting what this one process claims.
///
/// # Example `autumn.toml`
///
/// ```toml
/// [jobs.fleet]
/// # One entry per worker tier, each holding that tier's `jobs.pin`. Must list
/// # every tier actually running: doctor can only reason about declared tiers,
/// # so omitting one reports a coverage gap that does not exist.
/// # An empty entry is an *unpinned* tier that drains every queue.
/// tiers = [["critical"], ["bulk", "default", "thumbnails"]]
/// # Optional: where the compiled `#[job(queue = "…")]` set comes from, so the
/// # check also covers queues declared in code but absent from `[jobs.queues]`.
/// # `manifest` (emitted by `autumn jobs manifest <path>`) wins when both are
/// # set. Every queue they name must be covered by some tier above.
/// manifest = "target/jobs-manifest.toml"
/// declared_queues = ["thumbnails"]
/// ```
///
/// The framework itself never reads this at runtime — it is operator-declared
/// input for the `doctor` check, and an app that declares nothing keeps today's
/// behavior exactly (the check stays informational-only).
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct JobFleetConfig {
    /// One entry per worker tier, each entry being that tier's `jobs.pin`. An
    /// **empty** entry is an unpinned tier that drains every queue, which makes
    /// topology-wide coverage total. Empty/unset declares no topology.
    #[serde(default)]
    pub tiers: Vec<Vec<String>>,

    /// Path to a jobs manifest (a TOML file with a `queues = [...]` array) the
    /// app emits, naming the queues `#[job(queue = "…")]` declares. Lets the
    /// coverage check see queues that exist in code but not in `[jobs.queues]`.
    /// Takes precedence over [`Self::declared_queues`].
    #[serde(default)]
    pub manifest: Option<String>,

    /// Inline list of `#[job(queue = "…")]`-declared queue names, for operators
    /// who don't emit a manifest. Only *adds* to the set of queues that must be
    /// covered, so an incomplete list can never manufacture a false failure.
    #[serde(default)]
    pub declared_queues: Vec<String>,
}

/// Redis backend configuration options for the job runner.
#[derive(Debug, Clone, Deserialize)]
pub struct JobRedisConfig {
    /// Redis URL used when `jobs.backend = "redis"`.
    #[serde(default)]
    pub url: Option<String>,
    /// Key prefix for all queue keys.
    #[serde(default = "default_jobs_redis_prefix")]
    pub key_prefix: String,
    /// Duration before an in-flight job claim is considered stale.
    #[serde(default = "default_jobs_redis_visibility_timeout_ms")]
    pub visibility_timeout_ms: u64,
    /// Maximum number of entries in the dead-letter list. The worker removes
    /// the oldest entries above this limit, logs a warning and increments
    /// `autumn_jobs_dead_letter_trimmed_total`. `0` keeps all entries.
    /// Default: 10 000.
    #[serde(default = "default_jobs_redis_dead_letter_limit")]
    pub dead_letter_limit: usize,
}

impl Default for JobRedisConfig {
    fn default() -> Self {
        Self {
            url: None,
            key_prefix: default_jobs_redis_prefix(),
            visibility_timeout_ms: default_jobs_redis_visibility_timeout_ms(),
            dead_letter_limit: default_jobs_redis_dead_letter_limit(),
        }
    }
}

/// Postgres backend configuration options for the job runner.
#[derive(Debug, Clone, Deserialize)]
pub struct JobPostgresConfig {
    /// Duration before an in-flight job claim is considered stale and recovered.
    ///
    /// Workers that crash mid-job have their claim reclaimed by another worker
    /// within this bound. Default: 30 seconds.
    #[serde(default = "default_jobs_pg_visibility_timeout_ms")]
    pub visibility_timeout_ms: u64,
    /// Shard-local jobs (issue #3072). Make an `autumn_jobs` table on each
    /// shard. Run workers for each shard. Then `enqueue_in_tx` on a shard
    /// connection commits or rolls back with the shard's data. Default:
    /// `false`.
    #[serde(default)]
    pub shard_local: bool,
}

impl Default for JobPostgresConfig {
    fn default() -> Self {
        Self {
            visibility_timeout_ms: default_jobs_pg_visibility_timeout_ms(),
            shard_local: false,
        }
    }
}

/// `SQLite` backend configuration options for the job runner (issue #1907).
#[derive(Debug, Clone, Deserialize)]
pub struct JobSqliteConfig {
    /// Duration before an in-flight job claim is considered stale and recovered.
    ///
    /// A worker that dies mid-job has its claim reclaimed within this bound.
    /// Default: 30 seconds.
    #[serde(default = "default_jobs_sqlite_visibility_timeout_ms")]
    pub visibility_timeout_ms: u64,
    /// How long an idle worker waits before it polls the queue table again.
    ///
    /// `SQLite` has no `LISTEN`/`NOTIFY`, so a worker polls. An enqueue in the
    /// same process wakes a worker directly, so this bound sets how fast a
    /// worker sees work another process enqueued. Default: 250ms.
    #[serde(default = "default_jobs_sqlite_poll_interval_ms")]
    pub poll_interval_ms: u64,
}

impl Default for JobSqliteConfig {
    fn default() -> Self {
        Self {
            visibility_timeout_ms: default_jobs_sqlite_visibility_timeout_ms(),
            poll_interval_ms: default_jobs_sqlite_poll_interval_ms(),
        }
    }
}

pub(super) const fn default_jobs_sqlite_visibility_timeout_ms() -> u64 {
    30_000
}

pub(super) const fn default_jobs_sqlite_poll_interval_ms() -> u64 {
    250
}

/// Tracked-job progress/result store configuration.
#[derive(Debug, Clone, Deserialize)]
pub struct JobTrackingConfig {
    /// How long a tracked job's progress/result record is retained after its
    /// last write, in seconds. Default: 24 hours.
    #[serde(default = "default_jobs_tracking_ttl_secs")]
    pub ttl_secs: u64,
    /// Whether the built-in `GET /_autumn/jobs/{token}` status route is
    /// mounted. Default: `true`.
    #[serde(default = "default_jobs_tracking_route_enabled")]
    pub route_enabled: bool,
}

impl Default for JobTrackingConfig {
    fn default() -> Self {
        Self {
            ttl_secs: default_jobs_tracking_ttl_secs(),
            route_enabled: default_jobs_tracking_route_enabled(),
        }
    }
}

pub(super) const fn default_jobs_tracking_ttl_secs() -> u64 {
    86_400
}

pub(super) const fn default_jobs_tracking_route_enabled() -> bool {
    true
}

pub(super) const fn default_jobs_pg_visibility_timeout_ms() -> u64 {
    30_000
}

pub(super) fn default_job_backend() -> String {
    "local".to_owned()
}

fn deserialize_job_backend<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    JobBackendName::deserialize(deserializer).map(|name| name.as_str().to_owned())
}

pub(super) const fn default_job_workers() -> usize {
    1
}

pub(super) const fn default_job_max_attempts() -> u32 {
    5
}

pub(super) const fn default_job_backoff_ms() -> u64 {
    250
}

pub(super) const fn default_job_max_backoff_ms() -> u64 {
    crate::backoff::DEFAULT_JOB_MAX_BACKOFF_MS
}

pub(super) fn default_jobs_redis_prefix() -> String {
    "autumn:jobs".to_owned()
}

pub(super) const fn default_jobs_redis_dead_letter_limit() -> usize {
    10_000
}

pub(super) const fn default_jobs_redis_visibility_timeout_ms() -> u64 {
    30_000
}
