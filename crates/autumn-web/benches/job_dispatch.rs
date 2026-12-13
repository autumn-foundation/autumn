//! Drives background jobs through the production **local** job runtime, so the
//! per-job framework cost of `enqueue` → worker claim → handler → settle can
//! be profiled.
//!
//! The app declares one `#[job]` the way an app does and hands `jobs![..]` to
//! `job::start_runtime`, the call `autumn::run` makes at startup with the
//! default `jobs.backend = "local"`. It deliberately does not go through
//! `TestApp`: `TestApp` installs a recording `JobInterceptor`, which a
//! production app does not have and which changes the enqueue and execute
//! paths. Each iteration enqueues
//! a small JSON payload through the macro-generated `enqueue` helper (the
//! global job client every handler uses) and waits until the worker has run
//! it, so enqueue, dispatch, attempt recording and settle all land in the
//! measured window. The handler itself does nothing but count, so what the
//! profile shows is framework overhead.
//!
//! Like the other benches in this crate it is `harness = false` and asserts
//! nothing beyond a sanity check that every job ran: it is a workload to point
//! a profiler at.
//!
//! ```sh
//! cargo build --release -p autumn-web --bench job_dispatch
//! BIN=$(find target/release/deps -maxdepth 1 -name "job_dispatch-*" -type f ! -name "*.d")
//!
//! # Instruction profile, marginal per job (two runs, subtracted).
//! valgrind --tool=callgrind --callgrind-out-file=cg0.out "$BIN" --iterations 0
//! valgrind --tool=callgrind --callgrind-out-file=cg.out  "$BIN" --iterations 2000
//!
//! # Allocation profile (valgrind's built-in dhat tool).
//! valgrind --tool=dhat --dhat-out-file=dhat-base.json "$BIN" --iterations 0
//! valgrind --tool=dhat --dhat-out-file=dhat-run.json  "$BIN" --iterations 500
//! ```
//!
//! `--iterations N` enqueues and runs N jobs after a fixed 50-job warm-up.

use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};

use autumn_web::config::JobConfig;
use autumn_web::job;
use autumn_web::prelude::*;
use serde::{Deserialize, Serialize};

static RUNS: AtomicU64 = AtomicU64::new(0);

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

/// Enqueue one job and yield until the worker has run it.
async fn run_one(i: i64) {
    let before = RUNS.load(Ordering::SeqCst);
    SendWelcomeJob::enqueue(WelcomeArgs {
        user_id: i,
        email: format!("user{i}@example.com"),
    })
    .await
    .expect("enqueue must succeed");
    while RUNS.load(Ordering::SeqCst) == before {
        tokio::task::yield_now().await;
    }
}

fn main() {
    let iterations: i64 = std::env::args()
        .position(|a| a == "--iterations")
        .and_then(|i| std::env::args().nth(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(2_000);

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build tokio runtime");

    rt.block_on(async {
        let state = AppState::detached().with_profile("prod");
        let shutdown = tokio_util::sync::CancellationToken::new();
        job::start_runtime(
            jobs![send_welcome],
            &state,
            &shutdown,
            &JobConfig::default(),
            true,
        )
        .expect("job runtime must start");

        for i in 0..50 {
            run_one(i).await;
        }
        for i in 0..iterations {
            run_one(50 + i).await;
        }
        shutdown.cancel();
    });

    let runs = RUNS.load(Ordering::SeqCst);
    assert_eq!(
        runs,
        u64::try_from(iterations + 50).unwrap_or(0),
        "every job ran"
    );
    println!("completed {runs} jobs");
}
