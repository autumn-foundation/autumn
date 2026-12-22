//! The Postgres runtime start, shard job schema and workers, and job list checks.

use std::collections::HashMap;
#[cfg(all(feature = "db", not(feature = "sqlite")))]
use std::sync::Arc;
#[cfg(all(feature = "db", not(feature = "sqlite")))]
use std::sync::RwLock;

#[cfg(feature = "db")]
use crate::AppState;
#[cfg(feature = "db")]
use crate::AutumnError;
#[cfg(feature = "db")]
use crate::AutumnResult;

#[cfg(all(feature = "db", not(feature = "sqlite")))]
use super::admin::JobAdminBackendEntry;
#[cfg(all(feature = "db", not(feature = "sqlite")))]
use super::admin::JobAdminMemoryBackend;
#[cfg(all(feature = "db", not(feature = "sqlite")))]
use super::admin::job_admin_backend;
#[cfg(all(feature = "db", not(feature = "sqlite")))]
use super::enqueue::install_job_client;
#[cfg(all(feature = "db", not(feature = "sqlite")))]
use super::enqueue::job_client_entropy;
#[cfg(all(feature = "db", not(feature = "sqlite")))]
use super::execution::JobClient;
use super::execution::JobRuntimeSettings;
#[cfg(all(feature = "db", not(feature = "sqlite")))]
use super::execution::runtime_visibility_timeout_ms;
use super::info::JobInfo;
#[cfg(all(feature = "db", not(feature = "sqlite")))]
use super::local::background_task_queues;
#[cfg(all(feature = "db", not(feature = "sqlite")))]
use super::local::collect_declared_queues;
#[cfg(all(feature = "db", not(feature = "sqlite")))]
use super::local::should_warn_pin_coverage;
#[cfg(all(feature = "db", not(feature = "sqlite")))]
use super::local::warn_pinned_uncovered_queues;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::pg_admin::PgJobAdminBackend;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::pg_worker::pg_queue_depth_survey_loop;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::pg_worker::pg_worker_loop;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::pg_worker::{MaintenanceScope, pg_maintenance_loop};
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
use super::postgres::PgPool;
#[cfg(all(feature = "db", not(feature = "sqlite")))]
use super::queues::QueueLimits;
#[cfg(all(feature = "db", not(feature = "sqlite")))]
use super::queues::QueueSchedule;
#[cfg(all(feature = "db", not(feature = "sqlite")))]
use super::queues::QueueSlots;
use super::queues::normalize_queue_name;

/// `SQLite` stub for the Postgres job runtime.
///
/// The durable Postgres job backend uses `FOR UPDATE SKIP LOCKED` claiming
/// and advisory locks — `SQLite` provides neither — so
/// under the `sqlite` feature the runtime pool (`RuntimeConnection`) is a
/// `SQLite` pool that cannot drive the Postgres worker loops. Refuse a
/// `jobs.backend = "postgres"` configuration with a clear message instead of
/// mis-typing. `SQLite` deployments use `jobs.backend = "sqlite"` for a durable
/// queue in their own database file, or the in-process `local` backend (the
/// default) when durability is not needed.
#[cfg(all(feature = "db", feature = "sqlite"))]
pub(super) fn start_postgres_runtime(
    jobs: Vec<JobInfo>,
    state: &AppState,
    shutdown: &tokio_util::sync::CancellationToken,
    config: &crate::config::JobConfig,
    run_workers: bool,
) -> AutumnResult<()> {
    let _ = (jobs, state, shutdown, config, run_workers);
    Err(AutumnError::internal_server_error(std::io::Error::other(
        "jobs.backend=postgres is unsupported under the sqlite feature; SQLite has no \
         FOR UPDATE SKIP LOCKED or advisory locks. Use jobs.backend=sqlite for a durable queue \
         in your own SQLite file, or jobs.backend=local (the default) for the in-process \
         queue.",
    )))
}

/// The `autumn_jobs` migrations, in order (#3072, ADR 0018).
///
/// A shard-local job table is made from these same files, so it cannot drift
/// from the control table. Each file is idempotent (`IF NOT EXISTS`).
#[cfg(all(feature = "db", not(feature = "sqlite")))]
pub(super) const SHARD_JOB_SCHEMA: [(&str, &str); 7] = [
    (
        "20260513000000_create_job_queue",
        include_str!("../../migrations/20260513000000_create_job_queue/up.sql"),
    ),
    (
        "20260519000000_add_trace_context_to_jobs",
        include_str!("../../migrations/20260519000000_add_trace_context_to_jobs/up.sql"),
    ),
    (
        "20260610000000_add_job_uniqueness_concurrency",
        include_str!("../../migrations/20260610000000_add_job_uniqueness_concurrency/up.sql"),
    ),
    (
        "20260611000000_add_pending_unique_key_to_jobs",
        include_str!("../../migrations/20260611000000_add_pending_unique_key_to_jobs/up.sql"),
    ),
    (
        "20260628000000_add_queue_to_jobs",
        include_str!("../../migrations/20260628000000_add_queue_to_jobs/up.sql"),
    ),
    (
        "20261026170000_add_jobs_queue_name_ready_index",
        include_str!("../../migrations/20261026170000_add_jobs_queue_name_ready_index/up.sql"),
    ),
    (
        "20261112170000_add_jobs_unique_key_enqueued_index",
        include_str!("../../migrations/20261112170000_add_jobs_unique_key_enqueued_index/up.sql"),
    ),
];

/// Advisory-lock key that serializes the shard job DDL across replicas.
#[cfg(all(feature = "db", not(feature = "sqlite")))]
pub(super) const SHARD_JOB_SCHEMA_LOCK_KEY: i64 = 0x6175_746d_6a6f_6273; // "autmjobs"

/// Make the job table on one shard. One transaction, under an advisory lock,
/// so two replicas that boot together do not race on the DDL.
#[cfg(all(feature = "db", not(feature = "sqlite")))]
pub(super) async fn ensure_shard_job_schema(pool: &PgPool) -> Result<(), String> {
    use diesel_async::SimpleAsyncConnection as _;
    let mut conn = pool.get().await.map_err(|e| e.to_string())?;
    // `ALTER TABLE` takes a strong lock even when the column exists. The
    // lock timeout stops a long shard transaction from blocking boot; the
    // caller tries again.
    let mut sql = format!(
        "BEGIN; SET LOCAL lock_timeout = '3s'; \
         SELECT pg_advisory_xact_lock({SHARD_JOB_SCHEMA_LOCK_KEY});\n"
    );
    for (_, up) in SHARD_JOB_SCHEMA {
        sql.push_str(up);
        sql.push('\n');
    }
    sql.push_str("COMMIT;");
    if let Err(error) = conn.batch_execute(&sql).await {
        let _ = conn.batch_execute("ROLLBACK").await;
        return Err(error.to_string());
    }
    Ok(())
}

/// The job workers of one shard (#3072).
#[cfg(all(feature = "db", not(feature = "sqlite")))]
pub(super) struct ShardJobWorkers {
    shard: String,
    pool: PgPool,
    jobs_by_name: Arc<RwLock<HashMap<String, JobInfo>>>,
    state: AppState,
    job_admin: JobAdminMemoryBackend,
    serialize_claims: bool,
    schedule: QueueSchedule,
    slots: Arc<QueueSlots>,
    visibility_timeout_ms: u64,
    /// `0` on a web replica: make the table, run no loops.
    worker_count: usize,
    shutdown: tokio_util::sync::CancellationToken,
}

#[cfg(all(feature = "db", not(feature = "sqlite")))]
impl ShardJobWorkers {
    /// Make the shard's job table, then start its loops. A shard that is down
    /// at boot is retried with backoff. It does not stop the other shards.
    async fn run(self) {
        let mut delay = std::time::Duration::from_secs(1);
        loop {
            match ensure_shard_job_schema(&self.pool).await {
                Ok(()) => break,
                Err(error) => {
                    tracing::warn!(
                        shard = %self.shard,
                        error = %error,
                        retry_in = ?delay,
                        "cannot make the shard-local job table; retrying"
                    );
                    tokio::select! {
                        () = tokio::time::sleep(delay) => {}
                        () = self.shutdown.cancelled() => return,
                    }
                    delay = delay
                        .saturating_mul(2)
                        .min(std::time::Duration::from_secs(30));
                }
            }
        }
        if self.worker_count == 0 {
            return;
        }
        // The control registry backs the control queue gauges, which the
        // control survey sets. Shard runs use a registry of their own, so
        // they do not change those gauges.
        let mut shard_state = self.state.clone();
        shard_state.fields_mut().job_registry = crate::actuator::JobRegistry::new();
        for job in self
            .jobs_by_name
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
        {
            shard_state
                .job_registry
                .register_on_queue(&job.name, &normalize_queue_name(&job.queue));
        }
        {
            let pool = self.pool.clone();
            let state = shard_state.clone();
            let job_admin = self.job_admin.clone();
            let shutdown = self.shutdown.clone();
            let visibility_timeout_ms = self.visibility_timeout_ms;
            // Gauges and tracking rows are on the control database only.
            tokio::spawn(async move {
                pg_maintenance_loop(
                    pool,
                    visibility_timeout_ms,
                    state,
                    job_admin,
                    MaintenanceScope::Shard,
                    shutdown,
                )
                .await;
            });
        }
        for _ in 0..self.worker_count {
            let pool = self.pool.clone();
            let jobs_by_name = Arc::clone(&self.jobs_by_name);
            let state = shard_state.clone();
            let job_admin = self.job_admin.clone();
            let shutdown = self.shutdown.clone();
            let schedule = self.schedule.clone();
            let slots = Arc::clone(&self.slots);
            let (visibility_timeout_ms, serialize_claims) =
                (self.visibility_timeout_ms, self.serialize_claims);
            let shard = self.shard.clone();
            tokio::spawn(async move {
                let worker_id = super::WorkerId::new(format!(
                    "{}:{shard}:{}",
                    std::process::id(),
                    state.entropy().uuid_v4()
                ));
                pg_worker_loop(
                    pool,
                    worker_id,
                    jobs_by_name,
                    state,
                    job_admin,
                    serialize_claims,
                    schedule,
                    slots,
                    visibility_timeout_ms,
                    shutdown,
                )
                .await;
            });
        }
    }
}

/// Start the Postgres job runtime.
#[cfg(all(feature = "db", not(feature = "sqlite")))]
#[allow(clippy::too_many_lines)]
pub(super) fn start_postgres_runtime(
    jobs: Vec<JobInfo>,
    state: &AppState,
    shutdown: &tokio_util::sync::CancellationToken,
    config: &crate::config::JobConfig,
    run_workers: bool,
) -> AutumnResult<()> {
    let pool = state.pool().cloned().ok_or_else(|| {
        AutumnError::internal_server_error(std::io::Error::other(
            "jobs.backend=postgres requires a configured database; \
             set database.url or call AppBuilder::with_pool()",
        ))
    })?;

    let job_admin = JobAdminMemoryBackend::new().with_clock(state.clock_arc());
    let per_job_settings = build_per_job_settings(&jobs);
    let serialize_claims = any_job_has_concurrency(&jobs);
    let jobs_by_name: Arc<RwLock<HashMap<String, JobInfo>>> = Arc::new(RwLock::new(
        jobs.into_iter().map(|j| (j.name.clone(), j)).collect(),
    ));

    {
        let guard = jobs_by_name
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for job in guard.values() {
            state
                .job_registry
                .register_on_queue(&job.name, &normalize_queue_name(&job.queue));
        }
    }

    if job_admin_backend(state).is_none() {
        state.insert_extension(JobAdminBackendEntry(Arc::new(PgJobAdminBackend {
            pool: pool.clone(),
            registry: state.job_registry.clone(),
            clock: state.clock_arc(),
        })));
    }

    let (mut schedule, unconfigured) =
        QueueSchedule::effective(&config.queues, &collect_declared_queues(&jobs_by_name));
    for queue in &unconfigured {
        tracing::warn!(
            queue = %queue,
            "job declares queue '{queue}' which is not in [jobs] queues; draining it at \
             lowest priority. Add it to the configured queue list to control its priority.",
        );
    }
    // Queue pinning (#1623): this process drains only the pinned subset.
    let uncovered = schedule.retain_pinned(&config.pin);
    // Only worker roles claim queues; a web replica drains nothing and must not warn about
    // queues it never claims. This runs before the `run_workers` early return below.
    if should_warn_pin_coverage(run_workers, &config.pin) {
        warn_pinned_uncovered_queues(
            &uncovered,
            &config.pin,
            schedule.names().is_empty(),
            &background_task_queues(state),
        );
    }
    // Filter limits to the pinned subset so reservations/caps for queues served
    // by other replicas don't consume this process's shared slots (#1623).
    let mut limits = QueueLimits::from_config(&config.queues);
    limits.retain_queues(&schedule.names());
    let slots = QueueSlots::new(config.workers.max(1), limits.clone());

    install_job_client(
        state,
        JobClient {
            local_sender: None,
            local_coordination: None,
            #[cfg(feature = "redis")]
            redis: None,
            pg_pool: Some(pool.clone()),
            #[cfg(feature = "sqlite")]
            sqlite: None,
            registry: state.job_registry.clone(),
            job_admin: job_admin.clone(),
            default_max_attempts: config.max_attempts,
            default_initial_backoff_ms: config.initial_backoff_ms,
            per_job_settings,
            interceptor: state
                .extension::<Arc<dyn crate::interceptor::JobInterceptor>>()
                .map(|arc| (*arc).clone()),
            entropy: job_client_entropy(state),
            clock: state.clock_arc(),
            resilience_config: state
                .extension::<crate::config::AutumnConfig>()
                .map(|c| Arc::new(c.resilience.clone())),
            #[cfg(feature = "postgres")]
            shard_local: config.postgres.shard_local,
        },
    );

    // Survey the durable store for per-queue depth and age and per-job-type `queued` (#1752).
    // Spawned for every role, before the web-role early return below, so an enqueue-only web
    // replica reports the shared backlog instead of its own local enqueue marks.
    {
        let pool = pool.clone();
        let state = state.clone();
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            pg_queue_depth_survey_loop(pool, state, shutdown).await;
        });
    }

    let visibility_timeout_ms =
        runtime_visibility_timeout_ms("postgres", config.postgres.visibility_timeout_ms);
    let worker_count = config.workers.max(1);

    // Shard-local jobs (#3072, ADR 0018): a job table and workers on each
    // shard. Every role makes the table, so `enqueue_in_tx` works on a web
    // replica too. Only worker roles run loops.
    if config.postgres.shard_local {
        let shards = crate::db::DbState::shards(state).cloned().ok_or_else(|| {
            AutumnError::internal_server_error(std::io::Error::other(
                "jobs.postgres.shard_local = true needs [[database.shards]]",
            ))
        })?;
        for shard in shards.iter() {
            let shard_workers = ShardJobWorkers {
                shard: shard.name().to_owned(),
                pool: shard.primary_pool().clone(),
                jobs_by_name: Arc::clone(&jobs_by_name),
                state: state.clone(),
                job_admin: job_admin.clone(),
                serialize_claims,
                schedule: schedule.clone(),
                // Own slots: a control backlog must not hold a shard's workers.
                slots: QueueSlots::new(worker_count, limits.clone()),
                visibility_timeout_ms,
                worker_count: if run_workers { worker_count } else { 0 },
                shutdown: shutdown.clone(),
            };
            tokio::spawn(shard_workers.run());
        }
    }

    // The web role enqueues but runs no worker or maintenance loops; another replica drains the
    // queue. Return before the `workers.max(1)` floor so zero loops run.
    if !run_workers {
        return Ok(());
    }

    // Single maintenance task shared across all workers.
    {
        let pool = pool.clone();
        let state = state.clone();
        let job_admin = job_admin.clone();
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            pg_maintenance_loop(
                pool,
                visibility_timeout_ms,
                state,
                job_admin,
                MaintenanceScope::Control {
                    survey_blocked: serialize_claims,
                },
                shutdown,
            )
            .await;
        });
    }

    for _ in 0..worker_count {
        let pool = pool.clone();
        let jobs_by_name = Arc::clone(&jobs_by_name);
        let state = state.clone();
        let job_admin = job_admin.clone();
        let shutdown = shutdown.clone();
        let schedule = schedule.clone();
        let slots = Arc::clone(&slots);
        tokio::spawn(async move {
            let worker_id = super::WorkerId::new(format!(
                "{}:{}",
                std::process::id(),
                state.entropy().uuid_v4()
            ));
            pg_worker_loop(
                pool,
                worker_id,
                jobs_by_name,
                state,
                job_admin,
                serialize_claims,
                schedule,
                slots,
                visibility_timeout_ms,
                shutdown,
            )
            .await;
        });
    }

    Ok(())
}

pub(super) fn build_per_job_settings(jobs: &[JobInfo]) -> HashMap<String, JobRuntimeSettings> {
    jobs.iter()
        .map(|job| {
            (
                job.name.clone(),
                JobRuntimeSettings {
                    max_attempts: job.max_attempts,
                    initial_backoff_ms: job.initial_backoff_ms,
                    queue: normalize_queue_name(&job.queue),
                    uniqueness: job.uniqueness.clone(),
                    concurrency: job.concurrency.clone(),
                    version: job.version,
                },
            )
        })
        .collect()
}

/// Whether any registered job declares a concurrency limit.
#[cfg(feature = "postgres")]
pub(super) fn any_job_has_concurrency(jobs: &[JobInfo]) -> bool {
    jobs.iter().any(|job| job.concurrency.is_some())
}

pub(super) fn validate_unique_job_names(jobs: &[JobInfo]) -> Result<(), String> {
    let mut names = std::collections::HashSet::new();
    for job in jobs {
        if !names.insert(job.name.clone()) {
            return Err(format!("duplicate job name '{}'", job.name));
        }
    }
    Ok(())
}
