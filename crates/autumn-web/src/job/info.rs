//! Job metadata: `JobInfo`, uniqueness and concurrency.

use super::JobHandler;

/// Uniqueness window controlling how long a unique job's key stays held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobUniquenessWindow {
    /// The key is held while the job is pending and released when execution
    /// starts, so a duplicate may be enqueued once the original is running.
    Pending,
    /// The key is held while the job is pending **or** running and released
    /// when it finishes (success or terminal failure). This is the default.
    Running,
    /// The key is held for this many milliseconds from enqueue time, deduping
    /// bursts even after the original job completed within the window.
    TtlMs(u64),
}

impl JobUniquenessWindow {
    /// Stable serialization tag persisted with durable job records.
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::TtlMs(_) => "ttl",
        }
    }
}

/// Uniqueness configuration declared with `#[job(unique, ...)]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobUniqueness {
    /// Payload field names the unique key derives from.
    ///
    /// Empty means the key is a stable hash of the full args payload.
    pub by: Vec<String>,
    /// How long the unique key stays held.
    pub window: JobUniquenessWindow,
}

/// Concurrency limit configuration declared with `#[job(concurrency = N)]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobConcurrency {
    /// Maximum simultaneously-executing jobs of this type.
    pub limit: u32,
    /// Optional payload field that scopes the limit per distinct value.
    pub key: Option<String>,
}

/// Metadata describing a registered background job.
#[derive(Clone)]
pub struct JobInfo {
    /// The unique identifier for this job type.
    pub name: String,
    /// Maximum number of times a failing job will be retried.
    pub max_attempts: u32,
    /// Base delay in milliseconds before the first retry (scales exponentially).
    pub initial_backoff_ms: u64,
    /// Named queue this job is routed to. Workers drain queues in the priority
    /// order configured under `[jobs] queues`. Defaults to `"default"`.
    pub queue: String,
    /// Uniqueness (dedup) configuration; `None` means no dedup.
    pub uniqueness: Option<JobUniqueness>,
    /// In-flight concurrency cap; `None` means unbounded per-type concurrency.
    pub concurrency: Option<JobConcurrency>,
    /// Declared payload schema version (issue #1205). Defaults to `1`. When it
    /// is `> 1` every enqueue path wraps the args in the version envelope so a
    /// deploy that changes the args struct can upgrade in-flight payloads. This
    /// is threaded into `JobRuntimeSettings` so the name-keyed enqueue
    /// chokepoints (including the transactional free functions) can wrap by
    /// looking the version up from the registry.
    pub version: u32,
    /// Maximum duration of one run (issue #3051). A slower run fails and
    /// retries like any other failure. `None` uses `jobs.default_timeout_ms`.
    /// When that is `0`, there is no limit.
    pub timeout: Option<std::time::Duration>,
    /// The async function that executes the job logic.
    pub handler: JobHandler,
}

impl JobInfo {
    /// Construct job metadata with no uniqueness or concurrency constraints.
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        max_attempts: u32,
        initial_backoff_ms: u64,
        handler: JobHandler,
    ) -> Self {
        Self {
            name: name.into(),
            max_attempts,
            initial_backoff_ms,
            queue: "default".to_string(),
            uniqueness: None,
            concurrency: None,
            version: 1,
            timeout: None,
            handler,
        }
    }
}
