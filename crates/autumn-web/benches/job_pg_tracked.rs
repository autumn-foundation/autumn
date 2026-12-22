//! Runs tracked background jobs through the production **Postgres** job
//! runtime and its Postgres tracking store, so the per-job framework cost of
//! a job that reports its progress can be profiled.
//!
//! The app declares one `#[job]` with a `JobContext` argument, the way the
//! jobs guide's export example does: the handler reports progress twice and
//! sets a JSON result. Jobs are enqueued with the macro-generated
//! `enqueue_tracked` helper, as a request handler that hands its caller a
//! status link does. `job::start_runtime` with `jobs.backend = "postgres"`
//! installs the `PgJobTrackingStore` the status route reads, the same store a
//! production app gets. The pool comes from `db::create_pool`.
//!
//! The run has two phases, as in `job_pg_drain`. First the runtime starts in
//! the web role (no workers) and `--jobs N` tracked jobs are enqueued: one
//! tracking-record insert and one job insert each. Then the runtime starts
//! again in the worker role with one worker, which drains the backlog. Per
//! job the worker claims it, marks its record running, runs the handler (two
//! progress writes), acks it and settles the record. Each record write is a
//! read and an update, so a job makes seven tracking statements besides the
//! job queue's own. The handler does nothing else, so what the profile shows
//! is framework and driver overhead.
//!
//! Needs a TLS-free Postgres in `DATABASE_URL`. The bench drops and recreates
//! the job and job-tracking tables in the `public` schema of that database,
//! so point it at a scratch database.
//!
//! Like the other benches in this crate it is `harness = false` and asserts
//! nothing beyond a sanity check that every job ran: it is a workload to point
//! a profiler at.
//!
//! ```sh
//! cargo build --release -p autumn-web --bench job_pg_tracked
//! BIN=$(find target/release/deps -maxdepth 1 -name "job_pg_tracked-*" -type f ! -name "*.d")
//! export DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/postgres
//!
//! # Instruction profile, marginal per job (two runs, subtracted).
//! valgrind --tool=callgrind --callgrind-out-file=cg0.out "$BIN" --jobs 0
//! valgrind --tool=callgrind --callgrind-out-file=cg.out  "$BIN" --jobs 500
//!
//! # Allocation profile (valgrind's built-in dhat tool).
//! valgrind --tool=dhat --dhat-out-file=dhat-base.json "$BIN" --jobs 0
//! valgrind --tool=dhat --dhat-out-file=dhat-run.json  "$BIN" --jobs 200
//! ```
//!
//! `--jobs N` enqueues and drains N jobs after a fixed 20-job warm-up, which
//! runs through both phases the same way.

use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};

use autumn_web::config::{DatabaseConfig, JobConfig};
use autumn_web::job::{self, JobContext};
use autumn_web::prelude::*;
use diesel_async::SimpleAsyncConnection as _;
use serde::{Deserialize, Serialize};

static RUNS: AtomicU64 = AtomicU64::new(0);

const WARMUP: u64 = 20;

/// The `autumn_jobs` and `autumn_job_tracking` migrations the Postgres
/// runtime needs, in order.
const JOB_SCHEMA: [&str; 9] = [
    include_str!("../migrations/20260513000000_create_job_queue/up.sql"),
    include_str!("../migrations/20260519000000_add_trace_context_to_jobs/up.sql"),
    include_str!("../migrations/20260610000000_add_job_uniqueness_concurrency/up.sql"),
    include_str!("../migrations/20260611000000_add_pending_unique_key_to_jobs/up.sql"),
    include_str!("../migrations/20260628000000_add_queue_to_jobs/up.sql"),
    include_str!("../migrations/20260702000000_create_job_tracking/up.sql"),
    include_str!("../migrations/20261022120000_add_version_to_job_tracking/up.sql"),
    include_str!("../migrations/20261026170000_add_jobs_queue_name_ready_index/up.sql"),
    include_str!("../migrations/20261112170000_add_jobs_unique_key_enqueued_index/up.sql"),
];

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ExportArgs {
    account_id: i64,
}

#[job(name = "export_orders", max_attempts = 3, backoff_ms = 1)]
async fn export_orders(_state: AppState, args: ExportArgs, ctx: JobContext) -> AutumnResult<()> {
    ctx.set_progress(0, Some("Starting export")).await?;
    black_box(&args);
    ctx.set_progress(50, Some("Rows 2500/5000")).await?;
    ctx.set_result(serde_json::json!({
        "download_url": format!("/blob/orders-{}.csv", args.account_id),
    }));
    RUNS.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

fn job_config() -> JobConfig {
    JobConfig {
        backend: "postgres".to_owned(),
        workers: 1,
        ..JobConfig::default()
    }
}

/// Enqueue `count` tracked jobs with the runtime in the web role, then start
/// one worker and wait until it has run all of them.
async fn enqueue_then_drain(state: &AppState, from: i64, count: u64) {
    let target = RUNS.load(Ordering::SeqCst) + count;
    let web = tokio_util::sync::CancellationToken::new();
    job::start_runtime(jobs![export_orders], state, &web, &job_config(), false)
        .expect("web-role job runtime must start");
    for i in 0..i64::try_from(count).unwrap_or(0) {
        let handle = ExportOrdersJob::enqueue_tracked(ExportArgs {
            account_id: from + i,
        })
        .await
        .expect("enqueue must succeed");
        black_box(handle);
    }

    let worker = tokio_util::sync::CancellationToken::new();
    job::start_runtime(jobs![export_orders], state, &worker, &job_config(), true)
        .expect("worker job runtime must start");
    while RUNS.load(Ordering::SeqCst) < target {
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
    // The last record settles after its handler returns. Wait for it with a
    // coarse poll, so the poll count (and its cost) stays near one per phase.
    let pool = state.pool().expect("pool");
    loop {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let mut conn = pool.get().await.expect("connect to Postgres");
        let settled = conn
            .batch_execute(
                "DO $$ BEGIN IF EXISTS (SELECT 1 FROM autumn_job_tracking \
                 WHERE record->>'status' NOT IN ('succeeded', 'failed')) \
                 THEN RAISE EXCEPTION 'unsettled'; END IF; END $$",
            )
            .await
            .is_ok();
        if settled {
            break;
        }
    }
    worker.cancel();
    web.cancel();
    // Let the cancelled loops exit before the next phase starts its own.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
}

fn main() {
    let jobs: u64 = std::env::args()
        .position(|a| a == "--jobs")
        .and_then(|i| std::env::args().nth(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(500);
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must point at a scratch Postgres");

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build tokio runtime");

    rt.block_on(async {
        let config = DatabaseConfig {
            url: Some(url),
            ..DatabaseConfig::default()
        };
        let pool = autumn_web::db::create_pool(&config)
            .expect("pool must build")
            .expect("a database URL is configured");
        {
            let mut conn = pool.get().await.expect("connect to Postgres");
            let mut ddl = String::from(
                "DROP TABLE IF EXISTS autumn_jobs CASCADE;\n\
                 DROP TABLE IF EXISTS autumn_job_tracking CASCADE;\n",
            );
            for up in JOB_SCHEMA {
                ddl.push_str(up);
                ddl.push('\n');
            }
            conn.batch_execute(&ddl)
                .await
                .expect("job schema must apply");
        }
        let state = AppState::detached().with_profile("prod").with_pool(pool);

        enqueue_then_drain(&state, 0, WARMUP).await;
        enqueue_then_drain(&state, 1_000_000, jobs).await;
    });

    let runs = RUNS.load(Ordering::SeqCst);
    assert_eq!(runs, jobs + WARMUP, "every job ran");
    println!("completed {runs} jobs");
}
