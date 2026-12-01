//! Sends outbound webhook requests through the framework HTTP client to a real
//! HTTP receiver, so the per-delivery transport cost can be profiled.
//!
//! `deliver_webhook_job` sends every delivery with `.ssrf_safe()`: it resolves
//! the subscriber's host, checks every address against the SSRF deny-list, and
//! pins the request to the checked set. The pin is what the `pinned` path below
//! exercises. `ssrf_safe()` itself cannot reach a receiver in this process,
//! because the deny-list refuses loopback, so the bench pins with
//! [`RequestBuilder::pin_to`] instead. Both go through the same pinned send
//! (`build_oneshot_client` with `resolve_to_addrs` and no redirects). What
//! `ssrf_safe()` adds on top (a `getaddrinfo` lookup and the address check) is
//! not measured here.
//!
//! Each iteration POSTs a 1 KiB JSON event with the five headers
//! `deliver_webhook_job` sets (content type, the `t=…,v1=…` signature and the
//! three Standard Webhooks headers) and reads the receiver's `200 OK`. The
//! receiver is an axum router on the same current-thread runtime, so its cost
//! is in the profile too; it is the same in both paths.
//!
//! - `--path pinned`: `client.post(url).pin_to(addr)`, the send a webhook
//!   delivery makes. (Delivery also scopes the circuit breaker to the host,
//!   which is crate-private and not measured here.)
//! - `--path plain`: `client.post(url)`, the pooled send every other outbound
//!   call makes. The reference floor.
//!
//! Plain HTTP only. A subscriber on `https` adds a TLS handshake to every
//! request that opens a new connection, which this bench does not measure.
//!
//! ```sh
//! cargo build --release -p autumn-web --bench webhook_send
//! BIN=$(find target/release/deps -maxdepth 1 -name "webhook_send-*" -type f ! -name "*.d")
//!
//! # Instruction profile, marginal per request (two runs, subtracted).
//! valgrind --tool=callgrind --callgrind-out-file=cg0.out "$BIN" --iterations 0
//! valgrind --tool=callgrind --callgrind-out-file=cg.out  "$BIN" --iterations 500
//!
//! # Allocation profile (valgrind's built-in dhat tool).
//! valgrind --tool=dhat --dhat-out-file=dhat-base.json "$BIN" --iterations 0
//! valgrind --tool=dhat --dhat-out-file=dhat-run.json  "$BIN" --iterations 200
//!
//! # Syscalls per request.
//! strace -f -c "$BIN" --iterations 500
//! ```
//!
//! `--iterations N` sends N requests after a fixed 20-request warm-up. The
//! default path is `pinned`.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};

use autumn_web::http::Client;

static RECEIVED: AtomicU64 = AtomicU64::new(0);

/// A 1 KiB event body, shaped like an order webhook.
fn event_body() -> String {
    let items: Vec<serde_json::Value> = (0..8)
        .map(|i| {
            serde_json::json!({
                "sku": format!("SKU-{i:05}"),
                "name": format!("Item number {i}"),
                "quantity": i + 1,
                "unit_price_cents": 1299 + i * 100,
            })
        })
        .collect();
    serde_json::json!({
        "type": "order.created",
        "id": "evt_01JD4Y8B3K6Q2W9X7Z5M1N0P4R",
        "created_at": "2026-12-01T09:30:00Z",
        "data": {
            "order_id": "ord_8f2c1a9e",
            "customer": { "id": "cus_51f0", "email": "buyer@example.com" },
            "currency": "USD",
            "items": items,
        },
    })
    .to_string()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Path {
    Pinned,
    Plain,
}

async fn send_one(client: &Client, path: Path, addr: SocketAddr, body: &str, i: u64) {
    let request = match path {
        Path::Pinned => client
            .post(format!("http://hooks.receiver.test:{}/hook", addr.port()))
            .pin_to(addr),
        Path::Plain => client.post(format!("http://{addr}/hook")),
    };
    let timestamp = 1_764_581_400 + i;
    let response = request
        .header("Autumn-Signature", format!("t={timestamp},v1={:064x}", i))
        .header("Content-Type", "application/json")
        .header("webhook-id", format!("7d0b5b4e-3f2a-4c1d-9e8f-{i:012x}"))
        .header(
            "webhook-signature",
            "v1,K5oZfzN95Z9UVu1EsfQmfVNQhnkZ2pj9o9NDN/H/pI4=",
        )
        .header("webhook-timestamp", timestamp.to_string())
        .text_body(body.to_owned())
        .send()
        .await
        .expect("the receiver answers");
    assert!(response.is_success(), "the receiver returns 200");
}

fn arg(name: &str) -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn main() {
    let iterations: u64 = arg("--iterations")
        .and_then(|v| v.parse().ok())
        .unwrap_or(500);
    let path = match arg("--path").as_deref() {
        None | Some("pinned") => Path::Pinned,
        Some("plain") => Path::Plain,
        Some(other) => panic!("unknown --path {other}: use pinned or plain"),
    };

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build tokio runtime");

    rt.block_on(async {
        let receiver = axum::Router::new().route(
            "/hook",
            axum::routing::post(|body: String| async move {
                std::hint::black_box(&body);
                RECEIVED.fetch_add(1, Ordering::SeqCst);
                "ok"
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the receiver");
        let addr = listener.local_addr().expect("receiver address");
        tokio::spawn(async move {
            axum::serve(listener, receiver)
                .await
                .expect("receiver runs");
        });

        let client = Client::new();
        let body = event_body();
        for i in 0..20 {
            send_one(&client, path, addr, &body, i).await;
        }
        for i in 0..iterations {
            send_one(&client, path, addr, &body, 20 + i).await;
        }
    });

    let received = RECEIVED.load(Ordering::SeqCst);
    assert_eq!(
        received,
        iterations + 20,
        "every request reached the receiver"
    );
    println!("delivered {received} webhooks");
}
