//! Drives a job backlog through the production **local** job runtime: a burst
//! of enqueues that the workers have not drained yet, the shape a fan-out
//! handler (one notification job per follower, one email per subscriber) or a
//! batch of delayed reminders (`enqueue_in`) puts on a process.
//!
//! `--mode burst` enqueues `--jobs N` jobs back to back through the
//! macro-generated `enqueue` helper, then yields until the workers have run
//! all of them. `--mode delayed` enqueues `N` jobs through `enqueue_in` with a
//! one-hour delay, so all `N` stay scheduled, then enqueues and runs
//! `--tail` (default 100) immediate jobs on top of that backlog.
//!
//! Like `job_dispatch` it calls `job::start_runtime` the way `autumn::run`
//! does with the default `jobs.backend = "local"`, and not `TestApp`, whose
//! recording `JobInterceptor` changes the enqueue path. The handler only
//! counts, so the profile shows framework cost.
//!
//! The cost to look at is per job as the backlog grows: run it at several `N`
//! and divide. Like the other benches in this crate it is `harness = false`
//! and asserts nothing beyond a sanity check that every job ran.
//!
//! ```sh
//! cargo build --release -p autumn-web --bench job_backlog
//! BIN=$(find target/release/deps -maxdepth 1 -name "job_backlog-*" -type f ! -name "*.d")
//! for n in 0 1000 2000 4000 8000; do
//!   valgrind --tool=callgrind --callgrind-out-file=cg-$n.out "$BIN" --mode burst --jobs $n
//! done
//! ```

use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use autumn_web::config::JobConfig;
use autumn_web::job;
use autumn_web::prelude::*;
use serde::{Deserialize, Serialize};

static RUNS: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize)]
struct NotifyArgs {
    user_id: i64,
    email: String,
}

#[job(name = "notify_follower", max_attempts = 3, backoff_ms = 1)]
async fn notify_follower(_state: AppState, args: NotifyArgs) -> AutumnResult<()> {
    black_box(&args);
    RUNS.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

fn args(i: i64) -> NotifyArgs {
    NotifyArgs {
        user_id: i,
        email: format!("user{i}@example.com"),
    }
}

fn arg<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::args()
        .position(|a| a == name)
        .and_then(|i| std::env::args().nth(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// Yield until the workers have run `target` jobs in total.
async fn wait_for(target: u64) {
    while RUNS.load(Ordering::SeqCst) < target {
        tokio::task::yield_now().await;
    }
}

fn main() {
    let mode: String = arg("--mode", "burst".to_owned());
    let jobs: i64 = arg("--jobs", 1_000);
    let tail: i64 = arg("--tail", 100);

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build tokio runtime");

    let expected = rt.block_on(async {
        let state = AppState::detached().with_profile("prod");
        let shutdown = tokio_util::sync::CancellationToken::new();
        job::start_runtime(
            jobs![notify_follower],
            &state,
            &shutdown,
            &JobConfig::default(),
            true,
        )
        .expect("job runtime must start");

        let expected = match mode.as_str() {
            "burst" => {
                for i in 0..jobs {
                    NotifyFollowerJob::enqueue(args(i))
                        .await
                        .expect("enqueue must succeed");
                }
                u64::try_from(jobs).unwrap_or(0)
            }
            "delayed" => {
                for i in 0..jobs {
                    NotifyFollowerJob::enqueue_in(args(i), Duration::from_hours(1))
                        .await
                        .expect("enqueue_in must succeed");
                }
                for i in 0..tail {
                    NotifyFollowerJob::enqueue(args(jobs + i))
                        .await
                        .expect("enqueue must succeed");
                }
                u64::try_from(tail).unwrap_or(0)
            }
            other => panic!("unknown --mode {other}; expected burst or delayed"),
        };
        wait_for(expected).await;
        shutdown.cancel();
        expected
    });

    assert_eq!(RUNS.load(Ordering::SeqCst), expected, "every job ran");
    println!("completed {expected} jobs ({mode}, backlog {jobs})");
    // The delayed jobs' timers are still pending; do not wait for them.
    std::process::exit(0);
}
