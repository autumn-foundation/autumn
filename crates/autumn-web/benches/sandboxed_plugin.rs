//! Benchmark: requests a sandboxed plugin answers, through the router that
//! [`SandboxedPlugin`] mounts in an app.
//!
//! The guest is the plugin of `docs/guide/sandboxed-plugins.md`, built for
//! `wasm32-wasip1`, under that page's manifest. Each request gets a new
//! instance of it, so each request pays for the header copy, the request frame,
//! the instance, the guest's own work, and the check of its answer.
//!
//! # Workload
//!
//! `GET /hello/{name}` with a browser's headers, one request at a time. An
//! answer other than the expected one panics.
//!
//! ```sh
//! rustup target add wasm32-wasip1
//! cargo build --release --locked --target wasm32-wasip1 --target-dir target \
//!   --manifest-path crates/autumn-web/benches/sandbox-guest/Cargo.toml
//! scripts/bolt-profile.sh autumn-web/sandboxed_plugin
//! ```

use std::hint::black_box;

use autumn_web::plugin_sandbox::{SandboxArtifact, SandboxManifest, SandboxedPlugin};
use axum::Router;
use axum::body::Body;
use http::{Request, StatusCode};
use tower::ServiceExt as _;

const GUEST: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../target/wasm32-wasip1/release/sandbox-guest.wasm"
);

const MANIFEST: &str = r#"
name = "autumn-plugin-hello"
version = "0.1.0"
wire_version = 1
prefix = "/hello"
capabilities = ["http-request"]
sha256 = "0000000000000000000000000000000000000000000000000000000000000000"

[[routes]]
method = "GET"
path = "/hello/{name}"

[limits]
fuel = 200_000_000
memory_bytes = 33_554_432
max_request_body_bytes = 1_048_576
max_response_bytes = 4_194_304
max_concurrency = 8
request_body_timeout_ms = 5_000
"#;

const NAMES: &[&str] = &["ada", "grace", "katherine", "margaret"];

const HEADERS: &[(&str, &str)] = &[
    ("host", "app.example.com"),
    (
        "accept",
        "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
    ),
    ("accept-language", "en-GB,en;q=0.7"),
    ("accept-encoding", "gzip, deflate, br, zstd"),
    (
        "user-agent",
        "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0",
    ),
    (
        "cookie",
        "autumn_session=0123456789abcdef0123456789abcdef; theme=dark",
    ),
];

fn requests_from_args() -> usize {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--requests" {
            return args
                .next()
                .and_then(|value| value.parse().ok())
                .expect("--requests needs a number");
        }
    }
    100
}

async fn greet(app: &Router, name: &str) {
    let mut request = Request::get(format!("/hello/{name}"));
    for (header, value) in HEADERS {
        request = request.header(*header, *value);
    }
    let request = request.body(Body::empty()).expect("a valid request");
    let response = app.clone().oneshot(request).await.expect("infallible");
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .expect("a whole body");
    assert_eq!(body, format!("hi {name}\n"));
    black_box(body);
}

fn main() {
    let requests = requests_from_args();
    let wasm = std::fs::read(GUEST).unwrap_or_else(|err| {
        panic!("{GUEST}: {err}; build the guest first, as this bench's module docs show")
    });
    let manifest = SandboxManifest::parse(MANIFEST).expect("a valid manifest");
    let artifact = SandboxArtifact::seal(manifest, wasm).expect("the artifact seals");
    let plugin = SandboxedPlugin::from_artifact(&artifact).expect("the plugin loads");
    let app: Router = plugin.mounted_router();

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(async {
            // One round first, so `--requests 0` holds every one-time cost.
            for name in NAMES {
                greet(&app, name).await;
            }
            for name in NAMES.iter().cycle().take(requests) {
                greet(&app, name).await;
            }
        });
}
