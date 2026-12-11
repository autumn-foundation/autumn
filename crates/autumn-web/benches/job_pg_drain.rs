//! Drains a backlog of background jobs through the production **Postgres**
//! job runtime, so the per-job framework cost of claim → handler → ack can be
//! profiled.
//!
//! The app declares one `#[job]` the way an app does and hands `jobs![..]` to
//! `job::start_runtime` with `jobs.backend = "postgres"`, the call
//! `autumn::run` makes at startup. The pool comes from `db::create_pool`, the
//! same constructor a production app uses.
//!
//! The run has two phases. First the runtime starts in the web role (no
//! workers) and `--jobs N` jobs are enqueued through the macro-generated
//! `enqueue` helper, one `INSERT` each, as request handlers do. Then the
//! runtime starts again in the worker role with one worker, which drains the
//! backlog: one claim `UPDATE … FOR UPDATE SKIP LOCKED`, the handler, and one
//! ack `UPDATE` per job. Splitting the phases keeps the worker from polling an
//! empty queue between enqueues, so the claim count is exactly N plus the one
//! empty claim that follows a drained queue. The handler does nothing but
//! count, so what the profile shows is framework and driver overhead.
//!
//! Needs a TLS-free Postgres in `DATABASE_URL`. The bench drops and recreates
//! the job tables in the `public` schema of that database, so point it at a
//! scratch database.
//!
//! Like the other benches in this crate it is `harness = false` and asserts
//! nothing beyond a sanity check that every job ran: it is a workload to point
//! a profiler at.
//!
//! ```sh
//! cargo build --release -p autumn-web --bench job_pg_drain
//! BIN=$(find target/release/deps -maxdepth 1 -name "job_pg_drain-*" -type f ! -name "*.d")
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
use autumn_web::job;
use autumn_web::prelude::*;
use diesel_async::SimpleAsyncConnection as _;
use serde::{Deserialize, Serialize};

static RUNS: AtomicU64 = AtomicU64::new(0);

const WARMUP: u64 = 20;

/// The `autumn_jobs` migrations the Postgres runtime needs, in order.
const JOB_SCHEMA: [&str; 7] = [
    include_str!("../migrations/20260513000000_create_job_queue/up.sql"),
    include_str!("../migrations/20260519000000_add_trace_context_to_jobs/up.sql"),
    include_str!("../migrations/20260610000000_add_job_uniqueness_concurrency/up.sql"),
    include_str!("../migrations/20260611000000_add_pending_unique_key_to_jobs/up.sql"),
    include_str!("../migrations/20260628000000_add_queue_to_jobs/up.sql"),
    include_str!("../migrations/20261026170000_add_jobs_queue_name_ready_index/up.sql"),
    include_str!("../migrations/20261112170000_add_jobs_unique_key_enqueued_index/up.sql"),
];

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WelcomeArgs {
    user_id: i64,
    email: String,
}

#[job(name = "send_welcome", max_attempts = 3, backoff_ms = 1)]
async fn send_welcome(_state: AppState, args: WelcomeArgs) -> AutumnResult<()> {
    black_box(&args);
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

/// Enqueue `count` jobs with the runtime in the web role, then start one
/// worker and wait until it has run all of them.
async fn enqueue_then_drain(state: &AppState, from: i64, count: u64) {
    let target = RUNS.load(Ordering::SeqCst) + count;
    let web = tokio_util::sync::CancellationToken::new();
    job::start_runtime(jobs![send_welcome], state, &web, &job_config(), false)
        .expect("web-role job runtime must start");
    for i in 0..i64::try_from(count).unwrap_or(0) {
        let user_id = from + i;
        SendWelcomeJob::enqueue(WelcomeArgs {
            user_id,
            email: format!("user{user_id}@example.com"),
        })
        .await
        .expect("enqueue must succeed");
    }

    let worker = tokio_util::sync::CancellationToken::new();
    job::start_runtime(jobs![send_welcome], state, &worker, &job_config(), true)
        .expect("worker job runtime must start");
    while RUNS.load(Ordering::SeqCst) < target {
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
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
            let mut ddl = String::from("DROP TABLE IF EXISTS autumn_jobs CASCADE;\n");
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
