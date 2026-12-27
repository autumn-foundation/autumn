//! Benchmark: requests an edge capsule answers, through the public
//! [`EdgeGateway`], as `autumn edge serve` and the conformance suite run them.
//!
//! The capsule is the real `wasm32-wasip1` artifact of `examples/edge-greeting`.
//! Each request gets a new instance of it, so each request pays for the
//! instance, the capsule's start (its route table), the handler, and whatever
//! the capsule does after it answers.
//!
//! # Workload
//!
//! Requests cycle over [`REQUESTS`], a browser's headers on each: two whole
//! autumn-ui pages, a greeting, two KV reads (a hit and a miss), a query route,
//! and one path that only the origin has. The origin here is one empty handler,
//! so the profile is the edge lane. A lane other than the expected one panics.
//!
//! ```sh
//! AUTUMN_EDGE_ASSET_MAP="$PWD/crates/autumn-edge/benches/asset-map.txt" \
//!   cargo build --release --target wasm32-wasip1 -p edge-greeting --bin edge-capsule
//! scripts/bolt-profile.sh autumn-edge/capsule_request
//! ```
//!
//! `AUTUMN_BENCH_EDGE_CAPSULE` names another artifact.

use std::hint::black_box;
use std::path::PathBuf;
use std::sync::Arc;

use autumn_edge::gateway::{EdgeGateway, Lane};
use autumn_edge::host::EdgeArtifact;
use autumn_edge::kv::InMemoryEdgeKv;
use autumn_edge::wire::FallthroughReason;
use axum::Router;
use axum::body::Body;

const BUILT_CAPSULE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../target/wasm32-wasip1/release/edge-capsule.wasm"
);

const ORIGIN: Lane = Lane::Fallthrough(FallthroughReason::UnknownRoute);

const REQUESTS: &[(&str, Lane)] = &[
    ("/page/Ada", Lane::Edge),
    ("/greet/Ada%20Lovelace", Lane::Edge),
    ("/note/motd", Lane::Edge),
    ("/page/Grace", Lane::Edge),
    ("/note/absent", Lane::Edge),
    ("/stats?tag=rust&tag=wasm&page=2", Lane::Edge),
    ("/account/orders", ORIGIN),
];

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
    70
}

fn main() {
    let requests = requests_from_args();
    let path = std::env::var_os("AUTUMN_BENCH_EDGE_CAPSULE")
        .map_or_else(|| PathBuf::from(BUILT_CAPSULE), PathBuf::from);
    let wasm = std::fs::read(&path).unwrap_or_else(|err| {
        panic!(
            "{}: {err}; build the capsule first, as this bench's module docs show",
            path.display()
        )
    });
    let artifact = Arc::new(EdgeArtifact::from_bytes(&wasm).expect("the capsule loads"));
    let gateway = EdgeGateway::new(artifact, Router::new().fallback(|| async { "origin" }))
        .with_kv(Arc::new(
            InMemoryEdgeKv::new().with("motd", "The orchard opens at nine."),
        ));

    // One untimed round, so `--requests 0` holds every one-time cost.
    for (index, (uri, lane)) in REQUESTS
        .iter()
        .chain(REQUESTS.iter().cycle().take(requests))
        .enumerate()
    {
        let mut request = http::Request::builder().uri(*uri);
        for (name, value) in HEADERS {
            request = request.header(*name, *value);
        }
        let request = request.body(Body::empty()).expect("a valid request");
        let response = futures::executor::block_on(gateway.handle(request));
        assert_eq!(
            response.extensions().get::<Lane>(),
            Some(lane),
            "request {index} ({uri}) took the wrong lane"
        );
        black_box(response);
    }
}
