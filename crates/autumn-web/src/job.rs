//! On-demand background job infrastructure.
//!
//! Provides [`JobInfo`] metadata used by `#[job]` and `jobs![]`, plus local
//! and Redis-backed queue backends.

// autumn-determinism-gate: production code in this module must read time and
// mint identifiers through the framework's injected seams (ClockSource /
// Entropy), never `Instant::now()` / `Timestamp::now()` / `SystemTime::now()` /
// `Uuid::new_v4()` directly. See CONTRIBUTING.md "Determinism seam gate"
// (issue #1797). Justify exceptions with
// #[allow(clippy::disallowed_methods, reason = "…")] at the narrowest scope.
#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
// autumn-panic-gate: request-path module — production code path must be panic-free.
// See CONTRIBUTING.md "Request-path panic gate". Justify exceptions with
// #[allow(clippy::<lint>, reason = "…")] at the narrowest scope.
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented,
        clippy::indexing_slicing,
        clippy::string_slice,
        clippy::arithmetic_side_effects,
    )
)]
// The durable Postgres backend is refused under `sqlite` (no `FOR UPDATE SKIP LOCKED` or
// advisory locks), so its helpers are dead in that build. Allowing dead code there beats
// cfg-gating dozens of pg-only items.
#![cfg_attr(feature = "sqlite", allow(dead_code))]

#[cfg(test)]
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
#[cfg(test)]
use std::sync::Arc;
#[cfg(test)]
use std::sync::OnceLock;
#[cfg(test)]
use std::sync::RwLock;

use serde_json::Value;

#[cfg(test)]
use crate::AutumnError;
#[cfg(test)]
use crate::time::SignedDuration;
#[cfg(test)]
use crate::time::Timestamp;
use crate::{AppState, AutumnResult};

pub use crate::job_tracking::{
    JobContext, JobTrackingStore, JobTrackingStoreEntry, RetryToken, TrackedJobHandle,
    TrackedJobOwner, TrackedJobRecord, TrackedJobStatus, enqueue_tracked, enqueue_tracked_for,
};

/// The asynchronous function signature for a background job.
///
/// Handlers receive the full `AppState` and a JSON `Value` representing the job's payload.
pub type JobHandler =
    fn(AppState, Value) -> Pin<Box<dyn Future<Output = AutumnResult<()>> + Send + 'static>>;

/// Durable job queue for the `SQLite` backend (issue #1907).
#[cfg(feature = "sqlite")]
pub(crate) mod sqlite;

mod tenant_lanes;

mod admin;
mod id;
pub use id::JobId;
pub(crate) use id::WorkerId;
mod capsule;
mod client;
mod enqueue;
mod execution;
#[cfg(feature = "job-forecast")]
pub mod forecast;
mod handler;
mod info;
mod local;
mod pg_admin;
mod pg_runtime;

#[cfg(feature = "sqlite")]
use self::admin::DEFAULT_JOB_ADMIN_HISTORY_LIMIT;
#[cfg(feature = "sqlite")]
use self::admin::JobAdminStartDecision;
#[cfg(feature = "sqlite")]
use self::admin::format_job_admin_time;
#[cfg(feature = "sqlite")]
use self::admin::is_final_attempt;
#[cfg(feature = "sqlite")]
use self::admin::job_payload_identity;
#[cfg(feature = "sqlite")]
use self::admin::job_unique_key;
#[cfg(feature = "reporting")]
pub(crate) use self::capsule::EnqueueSchedule;
#[cfg(feature = "reporting")]
pub(crate) use self::capsule::delay_seconds;
#[cfg(feature = "reporting")]
pub(crate) use self::capsule::run_handler_with_interceptor;
#[cfg(feature = "sqlite")]
use self::enqueue::install_job_client;
pub(crate) use self::execution::EnqueueOutcome;
#[cfg(feature = "sqlite")]
use self::execution::ExecutionBounds;
#[cfg(feature = "sqlite")]
use self::execution::JobExecutionOutcome;
#[cfg(feature = "sqlite")]
use self::execution::JobRuntimeSettings;
#[cfg(feature = "sqlite")]
#[cfg(any(feature = "db", feature = "redis"))]
use self::execution::LeaseHeartbeat;
#[cfg(feature = "sqlite")]
#[cfg(any(feature = "db", feature = "redis"))]
use self::execution::LeaseRenewal;
#[cfg(feature = "sqlite")]
use self::execution::ResolvedJobConstraints;
#[cfg(feature = "sqlite")]
#[cfg(any(feature = "db", feature = "redis"))]
use self::execution::record_attempt_start;
#[cfg(feature = "sqlite")]
#[cfg(any(feature = "db", feature = "redis"))]
use self::execution::record_lease_lost;
#[cfg(feature = "sqlite")]
#[cfg(any(feature = "db", feature = "redis"))]
use self::execution::record_recovered_failure;
#[cfg(feature = "sqlite")]
#[cfg(feature = "db")]
use self::execution::record_recovered_requeue;
#[cfg(feature = "sqlite")]
#[cfg(any(feature = "db", feature = "redis"))]
use self::execution::runtime_visibility_timeout_ms;
#[cfg(feature = "sqlite")]
use self::handler::build_job_consumer_span;
#[cfg(feature = "sqlite")]
use self::handler::capture_job_trace_context_for_backend;
#[cfg(feature = "sqlite")]
use self::handler::restore_job_trace_context_for_backend;
#[cfg(feature = "sqlite")]
use self::handler::run_claimed_job_handler;
#[cfg(test)]
use self::local::LocalJobCoordination;
#[cfg(feature = "sqlite")]
use self::local::background_task_queues;
#[cfg(feature = "sqlite")]
use self::local::collect_declared_queues;
#[cfg(feature = "sqlite")]
#[cfg(any(feature = "db", feature = "redis"))]
use self::local::deferred_job_names;
#[cfg(feature = "sqlite")]
#[cfg(any(feature = "sqlite", feature = "redis"))]
use self::local::deferred_names_json;
#[cfg(feature = "sqlite")]
#[cfg(any(feature = "db", feature = "redis"))]
use self::local::durable_work_run;
pub(crate) use self::local::render_jobs_manifest;
#[cfg(feature = "sqlite")]
use self::local::should_warn_pin_coverage;
#[cfg(test)]
pub(crate) use self::local::start_local_runtime;
#[cfg(feature = "sqlite")]
use self::local::warn_pinned_uncovered_queues;
#[cfg(test)]
#[cfg(all(feature = "db", not(feature = "sqlite")))]
use self::pg_runtime::SHARD_JOB_SCHEMA;
#[cfg(feature = "sqlite")]
use self::pg_runtime::build_per_job_settings;
#[cfg(feature = "sqlite")]
use self::pg_runtime::validate_unique_job_names;
#[cfg(feature = "sqlite")]
#[cfg(feature = "db")]
use self::pg_worker::aggregate_surveyed_job_gauges;
#[cfg(feature = "sqlite")]
#[cfg(feature = "db")]
use self::postgres::PgLifecycleRecord;
#[cfg(feature = "sqlite")]
#[cfg(feature = "db")]
use self::postgres::record_pg_cancel_after_ack;
#[cfg(feature = "sqlite")]
#[cfg(feature = "db")]
use self::postgres::record_pg_lifecycle_ack_result;
#[cfg(feature = "sqlite")]
#[cfg(feature = "db")]
use self::postgres::sql_row_retry_delay_ms;
#[cfg(feature = "sqlite")]
#[cfg(feature = "db")]
use self::postgres::stale_requeue_cap_ms;
#[cfg(feature = "sqlite")]
use self::queues::QueueLimits;
#[cfg(any(test, feature = "sqlite"))]
pub(crate) use self::queues::QueueSchedule;
#[cfg(feature = "sqlite")]
use self::queues::QueueSlots;
pub(crate) use self::queues::normalize_queue_name;
mod pg_worker;
mod postgres;
mod queues;
mod redis_admin;
mod redis_queue;
mod redis_records;
mod redis_worker;

pub use self::admin::{
    JobAdminBackend, JobAdminBackendEntry, JobAdminCounts, JobAdminFuture, JobAdminMemoryBackend,
    JobAdminPage, JobAdminQuery, JobAdminRecord, JobAdminSnapshot, JobAdminStatus,
    JobScheduleSummary, job_admin_backend,
};
pub use self::enqueue::{
    clear_global_job_client, enqueue, enqueue_after_commit, enqueue_at, enqueue_at_after_commit,
    enqueue_in, enqueue_in_after_commit, global_job_client, global_job_runtime_test_lock,
};
#[cfg(feature = "postgres")]
pub use self::enqueue::{enqueue_at_on_conn, enqueue_in_on_conn, enqueue_in_tx, enqueue_on_conn};
pub use self::execution::JobClient;
pub use self::info::{JobConcurrency, JobInfo, JobUniqueness, JobUniquenessWindow};
pub use self::local::start_runtime;

#[cfg(test)]
mod local_unique_hold_clock_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod uniqueness_concurrency_tests;

#[cfg(test)]
mod queue_schedule_tests;

/// Claim lease and execution timeout (issue #3051).
#[cfg(test)]
mod lease_tests;

#[cfg(all(test, feature = "db", not(feature = "sqlite")))]
mod shard_job_schema_tests;
