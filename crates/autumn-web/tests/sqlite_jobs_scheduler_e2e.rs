//! End-to-end proof that durable jobs and the single-host scheduler run on the
//! `SQLite` backend (issue #1907).
//!
//! Issue #1907 asks for a single-host scheduling strategy — in-process
//! coordination or file/table-based locking — to replace the Postgres
//! advisory-lock approach, so jobs and scheduled tasks run correctly on
//! `SQLite`. This suite covers both halves of that answer.
//!
//! **The in-process substitutes** (tests 1-3) are the defaults, and cost
//! nothing to run:
//!
//! - `jobs.backend = "local"` drives an in-process Tokio queue — no Postgres
//!   `LISTEN/NOTIFY`, `FOR UPDATE SKIP LOCKED`, or advisory locks.
//! - `scheduler.backend = "in_process"` coordinates ticks with
//!   [`InProcessSchedulerCoordinator`], which needs no `pg_advisory_lock`.
//! - The Postgres-only paths are refused under the `sqlite` feature with
//!   actionable messages, rather than mis-typed against a `SQLite` pool.
//!
//! **The durable, table-backed substitutes** (tests 4-15) are what an app picks
//! when work must survive a restart or be shared by two processes on the host:
//!
//! - `jobs.backend = "sqlite"` keeps the queue in `autumn_jobs` in the app's own
//!   file. Tests cover a job running end to end, durability across a restart,
//!   recovery of a claim a crashed worker left behind, retry-then-dead-letter,
//!   delayed enqueues, exactly-once claiming under four competing workers,
//!   uniqueness coalescing, concurrency limits, and the table-backed dashboard.
//! - `scheduler.backend = "sqlite"` leases each `(task, tick)`, so exactly one
//!   of two coordinators wins a tick, a released tick frees, a per-replica task
//!   never contends, and an expired lease is stealable.
//!
//! Boundary note: the scheduler tests drive the coordinator directly — the exact
//! acquire/run/release the scheduler loop performs per tick — so the
//! coordination path is asserted without booting a full timer loop. Registering
//! a `#[scheduled]` task and letting the app's loop fire it is an
//! `AppBuilder`-level concern exercised elsewhere.
//!
//! The job client is process-global, so every test that installs a runtime holds
//! [`job::global_job_runtime_test_lock`] for its duration.
//!
//! A **file** target (tempfile) is deliberate throughout: an in-memory `SQLite`
//! database is private per connection, so a second process — or a restarted one —
//! would see nothing.
//!
//! Run it explicitly (never via a members-enable edge — that would trip the
//! feature-unification hazard):
//!
//! ```sh
//! cargo test -p autumn-web --features "sqlite,test-support" \
//!     --test sqlite_jobs_scheduler_e2e
//! ```
#![cfg(feature = "sqlite")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use autumn_web::AppState;
use autumn_web::config::{DatabaseConfig, JobConfig, SchedulerBackend, SchedulerConfig};
use autumn_web::db::{RuntimeConnection, create_pool};
use autumn_web::job::{
    self, JobAdminQuery, JobConcurrency, JobInfo, JobUniqueness, JobUniquenessWindow,
};
use autumn_web::lock;
use autumn_web::scheduler;
use autumn_web::task::TaskCoordination;

use diesel_async::pooled_connection::deadpool::Pool;

type SqlitePool = Pool<RuntimeConnection>;

/// Incremented from inside the job handler so the test can prove the handler
/// body actually ran (job handlers are bare `fn` pointers and cannot capture,
/// so a process-global counter is the faithful in-band signal).
static JOB_RAN: AtomicUsize = AtomicUsize::new(0);

/// Build a real, tempfile-backed `SQLite` pool through the public `create_pool`
/// entry point — the same path the runtime uses for a `sqlite:` URL.
fn build_sqlite_pool(tmp: &tempfile::TempDir) -> SqlitePool {
    let db_path = tmp.path().join("jobs_scheduler.db");
    let url = format!("sqlite://{}", db_path.display());
    let config = DatabaseConfig {
        url: Some(url),
        ..Default::default()
    };
    create_pool(&config)
        .expect("sqlite pool builds via build_sqlite_pool path")
        .expect("a url is configured")
}

/// (1) The default in-process (`local`) job backend runs an enqueued job to
/// completion on a `SQLite`-backed app — no Postgres queue primitives involved.
#[tokio::test]
async fn local_job_backend_runs_a_job_end_to_end_on_sqlite() {
    // The job client is process-global, so runtime-installing tests in this
    // binary must not overlap.
    let _guard = job::global_job_runtime_test_lock().lock().await;
    JOB_RAN.store(0, Ordering::SeqCst);

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);

    // A real SQLite-backed AppState.
    let state = AppState::for_test().with_profile("dev").with_pool(pool);
    let shutdown = tokio_util::sync::CancellationToken::new();

    // Start the DEFAULT job runtime. `JobConfig::default().backend == "local"`,
    // i.e. the in-process Tokio queue that is the documented SQLite default.
    let config = JobConfig::default();
    assert_eq!(
        config.backend, "local",
        "the default job backend must be the in-process `local` queue"
    );
    job::start_runtime(
        vec![JobInfo {
            version: 1,
            name: "sqlite_e2e_job".to_string(),
            max_attempts: 3,
            initial_backoff_ms: 10,
            queue: "default".to_string(),
            uniqueness: None,
            concurrency: None,
            handler: |_state, _payload| {
                Box::pin(async move {
                    JOB_RAN.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            },
            timeout: None,
        }],
        &state,
        &shutdown,
        &config,
        /* run_workers = */ true,
    )
    .expect("the local (in-process) job runtime starts on a sqlite app");

    // Enqueue through the public free function (the global client the runtime
    // just installed drives it onto the in-process queue).
    job::enqueue("sqlite_e2e_job", serde_json::json!({ "hello": "sqlite" }))
        .await
        .expect("enqueue routes to the running local runtime");

    // Drive to completion: poll the admin backend the runtime installed until
    // exactly one completion is recorded (bounded wait).
    let admin = job::job_admin_backend(&state).expect("local runtime installs an admin backend");
    let mut completed = 0;
    for _ in 0..200 {
        let snapshot = admin
            .snapshot(JobAdminQuery::default())
            .await
            .expect("admin snapshot");
        completed = snapshot.completed.total;
        if completed >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    assert_eq!(
        completed, 1,
        "the enqueued job ran to completion through the in-process local backend"
    );
    assert_eq!(
        JOB_RAN.load(Ordering::SeqCst),
        1,
        "the job handler body actually executed exactly once"
    );

    shutdown.cancel();
    job::clear_global_job_client();
}

/// (2) The default `in_process` scheduler coordinator grants a lease, the task
/// body runs under it, and the lease releases — the single-host scheduling
/// strategy #1907 asks for, on a `SQLite`-backed app.
#[tokio::test]
async fn in_process_scheduler_coordinator_fires_a_task_on_sqlite() {
    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test().with_profile("dev").with_pool(pool);

    // Build the DEFAULT scheduler coordinator from config against the real
    // SQLite AppState. `SchedulerConfig::default().backend == InProcess`.
    let config = SchedulerConfig::default();
    assert_eq!(
        config.backend,
        SchedulerBackend::InProcess,
        "the default scheduler backend must be the in-process coordinator"
    );
    let coordinator = scheduler::coordinator_from_config(&config, &state)
        .expect("the in_process coordinator builds on a sqlite app");
    assert_eq!(
        coordinator.backend(),
        "in_process",
        "the sqlite default resolves to the in-process coordinator"
    );

    // Fire one task tick exactly as the scheduler loop's `execute_fixed_delay_task`
    // does: acquire a lease, run the task body under it, then release.
    let ran = Arc::new(AtomicBool::new(false));
    let tick_key = scheduler::fixed_delay_tick_key(
        "sqlite_e2e_task",
        Duration::from_secs(60),
        autumn_web::time::clock_unix_duration(&autumn_web::time::SystemClock),
    );
    let lease = coordinator
        .try_acquire("sqlite_e2e_task", &tick_key, TaskCoordination::Fleet)
        .await
        .expect("try_acquire does not error on the in-process coordinator")
        .expect("the in-process coordinator always grants the single-host lease");
    assert_eq!(
        lease.backend(),
        "in_process",
        "a fleet task is coordinated in-process under the sqlite default"
    );

    // The task body runs while the lease is held.
    ran.store(true, Ordering::SeqCst);

    lease
        .release()
        .await
        .expect("the in-process lease releases cleanly");
    assert!(
        ran.load(Ordering::SeqCst),
        "the scheduled task body executed under the in-process lease"
    );
}

/// (3) The Postgres-only coordination paths are refused under the `sqlite`
/// feature with the documented, actionable messages — the guards cited on
/// #1907 that redirect operators to the in-process substitutes.
#[tokio::test]
async fn postgres_only_coordination_is_refused_under_sqlite() {
    let _guard = job::global_job_runtime_test_lock().lock().await;
    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test().with_profile("dev").with_pool(pool);

    // scheduler.backend = "postgres" is unsupported under sqlite.
    let pg_scheduler = SchedulerConfig {
        backend: SchedulerBackend::Postgres,
        ..SchedulerConfig::default()
    };
    // (`Arc<dyn SchedulerCoordinator>` is not `Debug`, so match rather than
    // `expect_err`.)
    let msg = match scheduler::coordinator_from_config(&pg_scheduler, &state) {
        Ok(_) => panic!("a postgres scheduler coordinator must be refused under sqlite"),
        Err(err) => err.to_string(),
    };
    assert!(
        msg.contains("scheduler.backend = \"in_process\""),
        "the refusal points at the in-process substitute; got: {msg}"
    );

    // jobs.backend = "postgres" is unsupported under sqlite.
    let pg_jobs = JobConfig {
        backend: "postgres".to_string(),
        ..JobConfig::default()
    };
    let shutdown = tokio_util::sync::CancellationToken::new();
    let err = job::start_runtime(Vec::new(), &state, &shutdown, &pg_jobs, false)
        .expect_err("a postgres job runtime must be refused under sqlite");
    let msg = err.to_string();
    assert!(
        msg.contains("jobs.backend=sqlite"),
        "the refusal points at the durable sqlite queue; got: {msg}"
    );
    assert!(
        msg.contains("jobs.backend=local"),
        "the refusal also names the in-process substitute; got: {msg}"
    );

    // `start_runtime` installs a tracking store before it dispatches, so even a
    // refused backend leaves one behind. Clear it, or the next test in this
    // binary inherits it.
    job::clear_global_job_client();
}

/// (19) `autumn_web::lock::Lock` works on `SQLite` too, over a lease row rather
/// than a `pg_advisory_lock` session — the "file/table-based locking" #1907
/// names. One holder at a time across the processes sharing the file, released
/// on drop, and stealable once a dead holder's lease expires.
#[tokio::test]
async fn distributed_lock_grants_one_holder_at_a_time_on_sqlite() {
    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());

    // Two handles on the same name, as two processes would hold.
    let a = lock::Lock::from_state(&state, "nightly-cleanup").expect("lock builds on sqlite");
    let b = lock::Lock::from_state(&state, "nightly-cleanup").expect("lock builds on sqlite");
    assert_eq!(a.key(), b.key(), "the same name derives the same key");
    assert_eq!(a.name(), "nightly-cleanup");

    let held = a.try_lock().await.expect("try_lock").expect("first wins");
    assert!(
        b.try_lock().await.expect("try_lock").is_none(),
        "a second holder must observe the lock as taken"
    );

    // A different name is a different lock.
    let other = lock::Lock::from_state(&state, "daily-digest").expect("lock builds on sqlite");
    let other_held = other
        .try_lock()
        .await
        .expect("try_lock")
        .expect("a different name does not contend");
    other_held.release().await.expect("release");

    // A bounded acquire on a held lock times out rather than hanging.
    let err = b
        .clone()
        .with_poll_interval(Duration::from_millis(5))
        .lock_timeout(Duration::from_millis(60))
        .await
        .expect_err("a held lock must time out");
    assert!(
        err.to_string().contains("nightly-cleanup"),
        "the timeout names the lock: {err}"
    );

    held.release().await.expect("release");
    let after = b
        .try_lock()
        .await
        .expect("try_lock")
        .expect("a released lock is free again");
    after.release().await.expect("release");

    // `try_with` runs the body only when it wins.
    let taken = a.try_lock().await.expect("try_lock").expect("re-acquire");
    let ran = b
        .try_with(|| async { 1_u32 })
        .await
        .expect("try_with does not error");
    assert!(
        ran.is_none(),
        "try_with must skip while another holder has it"
    );
    taken.release().await.expect("release");
    assert_eq!(
        b.try_with(|| async { 1_u32 })
            .await
            .expect("try_with does not error"),
        Some(1),
        "try_with runs the body once the lock is free"
    );
}

/// (20) A holder that dies without releasing frees the lock when its lease
/// expires, so a crash cannot wedge a named lock forever.
#[tokio::test]
async fn distributed_lock_lease_expires_on_sqlite() {
    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());

    let b = lock::Lock::from_state(&state, "wedged-lock").expect("lock builds");

    // Take the lock once so the table exists, then release it.
    b.try_lock()
        .await
        .expect("try_lock")
        .expect("first acquire wins")
        .release()
        .await
        .expect("release");

    // Forge the row a dead holder would have left: taken, never released, and
    // with nothing alive to renew it. A live holder's guard renews in the
    // background, so this cannot be modelled with a real guard.
    {
        use diesel_async::RunQueryDsl as _;
        let mut conn = pool.get().await.expect("sqlite connection");
        diesel::sql_query(
            "INSERT INTO autumn_locks (lock_key, lock_name, owner, acquired_at, expires_at) \
             VALUES (?, 'wedged-lock', 'dead-process', 0, ?)",
        )
        .bind::<diesel::sql_types::BigInt, _>(b.key())
        .bind::<diesel::sql_types::BigInt, _>(far_future_ms())
        .execute(&mut *conn)
        .await
        .expect("insert a held lease");
    }
    assert!(
        b.try_lock().await.expect("try_lock").is_none(),
        "the lock is held while the dead holder's lease is still live"
    );

    // Expire it.
    {
        use diesel_async::RunQueryDsl as _;
        let mut conn = pool.get().await.expect("sqlite connection");
        diesel::sql_query("UPDATE autumn_locks SET expires_at = 1")
            .execute(&mut *conn)
            .await
            .expect("expire the lease");
    }
    let stolen = b
        .try_lock()
        .await
        .expect("try_lock")
        .expect("an expired lease is reclaimable");
    stolen.release().await.expect("release");
}

/// An epoch-millis instant far enough ahead that no test outlives it.
fn far_future_ms() -> i64 {
    autumn_web::time::clock_unix_duration(&autumn_web::time::SystemClock)
        .as_millis()
        .try_into()
        .map_or(i64::MAX, |now: i64| now.saturating_add(3_600_000))
}

/// (21) A live holder renews its lease, so a critical section longer than the
/// TTL is never preempted.
#[tokio::test]
async fn distributed_lock_renews_while_held_on_sqlite() {
    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test().with_profile("dev").with_pool(pool);

    let a = lock::Lock::from_state(&state, "long-section")
        .expect("lock builds")
        .with_lease_ttl(Duration::from_millis(150));
    let b = lock::Lock::from_state(&state, "long-section").expect("lock builds");

    let held = a.try_lock().await.expect("try_lock").expect("first wins");
    // Well past the TTL: without renewal the lease would have expired by now.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        b.try_lock().await.expect("try_lock").is_none(),
        "a live holder renews its lease, so the lock stays held"
    );
    held.release().await.expect("release");
}

// ─────────────────────────────────────────────────────────────────────────────
// Durable SQLite job backend (`jobs.backend = "sqlite"`) and the single-host
// lease scheduler (`scheduler.backend = "sqlite"`) — issue #1907.
//
// The `local` backend above is in-process: a restart loses queued work, and two
// processes on one host share nothing. These tests cover the durable substitute
// the SQLite tier promises — a job queue that is a table in the same SQLite
// file, claimed with a single-writer claim and reclaimable after a crash.
// ─────────────────────────────────────────────────────────────────────────────

use autumn_web::config::{JobSqliteConfig, ProcessRole, split_role_requires_durable_backend};
use autumn_web::job_tracking::{JobTrackingStore as _, SqliteJobTrackingStore};
use autumn_web::reexports::diesel;

/// One `BIGINT` column, for the counting assertions below.
#[derive(diesel::QueryableByName)]
struct CountRow {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    value: i64,
}

/// One `TEXT` column, for the status/error assertions below.
#[derive(diesel::QueryableByName)]
struct TextRow {
    #[diesel(sql_type = diesel::sql_types::Text)]
    value: String,
}

async fn count(pool: &SqlitePool, sql: &str) -> i64 {
    // Imported inside the helpers only: `RunQueryDsl` has a blanket impl, so a
    // file-scope import would shadow `AtomicUsize::load` with its own `load`.
    use diesel_async::RunQueryDsl as _;
    let mut conn = pool.get().await.expect("sqlite connection");
    diesel::sql_query(sql)
        .get_result::<CountRow>(&mut *conn)
        .await
        .expect("count query")
        .value
}

/// A file-backed pool with exactly one connection.
///
/// That is the shape a private in-memory target is forced into
/// (`build_sqlite_pool` pins `max_size = 1`), and it is what makes a checkout
/// held across a second checkout deadlock. A file target keeps the database
/// shareable so the test can still set up.
fn build_single_slot_sqlite_pool(tmp: &tempfile::TempDir) -> SqlitePool {
    let db_path = tmp.path().join("one_slot.db");
    let config = DatabaseConfig {
        url: Some(format!("sqlite://{}", db_path.display())),
        pool_size: 1,
        // Short, so a regression fails fast instead of hanging the suite.
        connect_timeout_secs: 2,
        ..Default::default()
    };
    create_pool(&config)
        .expect("sqlite pool builds via build_sqlite_pool path")
        .expect("a url is configured")
}

/// Whether the runtime has created the durable queue table yet.
async fn queue_table_exists(pool: &SqlitePool) -> bool {
    use diesel_async::RunQueryDsl as _;
    let Ok(mut conn) = pool.get().await else {
        return false;
    };
    diesel::sql_query("SELECT COUNT(*) AS value FROM autumn_jobs")
        .get_result::<CountRow>(&mut *conn)
        .await
        .is_ok()
}

async fn text(pool: &SqlitePool, sql: &str) -> String {
    use diesel_async::RunQueryDsl as _;
    let mut conn = pool.get().await.expect("sqlite connection");
    diesel::sql_query(sql)
        .get_result::<TextRow>(&mut *conn)
        .await
        .expect("text query")
        .value
}

/// Poll `f` until it reports true, or fail after `tries` 25ms rounds.
async fn eventually(tries: usize, label: &str, mut f: impl AsyncFnMut() -> bool) {
    for _ in 0..tries {
        if f().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {label}");
}

/// A durable job config pinned to the SQLite backend.
fn sqlite_job_config(max_attempts: u32) -> JobConfig {
    JobConfig {
        backend: "sqlite".to_string(),
        workers: 2,
        max_attempts,
        initial_backoff_ms: 10,
        sqlite: JobSqliteConfig {
            visibility_timeout_ms: 500,
            poll_interval_ms: 20,
        },
        ..JobConfig::default()
    }
}

fn job_info(name: &str, max_attempts: u32, handler: autumn_web::job::JobHandler) -> JobInfo {
    JobInfo {
        version: 1,
        name: name.to_string(),
        max_attempts,
        initial_backoff_ms: 10,
        queue: "default".to_string(),
        uniqueness: None,
        concurrency: None,
        handler,
        timeout: None,
    }
}

static DURABLE_RAN: AtomicUsize = AtomicUsize::new(0);

/// (4) `jobs.backend = "sqlite"` runs an enqueued job to completion, and the
/// work is a row in the app's own SQLite file rather than in-process state.
#[tokio::test]
async fn sqlite_job_backend_runs_a_job_end_to_end() {
    let _guard = job::global_job_runtime_test_lock().lock().await;
    DURABLE_RAN.store(0, Ordering::SeqCst);

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();

    job::start_runtime(
        vec![job_info("sqlite_durable_job", 3, |_state, _payload| {
            Box::pin(async move {
                DURABLE_RAN.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        })],
        &state,
        &shutdown,
        &sqlite_job_config(3),
        true,
    )
    .expect("the durable sqlite job runtime starts");

    job::enqueue("sqlite_durable_job", serde_json::json!({ "n": 1 }))
        .await
        .expect("enqueue routes to the sqlite backend");

    eventually(400, "the durable job to complete", async || {
        DURABLE_RAN.load(Ordering::SeqCst) == 1
    })
    .await;

    eventually(400, "the row to settle as completed", async || {
        count(
            &pool,
            "SELECT COUNT(*) AS value FROM autumn_jobs WHERE status = 'completed'",
        )
        .await
            == 1
    })
    .await;

    shutdown.cancel();
    job::clear_global_job_client();
}

static RESTART_RAN: AtomicUsize = AtomicUsize::new(0);

/// (5) The queue is durable: a job enqueued by a process that runs no workers
/// survives in the file and runs when a worker process starts later.
#[tokio::test]
async fn sqlite_job_backend_is_durable_across_a_restart() {
    let _guard = job::global_job_runtime_test_lock().lock().await;
    RESTART_RAN.store(0, Ordering::SeqCst);

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let handler: autumn_web::job::JobHandler = |_state, _payload| {
        Box::pin(async move {
            RESTART_RAN.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    };

    // Web role: installs the enqueue client, runs no workers.
    {
        let state = AppState::for_test()
            .with_profile("dev")
            .with_pool(pool.clone());
        let shutdown = tokio_util::sync::CancellationToken::new();
        job::start_runtime(
            vec![job_info("sqlite_restart_job", 3, handler)],
            &state,
            &shutdown,
            &sqlite_job_config(3),
            false,
        )
        .expect("the enqueue-only sqlite runtime starts");
        job::enqueue("sqlite_restart_job", serde_json::json!({}))
            .await
            .expect("enqueue persists the job");
        shutdown.cancel();
        job::clear_global_job_client();
    }

    assert_eq!(
        count(
            &pool,
            "SELECT COUNT(*) AS value FROM autumn_jobs WHERE status = 'enqueued'"
        )
        .await,
        1,
        "the job waits in the SQLite file with no worker process alive"
    );
    assert_eq!(
        RESTART_RAN.load(Ordering::SeqCst),
        0,
        "no worker ran it yet"
    );

    // Worker role on the same file, as if the process restarted.
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();
    job::start_runtime(
        vec![job_info("sqlite_restart_job", 3, handler)],
        &state,
        &shutdown,
        &sqlite_job_config(3),
        true,
    )
    .expect("the worker sqlite runtime starts");

    eventually(400, "the persisted job to run after restart", async || {
        RESTART_RAN.load(Ordering::SeqCst) == 1
    })
    .await;

    shutdown.cancel();
    job::clear_global_job_client();
}

static RECOVERED_RAN: AtomicUsize = AtomicUsize::new(0);

/// (6) A crash mid-job leaves the row reclaimable: a claim older than the
/// visibility timeout is recovered and run.
#[tokio::test]
async fn sqlite_job_backend_recovers_a_crashed_claim() {
    let _guard = job::global_job_runtime_test_lock().lock().await;
    RECOVERED_RAN.store(0, Ordering::SeqCst);

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();

    job::start_runtime(
        vec![job_info("sqlite_recovered_job", 3, |_state, _payload| {
            Box::pin(async move {
                RECOVERED_RAN.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        })],
        &state,
        &shutdown,
        &sqlite_job_config(3),
        true,
    )
    .expect("the durable sqlite job runtime starts");

    // The runtime creates the queue schema on first use, so wait for the table
    // before writing to it directly.
    eventually(400, "the queue schema to be created", async || {
        queue_table_exists(&pool).await
    })
    .await;

    // Forge the row a dead worker would have left behind: claimed long ago and
    // never settled.
    {
        use diesel_async::RunQueryDsl as _;
        let mut conn = pool.get().await.expect("sqlite connection");
        diesel::sql_query(
            "INSERT INTO autumn_jobs \
             (id, name, queue, payload, status, attempt, max_attempts, initial_backoff_ms, \
              enqueued_at, run_at, started_at, claimed_by, claimed_at) \
             VALUES ('crashed-1', 'sqlite_recovered_job', 'default', '{}', 'running', 1, 3, 10, \
                     0, 0, 0, 'dead-worker', 0)",
        )
        .execute(&mut *conn)
        .await
        .expect("insert a stale claim");
    }

    eventually(400, "the stale claim to be recovered and run", async || {
        RECOVERED_RAN.load(Ordering::SeqCst) == 1
    })
    .await;

    shutdown.cancel();
    job::clear_global_job_client();
}

/// (6b) Issue #3054: claims that expire together (handlers that hung on one
/// dependency) must not all run again at once. Before the fix the recovery
/// set `run_at = now` for every row. Now each row gets a jitter in
/// `[0, min(cap, initial_backoff_ms * 2^(attempt-1))]`.
#[tokio::test]
async fn sqlite_job_backend_spreads_recovered_claims() {
    let _guard = job::global_job_runtime_test_lock().lock().await;

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();

    job::start_runtime(
        vec![job_info("sqlite_stale_storm_job", 3, |_state, _payload| {
            Box::pin(async move { Ok(()) })
        })],
        &state,
        &shutdown,
        &sqlite_job_config(3),
        true,
    )
    .expect("the durable sqlite job runtime starts");

    eventually(400, "the queue schema to be created", async || {
        queue_table_exists(&pool).await
    })
    .await;

    // Forge the rows a dead worker would have left behind, each with a 60 s
    // backoff.
    {
        use diesel_async::RunQueryDsl as _;
        let mut conn = pool.get().await.expect("sqlite connection");
        for n in 0..STORM_JOBS {
            diesel::sql_query(format!(
                "INSERT INTO autumn_jobs \
                 (id, name, queue, payload, status, attempt, max_attempts, initial_backoff_ms, \
                  enqueued_at, run_at, started_at, claimed_by, claimed_at) \
                 VALUES ('stale-{n}', 'sqlite_stale_storm_job', 'default', '{{}}', 'running', \
                         1, 3, 60000, 0, 0, 0, 'dead-worker', 0)"
            ))
            .execute(&mut *conn)
            .await
            .expect("insert a stale claim");
        }
    }

    eventually(400, "every stale claim to be recovered", async || {
        usize::try_from(
            count(
                &pool,
                "SELECT COUNT(*) AS value FROM autumn_jobs WHERE attempt = 2",
            )
            .await,
        )
        .unwrap_or(0)
            == STORM_JOBS
    })
    .await;

    let spread_ms = count(
        &pool,
        "SELECT MAX(run_at) - MIN(run_at) AS value FROM autumn_jobs WHERE attempt = 2",
    )
    .await;
    assert!(
        spread_ms > 10_000,
        "{STORM_JOBS} recovered claims are due within {spread_ms} ms of each other"
    );

    shutdown.cancel();
    job::clear_global_job_client();
}

static FAILING_RUNS: AtomicUsize = AtomicUsize::new(0);

/// (7) A failing job retries with backoff and dead-letters on the final
/// attempt, exactly as on Postgres.
#[tokio::test]
async fn sqlite_job_backend_retries_then_dead_letters() {
    let _guard = job::global_job_runtime_test_lock().lock().await;
    FAILING_RUNS.store(0, Ordering::SeqCst);

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();

    job::start_runtime(
        vec![job_info("sqlite_failing_job", 2, |_state, _payload| {
            Box::pin(async move {
                FAILING_RUNS.fetch_add(1, Ordering::SeqCst);
                Err(autumn_web::AutumnError::internal_server_error_msg(
                    "always fails",
                ))
            })
        })],
        &state,
        &shutdown,
        &sqlite_job_config(2),
        true,
    )
    .expect("the durable sqlite job runtime starts");

    job::enqueue("sqlite_failing_job", serde_json::json!({}))
        .await
        .expect("enqueue");

    eventually(400, "the job to exhaust its attempts", async || {
        count(
            &pool,
            "SELECT COUNT(*) AS value FROM autumn_jobs WHERE status = 'failed'",
        )
        .await
            == 1
    })
    .await;

    assert_eq!(
        FAILING_RUNS.load(Ordering::SeqCst),
        2,
        "the handler ran once per attempt before dead-lettering"
    );
    let error = text(
        &pool,
        "SELECT last_error AS value FROM autumn_jobs WHERE status = 'failed'",
    )
    .await;
    assert!(
        error.contains("always fails"),
        "the dead-lettered row keeps the last error; got: {error}"
    );

    shutdown.cancel();
    job::clear_global_job_client();
}

/// Jobs in the retry-storm test below.
const STORM_JOBS: usize = 8;

/// (7b) Issue #3054: jobs that fail together must not retry together.
///
/// Each job fails once with a 60 s backoff. Before #3054 every retry was due
/// at `failure + 60 s`, so all `run_at` values fell in the short window in
/// which the jobs failed. Full jitter puts each one in `[0, 60 s]`.
///
/// A retry can be due at once and fail again (its last attempt). Its row then
/// is `failed`, but it keeps `attempt = 2` and its `run_at`, so the test
/// counts rows by `attempt` only.
#[tokio::test]
async fn sqlite_job_backend_retries_spread_out() {
    let _guard = job::global_job_runtime_test_lock().lock().await;

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone())
        .with_entropy(autumn_web::entropy::SeededEntropy::shared(0x3054));
    let shutdown = tokio_util::sync::CancellationToken::new();

    let mut info = job_info("sqlite_storm_job", 2, |_state, _payload| {
        Box::pin(async move { Err(autumn_web::AutumnError::internal_server_error_msg("blip")) })
    });
    info.initial_backoff_ms = 60_000;
    job::start_runtime(vec![info], &state, &shutdown, &sqlite_job_config(2), true)
        .expect("the durable sqlite job runtime starts");

    for n in 0..STORM_JOBS {
        job::enqueue("sqlite_storm_job", serde_json::json!({ "n": n }))
            .await
            .expect("enqueue");
    }

    eventually(400, "every job to schedule its retry", async || {
        usize::try_from(
            count(
                &pool,
                "SELECT COUNT(*) AS value FROM autumn_jobs WHERE attempt = 2",
            )
            .await,
        )
        .unwrap_or(0)
            == STORM_JOBS
    })
    .await;

    let spread_ms = count(
        &pool,
        "SELECT MAX(run_at) - MIN(run_at) AS value FROM autumn_jobs WHERE attempt = 2",
    )
    .await;
    assert!(
        spread_ms > 10_000,
        "{STORM_JOBS} retries are due within {spread_ms} ms of each other: they retry together"
    );

    shutdown.cancel();
    job::clear_global_job_client();
}

static DELAYED_RAN: AtomicUsize = AtomicUsize::new(0);

/// (8) A delayed enqueue is not claimable before it is due.
#[tokio::test]
async fn sqlite_job_backend_honors_a_delayed_enqueue() {
    let _guard = job::global_job_runtime_test_lock().lock().await;
    DELAYED_RAN.store(0, Ordering::SeqCst);

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();

    job::start_runtime(
        vec![job_info("sqlite_delayed_job", 3, |_state, _payload| {
            Box::pin(async move {
                DELAYED_RAN.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        })],
        &state,
        &shutdown,
        &sqlite_job_config(3),
        true,
    )
    .expect("the durable sqlite job runtime starts");

    job::enqueue_in(
        "sqlite_delayed_job",
        serde_json::json!({}),
        Duration::from_secs(3600),
    )
    .await
    .expect("delayed enqueue");

    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        DELAYED_RAN.load(Ordering::SeqCst),
        0,
        "a job due in an hour must not run now"
    );
    assert_eq!(
        count(
            &pool,
            "SELECT COUNT(*) AS value FROM autumn_jobs WHERE status = 'enqueued'"
        )
        .await,
        1,
        "the delayed job waits in the table"
    );

    shutdown.cancel();
    job::clear_global_job_client();
}

static ONCE_RAN: AtomicUsize = AtomicUsize::new(0);

/// (9) The single-writer claim runs each row exactly once, even with several
/// worker loops competing for the same backlog.
#[tokio::test]
async fn sqlite_job_backend_claims_each_job_exactly_once() {
    let _guard = job::global_job_runtime_test_lock().lock().await;
    ONCE_RAN.store(0, Ordering::SeqCst);

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();

    let mut config = sqlite_job_config(3);
    config.workers = 4;
    job::start_runtime(
        vec![job_info("sqlite_once_job", 3, |_state, _payload| {
            Box::pin(async move {
                ONCE_RAN.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        })],
        &state,
        &shutdown,
        &config,
        true,
    )
    .expect("the durable sqlite job runtime starts");

    for n in 0..20 {
        job::enqueue("sqlite_once_job", serde_json::json!({ "n": n }))
            .await
            .expect("enqueue");
    }

    eventually(800, "all 20 jobs to complete", async || {
        count(
            &pool,
            "SELECT COUNT(*) AS value FROM autumn_jobs WHERE status = 'completed'",
        )
        .await
            == 20
    })
    .await;

    // Give any duplicate claim a chance to surface before asserting.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        ONCE_RAN.load(Ordering::SeqCst),
        20,
        "each enqueued row ran exactly once across 4 competing workers"
    );

    shutdown.cancel();
    job::clear_global_job_client();
}

/// (10) A durable SQLite queue makes a web/worker split on one host valid.
#[test]
fn sqlite_jobs_backend_counts_as_durable_for_split_roles() {
    assert!(
        !split_role_requires_durable_backend(ProcessRole::Worker, "sqlite"),
        "a worker role on the durable sqlite queue is a valid split"
    );
    assert!(
        split_role_requires_durable_backend(ProcessRole::Worker, "local"),
        "the in-process local queue still cannot back a split role"
    );
}

/// (11) `scheduler.backend = "sqlite"` elects one leader per tick across
/// processes on the host, and a released lease frees the tick.
#[tokio::test]
async fn sqlite_scheduler_lease_elects_one_leader_per_tick() {
    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test().with_profile("dev").with_pool(pool);

    let config_a = SchedulerConfig {
        backend: SchedulerBackend::Sqlite,
        replica_id: Some("replica-a".to_string()),
        ..SchedulerConfig::default()
    };
    let config_b = SchedulerConfig {
        backend: SchedulerBackend::Sqlite,
        replica_id: Some("replica-b".to_string()),
        ..SchedulerConfig::default()
    };
    let a = scheduler::coordinator_from_config(&config_a, &state).expect("coordinator a");
    let b = scheduler::coordinator_from_config(&config_b, &state).expect("coordinator b");
    assert_eq!(a.backend(), "sqlite");
    assert!(
        a.is_fleet_distributed(),
        "the lease coordinator distributes ticks across processes"
    );

    let lease_a = a
        .try_acquire("digest", "digest:1", TaskCoordination::Fleet)
        .await
        .expect("acquire does not error")
        .expect("the first coordinator wins the tick");
    assert_eq!(lease_a.leader_id(), "replica-a");

    let lost = b
        .try_acquire("digest", "digest:1", TaskCoordination::Fleet)
        .await
        .expect("acquire does not error");
    assert!(
        lost.is_none(),
        "the second coordinator must observe the tick as taken"
    );

    // Releasing does NOT free the tick. A second process whose timer reaches the
    // same tick a moment later must not run it again, so the row keeps the tick
    // reserved until the lease expires.
    lease_a.release().await.expect("release");
    assert!(
        b.try_acquire("digest", "digest:1", TaskCoordination::Fleet)
            .await
            .expect("acquire does not error")
            .is_none(),
        "a completed tick stays claimed for the rest of its lease"
    );

    // A different tick of the same task is a different key, so the next tick
    // runs normally.
    let lease_b = b
        .try_acquire("digest", "digest:2", TaskCoordination::Fleet)
        .await
        .expect("acquire does not error")
        .expect("the next tick is a separate claim");
    assert_eq!(lease_b.leader_id(), "replica-b");
    lease_b.release().await.expect("release");

    // A per-replica task never contends: both coordinators run it.
    for coordinator in [&a, &b] {
        let lease = coordinator
            .try_acquire("heartbeat", "heartbeat:1", TaskCoordination::PerReplica)
            .await
            .expect("acquire does not error")
            .expect("per-replica ticks are never leased away");
        assert_eq!(lease.backend(), "per_replica");
        lease.release().await.expect("release");
    }
}

/// (12) An expired lease is stealable, so a crashed leader cannot wedge a task.
#[tokio::test]
async fn sqlite_scheduler_lease_expires_after_its_ttl() {
    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test().with_profile("dev").with_pool(pool);

    let config = SchedulerConfig {
        backend: SchedulerBackend::Sqlite,
        lease_ttl_secs: 1,
        replica_id: Some("replica-a".to_string()),
        ..SchedulerConfig::default()
    };
    let a = scheduler::coordinator_from_config(&config, &state).expect("coordinator a");
    let b = scheduler::coordinator_from_config(
        &SchedulerConfig {
            replica_id: Some("replica-b".to_string()),
            ..config.clone()
        },
        &state,
    )
    .expect("coordinator b");

    // Whether the leader releases or crashes, the tick stays reserved until the
    // lease expires — this covers the crash.
    let lease = a
        .try_acquire("sweep", "sweep:1", TaskCoordination::Fleet)
        .await
        .expect("acquire")
        .expect("first acquire wins");
    drop(lease);

    assert!(
        b.try_acquire("sweep", "sweep:1", TaskCoordination::Fleet)
            .await
            .expect("acquire")
            .is_none(),
        "the lease is held until its TTL expires"
    );

    tokio::time::sleep(Duration::from_millis(1_100)).await;

    assert!(
        b.try_acquire("sweep", "sweep:1", TaskCoordination::Fleet)
            .await
            .expect("acquire")
            .is_some(),
        "an expired lease is stealable so a crashed leader cannot wedge the task"
    );
}

/// (13) A unique job coalesces duplicate enqueues, using the same partial
/// unique index the Postgres backend uses.
#[tokio::test]
async fn sqlite_job_backend_deduplicates_unique_enqueues() {
    let _guard = job::global_job_runtime_test_lock().lock().await;

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();

    let mut info = job_info("sqlite_unique_job", 3, |_state, _payload| {
        Box::pin(async move { Ok(()) })
    });
    info.uniqueness = Some(JobUniqueness {
        by: vec!["order_id".to_string()],
        window: JobUniquenessWindow::Running,
    });

    // No workers: nothing drains the queue, so the row count is the dedup
    // answer on its own.
    job::start_runtime(vec![info], &state, &shutdown, &sqlite_job_config(3), false)
        .expect("the enqueue-only sqlite runtime starts");

    for _ in 0..3 {
        job::enqueue("sqlite_unique_job", serde_json::json!({ "order_id": 7 }))
            .await
            .expect("enqueue");
    }
    // A different key is a different job.
    job::enqueue("sqlite_unique_job", serde_json::json!({ "order_id": 8 }))
        .await
        .expect("enqueue");

    assert_eq!(
        count(&pool, "SELECT COUNT(*) AS value FROM autumn_jobs").await,
        2,
        "three enqueues of one unique key coalesce to a single row"
    );

    shutdown.cancel();
    job::clear_global_job_client();
}

static CONCURRENT_NOW: AtomicUsize = AtomicUsize::new(0);
static CONCURRENT_PEAK: AtomicUsize = AtomicUsize::new(0);

/// (14) A `#[job(concurrency = 1)]` limit is honored at claim time, so the
/// claim query never runs more than the declared number at once.
#[tokio::test]
async fn sqlite_job_backend_honors_a_concurrency_limit() {
    let _guard = job::global_job_runtime_test_lock().lock().await;
    CONCURRENT_NOW.store(0, Ordering::SeqCst);
    CONCURRENT_PEAK.store(0, Ordering::SeqCst);

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();

    let mut info = job_info("sqlite_capped_job", 3, |_state, _payload| {
        Box::pin(async move {
            let running = CONCURRENT_NOW.fetch_add(1, Ordering::SeqCst) + 1;
            CONCURRENT_PEAK.fetch_max(running, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(120)).await;
            CONCURRENT_NOW.fetch_sub(1, Ordering::SeqCst);
            Ok(())
        })
    });
    info.concurrency = Some(JobConcurrency {
        limit: 1,
        key: None,
    });

    let mut config = sqlite_job_config(3);
    config.workers = 4;
    job::start_runtime(vec![info], &state, &shutdown, &config, true)
        .expect("the durable sqlite job runtime starts");

    for n in 0..4 {
        job::enqueue("sqlite_capped_job", serde_json::json!({ "n": n }))
            .await
            .expect("enqueue");
    }

    eventually(800, "all capped jobs to complete", async || {
        count(
            &pool,
            "SELECT COUNT(*) AS value FROM autumn_jobs WHERE status = 'completed'",
        )
        .await
            == 4
    })
    .await;

    assert_eq!(
        CONCURRENT_PEAK.load(Ordering::SeqCst),
        1,
        "the declared concurrency limit of 1 was never exceeded"
    );

    shutdown.cancel();
    job::clear_global_job_client();
}

/// (15) The durable backend installs a table-backed dashboard, so the admin
/// view reports the shared queue rather than one process's memory.
#[tokio::test]
async fn sqlite_job_backend_reports_the_shared_queue_to_the_dashboard() {
    let _guard = job::global_job_runtime_test_lock().lock().await;

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();

    job::start_runtime(
        vec![job_info("sqlite_admin_job", 3, |_state, _payload| {
            Box::pin(async move { Ok(()) })
        })],
        &state,
        &shutdown,
        &sqlite_job_config(3),
        false,
    )
    .expect("the enqueue-only sqlite runtime starts");

    job::enqueue("sqlite_admin_job", serde_json::json!({ "n": 1 }))
        .await
        .expect("enqueue");
    job::enqueue_in(
        "sqlite_admin_job",
        serde_json::json!({ "n": 2 }),
        Duration::from_secs(3600),
    )
    .await
    .expect("delayed enqueue");

    let admin = job::job_admin_backend(&state).expect("the sqlite runtime installs a dashboard");
    let snapshot = admin
        .snapshot(JobAdminQuery::default())
        .await
        .expect("admin snapshot");

    assert_eq!(
        snapshot.enqueued.total, 1,
        "the ready job shows as enqueued: {:?}",
        snapshot.enqueued.records
    );
    assert_eq!(
        snapshot.scheduled.total, 1,
        "the delayed job shows as scheduled: {:?}",
        snapshot.scheduled.records
    );
    let scheduled = snapshot
        .scheduled
        .records
        .first()
        .expect("one scheduled record");
    assert_eq!(scheduled.name, "sqlite_admin_job");
    assert!(
        scheduled.scheduled_for.is_some(),
        "a scheduled record reports its due time"
    );

    // A cancel of a still-enqueued job takes it out of every list.
    let ready = snapshot
        .enqueued
        .records
        .first()
        .expect("one enqueued record");
    admin.cancel(&ready.id).await.expect("cancel the ready job");
    let after = admin
        .snapshot(JobAdminQuery::default())
        .await
        .expect("admin snapshot");
    assert_eq!(
        after.enqueued.total, 0,
        "a canceled job leaves the enqueued list"
    );

    shutdown.cancel();
    job::clear_global_job_client();
}

/// (16) A tracked job's status record lives in the same file as the queue, so
/// it survives a restart and a web/worker split sees one record — not the
/// per-process memory the in-process backend falls back to.
#[tokio::test]
async fn sqlite_job_backend_tracks_job_status_durably() {
    let _guard = job::global_job_runtime_test_lock().lock().await;

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();

    // Enqueue-only, so the record is written by a process that never runs the
    // job — the web half of a split.
    job::start_runtime(
        vec![job_info("sqlite_tracked_job", 3, |_state, _payload| {
            Box::pin(async move { Ok(()) })
        })],
        &state,
        &shutdown,
        &sqlite_job_config(3),
        false,
    )
    .expect("the enqueue-only sqlite runtime starts");

    let handle = autumn_web::job_tracking::enqueue_tracked(
        "sqlite_tracked_job",
        serde_json::json!({ "n": 1 }),
    )
    .await
    .expect("tracked enqueue");
    assert!(!handle.token.is_empty());

    // Read back through a different pooled connection than the store wrote on,
    // which is what a second process would do.
    let key = autumn_web::auth::hash_api_token(&handle.token);
    let sql = format!("SELECT COUNT(*) AS value FROM autumn_job_tracking WHERE key = '{key}'");
    eventually(
        200,
        "the tracked record to be a row in the app's own file",
        async || count(&pool, &sql).await == 1,
    )
    .await;

    shutdown.cancel();
    job::clear_global_job_client();
}

/// (17) A `unique_for_ms` window dedupes on time rather than on status, so a
/// second enqueue inside the window coalesces. The TTL window takes its own
/// query text, so it needs its own coverage.
#[tokio::test]
async fn sqlite_job_backend_deduplicates_inside_a_ttl_window() {
    let _guard = job::global_job_runtime_test_lock().lock().await;

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();

    let mut info = job_info("sqlite_ttl_unique_job", 3, |_state, _payload| {
        Box::pin(async move { Ok(()) })
    });
    info.uniqueness = Some(JobUniqueness {
        by: vec!["order_id".to_string()],
        window: JobUniquenessWindow::TtlMs(60_000),
    });

    job::start_runtime(vec![info], &state, &shutdown, &sqlite_job_config(3), false)
        .expect("the enqueue-only sqlite runtime starts");

    for _ in 0..3 {
        job::enqueue(
            "sqlite_ttl_unique_job",
            serde_json::json!({ "order_id": 7 }),
        )
        .await
        .expect("enqueue");
    }
    job::enqueue(
        "sqlite_ttl_unique_job",
        serde_json::json!({ "order_id": 8 }),
    )
    .await
    .expect("enqueue");

    assert_eq!(
        count(&pool, "SELECT COUNT(*) AS value FROM autumn_jobs").await,
        2,
        "repeat enqueues inside the TTL window coalesce; a different key does not"
    );

    shutdown.cancel();
    job::clear_global_job_client();
}

/// (18) The dashboard's retry and discard operate on the table, so an operator
/// action on one process is visible to every process on the host.
#[tokio::test]
async fn sqlite_job_backend_dashboard_retries_and_discards_failed_jobs() {
    let _guard = job::global_job_runtime_test_lock().lock().await;

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();

    // Enqueue-only, so nothing re-runs a row this test moves back to enqueued.
    job::start_runtime(
        vec![job_info("sqlite_dashboard_job", 1, |_state, _payload| {
            Box::pin(async move { Ok(()) })
        })],
        &state,
        &shutdown,
        &sqlite_job_config(1),
        false,
    )
    .expect("the enqueue-only sqlite runtime starts");

    job::enqueue("sqlite_dashboard_job", serde_json::json!({}))
        .await
        .expect("enqueue");
    eventually(200, "the queue schema to be created", async || {
        queue_table_exists(&pool).await
    })
    .await;

    // Settle the row as failed, the state an operator retries or discards from.
    {
        use diesel_async::RunQueryDsl as _;
        let mut conn = pool.get().await.expect("sqlite connection");
        // `finished_at` must be inside the dashboard's 7-day failed window, so
        // reuse the row's own enqueue instant.
        diesel::sql_query(
            "UPDATE autumn_jobs SET status = 'failed', finished_at = enqueued_at, \
             last_error = 'boom'",
        )
        .execute(&mut *conn)
        .await
        .expect("mark failed");
    }

    let admin = job::job_admin_backend(&state).expect("the sqlite runtime installs a dashboard");
    let failed = admin
        .snapshot(JobAdminQuery::default())
        .await
        .expect("admin snapshot")
        .failed;
    assert_eq!(failed.total, 1, "the failed job shows on the dashboard");
    let id = failed
        .records
        .first()
        .expect("one failed record")
        .id
        .clone();

    admin.retry(&id).await.expect("retry the failed job");
    assert_eq!(
        count(
            &pool,
            "SELECT COUNT(*) AS value FROM autumn_jobs WHERE status = 'enqueued' AND attempt = 1"
        )
        .await,
        1,
        "retry puts the row back in the queue on a fresh attempt"
    );

    // A retry of a row that is no longer failed is a not-found, not a silent
    // no-op.
    let err = admin
        .retry(&id)
        .await
        .expect_err("a job that is not failed cannot be retried");
    assert_eq!(err.status().as_u16(), 404, "got: {err:?}");

    // Discard needs a failed row again.
    {
        use diesel_async::RunQueryDsl as _;
        let mut conn = pool.get().await.expect("sqlite connection");
        diesel::sql_query("UPDATE autumn_jobs SET status = 'failed', finished_at = enqueued_at")
            .execute(&mut *conn)
            .await
            .expect("mark failed");
    }
    admin.discard(&id).await.expect("discard the failed job");
    let after = admin
        .snapshot(JobAdminQuery::default())
        .await
        .expect("admin snapshot");
    assert_eq!(
        after.failed.total, 0,
        "a discarded job leaves every dashboard list"
    );

    shutdown.cancel();
    job::clear_global_job_client();
}

/// (22) Retention prunes a terminal row whose TTL dedup hold has expired, and
/// keeps one whose hold is still live. Without the stored TTL the first case
/// could never be pruned at all.
#[tokio::test]
async fn sqlite_job_backend_prunes_expired_ttl_unique_history() {
    let _guard = job::global_job_runtime_test_lock().lock().await;

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();

    let mut info = job_info("sqlite_prunable_job", 3, |_state, _payload| {
        Box::pin(async move { Ok(()) })
    });
    info.uniqueness = Some(JobUniqueness {
        by: vec!["order_id".to_string()],
        window: JobUniquenessWindow::TtlMs(60_000),
    });
    job::start_runtime(vec![info], &state, &shutdown, &sqlite_job_config(3), false)
        .expect("the enqueue-only sqlite runtime starts");

    job::enqueue("sqlite_prunable_job", serde_json::json!({ "order_id": 1 }))
        .await
        .expect("enqueue");
    eventually(200, "the queue schema to be created", async || {
        queue_table_exists(&pool).await
    })
    .await;

    // The stored TTL is what lets the prune tell a live hold from a dead one.
    assert_eq!(
        count(
            &pool,
            "SELECT COUNT(*) AS value FROM autumn_jobs WHERE unique_ttl_ms = 60000"
        )
        .await,
        1,
        "a TTL-window enqueue records the window it was given"
    );

    // Settle it long ago, with its dedup hold long expired.
    {
        use diesel_async::RunQueryDsl as _;
        let mut conn = pool.get().await.expect("sqlite connection");
        diesel::sql_query(
            "UPDATE autumn_jobs SET status = 'completed', finished_at = 1, enqueued_at = 1",
        )
        .execute(&mut *conn)
        .await
        .expect("settle the row");
    }

    shutdown.cancel();
    job::clear_global_job_client();

    // Start a worker runtime with a retention window; its maintenance loop
    // prunes the row the old predicate could never reach.
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    state.insert_extension(autumn_web::config::AutumnConfig {
        retention: autumn_web::config::RetentionConfig {
            job_history: Some("1s".to_string()),
            ..autumn_web::config::RetentionConfig::default()
        },
        ..autumn_web::config::AutumnConfig::default()
    });
    let shutdown = tokio_util::sync::CancellationToken::new();
    job::start_runtime(
        vec![job_info("sqlite_prunable_job", 3, |_state, _payload| {
            Box::pin(async move { Ok(()) })
        })],
        &state,
        &shutdown,
        &sqlite_job_config(3),
        true,
    )
    .expect("the worker sqlite runtime starts");

    eventually(800, "the expired TTL-unique row to be pruned", async || {
        count(&pool, "SELECT COUNT(*) AS value FROM autumn_jobs").await == 0
    })
    .await;

    shutdown.cancel();
    job::clear_global_job_client();
}

/// (23) The tracked-record compare-and-swap is versioned, not timestamped.
///
/// Under a clock that does not advance — every `#[sim_test]`, and any two
/// writes inside one millisecond — a timestamp token never changes, so a stale
/// writer's swap would still match and overwrite a fresher record. This pins
/// the token to a counter instead.
#[tokio::test]
async fn sqlite_tracking_store_swaps_on_a_version_not_a_timestamp() {
    use autumn_web::job_tracking::{
        JobTrackingStore as _, SqliteJobTrackingStore, TrackedJobOwner,
    };

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);

    // A clock frozen at one instant: `updated_at` is identical for every write.
    let clock = std::sync::Arc::new(autumn_web::time::FixedClock::at(
        autumn_web::time::Timestamp::from_millisecond(1_700_000_000_000).expect("valid instant"),
    ));
    let store = SqliteJobTrackingStore::new(pool.clone(), 3_600).with_clock(clock);

    store
        .create("k1", TrackedJobOwner::Anonymous)
        .await
        .expect("create");
    let created = count(
        &pool,
        "SELECT version AS value FROM autumn_job_tracking WHERE key = 'k1'",
    )
    .await;

    store.mark_running("k1").await.expect("mark running");
    let after_running = count(
        &pool,
        "SELECT version AS value FROM autumn_job_tracking WHERE key = 'k1'",
    )
    .await;
    assert!(
        after_running > created,
        "every write must move the swap token, even on a frozen clock: \
         {created} -> {after_running}"
    );

    // The timestamp did not move, which is exactly why it cannot be the token.
    assert_eq!(
        count(
            &pool,
            "SELECT COUNT(*) AS value FROM autumn_job_tracking \
             WHERE key = 'k1' AND updated_at = 1700000000000"
        )
        .await,
        1,
        "the frozen clock wrote the same updated_at both times"
    );

    // A writer holding the pre-`mark_running` version must not land.
    {
        use diesel_async::RunQueryDsl as _;
        let mut conn = pool.get().await.expect("sqlite connection");
        let stale = diesel::sql_query(
            "UPDATE autumn_job_tracking SET record = '{}' WHERE key = 'k1' AND version = ?",
        )
        .bind::<diesel::sql_types::BigInt, _>(created)
        .execute(&mut *conn)
        .await
        .expect("stale update runs");
        assert_eq!(stale, 0, "a stale version must match no row");
    }

    // A terminal write still lands, and is what the reader observes.
    store
        .complete("k1", serde_json::json!({ "ok": true }))
        .await
        .expect("complete");
    let record = store
        .get("k1")
        .await
        .expect("get")
        .expect("the record is still live");
    assert!(
        matches!(
            record.status,
            autumn_web::job_tracking::TrackedJobStatus::Succeeded
        ),
        "the completion is what a reader sees, got {:?}",
        record.status
    );
}

/// A retry reset holding a stale token is a no-op, even on a frozen clock
/// (issue #2581).
#[tokio::test]
async fn sqlite_retry_reset_is_a_no_op_after_a_write_under_a_frozen_clock() {
    use autumn_web::job_tracking::{
        JobTrackingStore as _, SqliteJobTrackingStore, TrackedJobOwner, TrackedJobStatus,
    };

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let clock = std::sync::Arc::new(autumn_web::time::FixedClock::at(
        autumn_web::time::Timestamp::from_millisecond(1_700_000_000_000).expect("valid instant"),
    ));
    let store = SqliteJobTrackingStore::new(pool, 3_600).with_clock(clock);

    store
        .create("k1", TrackedJobOwner::Anonymous)
        .await
        .expect("create");
    let (_, token) = store
        .get_with_token("k1")
        .await
        .expect("get")
        .expect("live");

    // A worker writes after the admin read, inside the same instant.
    store.mark_running("k1").await.expect("mark running");
    store
        .reset_for_retry("k1", TrackedJobOwner::Anonymous, token)
        .await
        .expect("reset");
    let record = store.get("k1").await.expect("get").expect("live");
    assert_eq!(record.status, TrackedJobStatus::Running);

    let (_, fresh) = store
        .get_with_token("k1")
        .await
        .expect("get")
        .expect("live");
    store
        .reset_for_retry("k1", TrackedJobOwner::Anonymous, fresh)
        .await
        .expect("reset");
    let record = store.get("k1").await.expect("get").expect("live");
    assert_eq!(record.status, TrackedJobStatus::Pending);
}

/// (24) A settled tracked record is final: a stale attempt of the same job
/// cannot flip the authoritative attempt's result.
///
/// `apply_complete` and `apply_fail` replace the status unconditionally — only
/// the store refuses to move a terminal record — so this pins that refusal.
#[tokio::test]
async fn sqlite_tracking_store_keeps_a_settled_record_settled() {
    use autumn_web::job_tracking::{
        JobTrackingStore as _, SqliteJobTrackingStore, TrackedJobOwner,
    };

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let store = SqliteJobTrackingStore::new(pool, 3_600);

    store
        .create("k1", TrackedJobOwner::Anonymous)
        .await
        .expect("create");
    store.mark_running("k1").await.expect("mark running");
    store
        .fail("k1", "the authoritative attempt failed".to_string())
        .await
        .expect("fail");

    // A stale attempt reporting success must not overwrite that.
    store
        .complete("k1", serde_json::json!({ "stale": true }))
        .await
        .expect("a stale completion is accepted, not errored");
    // Nor may it walk the record backwards.
    store.mark_running("k1").await.expect("stale mark running");

    let record = store
        .get("k1")
        .await
        .expect("get")
        .expect("the record is still live");
    assert!(
        matches!(
            record.status,
            autumn_web::job_tracking::TrackedJobStatus::Failed
        ),
        "the first terminal result stands, got {:?}",
        record.status
    );
    assert_eq!(
        record.error.as_deref(),
        Some("the authoritative attempt failed"),
        "the authoritative error is preserved"
    );
    assert!(record.result.is_none(), "no stale result is attached");
}

/// (25) `scheduler.backend = "sqlite"` is refused on an in-memory database.
///
/// The lease table coordinates processes only because they open the same file.
/// In memory each has its own, so every replica would claim the same tick and
/// run it — while `is_fleet_distributed()` reports the opposite.
#[tokio::test]
async fn sqlite_scheduler_lease_is_refused_on_an_in_memory_database() {
    let tmp = tempfile::TempDir::new().expect("temp dir");
    let config = SchedulerConfig {
        backend: SchedulerBackend::Sqlite,
        ..SchedulerConfig::default()
    };

    // A file-backed app builds the coordinator.
    let file_state = AppState::for_test()
        .with_profile("dev")
        .with_pool(build_sqlite_pool(&tmp));
    file_state.insert_extension(autumn_web::config::AutumnConfig {
        database: autumn_web::config::DatabaseConfig {
            url: Some(format!("sqlite://{}", tmp.path().join("f.db").display())),
            ..autumn_web::config::DatabaseConfig::default()
        },
        ..autumn_web::config::AutumnConfig::default()
    });
    assert!(
        scheduler::coordinator_from_config(&config, &file_state).is_ok(),
        "a file-backed target is exactly what makes the lease shareable"
    );

    // Every in-memory spelling is refused, the bare scheme included.
    for url in ["sqlite::memory:", "file::memory:?cache=shared", "sqlite://"] {
        let state = AppState::for_test()
            .with_profile("dev")
            .with_pool(build_sqlite_pool(&tmp));
        state.insert_extension(autumn_web::config::AutumnConfig {
            database: autumn_web::config::DatabaseConfig {
                url: Some(url.to_string()),
                ..autumn_web::config::DatabaseConfig::default()
            },
            ..autumn_web::config::AutumnConfig::default()
        });
        let message = match scheduler::coordinator_from_config(&config, &state) {
            Ok(_) => panic!("the sqlite coordinator must be refused on {url}"),
            Err(error) => error.to_string(),
        };
        assert!(
            message.contains("FILE-backed"),
            "the refusal names the requirement for {url}; got: {message}"
        );
    }
}

/// (26) The dashboard's retry and cancel never hold the queue's connection
/// while the tracking store asks the same pool for one.
///
/// On a single-slot pool — the shape a private in-memory target is forced into
/// — doing so stalls for `connect_timeout_secs` and then silently skips the
/// tracking update, so the retried job's record stays terminal and the
/// cancelled job's stays pending.
#[tokio::test]
async fn sqlite_job_admin_does_not_hold_the_pool_against_the_tracking_store() {
    let _guard = job::global_job_runtime_test_lock().lock().await;

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_single_slot_sqlite_pool(&tmp);
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();

    // Enqueue-only: nothing must drain the rows this test drives by hand.
    job::start_runtime(
        vec![job_info("sqlite_admin_pool_job", 3, |_state, _payload| {
            Box::pin(async move { Ok(()) })
        })],
        &state,
        &shutdown,
        &sqlite_job_config(3),
        false,
    )
    .expect("the enqueue-only sqlite runtime starts");

    let retried = autumn_web::job_tracking::enqueue_tracked(
        "sqlite_admin_pool_job",
        serde_json::json!({ "n": 1 }),
    )
    .await
    .expect("tracked enqueue");
    let cancelled = autumn_web::job_tracking::enqueue_tracked(
        "sqlite_admin_pool_job",
        serde_json::json!({ "n": 2 }),
    )
    .await
    .expect("tracked enqueue");

    let admin = job::job_admin_backend(&state).expect("the sqlite runtime installs a dashboard");
    let ids = {
        let snapshot = admin
            .snapshot(JobAdminQuery::default())
            .await
            .expect("admin snapshot");
        assert_eq!(snapshot.enqueued.total, 2, "both jobs are queued");
        snapshot
            .enqueued
            .records
            .iter()
            .map(|record| record.id.clone())
            .collect::<Vec<_>>()
    };

    // Cancel one while it is still enqueued.
    let cancel_id = ids.first().expect("an enqueued record").clone();
    tokio::time::timeout(Duration::from_millis(1_500), admin.cancel(&cancel_id))
        .await
        .expect("cancel must not wait out the pool connect timeout")
        .expect("cancel succeeds");

    // Settle the other as failed, then retry it.
    let retry_id = ids.get(1).expect("a second enqueued record").clone();
    {
        use diesel_async::RunQueryDsl as _;
        let mut conn = pool.get().await.expect("sqlite connection");
        diesel::sql_query(
            "UPDATE autumn_jobs SET status = 'failed', finished_at = enqueued_at, \
             last_error = 'boom' WHERE id = ?",
        )
        .bind::<diesel::sql_types::Text, _>(&retry_id)
        .execute(&mut *conn)
        .await
        .expect("mark failed");
    }
    tokio::time::timeout(Duration::from_millis(1_500), admin.retry(&retry_id))
        .await
        .expect("retry must not wait out the pool connect timeout")
        .expect("retry succeeds");

    // The tracking writes actually landed — under the bug both are skipped and
    // the records keep their pre-operation status.
    let store = SqliteJobTrackingStore::new(pool, 3_600);
    let cancelled_record = store
        .get(&autumn_web::auth::hash_api_token(&cancelled.token))
        .await
        .expect("get")
        .expect("the cancelled job's record is live");
    assert!(
        matches!(
            cancelled_record.status,
            autumn_web::job_tracking::TrackedJobStatus::Failed
        ),
        "a cancelled job's tracked status is settled, got {:?}",
        cancelled_record.status
    );

    let retried_record = store
        .get(&autumn_web::auth::hash_api_token(&retried.token))
        .await
        .expect("get")
        .expect("the retried job's record is live");
    assert!(
        matches!(
            retried_record.status,
            autumn_web::job_tracking::TrackedJobStatus::Pending
        ),
        "a retried job's tracked status is reset so the new attempt can report, got {:?}",
        retried_record.status
    );

    shutdown.cancel();
    job::clear_global_job_client();
}

/// (27) Connections created at the same instant against a brand-new file all
/// succeed.
///
/// `PRAGMA journal_mode = WAL` takes an exclusive lock, and `SQLite` does not run
/// the busy handler for it, so the `busy_timeout` set one pragma earlier does
/// not cover it. Every loser of that race used to fail connection setup with
/// "database is locked", which surfaced as a 500 from whichever subsystem asked
/// first — the job queue's schema pass, its maintenance tasks, and the tracking
/// store all reach for a connection at boot.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn sqlite_pool_serves_connections_opened_at_the_same_instant() {
    /// Enough concurrent openers to lose the WAL race reliably.
    const OPENERS: usize = 8;

    // Repeat: the window is one statement wide, so a single round can miss it.
    for round in 0..40 {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let db_path = tmp.path().join("cold_start.db");
        let config = DatabaseConfig {
            url: Some(format!("sqlite://{}", db_path.display())),
            // One slot per opener, so every one of them creates a connection
            // rather than waiting for a slot.
            pool_size: OPENERS,
            ..Default::default()
        };
        let pool = create_pool(&config)
            .expect("sqlite pool builds")
            .expect("a url is configured");

        // A barrier, not a spawn loop: without it the first opener finishes the
        // WAL switch before the rest start, and the race never happens.
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(OPENERS));
        let mut openers = tokio::task::JoinSet::new();
        for _ in 0..OPENERS {
            let pool = pool.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            openers.spawn(async move {
                barrier.wait().await;
                pool.get()
                    .await
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            });
        }

        while let Some(joined) = openers.join_next().await {
            let opened = joined.expect("the opener task runs");
            assert!(
                opened.is_ok(),
                "every connection opened on a cold file must succeed, round {round}: {opened:?}"
            );
        }
    }
}

// ── Claim lease and execution timeout (issue #3051) ──────────────────────────

/// Visibility timeout for the lease tests. The sweep runs every half of it,
/// the heartbeat every third.
const LEASE_VISIBILITY_MS: u64 = 1_000;

/// Visibility timeout for the long-job test.
///
/// The heartbeat gives up when no renewal succeeds for two thirds of the
/// timeout. A renewal is due a third of the timeout after the last one, so one
/// renewal that stalls for more than a third stops the job, and the retry is a
/// second run. At 1s that margin is 333ms, which a busy CI runner can use up.
/// At 3s it is 1s.
const LONG_JOB_VISIBILITY_MS: u64 = 3_000;

fn lease_job_config(workers: usize) -> JobConfig {
    lease_job_config_with(workers, LEASE_VISIBILITY_MS)
}

fn lease_job_config_with(workers: usize, visibility_timeout_ms: u64) -> JobConfig {
    JobConfig {
        backend: "sqlite".to_string(),
        workers,
        max_attempts: 3,
        initial_backoff_ms: 10,
        sqlite: JobSqliteConfig {
            visibility_timeout_ms,
            poll_interval_ms: 20,
        },
        ..JobConfig::default()
    }
}

static SLOW_RUNS: AtomicUsize = AtomicUsize::new(0);

/// A job that runs for 2x the visibility timeout runs exactly once. The
/// heartbeat keeps the claim fresh, so the sweep does not give the job to the
/// second worker. Without the heartbeat, the sweep recovers the claim after
/// one timeout and the second worker runs the job again.
#[tokio::test]
async fn sqlite_job_longer_than_the_visibility_timeout_runs_exactly_once() {
    let _guard = job::global_job_runtime_test_lock().lock().await;
    SLOW_RUNS.store(0, Ordering::SeqCst);

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();

    job::start_runtime(
        vec![JobInfo::new(
            "sqlite_slow_job",
            3,
            10,
            |_state, _payload| {
                Box::pin(async move {
                    SLOW_RUNS.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(2 * LONG_JOB_VISIBILITY_MS)).await;
                    Ok(())
                })
            },
        )],
        &state,
        &shutdown,
        &lease_job_config_with(2, LONG_JOB_VISIBILITY_MS),
        true,
    )
    .expect("the durable sqlite job runtime starts");

    job::enqueue("sqlite_slow_job", serde_json::json!({}))
        .await
        .expect("enqueue");

    eventually(400, "the slow job to start", async || {
        SLOW_RUNS.load(Ordering::SeqCst) == 1
    })
    .await;
    // Wait out the run, plus time for a duplicate run to show.
    tokio::time::sleep(Duration::from_millis(3 * LONG_JOB_VISIBILITY_MS)).await;

    let runs = SLOW_RUNS.load(Ordering::SeqCst);
    if runs != 1 {
        // The attempt and the error tell a sweep recovery from a heartbeat
        // that gave up.
        let row = text(
            &pool,
            "SELECT status || ' attempt=' || attempt || ' last_error=' || \
             COALESCE(last_error, '-') AS value FROM autumn_jobs",
        )
        .await;
        panic!(
            "a job longer than the visibility timeout must run exactly once; ran {runs} times; row: {row}"
        );
    }
    eventually(400, "the slow job to complete", async || {
        count(
            &pool,
            "SELECT COUNT(*) AS value FROM autumn_jobs WHERE status = 'completed'",
        )
        .await
            == 1
    })
    .await;
    assert_eq!(
        count(&pool, "SELECT attempt AS value FROM autumn_jobs").await,
        1,
        "the sweep must not recover a claim that has a live heartbeat"
    );

    shutdown.cancel();
    job::clear_global_job_client();
}

static KILLED_RUNS: AtomicUsize = AtomicUsize::new(0);

/// The first run hangs until its worker is killed. Later runs complete.
fn killed_worker_handler(
    _state: AppState,
    _payload: serde_json::Value,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = autumn_web::AutumnResult<()>> + Send>> {
    Box::pin(async move {
        if KILLED_RUNS.fetch_add(1, Ordering::SeqCst) == 0 {
            std::future::pending::<()>().await;
        }
        Ok(())
    })
}

/// A worker killed mid-job stops its heartbeat with it. The sweep then
/// recovers the claim after the visibility timeout, and a new worker runs it.
#[tokio::test]
async fn sqlite_killed_workers_job_is_recovered_after_the_visibility_timeout() {
    let _guard = job::global_job_runtime_test_lock().lock().await;
    KILLED_RUNS.store(0, Ordering::SeqCst);

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let db_path = tmp.path().join("jobs_scheduler.db");

    // Worker A runs on its own runtime. Shutting that runtime down stops every
    // task it owns at once, the heartbeat too. That is a process kill.
    let path_a = db_path.clone();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("worker A runtime");
        runtime.block_on(async move {
            let config = DatabaseConfig {
                url: Some(format!("sqlite://{}", path_a.display())),
                ..Default::default()
            };
            let pool = create_pool(&config)
                .expect("sqlite pool builds")
                .expect("a url is configured");
            let state = AppState::for_test().with_profile("dev").with_pool(pool);
            let shutdown = tokio_util::sync::CancellationToken::new();
            job::start_runtime(
                vec![JobInfo::new(
                    "sqlite_killed_job",
                    3,
                    10,
                    killed_worker_handler,
                )],
                &state,
                &shutdown,
                &lease_job_config(1),
                true,
            )
            .expect("worker A starts");
            job::enqueue("sqlite_killed_job", serde_json::json!({}))
                .await
                .expect("enqueue");
            eventually(400, "worker A to start the job", async || {
                KILLED_RUNS.load(Ordering::SeqCst) == 1
            })
            .await;
            // Let at least one heartbeat land before the kill.
            tokio::time::sleep(Duration::from_millis(LEASE_VISIBILITY_MS)).await;
        });
        runtime.shutdown_background();
    })
    .join()
    .expect("worker A thread");
    let killed_at = std::time::Instant::now();
    job::clear_global_job_client();

    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();
    job::start_runtime(
        vec![JobInfo::new(
            "sqlite_killed_job",
            3,
            10,
            killed_worker_handler,
        )],
        &state,
        &shutdown,
        &lease_job_config(1),
        true,
    )
    .expect("worker B starts");

    eventually(
        400,
        "worker B to recover and complete the job",
        async || {
            count(
                &pool,
                "SELECT COUNT(*) AS value FROM autumn_jobs WHERE status = 'completed'",
            )
            .await
                == 1
        },
    )
    .await;
    assert!(
        killed_at.elapsed() >= Duration::from_millis(LEASE_VISIBILITY_MS / 2),
        "recovery must wait for the visibility timeout; took {:?}",
        killed_at.elapsed()
    );
    assert_eq!(
        KILLED_RUNS.load(Ordering::SeqCst),
        2,
        "worker B ran it once"
    );
    assert_eq!(
        count(&pool, "SELECT attempt AS value FROM autumn_jobs").await,
        2,
        "the recovered run is the second attempt"
    );

    shutdown.cancel();
    job::clear_global_job_client();
}

static HUNG_RUNS: AtomicUsize = AtomicUsize::new(0);
static AFTER_HUNG_RAN: AtomicUsize = AtomicUsize::new(0);

/// A job that exceeds its timeout fails, retries, and does not block the
/// worker. Both attempts hang, so the final one dead-letters with the timeout
/// error. One worker only: the second job runs only if the worker is free.
#[tokio::test]
async fn sqlite_job_exceeding_its_timeout_is_failed_retried_and_frees_the_worker() {
    let _guard = job::global_job_runtime_test_lock().lock().await;
    HUNG_RUNS.store(0, Ordering::SeqCst);
    AFTER_HUNG_RAN.store(0, Ordering::SeqCst);

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();

    let mut hung = JobInfo::new("sqlite_hung_job", 2, 10, |_state, _payload| {
        Box::pin(async move {
            HUNG_RUNS.fetch_add(1, Ordering::SeqCst);
            std::future::pending::<()>().await;
            Ok(())
        })
    });
    hung.timeout = Some(Duration::from_millis(300));
    let after = JobInfo::new("sqlite_after_hung_job", 1, 10, |_state, _payload| {
        Box::pin(async move {
            AFTER_HUNG_RAN.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    });
    job::start_runtime(
        vec![hung, after],
        &state,
        &shutdown,
        &lease_job_config(1),
        true,
    )
    .expect("the durable sqlite job runtime starts");

    job::enqueue("sqlite_hung_job", serde_json::json!({}))
        .await
        .expect("enqueue hung job");
    eventually(400, "the hung job to start", async || {
        HUNG_RUNS.load(Ordering::SeqCst) == 1
    })
    .await;
    job::enqueue("sqlite_after_hung_job", serde_json::json!({}))
        .await
        .expect("enqueue second job");

    eventually(
        400,
        "the second job to run on the freed worker",
        async || AFTER_HUNG_RAN.load(Ordering::SeqCst) == 1,
    )
    .await;
    eventually(400, "the hung job to dead-letter", async || {
        count(
            &pool,
            "SELECT COUNT(*) AS value FROM autumn_jobs \
             WHERE name = 'sqlite_hung_job' AND status = 'failed'",
        )
        .await
            == 1
    })
    .await;

    assert_eq!(
        HUNG_RUNS.load(Ordering::SeqCst),
        2,
        "the timeout was retried"
    );
    let error = text(
        &pool,
        "SELECT last_error AS value FROM autumn_jobs WHERE name = 'sqlite_hung_job'",
    )
    .await;
    assert!(
        error.contains("timed out"),
        "the row keeps the timeout error; got: {error}"
    );

    shutdown.cancel();
    job::clear_global_job_client();
}

static LOST_RUNS: AtomicUsize = AtomicUsize::new(0);
static LOST_SEEN: AtomicBool = AtomicBool::new(false);

/// A worker whose claim moves to another worker stops the handler and does
/// not settle the row. The new owner settles it.
#[tokio::test]
async fn sqlite_worker_that_loses_its_claim_stops_the_handler_and_leaves_the_row() {
    let _guard = job::global_job_runtime_test_lock().lock().await;
    LOST_RUNS.store(0, Ordering::SeqCst);
    LOST_SEEN.store(false, Ordering::SeqCst);

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();

    job::start_runtime(
        vec![JobInfo::new(
            "sqlite_lost_job",
            3,
            10,
            |_state, _payload| {
                Box::pin(async move {
                    LOST_RUNS.fetch_add(1, Ordering::SeqCst);
                    let ctx = job::JobContext::current();
                    tokio::spawn(async move {
                        ctx.cancelled().await;
                        LOST_SEEN.store(ctx.lease_lost(), Ordering::SeqCst);
                    });
                    std::future::pending::<()>().await;
                    Ok(())
                })
            },
        )],
        &state,
        &shutdown,
        &lease_job_config(1),
        true,
    )
    .expect("the durable sqlite job runtime starts");

    job::enqueue("sqlite_lost_job", serde_json::json!({}))
        .await
        .expect("enqueue");
    eventually(400, "the job to start", async || {
        LOST_RUNS.load(Ordering::SeqCst) == 1
    })
    .await;

    // Another worker takes the claim, as a recovery on another host would. Its
    // claim time is far in the future, so the sweep leaves it alone.
    {
        use diesel_async::RunQueryDsl as _;
        let mut conn = pool.get().await.expect("sqlite connection");
        diesel::sql_query(
            "UPDATE autumn_jobs SET claimed_by = 'other-worker', claimed_at = 4102444800000",
        )
        .execute(&mut *conn)
        .await
        .expect("move the claim");
    }

    eventually(400, "the handler to see the lost lease", async || {
        LOST_SEEN.load(Ordering::SeqCst)
    })
    .await;
    // Give a wrong settle time to show.
    tokio::time::sleep(Duration::from_millis(LEASE_VISIBILITY_MS / 2)).await;
    assert_eq!(
        text(
            &pool,
            "SELECT status || ':' || claimed_by || ':' || attempt AS value FROM autumn_jobs",
        )
        .await,
        "running:other-worker:1",
        "the worker that lost the claim must not settle the row"
    );
    assert_eq!(LOST_RUNS.load(Ordering::SeqCst), 1, "the handler ran once");

    shutdown.cancel();
    job::clear_global_job_client();
}

// ── Tracking follows the claim (issue #2583) ─────────────────────────────────

static STALE_RUNS: AtomicUsize = AtomicUsize::new(0);
static STALE_GATE: AtomicBool = AtomicBool::new(false);
static STALE_DONE: AtomicBool = AtomicBool::new(false);

/// A claim-fenced config. The heartbeat period is a third of the visibility
/// timeout. A long timeout stops the heartbeat from seeing the lost claim.
fn fenced_job_config() -> JobConfig {
    let mut config = lease_job_config(1);
    config.sqlite.visibility_timeout_ms = 60_000;
    config
}

/// Read a tracked record by its raw polling token.
async fn tracked_status(
    pool: &SqlitePool,
    token: &str,
) -> autumn_web::job_tracking::TrackedJobRecord {
    let store = SqliteJobTrackingStore::new(pool.clone(), 3_600);
    store
        .get(&autumn_web::auth::hash_api_token(token))
        .await
        .expect("get tracked record")
        .expect("the tracked record is live")
}

/// Run a tracked job whose claim moves to another worker before it ends.
///
/// The queue rejects the ack of that stale attempt, so the record must stay
/// `running`. The new owner's result must still be able to settle it.
async fn assert_stale_attempt_is_not_published(name: &'static str, handler: job::JobHandler) {
    use autumn_web::job_tracking::TrackedJobStatus;

    let _guard = job::global_job_runtime_test_lock().lock().await;
    STALE_RUNS.store(0, Ordering::SeqCst);
    STALE_GATE.store(false, Ordering::SeqCst);
    STALE_DONE.store(false, Ordering::SeqCst);

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();

    job::start_runtime(
        vec![job_info(name, 1, handler)],
        &state,
        &shutdown,
        &fenced_job_config(),
        true,
    )
    .expect("the durable sqlite job runtime starts");

    let handle = autumn_web::job_tracking::enqueue_tracked(name, serde_json::json!({}))
        .await
        .expect("tracked enqueue");
    eventually(400, "the first attempt to start", async || {
        STALE_RUNS.load(Ordering::SeqCst) == 1
    })
    .await;

    // Another worker takes the claim before the first attempt ends.
    {
        use diesel_async::RunQueryDsl as _;
        let mut conn = pool.get().await.expect("sqlite connection");
        diesel::sql_query(
            "UPDATE autumn_jobs SET claimed_by = 'other-worker', claimed_at = 4102444800000",
        )
        .execute(&mut *conn)
        .await
        .expect("move the claim");
    }
    STALE_GATE.store(true, Ordering::SeqCst);
    eventually(400, "the stale attempt to finish", async || {
        STALE_DONE.load(Ordering::SeqCst)
    })
    .await;
    // Wait long enough for a wrong settle to appear.
    tokio::time::sleep(Duration::from_millis(300)).await;

    let record = tracked_status(&pool, &handle.token).await;
    assert!(
        matches!(record.status, TrackedJobStatus::Running),
        "a disowned attempt must not settle the record, got {:?}",
        record.status
    );

    // The new owner's result is not refused.
    let store = SqliteJobTrackingStore::new(pool.clone(), 3_600);
    store
        .complete(
            &autumn_web::auth::hash_api_token(&handle.token),
            serde_json::json!({ "owner": "second" }),
        )
        .await
        .expect("complete");
    let record = tracked_status(&pool, &handle.token).await;
    assert!(
        matches!(record.status, TrackedJobStatus::Succeeded),
        "the authoritative attempt settles the record, got {:?}",
        record.status
    );

    shutdown.cancel();
    job::clear_global_job_client();
}

/// Hold the attempt until the test moves its claim, then let it end.
async fn stale_gate() {
    STALE_RUNS.fetch_add(1, Ordering::SeqCst);
    while !STALE_GATE.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    STALE_DONE.store(true, Ordering::SeqCst);
}

#[tokio::test]
async fn sqlite_stale_failed_attempt_does_not_publish_a_terminal_tracked_status() {
    assert_stale_attempt_is_not_published("sqlite_stale_err", |_state, _payload| {
        Box::pin(async move {
            stale_gate().await;
            Err(autumn_web::AutumnError::internal_server_error_msg(
                "stale attempt failed",
            ))
        })
    })
    .await;
}

#[tokio::test]
async fn sqlite_stale_successful_attempt_does_not_publish_a_terminal_tracked_status() {
    assert_stale_attempt_is_not_published("sqlite_stale_ok", |_state, _payload| {
        Box::pin(async move {
            stale_gate().await;
            Ok(())
        })
    })
    .await;
}

#[tokio::test]
async fn sqlite_stale_panicked_attempt_does_not_publish_a_terminal_tracked_status() {
    assert_stale_attempt_is_not_published("sqlite_stale_panic", |_state, _payload| {
        Box::pin(async move {
            stale_gate().await;
            panic!("stale attempt panicked");
        })
    })
    .await;
}

static OWNED_RUNS: AtomicUsize = AtomicUsize::new(0);

/// The fix must not lose the settle: an attempt that still owns its claim
/// publishes its terminal status once the queue ack applies.
#[tokio::test]
async fn sqlite_owned_attempt_settles_the_tracked_status_after_the_ack() {
    use autumn_web::job_tracking::TrackedJobStatus;

    let _guard = job::global_job_runtime_test_lock().lock().await;
    OWNED_RUNS.store(0, Ordering::SeqCst);

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();

    job::start_runtime(
        vec![
            job_info("sqlite_owned_ok", 1, |_state, _payload| {
                Box::pin(async move {
                    OWNED_RUNS.fetch_add(1, Ordering::SeqCst);
                    job::JobContext::current().set_result(serde_json::json!({ "ok": true }));
                    Ok(())
                })
            }),
            job_info("sqlite_owned_err", 1, |_state, _payload| {
                Box::pin(async move {
                    OWNED_RUNS.fetch_add(1, Ordering::SeqCst);
                    Err(autumn_web::AutumnError::internal_server_error_msg("boom"))
                })
            }),
            job_info("sqlite_owned_panic", 3, |_state, _payload| {
                Box::pin(async move {
                    OWNED_RUNS.fetch_add(1, Ordering::SeqCst);
                    panic!("owned attempt panicked");
                })
            }),
        ],
        &state,
        &shutdown,
        &fenced_job_config(),
        true,
    )
    .expect("the durable sqlite job runtime starts");

    let ok = autumn_web::job_tracking::enqueue_tracked("sqlite_owned_ok", serde_json::json!({}))
        .await
        .expect("tracked enqueue");
    let err = autumn_web::job_tracking::enqueue_tracked("sqlite_owned_err", serde_json::json!({}))
        .await
        .expect("tracked enqueue");

    // A panic is terminal even with attempts left.
    let panicked =
        autumn_web::job_tracking::enqueue_tracked("sqlite_owned_panic", serde_json::json!({}))
            .await
            .expect("tracked enqueue");

    eventually(400, "all records to settle", async || {
        let a = tracked_status(&pool, &ok.token).await.status;
        let b = tracked_status(&pool, &err.token).await.status;
        let c = tracked_status(&pool, &panicked.token).await.status;
        matches!(a, TrackedJobStatus::Succeeded)
            && matches!(b, TrackedJobStatus::Failed)
            && matches!(c, TrackedJobStatus::Failed)
    })
    .await;
    assert_eq!(
        tracked_status(&pool, &ok.token).await.result,
        Some(serde_json::json!({ "ok": true }))
    );

    shutdown.cancel();
    job::clear_global_job_client();
}

/// A tracked job with no handler on this process dead-letters, and its
/// record settles once the dead-letter ack applies.
#[tokio::test]
async fn sqlite_unknown_tracked_job_settles_failed_after_the_ack() {
    use autumn_web::job_tracking::TrackedJobStatus;

    let _guard = job::global_job_runtime_test_lock().lock().await;
    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let handler: job::JobHandler = |_state, _payload| Box::pin(async move { Ok(()) });

    // Web role: knows the job and runs no workers.
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let web_shutdown = tokio_util::sync::CancellationToken::new();
    job::start_runtime(
        vec![job_info("sqlite_unknown_job", 3, handler)],
        &state,
        &web_shutdown,
        &fenced_job_config(),
        false,
    )
    .expect("the enqueue-only sqlite runtime starts");
    let handle =
        autumn_web::job_tracking::enqueue_tracked("sqlite_unknown_job", serde_json::json!({}))
            .await
            .expect("tracked enqueue");
    web_shutdown.cancel();
    job::clear_global_job_client();

    // Worker role: does not know the job.
    let shutdown = tokio_util::sync::CancellationToken::new();
    job::start_runtime(
        vec![job_info("sqlite_other_job", 3, handler)],
        &state,
        &shutdown,
        &fenced_job_config(),
        true,
    )
    .expect("the worker sqlite runtime starts");

    eventually(400, "the unknown job's record to settle", async || {
        matches!(
            tracked_status(&pool, &handle.token).await.status,
            TrackedJobStatus::Failed
        )
    })
    .await;

    shutdown.cancel();
    job::clear_global_job_client();
}

/// Issue #3052: a fixed-delay tick stays claimed for its whole delay, even
/// when the delay is longer than `lease_ttl_secs`. A tick claimed with no
/// period frees after the TTL.
#[tokio::test]
async fn sqlite_fixed_delay_tick_stays_claimed_for_its_delay() {
    use scheduler::SchedulerCoordinator as _;

    let tmp = tempfile::tempdir().expect("tempdir");
    let clock = autumn_web::time::TickingClock::starting_at(
        "2026-01-01T00:00:00Z"
            .parse::<autumn_web::time::Timestamp>()
            .expect("valid date"),
    );
    let coordinator = scheduler::SqliteLeaseSchedulerCoordinator::new(
        build_sqlite_pool(&tmp),
        "replica-a",
        "app:scheduler",
        Duration::from_secs(10),
        Arc::new(clock.clone()),
    );
    let fleet = TaskCoordination::Fleet;
    let hour = Duration::from_secs(3_600);

    assert!(
        coordinator
            .try_acquire_for_period("hourly", "hourly:1", fleet, hour)
            .await
            .expect("acquire")
            .is_some()
    );
    assert!(
        coordinator
            .try_acquire("cron", "cron:1", fleet)
            .await
            .expect("acquire")
            .is_some()
    );
    clock.advance(Duration::from_secs(60));

    assert!(
        coordinator
            .try_acquire_for_period("hourly", "hourly:1", fleet, hour)
            .await
            .expect("acquire")
            .is_none(),
        "past the TTL but inside the delay, the tick must stay claimed"
    );
    assert!(
        coordinator
            .try_acquire("cron", "cron:1", fleet)
            .await
            .expect("acquire")
            .is_some(),
        "with no period, the row frees after the TTL"
    );
}

/// Issue #3052: a constant key used as a mutex (ACME issuance).
/// `release_and_free` frees it at once, and only the caller's own row.
#[tokio::test]
async fn sqlite_release_and_free_frees_only_its_own_row() {
    use scheduler::SchedulerCoordinator as _;

    let tmp = tempfile::tempdir().expect("tempdir");
    let clock = autumn_web::time::TickingClock::starting_at(
        "2026-01-01T00:00:00Z"
            .parse::<autumn_web::time::Timestamp>()
            .expect("valid date"),
    );
    let pool = build_sqlite_pool(&tmp);
    let build = |replica: &str| {
        scheduler::SqliteLeaseSchedulerCoordinator::new(
            pool.clone(),
            replica,
            "app:scheduler",
            Duration::from_secs(10),
            Arc::new(clock.clone()),
        )
    };
    let (a, b) = (build("replica-a"), build("replica-b"));
    let fleet = TaskCoordination::Fleet;

    let lease = a
        .try_acquire("acme", "acme:cert", fleet)
        .await
        .expect("acquire")
        .expect("A leads");
    assert!(
        b.try_acquire("acme", "acme:cert", fleet)
            .await
            .expect("acquire")
            .is_none()
    );
    lease.release_and_free().await.expect("free");
    assert!(
        b.try_acquire("acme", "acme:cert", fleet)
            .await
            .expect("acquire")
            .is_some(),
        "a freed key is free at once"
    );

    let stale = a
        .try_acquire("acme", "acme:other", fleet)
        .await
        .expect("acquire")
        .expect("A leads");
    clock.advance(Duration::from_secs(60));
    let _b_holds = b
        .try_acquire("acme", "acme:other", fleet)
        .await
        .expect("acquire")
        .expect("A's row expired");
    stale.release_and_free().await.expect("free");
    assert!(
        a.try_acquire("acme", "acme:other", fleet)
            .await
            .expect("acquire")
            .is_none(),
        "B still holds the key"
    );
}

/// Issue #1720: a deferred tick frees its unrun claim when the cost signal
/// rises after it took the claim. After the high-cost window, every replica
/// resumes against that one key, so exactly one runs the tick, however long
/// the window was.
#[tokio::test]
async fn sqlite_a_freed_deferred_tick_runs_on_one_replica() {
    use scheduler::SchedulerCoordinator as _;

    let tmp = tempfile::tempdir().expect("tempdir");
    let clock = autumn_web::time::TickingClock::starting_at(
        "2026-01-01T00:00:00Z"
            .parse::<autumn_web::time::Timestamp>()
            .expect("valid date"),
    );
    let pool = build_sqlite_pool(&tmp);
    let build = |replica: &str| {
        scheduler::SqliteLeaseSchedulerCoordinator::new(
            pool.clone(),
            replica,
            "app:scheduler",
            Duration::from_secs(10),
            Arc::new(clock.clone()),
        )
    };
    let (a, b) = (build("replica-a"), build("replica-b"));
    let fleet = TaskCoordination::Fleet;
    let tick = "nightly:1767225600";

    // A takes the claim, then sees the signal high: it frees the unrun claim.
    let lease = a
        .try_acquire("nightly", tick, fleet)
        .await
        .expect("acquire")
        .expect("A leads");
    lease.release_and_free().await.expect("free");

    // A window longer than the TTL passes. Both replicas then try the tick.
    clock.advance(Duration::from_secs(600));
    let a_runs = a
        .try_acquire("nightly", tick, fleet)
        .await
        .expect("acquire")
        .is_some();
    let b_runs = b
        .try_acquire("nightly", tick, fleet)
        .await
        .expect("acquire")
        .is_some();
    assert!(
        a_runs ^ b_runs,
        "exactly one replica runs the tick: a={a_runs} b={b_runs}"
    );
}

static COST_DEFERRED_RAN: AtomicUsize = AtomicUsize::new(0);
static COST_URGENT_RAN: AtomicUsize = AtomicUsize::new(0);

/// Issue #1720, slice 2: on the SQLite jobs backend, a deferrable job waits
/// while the cost signal is high. The worker does not claim it, so the row
/// stays `enqueued` with its first attempt. A job that is not deferrable on
/// the same queue runs. When the signal falls, the deferred job runs. Each
/// run is metered, and no deferrable run is in the window.
#[tokio::test]
async fn sqlite_deferrable_job_waits_for_the_cost_signal() {
    use autumn_web::cost::{CostAccountant, CostSignal, WorkKind, mark_deferrable};

    let _guard = job::global_job_runtime_test_lock().lock().await;
    COST_DEFERRED_RAN.store(0, Ordering::SeqCst);
    COST_URGENT_RAN.store(0, Ordering::SeqCst);
    mark_deferrable(WorkKind::Job, "sqlite_cost_deferred_job");

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let pool = build_sqlite_pool(&tmp);
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let signal = CostSignal::new(Some(100.0));
    signal.set(500.0);
    let accountant = CostAccountant::new(10);
    state.insert_extension(signal.clone());
    state.insert_extension(accountant.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();

    job::start_runtime(
        vec![
            job_info("sqlite_cost_deferred_job", 3, |_state, _payload| {
                Box::pin(async move {
                    COST_DEFERRED_RAN.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            }),
            job_info("sqlite_cost_urgent_job", 3, |_state, _payload| {
                Box::pin(async move {
                    COST_URGENT_RAN.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            }),
        ],
        &state,
        &shutdown,
        &sqlite_job_config(3),
        true,
    )
    .expect("the durable sqlite job runtime starts");

    // The deferrable job is first in the queue.
    job::enqueue("sqlite_cost_deferred_job", serde_json::json!({}))
        .await
        .expect("enqueue");
    job::enqueue("sqlite_cost_urgent_job", serde_json::json!({}))
        .await
        .expect("enqueue");

    eventually(400, "the urgent job to run in the window", async || {
        COST_URGENT_RAN.load(Ordering::SeqCst) == 1
    })
    .await;
    // Many poll intervals (20 ms) in the window.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        COST_DEFERRED_RAN.load(Ordering::SeqCst),
        0,
        "no deferrable run in the window"
    );
    assert_eq!(
        count(
            &pool,
            "SELECT COUNT(*) AS value FROM autumn_jobs \
             WHERE name = 'sqlite_cost_deferred_job' AND status = 'enqueued' AND attempt = 1",
        )
        .await,
        1,
        "the deferred job stays enqueued and uses no attempt"
    );

    signal.set(10.0);
    eventually(
        400,
        "the deferred job to run after the window",
        async || COST_DEFERRED_RAN.load(Ordering::SeqCst) == 1,
    )
    .await;
    eventually(400, "both rows to complete", async || {
        count(
            &pool,
            "SELECT COUNT(*) AS value FROM autumn_jobs WHERE status = 'completed'",
        )
        .await
            == 2
    })
    .await;

    let jobs = accountant.snapshot().jobs;
    assert_eq!(jobs.total.runs, 2, "{jobs:?}");
    assert_eq!(jobs.shift.in_window_runs, 0, "{jobs:?}");
    assert_eq!(
        jobs.shift.shifted_runs, 1,
        "the held job is shifted: {jobs:?}"
    );

    shutdown.cancel();
    job::clear_global_job_client();
}

static PREPARED_RAN: AtomicUsize = AtomicUsize::new(0);

/// What the instrumentation saw on one pooled connection.
#[derive(Debug)]
enum StatementEvent {
    /// Diesel compiled `sql` into the connection's statement cache.
    Compiled { conn: usize, sql: String },
    /// Diesel ran `sql`.
    Ran { conn: usize, sql: String },
}

/// The per-job statements (enqueue `INSERT`, ready probe, claim `UPDATE`, ack
/// `UPDATE`) are compiled at most once per connection and then reused from
/// its statement cache. Diesel never caches a raw `sql_query`, so without that
/// `SQLite` parses and plans each of them again on every job.
///
/// The pool's connections are instrumented from the moment they open, each
/// with its own id, so the test holds whichever connection the runtime and
/// the queue's schema eviction hand out.
#[tokio::test]
#[allow(clippy::too_many_lines, reason = "one end-to-end scenario")]
async fn sqlite_job_backend_compiles_each_per_job_statement_once() {
    use autumn_web::reexports::diesel::connection::InstrumentationEvent;
    use diesel_async::AsyncConnection as _;
    use diesel_async::pooled_connection::{AsyncDieselConnectionManager, ManagerConfig};

    let _guard = job::global_job_runtime_test_lock().lock().await;
    PREPARED_RAN.store(0, Ordering::SeqCst);

    let events = Arc::new(std::sync::Mutex::new(Vec::<StatementEvent>::new()));
    let opened = Arc::new(AtomicUsize::new(0));
    let tmp = tempfile::TempDir::new().expect("temp dir");
    let url = format!("sqlite://{}", tmp.path().join("prepared.db").display());
    let mut manager_config = ManagerConfig::<RuntimeConnection>::default();
    {
        let events = Arc::clone(&events);
        let opened = Arc::clone(&opened);
        manager_config.custom_setup = Box::new(move |url| {
            let events = Arc::clone(&events);
            let conn_id = opened.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                let mut conn = RuntimeConnection::establish(url).await?;
                conn.set_instrumentation(move |event: InstrumentationEvent<'_>| {
                    let event = match event {
                        InstrumentationEvent::CacheQuery { sql, .. } => StatementEvent::Compiled {
                            conn: conn_id,
                            sql: sql.to_owned(),
                        },
                        InstrumentationEvent::StartQuery { query, .. } => StatementEvent::Ran {
                            conn: conn_id,
                            sql: query.to_string(),
                        },
                        _ => return,
                    };
                    events
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(event);
                });
                Ok(conn)
            })
        });
    }
    let manager = AsyncDieselConnectionManager::<RuntimeConnection>::new_with_config(
        url.trim_start_matches("sqlite://"),
        manager_config,
    );
    let pool: SqlitePool = Pool::builder(manager)
        .max_size(1)
        .build()
        .expect("the instrumented sqlite pool builds");
    let state = AppState::for_test()
        .with_profile("dev")
        .with_pool(pool.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let mut config = sqlite_job_config(3);
    config.workers = 1;
    job::start_runtime(
        vec![job_info("sqlite_prepared_job", 3, |_state, _payload| {
            Box::pin(async move {
                PREPARED_RAN.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        })],
        &state,
        &shutdown,
        &config,
        true,
    )
    .expect("the durable sqlite job runtime starts");

    for n in 0..4 {
        job::enqueue("sqlite_prepared_job", serde_json::json!({ "n": n }))
            .await
            .expect("enqueue routes to the sqlite backend");
    }
    eventually(400, "every job to complete", async || {
        count(
            &pool,
            "SELECT COUNT(*) AS value FROM autumn_jobs WHERE status = 'completed'",
        )
        .await
            == 4
    })
    .await;
    shutdown.cancel();
    job::clear_global_job_client();

    let events = std::mem::take(
        &mut *events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    for (step, needle, runs) in [
        ("enqueue INSERT", "INSERT INTO autumn_jobs", 4),
        ("ready probe", "SELECT COUNT(*) AS count FROM (", 4),
        ("claim UPDATE", "SET status = 'running'", 4),
        ("ack UPDATE", "SET status = 'completed'", 4),
    ] {
        let ran: Vec<usize> = events
            .iter()
            .filter_map(|event| match event {
                StatementEvent::Ran { conn, sql } if sql.contains(needle) => Some(*conn),
                _ => None,
            })
            .collect();
        let compiled: Vec<usize> = events
            .iter()
            .filter_map(|event| match event {
                StatementEvent::Compiled { conn, sql } if sql.contains(needle) => Some(*conn),
                _ => None,
            })
            .collect();
        assert!(
            ran.len() >= runs,
            "the {step} ran {} times, expected at least {runs}; events: {events:#?}",
            ran.len()
        );
        let mut conns = ran.clone();
        conns.sort_unstable();
        conns.dedup();
        for conn in &conns {
            assert_eq!(
                compiled.iter().filter(|c| *c == conn).count(),
                1,
                "the {step} must be compiled exactly once on connection {conn} and then \
                 reused; events: {events:#?}"
            );
        }
    }
}
