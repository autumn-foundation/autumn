//! An IPv6 client holds a whole /64 network, which is 2^64 addresses. A limit
//! "per client IP" must count that network as one client, or a new address for
//! each request gives a full bucket each time.

use autumn_web::config::AutumnConfig;
use autumn_web::security::{RateLimitConfig, RateLimitLayer};
use autumn_web::test::{TestApp, TestClient};
use autumn_web::{get, post, routes, throttle};
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use axum::{Router, body::Body};
use std::net::{IpAddr, SocketAddr};
use tower::ServiceExt;

/// The login route of the rate limiting guide.
#[post("/ipv6-prefix-login")]
#[throttle(limit = 5, per = "1h", key = "ip")]
async fn login() -> &'static str {
    "password checked"
}

#[get("/ipv6-prefix-global")]
async fn page() -> &'static str {
    "ok"
}

fn throttled_app() -> TestClient {
    let mut config = AutumnConfig::default();
    config.security.trusted_proxies.trust_forwarded_headers = true;
    config.security.trusted_proxies.trusted_hops = Some(0);
    TestApp::new().routes(routes![login]).config(config).build()
}

/// How many of the sign-in attempts, one from each address, reach the handler.
async fn attempts_that_run(client: &TestClient, addresses: &[String]) -> usize {
    let mut ran = 0;
    for address in addresses {
        let response = client
            .post("/ipv6-prefix-login")
            .header("X-Forwarded-For", address)
            .send()
            .await;
        if response.status == StatusCode::OK {
            ran += 1;
        } else {
            assert_eq!(response.status, StatusCode::TOO_MANY_REQUESTS);
        }
    }
    ran
}

/// A global limiter of one request per client, on a direct listener.
fn limited_router() -> Router {
    let config = RateLimitConfig {
        enabled: true,
        requests_per_second: 0.001,
        burst: 1,
        ..Default::default()
    };
    Router::new()
        .route("/", axum::routing::get(|| async { "ok" }))
        .layer(RateLimitLayer::from_config(&config))
}

async fn status_from_peer(app: &Router, peer: &str) -> StatusCode {
    let peer: IpAddr = peer.parse().expect("test address");
    let mut request = Request::new(Body::empty());
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::new(peer, 4000)));
    app.clone().oneshot(request).await.unwrap().status()
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn one_ipv6_network_gets_one_throttle_budget() {
    // The throttle registry is process-wide, and other tests clear it.
    let _throttle_lock = autumn_web::security::TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    autumn_web::security::__throttle_registry_reset();
    let client = throttled_app();

    let one_ipv4_host = vec!["198.51.100.7".to_owned(); 20];
    assert_eq!(attempts_that_run(&client, &one_ipv4_host).await, 5);

    let one_ipv6_network: Vec<String> = (1..=20)
        .map(|host| format!("2001:db8:1:2::{host:x}"))
        .collect();
    assert_eq!(
        attempts_that_run(&client, &one_ipv6_network).await,
        5,
        "a client that changes its address inside its own /64 passed the limit of 5"
    );

    // The next network is another client.
    let next_network = vec!["2001:db8:1:3::1".to_owned(); 20];
    assert_eq!(attempts_that_run(&client, &next_network).await, 5);
}

#[tokio::test]
async fn one_ipv6_network_gets_one_global_budget_on_a_direct_listener() {
    let app = limited_router();
    assert_eq!(status_from_peer(&app, "2001:db8:1:2::1").await, 200);
    assert_eq!(
        status_from_peer(&app, "2001:db8:1:2:ffff:ffff:ffff:ffff").await,
        429,
        "another address of the same /64 got a new bucket"
    );
    assert_eq!(status_from_peer(&app, "2001:db8:1:3::1").await, 200);
}

/// Only public IPv6 space is handed out one /64 to a client. In these ranges
/// one /64 holds many clients, so each address keeps its own bucket.
#[tokio::test]
async fn addresses_outside_public_ipv6_space_keep_a_bucket_each() {
    let app = limited_router();
    for peer in [
        // IPv4 clients of a dual-stack listener.
        "::ffff:198.51.100.7",
        "::ffff:198.51.100.8",
        // IPv4 clients behind NAT64.
        "64:ff9b::c633:6407",
        "64:ff9b::c633:6408",
        // Private networks, and the made-up addresses of iroh peers.
        "fd00:1:2:3::1",
        "fd00:1:2:3::2",
        "fe80::1",
        "fe80::2",
        "::1",
        "198.51.100.7",
        "198.51.100.8",
    ] {
        assert_eq!(status_from_peer(&app, peer).await, 200, "{peer}");
        assert_eq!(status_from_peer(&app, peer).await, 429, "{peer}");
    }
}

/// The limiter that `[security.rate_limit] enabled = true` mounts.
#[tokio::test]
async fn one_ipv6_network_gets_one_configured_budget() {
    let mut config = AutumnConfig::default();
    config.security.rate_limit.enabled = true;
    config.security.rate_limit.requests_per_second = 0.001;
    config.security.rate_limit.burst = 1;
    config.security.trusted_proxies.trust_forwarded_headers = true;
    config.security.trusted_proxies.trusted_hops = Some(0);
    let client = TestApp::new().routes(routes![page]).config(config).build();
    for (address, expected) in [
        ("2001:db8:1:2::1", 200),
        ("2001:db8:1:2::2", 429),
        ("2001:db8:1:3::1", 200),
    ] {
        client
            .get("/ipv6-prefix-global")
            .header("X-Forwarded-For", address)
            .send()
            .await
            .assert_status(expected);
    }
}
