//! Postgres-backed sweeps for the unified framework-owned data-retention
//! policy (issue #1605).
//!
//! **Requires Docker** to be running.
//!
//! Proves AC #2 end to end for every sweep-enforced dataset: records aged
//! past their window are removed on a run while newer records survive; a dry
//! run counts without deleting; a GDPR legal hold (AC #5) vetoes the dataset
//! entirely; and every run that touched a dataset leaves an auditable record
//! carrying the dataset, the cutoff, and the number of rows removed (AC #6).

#![cfg(feature = "db")]

use std::sync::Arc;

use autumn_web::AppState;
use autumn_web::audit::{AuditError, AuditEvent, AuditLogger, AuditSink, AuditStatus};
use autumn_web::config::AutumnConfig;
use autumn_web::data_retention::{RetentionRunOptions, framework_retention_task, run_retention};
use autumn_web::gdpr::{GdprRegistry, ModelRegistration};
use diesel::Connection as _;
use diesel::PgConnection;
use diesel::connection::SimpleConnection as _;
use diesel_async::pooled_connection::AsyncDieselConnectionManager;
use diesel_async::pooled_connection::deadpool::Pool;
use diesel_async::{AsyncPgConnection, RunQueryDsl as _};
use testcontainers::ImageExt as _;
use testcontainers::runners::AsyncRunner;
use testcontainers_modules::postgres::Postgres;
use tokio::sync::Mutex;

const JOBS_DDL: &str = include_str!("../../migrations/20260513000000_create_job_queue/up.sql");
const JOB_TRACKING_DDL: &str =
    include_str!("../../migrations/20260702000000_create_job_tracking/up.sql");
const JOB_TRACKING_VERSION_DDL: &str =
    include_str!("../../migrations/20261022120000_add_version_to_job_tracking/up.sql");
const EXPERIMENTS_DDL: &str =
    include_str!("../../migrations/20260530300000_create_experiments/up.sql");
const COMMIT_HOOKS_DDL: &str =
    include_str!("../../migrations/20260515000000_create_repository_commit_hook_queue/up.sql");
const UNIQUENESS_DDL: &str =
    include_str!("../../migrations/20260610000000_add_job_uniqueness_concurrency/up.sql");
const RETENTION_INDEX_DDL: &str =
    include_str!("../../migrations/20260831191622_retention_sweep_indexes/up.sql");

#[derive(diesel::QueryableByName)]
struct CountRow {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    count: i64,
}

#[derive(diesel::QueryableByName)]
struct TimestampRow {
    #[diesel(
        sql_type = diesel::sql_types::Timestamptz,
        deserialize_as = autumn_web::db::SqlTimestamp
    )]
    value: autumn_web::time::Timestamp,
}

#[derive(diesel::QueryableByName)]
struct TextRow {
    #[diesel(sql_type = diesel::sql_types::Text)]
    value: String,
}

/// An audit sink that records every event, so a test can assert on the
/// retention record's own contents.
#[derive(Default)]
struct RecordingAuditSink {
    events: Arc<Mutex<Vec<AuditEvent>>>,
}

impl AuditSink for RecordingAuditSink {
    fn write(
        &self,
        event: AuditEvent,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), AuditError>> + Send + '_>>
    {
        let events = self.events.clone();
        Box::pin(async move {
            events.lock().await.push(event);
            Ok(())
        })
    }
}

async fn start_pg() -> (
    Pool<AsyncPgConnection>,
    String,
    testcontainers::ContainerAsync<Postgres>,
) {
    start_pg_from(Postgres::default().into()).await
}

async fn start_pg_from(
    request: testcontainers::ContainerRequest<Postgres>,
) -> (
    Pool<AsyncPgConnection>,
    String,
    testcontainers::ContainerAsync<Postgres>,
) {
    let container = request
        .start()
        .await
        .expect("failed to start postgres container");
    let host = container.get_host().await.expect("host");
    let port = container.get_host_port_ipv4(5432).await.expect("port");
    let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");

    let mut sync_conn = PgConnection::establish(&url).expect("db connection");
    for ddl in [
        JOBS_DDL,
        UNIQUENESS_DDL,
        JOB_TRACKING_DDL,
        JOB_TRACKING_VERSION_DDL,
        EXPERIMENTS_DDL,
        COMMIT_HOOKS_DDL,
        RETENTION_INDEX_DDL,
    ] {
        sync_conn.batch_execute(ddl).expect("migration");
    }

    let manager = AsyncDieselConnectionManager::<AsyncPgConnection>::new(&url);
    let pool = Pool::builder(manager).max_size(4).build().expect("pool");
    (pool, url, container)
}

/// Insert one `autumn_jobs` row with the given status and `finished_at`
/// offset (negative days = in the past).
async fn insert_job(pool: &Pool<AsyncPgConnection>, id: &str, status: &str, age_days: i64) {
    let mut conn = pool.get().await.expect("conn");
    let finished = if status == "enqueued" {
        "NULL".to_owned()
    } else {
        format!("NOW() - INTERVAL '{age_days} days'")
    };
    diesel::sql_query(format!(
        "INSERT INTO autumn_jobs (id, name, status, enqueued_at, finished_at) \
         VALUES ($1, 'demo', $2, NOW() - INTERVAL '{age_days} days', {finished})"
    ))
    .bind::<diesel::sql_types::Text, _>(id)
    .bind::<diesel::sql_types::Text, _>(status)
    .execute(&mut conn)
    .await
    .expect("insert job");
}

async fn insert_tracking(pool: &Pool<AsyncPgConnection>, key: &str, age_days: i64) {
    let mut conn = pool.get().await.expect("conn");
    diesel::sql_query(format!(
        "INSERT INTO autumn_job_tracking (key, record, updated_at, expires_at) \
         VALUES ($1, '{{}}'::JSONB, NOW() - INTERVAL '{age_days} days', \
                 NOW() + INTERVAL '365 days')"
    ))
    .bind::<diesel::sql_types::Text, _>(key)
    .execute(&mut conn)
    .await
    .expect("insert tracking");
}

/// Insert an assignment for experiment `exp`, which by default has no
/// `autumn_experiments` row at all — the "the experiment is gone" case.
async fn insert_assignment(pool: &Pool<AsyncPgConnection>, actor: &str, age_days: i64) {
    insert_assignment_for(pool, "exp", actor, age_days).await;
}

async fn insert_assignment_for(
    pool: &Pool<AsyncPgConnection>,
    experiment: &str,
    actor: &str,
    age_days: i64,
) {
    let mut conn = pool.get().await.expect("conn");
    diesel::sql_query(format!(
        "INSERT INTO autumn_experiment_assignments (experiment, actor, variant, assigned_at) \
         VALUES ($1, $2, 'control', NOW() - INTERVAL '{age_days} days')"
    ))
    .bind::<diesel::sql_types::Text, _>(experiment)
    .bind::<diesel::sql_types::Text, _>(actor)
    .execute(&mut conn)
    .await
    .expect("insert assignment");
}

/// Create an experiment row in the given state.
async fn insert_experiment(pool: &Pool<AsyncPgConnection>, name: &str, state: &str) {
    let mut conn = pool.get().await.expect("conn");
    diesel::sql_query(format!(
        "INSERT INTO autumn_experiments (name, state) \
         VALUES ($1, '{state}'::autumn_experiment_state)"
    ))
    .bind::<diesel::sql_types::Text, _>(name)
    .execute(&mut conn)
    .await
    .expect("insert experiment");
}

/// Insert a terminal `#[after_commit]` hook row.
async fn insert_commit_hook(pool: &Pool<AsyncPgConnection>, id: &str, status: &str, age_days: i64) {
    let mut conn = pool.get().await.expect("conn");
    diesel::sql_query(format!(
        "INSERT INTO autumn_repository_commit_hooks \
             (id, handler_key, hook_name, status, enqueued_at, finished_at) \
         VALUES ($1, 'h', 'after_save', $2, NOW() - INTERVAL '{age_days} days', \
                 NOW() - INTERVAL '{age_days} days')"
    ))
    .bind::<diesel::sql_types::Text, _>(id)
    .bind::<diesel::sql_types::Text, _>(status)
    .execute(&mut conn)
    .await
    .expect("insert commit hook");
}

/// Insert a terminal job row that still holds a TTL-window dedup key.
async fn insert_ttl_unique_job(pool: &Pool<AsyncPgConnection>, id: &str, age_days: i64) {
    let mut conn = pool.get().await.expect("conn");
    diesel::sql_query(format!(
        "INSERT INTO autumn_jobs \
             (id, name, status, enqueued_at, finished_at, unique_key, unique_window) \
         VALUES ($1, 'welcome_email', 'completed', NOW() - INTERVAL '{age_days} days', \
                 NOW() - INTERVAL '{age_days} days', $1, 'ttl')"
    ))
    .bind::<diesel::sql_types::Text, _>(id)
    .execute(&mut conn)
    .await
    .expect("insert ttl-unique job");
}

async fn count(pool: &Pool<AsyncPgConnection>, sql: &str) -> i64 {
    let mut conn = pool.get().await.expect("conn");
    diesel::sql_query(sql)
        .get_result::<CountRow>(&mut conn)
        .await
        .expect("count")
        .count
}

async fn ids(pool: &Pool<AsyncPgConnection>, sql: &str) -> Vec<String> {
    let mut conn = pool.get().await.expect("conn");
    diesel::sql_query(sql)
        .load::<TextRow>(&mut conn)
        .await
        .expect("ids")
        .into_iter()
        .map(|row| row.value)
        .collect()
}

/// An `AppState` carrying the pool and a config with the given windows.
fn state_with(pool: &Pool<AsyncPgConnection>, config: AutumnConfig) -> AppState {
    let state = AppState::for_test().with_pool(pool.clone());
    state.insert_extension(config);
    state
}

fn config_with_windows() -> AutumnConfig {
    let mut config = AutumnConfig::default();
    config.retention.job_history = Some("30d".to_owned());
    config.retention.job_tracking = Some("30d".to_owned());
    config.retention.experiment_assignments = Some("30d".to_owned());
    // The job-tracking window competes with this knob; keep it wide so the
    // policy window is the bound under test.
    config.jobs.tracking.ttl_secs = 365 * 86_400;
    // Both jobs datasets are swept only on the Postgres jobs backend.
    "postgres".clone_into(&mut config.jobs.backend);
    config
}

// ── AC #2: aged records are removed, newer records survive ───────────────

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_sweep_removes_aged_records_and_leaves_newer_ones() {
    let (pool, _url, _container) = start_pg().await;

    insert_job(&pool, "old-completed", "completed", 90).await;
    insert_job(&pool, "old-failed", "failed", 90).await;
    insert_job(&pool, "recent-completed", "completed", 1).await;
    insert_tracking(&pool, "old-key", 90).await;
    insert_tracking(&pool, "recent-key", 1).await;
    insert_assignment(&pool, "old-actor", 90).await;
    insert_assignment(&pool, "recent-actor", 1).await;

    // `job_tracking` is only *sweep*-enforced when the jobs backend is
    // Postgres: under `local`/`redis` the rows do not live in
    // `autumn_job_tracking` at all and the window is applied by capping the
    // record TTL at write time instead (see
    // `RetentionDataset::enforcement_for`). This test inserts into that
    // table directly, so it must configure the backend that owns it.
    let mut config = config_with_windows();
    config.jobs.backend = "postgres".to_owned();

    let state = state_with(&pool, config);
    let reports = run_retention(&state, &RetentionRunOptions::default())
        .await
        .expect("sweep runs");

    let job_history = reports
        .iter()
        .find(|r| r.dataset == "job_history")
        .expect("job_history reported");
    assert_eq!(job_history.error, None, "{job_history:?}");
    assert_eq!(job_history.rows_removed, 2);
    assert_eq!(job_history.eligible_rows, Some(2));

    assert_eq!(
        ids(&pool, "SELECT id AS value FROM autumn_jobs ORDER BY id").await,
        vec!["recent-completed".to_owned()],
        "only the recent job row survives"
    );
    assert_eq!(
        ids(
            &pool,
            "SELECT key AS value FROM autumn_job_tracking ORDER BY key"
        )
        .await,
        vec!["recent-key".to_owned()]
    );
    assert_eq!(
        ids(
            &pool,
            "SELECT actor AS value FROM autumn_experiment_assignments ORDER BY actor"
        )
        .await,
        vec!["recent-actor".to_owned()]
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_sweep_never_touches_a_live_job_row_however_old() {
    // The single most dangerous thing a job-history sweep could do: delete a
    // job that has not run yet. An enqueued row has no `finished_at`, and a
    // row waiting on a retry is back in `enqueued` — neither may ever match.
    let (pool, _url, _container) = start_pg().await;
    insert_job(&pool, "ancient-enqueued", "enqueued", 400).await;
    insert_job(&pool, "ancient-running", "running", 400).await;
    insert_job(&pool, "ancient-completed", "completed", 400).await;

    let state = state_with(&pool, config_with_windows());
    run_retention(&state, &RetentionRunOptions::default())
        .await
        .expect("sweep runs");

    let survivors = ids(&pool, "SELECT id AS value FROM autumn_jobs ORDER BY id").await;
    assert_eq!(
        survivors,
        vec!["ancient-enqueued".to_owned(), "ancient-running".to_owned()],
        "only the terminal row may be swept"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_dry_run_counts_without_deleting() {
    let (pool, _url, _container) = start_pg().await;
    insert_job(&pool, "old-1", "completed", 90).await;
    insert_job(&pool, "old-2", "completed", 90).await;

    let state = state_with(&pool, config_with_windows());
    let reports = run_retention(
        &state,
        &RetentionRunOptions {
            dry_run: true,
            dataset: Some("job_history"),
        },
    )
    .await
    .expect("dry run");

    assert_eq!(reports.len(), 1, "--dataset narrows the run");
    assert_eq!(reports[0].eligible_rows, Some(2));
    assert_eq!(reports[0].rows_removed, 0);
    assert!(reports[0].dry_run);
    assert_eq!(
        count(&pool, "SELECT COUNT(*) AS count FROM autumn_jobs").await,
        2
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn no_configured_window_sweeps_nothing() {
    // AC #1: a dataset nothing bounds is left entirely alone. (The
    // "not even a query is issued" half of that guarantee belongs to
    // `framework_retention_task` returning `None`, which is asserted in
    // `framework_retention.rs` — a `run_retention` call, as here, still
    // *counts* any dataset that has a bound from a subsystem knob.)
    let (pool, _url, _container) = start_pg().await;
    insert_job(&pool, "ancient", "completed", 4_000).await;

    let state = state_with(&pool, AutumnConfig::default());
    let reports = run_retention(&state, &RetentionRunOptions::default())
        .await
        .expect("run");

    let job_history = reports
        .iter()
        .find(|r| r.dataset == "job_history")
        .expect("reported");
    assert_eq!(job_history.rows_removed, 0);
    assert_eq!(job_history.window_secs, None);
    assert_eq!(
        job_history.skipped.as_deref(),
        Some("no retention window configured")
    );
    assert_eq!(
        count(&pool, "SELECT COUNT(*) AS count FROM autumn_jobs").await,
        1
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_sweep_batches_past_its_batch_size() {
    // The sweep deletes in bounded batches; a table with more stale rows than
    // one batch must still end up fully drained in a single run.
    let (pool, _url, _container) = start_pg().await;
    {
        let mut conn = pool.get().await.expect("conn");
        diesel::sql_query(
            "INSERT INTO autumn_jobs (id, name, status, enqueued_at, finished_at) \
             SELECT 'job-' || g, 'demo', 'completed', NOW() - INTERVAL '90 days', \
                    NOW() - INTERVAL '90 days' \
             FROM generate_series(1, 1200) AS g",
        )
        .execute(&mut conn)
        .await
        .expect("bulk insert");
    }

    let state = state_with(&pool, config_with_windows());
    let reports = run_retention(
        &state,
        &RetentionRunOptions {
            dry_run: false,
            dataset: Some("job_history"),
        },
    )
    .await
    .expect("sweep");

    assert_eq!(reports[0].rows_removed, 1_200);
    assert_eq!(
        count(&pool, "SELECT COUNT(*) AS count FROM autumn_jobs").await,
        0
    );
}

// ── AC #3: precedence with the pre-existing knobs ────────────────────────

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_shorter_of_the_policy_and_tracking_ttl_is_what_gets_swept() {
    let (pool, _url, _container) = start_pg().await;
    insert_tracking(&pool, "two-days-old", 2).await;
    insert_tracking(&pool, "ten-days-old", 10).await;

    // Policy 30d, subsystem TTL 5d ⇒ the 5d bound governs, so only the
    // ten-day-old record is stale.
    let mut config = AutumnConfig::default();
    config.retention.job_tracking = Some("30d".to_owned());
    config.jobs.tracking.ttl_secs = 5 * 86_400;
    // Sweep enforcement for this dataset is backend-gated; see above.
    config.jobs.backend = "postgres".to_owned();

    let state = state_with(&pool, config);
    let reports = run_retention(
        &state,
        &RetentionRunOptions {
            dry_run: false,
            dataset: Some("job_tracking"),
        },
    )
    .await
    .expect("sweep");

    assert_eq!(reports[0].source, "jobs.tracking.ttl_secs");
    assert_eq!(reports[0].rows_removed, 1);
    assert_eq!(
        ids(
            &pool,
            "SELECT key AS value FROM autumn_job_tracking ORDER BY key"
        )
        .await,
        vec!["two-days-old".to_owned()]
    );
}

// ── AC #5: legal hold ────────────────────────────────────────────────────

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_legal_hold_stops_the_sweep_from_deleting_anything() {
    let (pool, _url, _container) = start_pg().await;
    insert_job(&pool, "held-1", "completed", 400).await;
    insert_job(&pool, "held-2", "failed", 400).await;
    insert_assignment(&pool, "not-held", 400).await;

    let state = state_with(&pool, config_with_windows());
    state.insert_extension(GdprRegistry::new().register(ModelRegistration::retain(
        "autumn_jobs",
        "litigation hold 2026-CV-1",
    )));

    let reports = run_retention(&state, &RetentionRunOptions::default())
        .await
        .expect("run");

    let job_history = reports
        .iter()
        .find(|r| r.dataset == "job_history")
        .expect("reported");
    assert_eq!(job_history.rows_removed, 0);
    assert_eq!(
        job_history.skipped.as_deref(),
        Some("legal hold: litigation hold 2026-CV-1")
    );
    assert_eq!(
        count(&pool, "SELECT COUNT(*) AS count FROM autumn_jobs").await,
        2,
        "a held dataset must not lose a single row"
    );
    // The hold is per dataset, not global: an unheld dataset still sweeps.
    assert_eq!(
        count(
            &pool,
            "SELECT COUNT(*) AS count FROM autumn_experiment_assignments"
        )
        .await,
        0
    );
}

// ── AC #6: every sweep emits an auditable record ─────────────────────────

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn every_sweep_emits_an_audit_record_with_dataset_cutoff_and_rows() {
    let (pool, _url, _container) = start_pg().await;
    insert_job(&pool, "old", "completed", 90).await;

    let events = Arc::new(Mutex::new(Vec::new()));
    let state = state_with(&pool, config_with_windows());
    state.insert_extension(AuditLogger::new().with_sink(Arc::new(RecordingAuditSink {
        events: events.clone(),
    })));

    run_retention(
        &state,
        &RetentionRunOptions {
            dry_run: false,
            dataset: Some("job_history"),
        },
    )
    .await
    .expect("sweep");

    // Cloned out of the guard so the lock is not held across the
    // assertions below (clippy::significant_drop_tightening).
    let recorded = events.lock().await.clone();
    let event = recorded
        .iter()
        .find(|event| event.action == "retention.sweep")
        .expect("a retention sweep must be audited");
    assert_eq!(event.status, AuditStatus::Success);
    assert_eq!(event.target_resource_id, "job_history");
    assert_eq!(
        event.metadata.get("dataset").map(String::as_str),
        Some("job_history")
    );
    assert_eq!(
        event.metadata.get("rows_removed").map(String::as_str),
        Some("1")
    );
    let cutoff = event.metadata.get("cutoff").expect("cutoff recorded");
    assert!(
        cutoff.parse::<autumn_web::time::Timestamp>().is_ok(),
        "the cutoff must be a real RFC-3339 timestamp: {cutoff}"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_dataset_held_back_by_a_legal_hold_is_still_audited() {
    // "The policy wanted to delete this and did not" is exactly what a
    // compliance reviewer needs to see.
    let (pool, _url, _container) = start_pg().await;
    insert_job(&pool, "held", "completed", 400).await;

    let events = Arc::new(Mutex::new(Vec::new()));
    let state = state_with(&pool, config_with_windows());
    state.insert_extension(AuditLogger::new().with_sink(Arc::new(RecordingAuditSink {
        events: events.clone(),
    })));
    state.insert_extension(
        GdprRegistry::new().register(ModelRegistration::retain("autumn_jobs", "tax records")),
    );

    run_retention(
        &state,
        &RetentionRunOptions {
            dry_run: false,
            dataset: Some("job_history"),
        },
    )
    .await
    .expect("run");

    // Cloned out of the guard so the lock is not held across the
    // assertions below (clippy::significant_drop_tightening).
    let recorded = events.lock().await.clone();
    let event = recorded
        .iter()
        .find(|event| event.action == "retention.sweep")
        .expect("a legal-hold skip must still be audited");
    assert_eq!(
        event.metadata.get("skipped").map(String::as_str),
        Some("legal hold: tax records")
    );
    assert_eq!(
        event.metadata.get("rows_removed").map(String::as_str),
        Some("0")
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn only_datasets_that_are_actually_bounded_are_audited() {
    // An audit trail that records "did nothing" for every unbounded dataset
    // buries the entries that matter. A default config bounds three datasets
    // — `job_tracking` (jobs.tracking.ttl_secs), `idempotency` and `sessions`
    // (both 24h) — but only `job_tracking` is *sweep*-enforced, and only a
    // sweep is a deletion worth auditing.
    let (pool, _url, _container) = start_pg().await;
    let events = Arc::new(Mutex::new(Vec::new()));
    // `job_tracking` counts as sweep-enforced only under the Postgres jobs
    // backend, which is what makes it the one audited dataset here.
    let mut config = AutumnConfig::default();
    config.jobs.backend = "postgres".to_owned();
    let state = state_with(&pool, config);
    state.insert_extension(AuditLogger::new().with_sink(Arc::new(RecordingAuditSink {
        events: events.clone(),
    })));

    run_retention(&state, &RetentionRunOptions::default())
        .await
        .expect("run");

    // Cloned out of the guard so the lock is not held across the
    // assertions below (clippy::significant_drop_tightening).
    let recorded = events.lock().await.clone();
    let datasets: Vec<&str> = recorded
        .iter()
        .map(|event| event.target_resource_id.as_str())
        .collect();
    assert_eq!(
        datasets,
        vec!["job_tracking"],
        "only the dataset with an actual retention bound may be audited"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_dry_run_writes_no_audit_record() {
    // A dry run deletes nothing, so it is not a sweep and must not appear in
    // the compliance trail as one.
    let (pool, _url, _container) = start_pg().await;
    insert_job(&pool, "old", "completed", 90).await;

    let events = Arc::new(Mutex::new(Vec::new()));
    let state = state_with(&pool, config_with_windows());
    state.insert_extension(AuditLogger::new().with_sink(Arc::new(RecordingAuditSink {
        events: events.clone(),
    })));

    run_retention(
        &state,
        &RetentionRunOptions {
            dry_run: true,
            dataset: Some("job_history"),
        },
    )
    .await
    .expect("dry run");

    assert!(events.lock().await.is_empty());
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_sweep_that_removed_nothing_is_still_audited() {
    // "We enforced the policy and there was nothing to delete" is a claim a
    // compliance reviewer needs evidence for.
    let (pool, _url, _container) = start_pg().await;
    insert_job(&pool, "recent", "completed", 1).await;

    let events = Arc::new(Mutex::new(Vec::new()));
    let state = state_with(&pool, config_with_windows());
    state.insert_extension(AuditLogger::new().with_sink(Arc::new(RecordingAuditSink {
        events: events.clone(),
    })));

    run_retention(
        &state,
        &RetentionRunOptions {
            dry_run: false,
            dataset: Some("job_history"),
        },
    )
    .await
    .expect("sweep");

    // Cloned out of the guard so the lock is not held across the
    // assertions below (clippy::significant_drop_tightening).
    let recorded = events.lock().await.clone();
    let event = recorded
        .iter()
        .find(|event| event.target_resource_id == "job_history")
        .expect("a zero-row sweep is still a sweep");
    assert_eq!(
        event.metadata.get("rows_removed").map(String::as_str),
        Some("0")
    );
    assert_eq!(
        event.metadata.get("eligible_rows").map(String::as_str),
        Some("0")
    );
}

// ── Predicates that guard other subsystems' invariants ───────────────────

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_sweep_removes_discarded_jobs_too() {
    // `discarded` is a terminal status set by an operator cancel or discard,
    // with `finished_at` recorded. Excluding it would leave every cancelled
    // job accumulating forever despite a declared window — the exact
    // unbounded growth the policy exists to stop.
    let (pool, _url, _container) = start_pg().await;
    insert_job(&pool, "old-discarded", "discarded", 90).await;
    insert_job(&pool, "recent-discarded", "discarded", 1).await;

    let state = state_with(&pool, config_with_windows());
    let reports = run_retention(
        &state,
        &RetentionRunOptions {
            dry_run: false,
            dataset: Some("job_history"),
        },
    )
    .await
    .expect("sweep");

    assert_eq!(reports[0].rows_removed, 1);
    assert_eq!(
        ids(&pool, "SELECT id AS value FROM autumn_jobs ORDER BY id").await,
        vec!["recent-discarded".to_owned()]
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_sweep_never_deletes_a_live_ttl_uniqueness_token() {
    // `#[job(unique, unique_for_ms = N)]` enforces its window purely by the
    // historical row's continued existence — a completed twin is what
    // suppresses a duplicate enqueue. Deleting it would silently run the job
    // a second time.
    let (pool, _url, _container) = start_pg().await;
    insert_ttl_unique_job(&pool, "welcome-user-42", 400).await;
    insert_job(&pool, "ordinary-completed", "completed", 400).await;

    let state = state_with(&pool, config_with_windows());
    let reports = run_retention(
        &state,
        &RetentionRunOptions {
            dry_run: false,
            dataset: Some("job_history"),
        },
    )
    .await
    .expect("sweep");

    assert_eq!(reports[0].rows_removed, 1);
    assert_eq!(
        ids(&pool, "SELECT id AS value FROM autumn_jobs ORDER BY id").await,
        vec!["welcome-user-42".to_owned()],
        "the dedup token must survive; only the ordinary row is swept"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_sweep_keeps_assignments_for_any_restartable_experiment() {
    // A sticky assignment is what keeps an actor on one variant while an
    // experiment runs. Deleting it re-buckets that actor through the current
    // weights, contaminating the results, and can admit them into a sibling
    // experiment in the same exclusion group.
    //
    // The line is restartability, not "finished" (#1605 review round 13).
    // `ExperimentService::start` restores a `draft` OR `concluded` experiment
    // to `running` and refuses only `archived`, so a concluded experiment's
    // assignments are still live data — sweeping them and then restarting
    // re-buckets every returning actor.
    let (pool, _url, _container) = start_pg().await;
    insert_experiment(&pool, "live", "running").await;
    insert_experiment(&pool, "planned", "draft").await;
    insert_experiment(&pool, "finished", "concluded").await;
    insert_experiment(&pool, "shelved", "archived").await;
    insert_assignment_for(&pool, "live", "actor-live", 400).await;
    insert_assignment_for(&pool, "planned", "actor-planned", 400).await;
    insert_assignment_for(&pool, "finished", "actor-finished", 400).await;
    // Archived is the one terminal state: `start` refuses it, so nothing can
    // ever re-read these assignments.
    insert_assignment_for(&pool, "shelved", "actor-shelved", 400).await;
    // No `autumn_experiments` row at all — the experiment is gone, so it
    // cannot be restarted either.
    insert_assignment_for(&pool, "orphan", "actor-orphan", 400).await;

    let state = state_with(&pool, config_with_windows());
    let reports = run_retention(
        &state,
        &RetentionRunOptions {
            dry_run: false,
            dataset: Some("experiment_assignments"),
        },
    )
    .await
    .expect("sweep");

    assert_eq!(reports[0].rows_removed, 2);
    assert_eq!(
        ids(
            &pool,
            "SELECT actor AS value FROM autumn_experiment_assignments ORDER BY actor"
        )
        .await,
        vec![
            "actor-finished".to_owned(),
            "actor-live".to_owned(),
            "actor-planned".to_owned(),
        ],
        "every restartable experiment keeps its assignments; only the archived \
         experiment's and the orphan's are swept"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_commit_hook_queue_is_swept_like_job_history() {
    let (pool, _url, _container) = start_pg().await;
    insert_commit_hook(&pool, "old-hook", "completed", 90).await;
    insert_commit_hook(&pool, "recent-hook", "completed", 1).await;
    {
        let mut conn = pool.get().await.expect("conn");
        diesel::sql_query(
            "INSERT INTO autumn_repository_commit_hooks (id, handler_key, hook_name, status) \
             VALUES ('live-hook', 'h', 'after_save', 'enqueued')",
        )
        .execute(&mut conn)
        .await
        .expect("insert live hook");
    }

    let mut config = AutumnConfig::default();
    config.retention.commit_hooks = Some("30d".to_owned());
    let state = state_with(&pool, config);
    let reports = run_retention(
        &state,
        &RetentionRunOptions {
            dry_run: false,
            dataset: Some("commit_hooks"),
        },
    )
    .await
    .expect("sweep");

    assert_eq!(reports[0].rows_removed, 1);
    assert_eq!(
        ids(
            &pool,
            "SELECT id AS value FROM autumn_repository_commit_hooks ORDER BY id"
        )
        .await,
        vec!["live-hook".to_owned(), "recent-hook".to_owned()],
        "an unfinished hook is never swept, however old"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_cutoff_comes_from_the_database_clock() {
    // The columns the predicates compare against are all written with the
    // database's `NOW()`, so the cutoff has to come from the same clock —
    // otherwise a replica running fast deletes rows younger than the window.
    // Asserting it against the database's own `NOW() - INTERVAL` is the only
    // check that can tell the two clocks apart.
    let (pool, _url, _container) = start_pg().await;
    insert_job(&pool, "old", "completed", 90).await;

    let state = state_with(&pool, config_with_windows());
    let reports = run_retention(
        &state,
        &RetentionRunOptions {
            dry_run: true,
            dataset: Some("job_history"),
        },
    )
    .await
    .expect("dry run");

    let reported = reports[0].cutoff.as_deref().expect("a cutoff is reported");
    let reported = reported
        .parse::<autumn_web::time::Timestamp>()
        .expect("an RFC-3339 cutoff");

    let mut conn = pool.get().await.expect("conn");
    let expected = diesel::sql_query("SELECT NOW() - INTERVAL '30 days' AS value")
        .get_result::<TimestampRow>(&mut conn)
        .await
        .expect("db cutoff")
        .value;

    let drift = expected.duration_since(reported).as_secs().abs();
    assert!(
        drift < 60,
        "the reported cutoff must be the database's NOW() minus the window \
         (expected≈{expected}, reported={reported}, drift={drift}s)"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_failing_dataset_is_reported_without_aborting_the_run() {
    // One dataset erroring must never stop another table from being bounded,
    // and the failure has to reach the report (and the audit trail) rather
    // than looking like a clean sweep of zero rows.
    let (pool, _url, _container) = start_pg().await;
    insert_assignment(&pool, "old-actor", 400).await;
    {
        let mut conn = pool.get().await.expect("conn");
        diesel::sql_query("DROP TABLE autumn_jobs")
            .execute(&mut conn)
            .await
            .expect("drop autumn_jobs");
    }

    let events = Arc::new(Mutex::new(Vec::new()));
    let state = state_with(&pool, config_with_windows());
    state.insert_extension(AuditLogger::new().with_sink(Arc::new(RecordingAuditSink {
        events: events.clone(),
    })));

    let reports = run_retention(&state, &RetentionRunOptions::default())
        .await
        .expect("the run itself must not fail");

    let job_history = reports
        .iter()
        .find(|r| r.dataset == "job_history")
        .expect("reported");
    assert!(job_history.error.is_some(), "{job_history:?}");
    assert_eq!(
        job_history.eligible_rows, None,
        "the pass failed before the count: {job_history:?}"
    );
    assert!(
        job_history.truncated,
        "a failed pass certainly did not drain the table: {job_history:?}"
    );
    let assignments = reports
        .iter()
        .find(|r| r.dataset == "experiment_assignments")
        .expect("reported");
    assert_eq!(assignments.error, None);
    assert_eq!(
        assignments.rows_removed, 1,
        "a sibling dataset must still be swept"
    );

    // Cloned out of the guard so the lock is not held across the
    // assertions below (clippy::significant_drop_tightening).
    let recorded = events.lock().await.clone();
    let failure = recorded
        .iter()
        .find(|event| event.target_resource_id == "job_history")
        .expect("a failed sweep must still be audited");
    assert_eq!(failure.status, AuditStatus::Failure);
    assert!(failure.metadata.contains_key("error"), "{failure:?}");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_batch_that_fails_after_the_count_reports_the_count() {
    // The count succeeds and the batch DELETE fails. The report keeps the
    // count and names the table.
    let (pool, _url, _container) = start_pg().await;
    insert_assignment(&pool, "old-actor", 400).await;
    {
        let mut conn = pool.get().await.expect("conn");
        diesel::sql_query(
            "CREATE FUNCTION refuse_delete() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'delete refused'; END $$",
        )
        .execute(&mut conn)
        .await
        .expect("create function");
        diesel::sql_query(
            "CREATE TRIGGER refuse_delete BEFORE DELETE ON autumn_experiment_assignments \
             FOR EACH ROW EXECUTE PROCEDURE refuse_delete()",
        )
        .execute(&mut conn)
        .await
        .expect("create trigger");
    }

    let state = state_with(&pool, config_with_windows());
    let reports = run_retention(&state, &RetentionRunOptions::default())
        .await
        .expect("the run itself must not fail");

    let assignments = reports
        .iter()
        .find(|r| r.dataset == "experiment_assignments")
        .expect("reported");
    let error = assignments.error.as_deref().expect("the batch failed");
    assert!(
        error.contains("autumn_experiment_assignments") && error.contains("delete refused"),
        "{error}"
    );
    assert_eq!(assignments.eligible_rows, Some(1), "{assignments:?}");
    assert_eq!(assignments.rows_removed, 0, "{assignments:?}");
    assert!(assignments.truncated, "{assignments:?}");
}

/// An audit sink whose every write fails, like a full archive disk.
struct UnwritableAuditSink;

impl AuditSink for UnwritableAuditSink {
    fn write(
        &self,
        _event: AuditEvent,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), AuditError>> + Send + '_>>
    {
        Box::pin(async { Err(AuditError::new("archive disk full")) })
    }
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_unwritable_audit_sink_fails_the_report_after_rows_are_removed() {
    // Rows are deleted before the audit write, so a lost record must reach
    // the report (and so the CLI exit code), not only a log line.
    let (pool, _url, _container) = start_pg().await;
    insert_job(&pool, "old", "completed", 400).await;

    let state = state_with(&pool, config_with_windows());
    state.insert_extension(AuditLogger::new().with_sink(Arc::new(UnwritableAuditSink)));

    let reports = run_retention(
        &state,
        &RetentionRunOptions {
            dry_run: false,
            dataset: Some("job_history"),
        },
    )
    .await
    .expect("the run itself must not fail");

    let report = &reports[0];
    assert_eq!(report.rows_removed, 1, "{report:?}");
    let error = report.error.as_deref().expect("audit failure in report");
    assert!(error.starts_with("audit record not written"), "{error}");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_scheduled_task_fails_when_a_dataset_fails_but_still_sweeps_the_rest() {
    let (pool, _url, _container) = start_pg().await;
    insert_assignment(&pool, "old-actor", 400).await;
    {
        let mut conn = pool.get().await.expect("conn");
        diesel::sql_query("DROP TABLE autumn_jobs")
            .execute(&mut conn)
            .await
            .expect("drop autumn_jobs");
    }
    let config = config_with_windows();
    let state = state_with(&pool, config.clone());
    let task = framework_retention_task(&config.retention).expect("windows are configured");

    let error = (task.handler)(state)
        .await
        .expect_err("a failed dataset must fail the task");

    assert!(error.to_string().contains("job_history"), "{error}");
    assert_eq!(
        count(
            &pool,
            "SELECT COUNT(*) AS count FROM autumn_experiment_assignments"
        )
        .await,
        0,
        "the sibling dataset must still be swept"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_short_batch_does_not_end_the_sweep_while_rows_remain() {
    // Regression (#1605 Codex round 2): the loop used to stop on any batch
    // smaller than the batch size, and reported `truncated = false` from it.
    // A batch is short whenever rows stopped qualifying between the
    // sub-select and the re-checked outer delete, so that inferred both the
    // stop and the completeness wrongly. Completion is now a fresh count.
    let (pool, _url, _container) = start_pg().await;
    {
        let mut conn = pool.get().await.expect("conn");
        diesel::sql_query(
            "INSERT INTO autumn_jobs (id, name, status, enqueued_at, finished_at) \
             SELECT 'job-' || g, 'demo', 'completed', NOW() - INTERVAL '90 days', \
                    NOW() - INTERVAL '90 days' \
             FROM generate_series(1, 1700) AS g",
        )
        .execute(&mut conn)
        .await
        .expect("bulk insert");
    }

    let state = state_with(&pool, config_with_windows());
    let reports = run_retention(
        &state,
        &RetentionRunOptions {
            dry_run: false,
            dataset: Some("job_history"),
        },
    )
    .await
    .expect("sweep");

    assert_eq!(reports[0].rows_removed, 1_700);
    assert!(
        !reports[0].truncated,
        "a fully drained table must never be reported as truncated: {:?}",
        reports[0]
    );
    assert_eq!(
        count(&pool, "SELECT COUNT(*) AS count FROM autumn_jobs").await,
        0
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_completed_sweep_reports_truncated_false_and_audits_it() {
    let (pool, _url, _container) = start_pg().await;
    insert_job(&pool, "old", "completed", 90).await;

    let events = Arc::new(Mutex::new(Vec::new()));
    let state = state_with(&pool, config_with_windows());
    state.insert_extension(AuditLogger::new().with_sink(Arc::new(RecordingAuditSink {
        events: events.clone(),
    })));

    run_retention(
        &state,
        &RetentionRunOptions {
            dry_run: false,
            dataset: Some("job_history"),
        },
    )
    .await
    .expect("sweep");

    let recorded = events.lock().await.clone();
    let event = recorded
        .iter()
        .find(|event| event.target_resource_id == "job_history")
        .expect("audited");
    assert_eq!(
        event.metadata.get("truncated").map(String::as_str),
        Some("false"),
        "a drained sweep must record completeness honestly: {event:?}"
    );
}

// ── Batches find their rows by ctid ──────────────────────────────────────

#[derive(Debug, diesel::QueryableByName)]
struct ScanRow {
    #[diesel(sql_type = diesel::sql_types::Text)]
    relname: String,
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    pkey_scans: i64,
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    inserted: i64,
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    deleted: i64,
}

/// For each sweep table: the scans of its primary-key index, and the rows
/// inserted into it and deleted from it, from the statistics views. A new
/// connection each call reads a fresh statistics snapshot.
fn sweep_table_stats(url: &str) -> Vec<ScanRow> {
    let mut conn = PgConnection::establish(url).expect("db connection");
    diesel::RunQueryDsl::load(
        diesel::sql_query(
            "SELECT t.relname::TEXT AS relname, \
                    COALESCE(SUM(i.idx_scan), 0)::BIGINT AS pkey_scans, \
                    t.n_tup_ins AS inserted, t.n_tup_del AS deleted \
             FROM pg_stat_user_tables t \
             JOIN pg_stat_user_indexes i ON i.relid = t.relid \
             JOIN pg_index x ON x.indexrelid = i.indexrelid AND x.indisprimary \
             WHERE t.relname IN ('autumn_jobs', 'autumn_job_tracking', \
                                 'autumn_repository_commit_hooks', \
                                 'autumn_experiment_assignments') \
             GROUP BY t.relname, t.n_tup_ins, t.n_tup_del \
             ORDER BY 1",
        ),
        &mut conn,
    )
    .expect("statistics")
}

/// Wait until the statistics of all four sweep tables satisfy `done`, then a
/// second more for late messages. Postgres 11 sends statistics when a session
/// ends or goes idle, and delivers them a little later.
async fn settled_stats(url: &str, done: impl Fn(&ScanRow) -> bool) -> Vec<ScanRow> {
    for _ in 0..100 {
        let stats = sweep_table_stats(url);
        if stats.len() == 4 && stats.iter().all(&done) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let stats = sweep_table_stats(url);
    assert_eq!(stats.len(), 4, "the statistics of the sweep tables");
    assert!(
        stats.iter().all(&done),
        "the statistics did not arrive: {stats:?}"
    );
    stats
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_sweep_never_scans_a_primary_key_index() {
    // The sub-select already found each row. A batch that finds it again by key
    // scans the primary-key index for each row.
    const ROWS: i64 = 3_000;
    let (_pool, url, _container) = start_pg().await;
    let mut setup = PgConnection::establish(&url).expect("db connection");
    setup
        .batch_execute(&format!(
            "INSERT INTO autumn_jobs (id, name, status, enqueued_at, finished_at) \
             SELECT md5(g::TEXT), 'demo', 'completed', NOW() - INTERVAL '90 days', \
                    NOW() - INTERVAL '90 days' FROM generate_series(1, {ROWS}) g; \
             INSERT INTO autumn_job_tracking (key, record, updated_at, expires_at) \
             SELECT md5(g::TEXT), '{{}}'::JSONB, NOW() - INTERVAL '90 days', \
                    NOW() + INTERVAL '365 days' FROM generate_series(1, {ROWS}) g; \
             INSERT INTO autumn_repository_commit_hooks \
                 (id, handler_key, hook_name, status, enqueued_at, finished_at) \
             SELECT md5(g::TEXT), 'h', 'after_save', 'completed', \
                    NOW() - INTERVAL '90 days', NOW() - INTERVAL '90 days' \
             FROM generate_series(1, {ROWS}) g; \
             INSERT INTO autumn_experiment_assignments (experiment, actor, variant, assigned_at) \
             SELECT 'gone', md5(g::TEXT), 'control', NOW() - INTERVAL '90 days' \
             FROM generate_series(1, {ROWS}) g; \
             ANALYZE;"
        ))
        .expect("seed");
    drop(setup);
    let before = settled_stats(&url, |row| row.inserted == ROWS).await;

    // A pool of its own: closing it ends its sessions, which sends their statistics.
    let manager = AsyncDieselConnectionManager::<AsyncPgConnection>::new(&url);
    let sweep_pool = Pool::builder(manager).max_size(1).build().expect("pool");
    let mut config = config_with_windows();
    config.retention.commit_hooks = Some("30d".to_owned());
    let state = state_with(&sweep_pool, config);
    let reports = run_retention(&state, &RetentionRunOptions::default())
        .await
        .expect("sweep");
    for dataset in [
        "job_history",
        "job_tracking",
        "commit_hooks",
        "experiment_assignments",
    ] {
        let report = reports
            .iter()
            .find(|r| r.dataset == dataset)
            .expect("reported");
        assert_eq!(report.error, None, "{report:?}");
        assert_eq!(report.rows_removed, 3_000, "{report:?}");
    }
    drop(state);
    sweep_pool.close();
    drop(sweep_pool);
    let after = settled_stats(&url, |row| row.deleted == ROWS).await;

    for (before, after) in before.iter().zip(&after) {
        assert_eq!(
            after.pkey_scans, before.pkey_scans,
            "the sweep of {} scanned its primary-key index",
            after.relname
        );
    }

    // The counter works: one lookup by key shows as one primary-key scan.
    let mut probe = PgConnection::establish(&url).expect("db connection");
    probe
        .batch_execute("SET enable_seqscan = off; SELECT 1 FROM autumn_jobs WHERE id = 'x';")
        .expect("probe");
    drop(probe);
    let jobs_scans = |stats: &[ScanRow]| {
        stats
            .iter()
            .find(|row| row.relname == "autumn_jobs")
            .map(|row| row.pkey_scans)
    };
    let expected = jobs_scans(&after).map(|scans| scans + 1);
    let mut probed = sweep_table_stats(&url);
    for _ in 0..100 {
        if jobs_scans(&probed) == expected {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        probed = sweep_table_stats(&url);
    }
    assert_eq!(
        jobs_scans(&probed),
        expected,
        "the key lookup was not counted"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_job_replayed_while_a_batch_waits_on_it_survives() {
    let (pool, url, _container) = start_pg().await;
    for i in 0..5 {
        insert_job(&pool, &format!("old-{i}"), "completed", 90).await;
    }

    // Another session replays `old-0` and updates `old-1`, and holds both row locks. The
    // update moves `old-1` to a new ctid, and `old-1` stays stale.
    let mut holder = PgConnection::establish(&url).expect("db connection");
    holder
        .batch_execute(
            "BEGIN; \
             UPDATE autumn_jobs SET status = 'enqueued', finished_at = NULL WHERE id = 'old-0'; \
             UPDATE autumn_jobs SET attempt = attempt + 1 WHERE id = 'old-1';",
        )
        .expect("hold the rows");

    let state = state_with(&pool, config_with_windows());
    let options = RetentionRunOptions {
        dry_run: false,
        dataset: Some("job_history"),
    };
    let sweep = run_retention(&state, &options);
    let release = async {
        let mut watcher = PgConnection::establish(&url).expect("db connection");
        let mut waited = false;
        for _ in 0..200 {
            let rows: Vec<CountRow> = diesel::RunQueryDsl::load(
                diesel::sql_query(
                    "SELECT COUNT(*) AS count FROM pg_stat_activity \
                     WHERE wait_event_type = 'Lock' AND query LIKE 'DELETE FROM autumn_jobs%'",
                ),
                &mut watcher,
            )
            .expect("activity");
            if rows[0].count > 0 {
                waited = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        holder.batch_execute("COMMIT").expect("commit");
        waited
    };
    let (reports, waited) = tokio::join!(sweep, release);
    let reports = reports.expect("sweep");

    assert!(waited, "the batch never waited on the held rows");
    assert_eq!(reports[0].error, None, "{:?}", reports[0]);
    assert_eq!(
        ids(&pool, "SELECT id AS value FROM autumn_jobs ORDER BY id").await,
        vec!["old-0".to_owned()],
        "the replayed job survives, and the updated job is swept"
    );
    assert_eq!(reports[0].rows_removed, 4);
    assert!(!reports[0].truncated, "{:?}", reports[0]);
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn every_table_drains_past_one_batch_and_keeps_its_fresh_rows() {
    // A batch names its rows by `ctid`. Stale rows and kept rows share heap
    // pages. An update before the sweep gives every row a new `ctid`.
    let (pool, url, _container) = start_pg().await;
    insert_experiment(&pool, "live", "running").await;
    PgConnection::establish(&url)
        .expect("db connection")
        .batch_execute(
            "INSERT INTO autumn_jobs (id, name, status, enqueued_at, finished_at) \
             SELECT 'job-' || g, 'demo', 'completed', NOW() - age, NOW() - age \
             FROM generate_series(1, 1500) AS g, \
                  LATERAL (SELECT CASE WHEN g % 3 = 0 THEN INTERVAL '1 day' \
                                       ELSE INTERVAL '90 days' END AS age) AS a; \
             INSERT INTO autumn_job_tracking (key, record, updated_at, expires_at) \
             SELECT 'key-' || g, '{}'::JSONB, \
                    NOW() - CASE WHEN g % 3 = 0 THEN INTERVAL '1 day' \
                                 ELSE INTERVAL '90 days' END, \
                    NOW() + INTERVAL '365 days' \
             FROM generate_series(1, 1500) AS g; \
             INSERT INTO autumn_repository_commit_hooks \
                 (id, handler_key, hook_name, status, enqueued_at, finished_at) \
             SELECT 'hook-' || g, 'h', 'after_save', 'completed', NOW() - age, NOW() - age \
             FROM generate_series(1, 1500) AS g, \
                  LATERAL (SELECT CASE WHEN g % 3 = 0 THEN INTERVAL '1 day' \
                                       ELSE INTERVAL '90 days' END AS age) AS a; \
             INSERT INTO autumn_experiment_assignments \
                 (experiment, actor, variant, assigned_at) \
             SELECT CASE WHEN g % 3 = 0 THEN 'live' ELSE 'gone' END, 'actor-' || g, \
                    'control', NOW() - INTERVAL '90 days' \
             FROM generate_series(1, 1500) AS g; \
             UPDATE autumn_jobs SET name = 'moved'; \
             UPDATE autumn_job_tracking SET record = '{\"moved\": true}'::JSONB; \
             UPDATE autumn_repository_commit_hooks SET hook_name = 'moved'; \
             UPDATE autumn_experiment_assignments SET variant = 'moved';",
        )
        .expect("seed");

    let mut config = config_with_windows();
    config.retention.commit_hooks = Some("30d".to_owned());
    let state = state_with(&pool, config);
    let reports = run_retention(&state, &RetentionRunOptions::default())
        .await
        .expect("sweep");

    for (dataset, table) in [
        ("job_history", "autumn_jobs"),
        ("job_tracking", "autumn_job_tracking"),
        ("commit_hooks", "autumn_repository_commit_hooks"),
        ("experiment_assignments", "autumn_experiment_assignments"),
    ] {
        let report = reports
            .iter()
            .find(|r| r.dataset == dataset)
            .unwrap_or_else(|| panic!("{dataset} reported"));
        assert_eq!(report.error, None, "{report:?}");
        assert_eq!(report.eligible_rows, Some(1_000), "{report:?}");
        assert_eq!(report.rows_removed, 1_000, "{report:?}");
        assert!(!report.truncated, "{report:?}");
        assert_eq!(
            count(&pool, &format!("SELECT COUNT(*) AS count FROM {table}")).await,
            500,
            "{table} keeps every fresh row"
        );
    }
    assert_eq!(
        count(
            &pool,
            "SELECT COUNT(*) AS count FROM autumn_experiment_assignments \
             WHERE experiment <> 'live'"
        )
        .await,
        0
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_row_rewritten_while_its_batch_waits_is_swept_by_the_next_lap() {
    // A batch finds its rows by tuple address. A concurrent UPDATE gives a row a new address.
    // On Postgres 16 the TID scan skips that row, so batch 2 deletes nothing. It selected
    // fewer rows than the batch size, so the next batch starts a new lap at block 0, and
    // that lap deletes the row.
    let (pool, _url, _container) = start_pg_from(Postgres::default().with_tag("16-alpine")).await;
    {
        // 500 old stale rows fill batch 1. The scrubbed row is the youngest stale row, so it is
        // alone in batch 2. The fresh rows and ANALYZE give the planner production statistics.
        let mut conn = pool.get().await.expect("conn");
        diesel_async::SimpleAsyncConnection::batch_execute(
            &mut *conn,
            "INSERT INTO autumn_jobs (id, name, status, enqueued_at, finished_at) \
             SELECT 'old-' || g, 'demo', 'completed', NOW() - INTERVAL '90 days', \
                    NOW() - INTERVAL '90 days' FROM generate_series(1, 500) AS g; \
             INSERT INTO autumn_jobs (id, name, status, enqueued_at, finished_at) \
             SELECT 'fresh-' || g, 'demo', 'completed', NOW(), NOW() \
             FROM generate_series(1, 5000) AS g; \
             INSERT INTO autumn_jobs (id, name, status, enqueued_at, finished_at) \
             VALUES ('scrubbed', 'demo', 'completed', NOW() - INTERVAL '31 days', \
                     NOW() - INTERVAL '31 days'); \
             ANALYZE autumn_jobs",
        )
        .await
        .expect("seed");
    }

    // A scrub rewrites the stale row and keeps it stale. The scrub transaction holds the row
    // lock until COMMIT.
    let mut scrub = pool.get().await.expect("conn");
    diesel_async::SimpleAsyncConnection::batch_execute(
        &mut *scrub,
        "BEGIN; UPDATE autumn_jobs SET last_error = NULL WHERE id = 'scrubbed'",
    )
    .await
    .expect("scrub");

    let state = state_with(&pool, config_with_windows());
    let options = RetentionRunOptions {
        dry_run: false,
        dataset: Some("job_history"),
    };
    let (first, plan) = tokio::join!(run_retention(&state, &options), async {
        // Wait until the batch DELETE waits on the scrubbed row's lock.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let batch = loop {
            let waiting = ids(
                &pool,
                "SELECT query AS value FROM pg_stat_activity \
                 WHERE wait_event_type = 'Lock' AND query LIKE 'DELETE FROM autumn_jobs%'",
            )
            .await;
            if let Some(batch) = waiting.into_iter().next() {
                break batch;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the batch DELETE never waited on the scrubbed row"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };
        // The plan of the statement the sweep sent, with the same statistics.
        let plan = plan_of(&pool, &batch).await;
        diesel_async::SimpleAsyncConnection::batch_execute(&mut *scrub, "COMMIT")
            .await
            .expect("commit scrub");
        plan
    });
    drop(scrub);
    assert!(
        plan.contains("TID Cond: (ctid = ANY"),
        "the batch DELETE must read its rows with a TID scan:\n{plan}"
    );

    let first = first.expect("sweep");
    assert_eq!(first[0].eligible_rows, Some(501), "{:?}", first[0]);
    assert_eq!(first[0].rows_removed, 501, "{:?}", first[0]);
    assert!(!first[0].truncated, "{:?}", first[0]);
    assert_eq!(
        count(&pool, "SELECT COUNT(*) AS count FROM autumn_jobs").await,
        5_000
    );

    let second = run_retention(&state, &options).await.expect("second sweep");
    assert_eq!(second[0].rows_removed, 0, "{:?}", second[0]);
    assert!(!second[0].truncated, "{:?}", second[0]);
}

#[derive(diesel::QueryableByName)]
struct PlanRow {
    #[diesel(sql_type = diesel::sql_types::Text, column_name = "QUERY PLAN")]
    line: String,
}

/// `EXPLAIN (COSTS OFF)` of a sweep batch, with a 30-day cutoff in place of `$1`. `$2` is a
/// tuple-id array in a heap-order `DELETE`, and the batch size in other batches.
async fn plan_of(pool: &Pool<AsyncPgConnection>, batch: &str) -> String {
    let mut conn = pool.get().await.expect("conn");
    let sql = batch
        .replace("$1", "(NOW() - INTERVAL '30 days')")
        .replace("$2::tid[]", "'{\"(0,1)\"}'::tid[]")
        .replace("$2", "500");
    diesel::sql_query(format!("EXPLAIN (COSTS OFF) {sql}"))
        .load::<PlanRow>(&mut conn)
        .await
        .expect("explain")
        .into_iter()
        .map(|row| row.line)
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_batch_that_fails_mid_pass_reports_the_rows_already_removed() {
    // Each batch autocommits. When batch 2 fails, the 500 rows of batch 1 are gone, and the
    // report must say so with the cutoff, the error and `truncated`.
    let (pool, _url, _container) = start_pg().await;
    {
        // 500 old stale rows fill batch 1. The poison row is the youngest stale row, so it is
        // in batch 2. A trigger makes any DELETE of the poison row fail.
        let mut conn = pool.get().await.expect("conn");
        diesel_async::SimpleAsyncConnection::batch_execute(
            &mut *conn,
            "INSERT INTO autumn_jobs (id, name, status, enqueued_at, finished_at) \
             SELECT 'old-' || g, 'demo', 'completed', NOW() - INTERVAL '90 days', \
                    NOW() - INTERVAL '90 days' FROM generate_series(1, 500) AS g; \
             INSERT INTO autumn_jobs (id, name, status, enqueued_at, finished_at) \
             VALUES ('poison', 'demo', 'completed', NOW() - INTERVAL '31 days', \
                     NOW() - INTERVAL '31 days'); \
             CREATE FUNCTION refuse_poison() RETURNS trigger AS $$ \
             BEGIN \
               IF OLD.id = 'poison' THEN RAISE EXCEPTION 'poison row'; END IF; \
               RETURN OLD; \
             END $$ LANGUAGE plpgsql; \
             CREATE TRIGGER refuse_poison BEFORE DELETE ON autumn_jobs \
             FOR EACH ROW EXECUTE PROCEDURE refuse_poison()",
        )
        .await
        .expect("seed");
    }

    let state = state_with(&pool, config_with_windows());
    let reports = run_retention(
        &state,
        &RetentionRunOptions {
            dry_run: false,
            dataset: Some("job_history"),
        },
    )
    .await
    .expect("the run itself must not fail");

    let report = &reports[0];
    assert_eq!(report.rows_removed, 500, "{report:?}");
    assert_eq!(report.eligible_rows, Some(501), "{report:?}");
    assert!(report.truncated, "{report:?}");
    assert!(report.cutoff.is_some(), "{report:?}");
    let error = report
        .error
        .as_deref()
        .expect("the failed batch is reported");
    assert!(
        error.contains("retention sweep of autumn_jobs failed") && error.contains("poison row"),
        "{error}"
    );
    assert_eq!(
        ids(&pool, "SELECT id AS value FROM autumn_jobs").await,
        vec!["poison".to_owned()]
    );
}

// ── Heap-order batches start at a block (#3889) ─────────────────────────

#[derive(Debug, diesel::QueryableByName)]
struct ReadRow {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    read: i64,
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    deleted: i64,
}

/// The tuples that scans and fetches read from `table`, and the rows deleted
/// from it. A new connection reads a fresh statistics snapshot.
fn table_reads(url: &str, table: &str) -> ReadRow {
    let mut conn = PgConnection::establish(url).expect("db connection");
    let mut rows: Vec<ReadRow> = diesel::RunQueryDsl::load(
        diesel::sql_query(format!(
            "SELECT (seq_tup_read + COALESCE(idx_tup_fetch, 0))::BIGINT AS read, \
                    n_tup_del AS deleted \
             FROM pg_stat_user_tables WHERE relname = '{table}'"
        )),
        &mut conn,
    )
    .expect("statistics");
    rows.pop().expect("a statistics row")
}

/// The statistics of `table` once `deleted` rows show as deleted.
async fn settled_reads(url: &str, table: &str, deleted: i64) -> ReadRow {
    for _ in 0..100 {
        if table_reads(url, table).deleted >= deleted {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let reads = table_reads(url, table);
    assert_eq!(reads.deleted, deleted, "the statistics of {table}");
    reads
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_heap_order_pass_reads_each_row_a_bounded_number_of_times() {
    // A kept row follows each stale row. A batch that starts at block 0 reads again each
    // kept row that earlier batches passed, so the pass reads the square of its rows. A
    // batch that starts where the last batch stopped reads each row about once per lap.
    // Postgres 14 and later read from a block with a Tid Range Scan.
    const ROWS: i64 = 40_000;
    let (pool, url, _container) = start_pg_from(Postgres::default().with_tag("16-alpine")).await;
    insert_experiment(&pool, "live", "running").await;
    PgConnection::establish(&url)
        .expect("db connection")
        .batch_execute(&format!(
            "INSERT INTO autumn_jobs \
                 (id, name, status, enqueued_at, finished_at, unique_key, unique_window) \
             SELECT 'job-' || g, 'demo', 'completed', NOW() - INTERVAL '90 days', \
                    NOW() - INTERVAL '90 days', \
                    CASE WHEN g % 2 = 0 THEN 'unique-' || g END, \
                    CASE WHEN g % 2 = 0 THEN 'ttl' END \
             FROM generate_series(1, {ROWS}) AS g; \
             INSERT INTO autumn_experiment_assignments \
                 (experiment, actor, variant, assigned_at) \
             SELECT CASE WHEN g % 2 = 0 THEN 'live' ELSE 'gone' END, 'actor-' || g, \
                    'control', NOW() - INTERVAL '90 days' \
             FROM generate_series(1, {ROWS}) AS g; \
             ANALYZE;"
        ))
        .expect("seed");
    let tables = ["autumn_jobs", "autumn_experiment_assignments"];
    let mut before = Vec::new();
    for table in tables {
        before.push(settled_reads(&url, table, 0).await);
    }

    // A pool of its own: closing it ends its sessions, which sends their statistics.
    let manager = AsyncDieselConnectionManager::<AsyncPgConnection>::new(&url);
    let sweep_pool = Pool::builder(manager).max_size(1).build().expect("pool");
    let state = state_with(&sweep_pool, config_with_windows());
    let reports = run_retention(&state, &RetentionRunOptions::default())
        .await
        .expect("sweep");
    for dataset in ["job_history", "experiment_assignments"] {
        let report = reports
            .iter()
            .find(|r| r.dataset == dataset)
            .expect("reported");
        assert_eq!(report.error, None, "{report:?}");
        assert_eq!(report.rows_removed, 20_000, "{report:?}");
        assert!(!report.truncated, "{report:?}");
    }
    drop(state);
    sweep_pool.close();
    drop(sweep_pool);

    for (table, before) in tables.into_iter().zip(before) {
        let after = settled_reads(&url, table, 20_000).await;
        let read = after.read - before.read;
        // Two counts read each row once. Each lap reads each row once more. The deletes
        // fetch each stale row once. Without a start block, the pass reads about 10x.
        assert!(
            read <= 5 * ROWS,
            "the pass of {table} read {read} tuples of a {ROWS}-row table"
        );
    }
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_pass_that_stops_at_the_batch_cap_reports_truncated() {
    // Each DELETE statement writes a new stale row, so every batch finds a row and the
    // pass stops at the batch cap with a stale row left.
    let (pool, _url, _container) = start_pg().await;
    {
        let mut conn = pool.get().await.expect("conn");
        diesel_async::SimpleAsyncConnection::batch_execute(
            &mut *conn,
            "CREATE SEQUENCE refill_ids; \
             CREATE FUNCTION refill() RETURNS trigger AS $$ \
             BEGIN \
               INSERT INTO autumn_jobs (id, name, status, enqueued_at, finished_at) \
               VALUES ('refill-' || nextval('refill_ids'), 'demo', 'completed', \
                       NOW() - INTERVAL '90 days', NOW() - INTERVAL '90 days'); \
               RETURN NULL; \
             END $$ LANGUAGE plpgsql; \
             CREATE TRIGGER refill AFTER DELETE ON autumn_jobs \
             FOR EACH STATEMENT EXECUTE PROCEDURE refill()",
        )
        .await
        .expect("seed");
    }
    insert_job(&pool, "old", "completed", 90).await;

    let state = state_with(&pool, config_with_windows());
    let reports = run_retention(
        &state,
        &RetentionRunOptions {
            dry_run: false,
            dataset: Some("job_history"),
        },
    )
    .await
    .expect("sweep");

    let report = &reports[0];
    assert_eq!(report.error, None, "{report:?}");
    assert_eq!(report.eligible_rows, Some(1), "{report:?}");
    assert_eq!(report.rows_removed, 1_000, "one row per batch: {report:?}");
    assert!(report.truncated, "{report:?}");
    assert_eq!(
        count(&pool, "SELECT COUNT(*) AS count FROM autumn_jobs").await,
        1
    );
}
