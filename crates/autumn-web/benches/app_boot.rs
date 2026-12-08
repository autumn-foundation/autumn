//! Workload: boot the smallest app with the default features, then stop it.
//!
//! The app is `examples/hello` (three `#[public]` routes). The bench runs it
//! through `AppBuilder::run`, the same entry point a deployed app uses: load
//! the config for the `prod` profile, build the router and its framework
//! routes, bind a TCP listener, write the readiness file, then drain on
//! `SIGTERM`. A helper thread sends the `SIGTERM` as soon as the readiness
//! file appears, so the process does one boot and one drain and nothing else.
//!
//! Per-process boot cost is paid by every replica start, every scale-from-zero
//! cold start, and every nextest test process that mounts an app.
//!
//! The environment comes from `docs/perf/bolt/workloads.toml`:
//! `AUTUMN_SERVE_READY_FILE` names the readiness file, and the `prod` profile
//! needs a signing secret and trusted hosts. Run it by hand with:
//!
//! ```text
//! cargo build --release -p autumn-web --bench app_boot
//! AUTUMN_PROFILE=prod AUTUMN_SERVER__HOST=127.0.0.1 AUTUMN_SERVER__PORT=0 \
//!   AUTUMN_SERVER__PRESTOP_GRACE_SECS=0 \
//!   AUTUMN_SECURITY__SIGNING_SECRET=<64 hex chars> \
//!   AUTUMN_SECURITY__TRUSTED_HOSTS__HOSTS=localhost \
//!   AUTUMN_SERVE_READY_FILE=/tmp/autumn-app-boot.ready \
//!   valgrind --tool=callgrind target/release/deps/app_boot-<hash>
//! ```

use autumn_web::prelude::*;

#[get("/")]
#[public]
async fn index() -> &'static str {
    "Welcome to Autumn!"
}

#[get("/hello")]
#[public]
async fn hello() -> &'static str {
    "Hello, Autumn!"
}

#[get("/hello/{name}")]
#[public]
async fn hello_name(name: Path<String>) -> String {
    format!("Hello, {}!", *name)
}

/// Send `SIGTERM` to this process once the app has written its readiness file.
fn stop_when_ready() {
    let ready = std::env::var_os("AUTUMN_SERVE_READY_FILE")
        .map(std::path::PathBuf::from)
        .expect("set AUTUMN_SERVE_READY_FILE; see the file header");
    // A file left by an earlier run would stop this one before it booted.
    let _ = std::fs::remove_file(&ready);
    std::thread::spawn(move || {
        while !ready.is_file() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let status = std::process::Command::new("kill")
            .args(["-TERM", &std::process::id().to_string()])
            .status()
            .expect("run kill");
        assert!(status.success(), "kill -TERM failed: {status}");
    });
}

#[autumn_web::main]
async fn main() {
    stop_when_ready();
    // Boxed: the boot future is ~26 KB, over clippy's `large_futures` limit.
    Box::pin(
        autumn_web::app()
            .routes(routes![index, hello, hello_name])
            .run(),
    )
    .await;
}
