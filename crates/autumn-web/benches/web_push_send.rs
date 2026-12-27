//! Sends Web Push notifications through [`WebPush::send`] to an in-process push
//! service, so the cost of one notification can be profiled.
//!
//! The population is 60 users with two devices each. Three quarters of the
//! devices subscribe at Google's push service, the rest at Mozilla's and
//! Apple's, so a few origins serve every message. That is the shape every app
//! sees: the browser vendor runs the push service.
//!
//! Each iteration is one `push.send(user, &message)`: the store lookup, then
//! for each of the two devices the RFC 8291 encryption, the RFC 8292 VAPID
//! header and an HTTP `POST`.
//!
//! The framework's own transport refuses loopback addresses, so the bench
//! brings a [`PushTransport`] that posts the same request with the framework's
//! HTTP client to a receiver in this process. The receiver runs on the same
//! current-thread runtime, so its cost is in the profile too. DNS, the address
//! check and TLS are not measured.
//!
//! ```sh
//! cargo build --release -p autumn-web --bench web_push_send
//! BIN=$(find target/release/deps -maxdepth 1 -name "web_push_send-*" -type f ! -name "*.d")
//!
//! # Instruction profile, marginal per send (two runs, subtracted).
//! valgrind --tool=callgrind --callgrind-out-file=cg0.out "$BIN" --sends 0
//! valgrind --tool=callgrind --callgrind-out-file=cg.out  "$BIN" --sends 200
//!
//! # Allocation profile (valgrind's built-in dhat tool).
//! valgrind --tool=dhat --dhat-out-file=dhat-base.json "$BIN" --sends 0
//! valgrind --tool=dhat --dhat-out-file=dhat-run.json  "$BIN" --sends 200
//! ```
//!
//! `--sends N` runs N sends after a fixed 10-send warm-up. The default is 200.

use std::sync::atomic::{AtomicU64, Ordering};

use autumn_web::http::Client;
use autumn_web::push::transport::PushTransportFuture;
use autumn_web::push::{
    BrowserSubscription, MemoryPushSubscriptionStore, PushError, PushMessage, PushRequest,
    PushTransport, SubscriptionKeys, VapidKey, WebPush,
};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

const USERS: u64 = 60;
const DEVICES_PER_USER: u64 = 2;
const WARM_UP: u64 = 10;

static RECEIVED: AtomicU64 = AtomicU64::new(0);

/// Posts every push request to the receiver in this process.
struct LoopbackTransport {
    client: Client,
    url: String,
}

impl PushTransport for LoopbackTransport {
    fn deliver<'a>(&'a self, request: &'a PushRequest) -> PushTransportFuture<'a> {
        Box::pin(async move {
            let mut post = self.client.post(&self.url);
            for (name, value) in &request.headers {
                post = post.header(name, value);
            }
            post.bytes_body(request.body.clone())
                .send()
                .await
                .map(|response| response.status().as_u16())
                .map_err(|e| PushError::Transport(e.to_string()))
        })
    }
}

/// A fixed, valid P-256 key per `seed`, so every run does the same work.
fn key(seed: u8) -> VapidKey {
    VapidKey::from_base64url(&URL_SAFE_NO_PAD.encode([seed; 32])).expect("a valid scalar")
}

fn subscription(device: u64) -> BrowserSubscription {
    let origin = match device % 8 {
        0..=5 => "https://fcm.googleapis.com/fcm/send",
        6 => "https://updates.push.services.mozilla.com/wpush/v2",
        _ => "https://web.push.apple.com",
    };
    let seed = u8::try_from(device % 200).expect("below 200") + 1;
    BrowserSubscription {
        endpoint: format!("{origin}/dXNlci1kZXZpY2U:APA91b{device:0>120}"),
        keys: SubscriptionKeys {
            p256dh: key(seed).public_key_base64url(),
            auth: URL_SAFE_NO_PAD.encode([seed; 16]),
        },
    }
}

fn arg(name: &str) -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

async fn start_receiver() -> String {
    let service = axum::Router::new().route(
        "/push",
        axum::routing::post(|body: axum::body::Bytes| async move {
            std::hint::black_box(&body);
            RECEIVED.fetch_add(1, Ordering::SeqCst);
            axum::http::StatusCode::CREATED
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the receiver");
    let addr = listener.local_addr().expect("receiver address");
    tokio::spawn(async move {
        axum::serve(listener, service).await.expect("receiver runs");
    });
    format!("http://{addr}/push")
}

async fn run(sends: u64) {
    let transport = LoopbackTransport {
        client: Client::new(),
        url: start_receiver().await,
    };
    let push = WebPush::new(
        MemoryPushSubscriptionStore::new(),
        key(201),
        "mailto:ops@example.com",
        transport,
    );
    for device in 0..USERS * DEVICES_PER_USER {
        push.subscribe(format!("user:{}", device % USERS), &subscription(device))
            .await
            .expect("subscribe");
    }

    for i in 0..WARM_UP + sends {
        let message = PushMessage::new("New comment", "Someone replied to your post")
            .url(format!("/posts/{i}#comments"));
        let report = push
            .send(format!("user:{}", i % USERS), &message)
            .await
            .expect("send");
        assert_eq!(
            u64::try_from(report.delivered).expect("fits"),
            DEVICES_PER_USER,
            "both devices get the message"
        );
    }
}

fn main() {
    let sends: u64 = arg("--sends").and_then(|v| v.parse().ok()).unwrap_or(200);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build tokio runtime")
        .block_on(Box::pin(run(sends)));
    let received = RECEIVED.load(Ordering::SeqCst);
    assert_eq!(
        received,
        (WARM_UP + sends) * DEVICES_PER_USER,
        "every message reached the receiver"
    );
    println!("delivered {received} push messages");
}
