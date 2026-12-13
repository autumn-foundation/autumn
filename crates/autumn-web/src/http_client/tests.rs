use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use reqwest::Method;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

use crate::config::RetryBudgetConfig;
use crate::deadline::{DEADLINE_HEADER, Deadline};
use crate::retry_budget::{RetryBudget, RetryBudgets, RetryKind};

use super::budget::{
    RetryGate, breaker_for_url, is_idempotent_method, is_iroh_url, is_retryable_status, url_host,
};
#[cfg(feature = "reporting")]
use super::capsule::{caller_headers, http_error_kind, rebuild_client_error};
use super::client::{Client, SharedThrottle, install_shared_throttle};
use super::error::ClientError;
use super::mock::{
    HttpMockRegistryExt, MockEntry, MockHandle, MockRegistry, MockSetupBuilder,
    SharedReqwestClient, outbound_blocked_for_replay,
};
use super::redirect::{
    is_sensitive_header, parse_retry_after, resolve_and_validate, validate_resolved_addrs,
};
use super::request::{RequestBuilder, SSRF_SAFE_MAX_REDIRECTS, set_referer};
use super::response::Response;
use super::retry_policy::{IDEMPOTENCY_KEY, RetryPolicy, retry_hint};
use super::send::{
    MAX_PINNED_CLIENTS, PinnedClients, SendOptions, send_one, serve_sim_host, throttle_accepts,
    throttle_host,
};
use super::ssrf::{is_blocked_ip, is_public_ip};
use super::trace::{
    add_current_request_id, client_attempt_span, inject_trace_context, log_request,
    trace_headers_to_send,
};

#[cfg(not(feature = "iroh"))]
#[tokio::test]
async fn an_iroh_url_needs_the_iroh_feature() {
    let url = "iroh://af06a3e3291714e4f356c19c9b15cd1951ec6e6662aa77be07547f289383341d/x";
    let error = Client::new()
        .get(url)
        .send()
        .await
        .expect_err("no iroh feature");
    assert!(
        matches!(&error, ClientError::Iroh(message) if message.contains("`iroh` feature")),
        "{error}"
    );
}

#[test]
fn a_relative_path_joins_an_iroh_base_url_and_an_iroh_url_stays_whole() {
    let id = "af06a3e3291714e4f356c19c9b15cd1951ec6e6662aa77be07547f289383341d";
    let client = Client::new().with_base_url(format!("iroh://{id}@127.0.0.1:7947/"));
    assert_eq!(
        client.get("/orders").url,
        format!("iroh://{id}@127.0.0.1:7947/orders")
    );
    assert_eq!(
        client.get(format!("IROH://{id}/x")).url,
        format!("IROH://{id}/x"),
        "the scheme is case-insensitive"
    );
    assert!(is_iroh_url("iroh://x") && !is_iroh_url("iroh:") && !is_iroh_url("https://x"));
}

/// Issue #3068: a capsule replays a local throttle reject as the same
/// variant, so a handler that matches it takes the same branch.
#[cfg(feature = "reporting")]
#[test]
fn throttled_locally_round_trips_through_a_capsule() {
    let err = ClientError::ThrottledLocally {
        host: "api.example.com:8443".to_owned(),
    };
    let kind = http_error_kind(&err);
    assert_eq!(
        kind,
        crate::capsule::schema::HttpErrorKind::ThrottledLocally
    );
    match rebuild_client_error(Some(kind), err.to_string()) {
        ClientError::ThrottledLocally { host } => assert_eq!(host, "api.example.com:8443"),
        other => panic!("rebuilt as {other:?}"),
    }
}

/// Codex review on #3222: two different opaque header values record
/// different text, and a text value cannot look like bytes.
#[cfg(feature = "reporting")]
#[test]
fn opaque_header_values_record_without_collision() {
    let recorded = |value: HeaderValue| {
        let mut builder = Client::new().get("http://example.test/");
        builder.extra_headers.insert("x-sig", value);
        caller_headers(&builder).remove(0).1
    };
    let first = recorded(HeaderValue::from_bytes(b"a\xfe").expect("value"));
    let second = recorded(HeaderValue::from_bytes(b"a\xff").expect("value"));
    assert_ne!(first, second);
    assert_eq!(recorded(HeaderValue::from_static("plain")), "plain");
    let look_alike = recorded(HeaderValue::from_static("[bytes] a\\xfe"));
    assert_ne!(look_alike, first);
}

/// Issue #3071: a capsule replays an injected fault as the same variant.
#[cfg(feature = "reporting")]
#[test]
fn fault_injected_round_trips_through_a_capsule() {
    let err = ClientError::FaultInjected("fault injection: injected http error".to_owned());
    let kind = http_error_kind(&err);
    assert_eq!(kind, crate::capsule::schema::HttpErrorKind::FaultInjected);
    match rebuild_client_error(Some(kind), err.to_string()) {
        ClientError::FaultInjected(text) => {
            assert_eq!(text, "fault injection: injected http error");
        }
        other => panic!("rebuilt as {other:?}"),
    }
}

/// Regression (#3068 review): a local throttle reject says nothing about
/// the host, so it must not count as a circuit-breaker failure.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn throttled_calls_do_not_open_the_circuit_breaker() {
    let _lock = crate::circuit_breaker::TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::circuit_breaker::global_registry().clear();

    // 429 is a reject for the throttle, but a success for the breaker.
    let app = axum::Router::new().route(
        "/x",
        axum::routing::get(|| async { axum::http::StatusCode::TOO_MANY_REQUESTS }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let mut config = HttpClientConfig::default();
    config.adaptive_throttle.enabled = true;
    let client = Client::from_config(&config);
    let url = format!("http://{addr}/x");
    let mut throttled = 0;
    for _ in 0..200 {
        match client.get(&url).no_retry().send().await {
            Err(ClientError::ThrottledLocally { .. }) => throttled += 1,
            Ok(r) => assert_eq!(r.status().as_u16(), 429),
            Err(e) => panic!("unexpected error: {e}"),
        }
    }
    assert!(
        throttled > 50,
        "the throttle must reject locally: {throttled}"
    );
    let breaker = crate::circuit_breaker::global_registry().get_or_create(
        &addr.to_string(),
        crate::circuit_breaker::CircuitBreakerPolicy::default(),
    );
    assert_eq!(
        breaker.state(),
        crate::circuit_breaker::CircuitState::Closed,
        "local rejects must not open the breaker"
    );
    crate::circuit_breaker::global_registry().clear();
}

/// Regression (#3183 review): a `state_initializer` that replaces the
/// config after boot gets one shared throttle for the new settings.
#[test]
fn from_state_shares_a_throttle_built_from_the_effective_config() {
    let state = crate::AppState::for_test();
    let boot = HttpClientConfig::default();
    install_shared_throttle(&state, &boot);
    assert!(state.extension::<SharedThrottle>().is_none(), "off at boot");
    assert!(Client::from_state(&state).throttle.is_none());

    let mut replaced = crate::config::HttpConfig::default();
    replaced.client.adaptive_throttle.enabled = true;
    state.insert_extension(replaced.clone());
    let a = Client::from_state(&state)
        .throttle
        .expect("on after replace");
    let b = Client::from_state(&state)
        .throttle
        .expect("on after replace");
    assert!(Arc::ptr_eq(&a, &b), "clients share one throttle");

    replaced.client.adaptive_throttle.k = 3.0;
    state.insert_extension(replaced.clone());
    let c = Client::from_state(&state).throttle.expect("still on");
    assert!(!Arc::ptr_eq(&a, &c), "new settings build a new throttle");

    replaced.client.adaptive_throttle.enabled = false;
    state.insert_extension(replaced);
    assert!(Client::from_state(&state).throttle.is_none(), "off again");
}

/// A `state_initializer` that replaces the config after boot gets retry
/// budgets built from the new settings, shared by all clients.
#[test]
fn from_state_rebuilds_the_retry_budgets_when_their_config_changes() {
    let state = crate::AppState::for_test();
    let mut config = crate::config::HttpConfig::default();
    state.insert_extension(config.clone());
    let a = Client::from_state(&state).retry.budgets.expect("on");
    let b = Client::from_state(&state).retry.budgets.expect("on");
    assert!(Arc::ptr_eq(&a, &b), "clients share one set of budgets");

    config.client.retry_budget.capacity = 50;
    state.insert_extension(config.clone());
    let c = Client::from_state(&state).retry.budgets.expect("still on");
    assert!(!Arc::ptr_eq(&a, &c), "new settings build new budgets");
    assert!((c.for_host("h:80").available() - 50.0).abs() < f64::EPSILON);

    config.client.retry_budget.enabled = false;
    state.insert_extension(config);
    assert!(Client::from_state(&state).retry.budgets.is_none(), "off");
}

/// Regression (#3183 review): concurrent first calls after a config
/// change share one throttle.
#[test]
fn concurrent_first_calls_share_one_throttle() {
    let state = crate::AppState::for_test();
    let mut config = crate::config::HttpConfig::default();
    config.client.adaptive_throttle.enabled = true;
    state.insert_extension(config);
    let throttles: Vec<_> = std::thread::scope(|scope| {
        // Spawn all threads before the first join, so the calls overlap.
        let mut handles = Vec::with_capacity(8);
        for _ in 0..8 {
            handles.push(scope.spawn(|| Client::from_state(&state).throttle.expect("on")));
        }
        handles
            .into_iter()
            .map(|h| h.join().expect("thread"))
            .collect()
    });
    assert!(
        throttles.iter().all(|t| Arc::ptr_eq(t, &throttles[0])),
        "every client must share the one throttle"
    );
}

/// Regression (#3183 review): a response whose body fails to arrive is
/// a transport error for the throttle, not an accept.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn a_truncated_body_is_not_an_accept() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let _lock = crate::circuit_breaker::TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::circuit_breaker::global_registry().clear();

    // A server that sends a 200 head with a 100-byte length, 3 bytes of
    // body, then closes.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut buf = [0_u8; 1024];
            let _ = socket.read(&mut buf).await;
            let _ = socket
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\nabc")
                .await;
            drop(socket);
        }
    });

    let mut config = HttpClientConfig::default();
    config.adaptive_throttle.enabled = true;
    let client = Client::from_config(&config);
    let url = format!("http://{addr}/x");
    for _ in 0..20 {
        let res = client.get(&url).no_retry().send().await;
        assert!(
            matches!(
                res,
                Err(ClientError::Request(_) | ClientError::ThrottledLocally { .. })
            ),
            "a truncated body is an error: {res:?}"
        );
    }
    let throttle = client.throttle.as_ref().expect("on");
    assert!(
        throttle.reject_probability(&addr.to_string(), crate::time::ambient_instant()) > 0.5,
        "truncated bodies must count as rejects"
    );
    crate::circuit_breaker::global_registry().clear();
}

#[test]
fn throttle_host_keeps_an_explicit_port() {
    assert_eq!(
        throttle_host("https://a.example/x").as_deref(),
        Some("a.example")
    );
    assert_eq!(
        throttle_host("http://a.example:8080/x").as_deref(),
        Some("a.example:8080")
    );
    assert_eq!(throttle_host("not a url"), None);
    assert!(throttle_accepts(200) && throttle_accepts(500));
    assert!(!throttle_accepts(429) && !throttle_accepts(503));
}
use crate::config::HttpClientConfig;

#[test]
fn client_constructs_with_defaults() {
    let client = Client::new();
    assert!(client.alias.is_none());
    assert!(client.base_url.is_none());
    assert_eq!(client.retry_policy.max_retries, 3);
}

#[test]
fn request_builder_fluent_api_compiles() {
    let client = Client::new();
    let _builder = client
        .post("https://example.com/api")
        .header("x-api-key", "secret")
        .json(&serde_json::json!({"key": "value"}))
        .retries(2);
}

#[test]
fn response_accessors_work() {
    let payload = serde_json::json!({"id": 42, "name": "Alice"});
    let body = serde_json::to_vec(&payload).unwrap();
    let resp = Response {
        status: reqwest::StatusCode::OK,
        headers: HeaderMap::new(),
        body: Bytes::from(body),
        url: None,
    };
    assert_eq!(resp.status().as_u16(), 200);
    assert!(resp.is_success());
}

#[test]
fn response_json_deserialises() {
    #[derive(serde::Deserialize, PartialEq, Debug)]
    struct User {
        id: i32,
        name: String,
    }
    let payload = serde_json::json!({"id": 1, "name": "Bob"});
    let resp = Response {
        status: reqwest::StatusCode::OK,
        headers: HeaderMap::new(),
        body: Bytes::from(serde_json::to_vec(&payload).unwrap()),
        url: None,
    };
    let user: User = resp.json().unwrap();
    assert_eq!(user.id, 1);
    assert_eq!(user.name, "Bob");
}

#[test]
fn response_text_returns_string() {
    let resp = Response {
        status: reqwest::StatusCode::OK,
        headers: HeaderMap::new(),
        body: Bytes::from_static(b"hello world"),
        url: None,
    };
    assert_eq!(resp.text(), "hello world");
}

#[test]
fn response_bytes_returns_raw() {
    let resp = Response {
        status: reqwest::StatusCode::CREATED,
        headers: HeaderMap::new(),
        body: Bytes::from_static(b"\x00\x01\x02"),
        url: None,
    };
    assert_eq!(resp.bytes(), Bytes::from_static(b"\x00\x01\x02"));
}

#[test]
fn config_deserialises_from_toml() {
    // Simulate the [http.client] section as it appears in autumn.toml.
    let toml = r#"
            [client]
            timeout_secs = 60
            max_retries = 5
            [client.base_urls]
            stripe = "https://api.stripe.com"
            sendgrid = "https://api.sendgrid.com"
        "#;
    let http_cfg: crate::config::HttpConfig = toml::from_str(toml).unwrap();
    let config = &http_cfg.client;
    assert_eq!(config.timeout_secs, 60);
    assert_eq!(config.max_retries, 5);
    assert_eq!(
        config.base_urls.get("stripe").map(String::as_str),
        Some("https://api.stripe.com")
    );
    assert_eq!(
        config.base_urls.get("sendgrid").map(String::as_str),
        Some("https://api.sendgrid.com")
    );
}

#[test]
fn config_has_correct_defaults() {
    let config = HttpClientConfig::default();
    assert_eq!(config.timeout_secs, 30);
    assert_eq!(config.max_retries, 3);
    assert!(config.base_urls.is_empty());
}

#[test]
fn idempotent_method_classification() {
    assert!(is_idempotent_method(&Method::GET));
    assert!(is_idempotent_method(&Method::HEAD));
    assert!(is_idempotent_method(&Method::PUT));
    assert!(is_idempotent_method(&Method::DELETE));
    assert!(is_idempotent_method(&Method::OPTIONS));
    assert!(is_idempotent_method(&Method::TRACE));
    assert!(!is_idempotent_method(&Method::POST));
    assert!(!is_idempotent_method(&Method::PATCH));
}

#[test]
fn retryable_status_classification() {
    assert!(is_retryable_status(502));
    assert!(is_retryable_status(503));
    assert!(is_retryable_status(504));
    assert!(!is_retryable_status(200));
    assert!(!is_retryable_status(400));
    assert!(!is_retryable_status(404));
    assert!(!is_retryable_status(500));
    assert!(!is_retryable_status(429));
}

#[test]
fn retry_after_header_parsing() {
    let mut headers = HeaderMap::new();
    headers.insert(
        reqwest::header::HeaderName::from_static("retry-after"),
        HeaderValue::from_static("5"),
    );
    assert_eq!(parse_retry_after(&headers), Some(Duration::from_secs(5)));

    let empty = HeaderMap::new();
    assert_eq!(parse_retry_after(&empty), None);
}

#[test]
fn sensitive_header_detection() {
    assert!(is_sensitive_header("authorization"));
    assert!(is_sensitive_header("Authorization"));
    assert!(is_sensitive_header("AUTHORIZATION"));
    assert!(is_sensitive_header("cookie"));
    assert!(is_sensitive_header("set-cookie"));
    assert!(!is_sensitive_header("content-type"));
    assert!(!is_sensitive_header("x-api-key"));
}

#[tokio::test]
async fn mock_registry_captures_calls() {
    let registry = Arc::new(MockRegistry::new());
    let call_count = Arc::new(AtomicUsize::new(0));

    registry.register(MockEntry {
        method: Some(Method::POST),
        path: "/charges".to_owned(),
        alias: Some("stripe".to_owned()),
        status: 200,
        body: Some(serde_json::json!({"id": "ch_123"})),
        call_count: call_count.clone(),
    });

    let client = Client::new().with_mock(registry).named("stripe");

    let resp = client
        .post("https://api.stripe.com/charges")
        .json(&serde_json::json!({"amount": 1000}))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status().as_u16(), 200);
    let body: serde_json::Value = resp.json().unwrap();
    assert_eq!(body["id"], "ch_123");
    assert_eq!(call_count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn mock_handle_expect_called_passes() {
    let registry = Arc::new(MockRegistry::new());
    let call_count = Arc::new(AtomicUsize::new(0));

    registry.register(MockEntry {
        method: Some(Method::GET),
        path: "/users/1".to_owned(),
        alias: None,
        status: 200,
        body: Some(serde_json::json!({"name": "Alice"})),
        call_count: call_count.clone(),
    });

    let handle = MockHandle {
        alias: "test".to_owned(),
        method: "GET".to_owned(),
        path: "/users/1".to_owned(),
        call_count: call_count.clone(),
    };

    let client = Client::new().with_mock(registry);
    client
        .get("https://api.example.com/users/1")
        .send()
        .await
        .unwrap();

    handle.expect_called(1);
    assert_eq!(handle.call_count(), 1);
}

#[tokio::test]
async fn mock_matches_by_path_suffix() {
    let registry = Arc::new(MockRegistry::new());
    let call_count = Arc::new(AtomicUsize::new(0));

    registry.register(MockEntry {
        method: Some(Method::POST),
        path: "/v1/charges".to_owned(),
        alias: None,
        status: 201,
        body: Some(serde_json::json!({"created": true})),
        call_count: call_count.clone(),
    });

    let client = Client::new().with_mock(registry);
    let resp = client
        .post("https://api.stripe.com/v1/charges")
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status().as_u16(), 201);
    assert_eq!(call_count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn no_mock_error_when_unmatched() {
    let registry = Arc::new(MockRegistry::new());
    let client = Client::new().with_mock(registry);
    let result = client.post("https://api.example.com/unknown").send().await;
    assert!(matches!(result, Err(ClientError::NoMock(_, _))));
}

#[tokio::test]
async fn mock_setup_builder_registers_entry() {
    let registry = Arc::new(MockRegistry::new());
    let builder = MockSetupBuilder {
        registry: registry.clone(),
        alias: "myservice".to_owned(),
        method: None,
        path: None,
    };

    let handle = builder
        .post("/api/resource")
        .respond_with(201, serde_json::json!({"ok": true}));

    let client = Client::new().with_mock(registry).named("myservice");
    client
        .post("https://myservice.example.com/api/resource")
        .send()
        .await
        .unwrap();

    handle.expect_called(1);
}

#[test]
fn client_from_config() {
    let config = HttpClientConfig {
        timeout_secs: 10,
        max_retries: 1,
        max_retry_after_secs: 10,
        max_backoff_ms: 20_000,
        base_urls: std::collections::HashMap::new(),
        ..HttpClientConfig::default()
    };
    let client = Client::from_config(&config);
    assert_eq!(client.retry_policy.max_retries, 1);
}

#[test]
fn named_client_preserves_mock_registry() {
    let registry = Arc::new(MockRegistry::new());
    let client = Client::new().with_mock(registry);
    let named = client.named("stripe");
    assert!(named.mock.is_some());
    assert_eq!(named.alias.as_deref(), Some("stripe"));
}

#[test]
fn base_url_prepended_to_relative_path() {
    let client = Client::new();
    let client = client.with_base_url("https://api.stripe.com");
    let builder = client.post("/v1/charges");
    assert_eq!(builder.url, "https://api.stripe.com/v1/charges");
}

#[test]
fn absolute_url_bypasses_base_url() {
    let client = Client::new().with_base_url("https://ignored.example.com");
    let builder = client.get("https://actual.example.com/path");
    assert_eq!(builder.url, "https://actual.example.com/path");
}

#[test]
fn retry_override_per_request() {
    let client = Client::new(); // default: 3 retries
    let builder = client.get("https://example.com").retries(0);
    assert_eq!(builder.retry_policy.max_retries, 0);

    let no_retry = client.get("https://example.com").no_retry();
    assert_eq!(no_retry.retry_policy.max_retries, 0);
}

#[tokio::test]
async fn client_extracts_from_state() {
    use axum::extract::FromRequestParts;
    let state = crate::AppState::for_test();
    let mut parts = axum::http::Request::new(axum::body::Body::empty())
        .into_parts()
        .0;
    let client = Client::from_request_parts(&mut parts, &state)
        .await
        .unwrap();
    assert!(client.mock.is_none());
    assert!(client.alias.is_none());
}

#[test]
fn mock_registry_ext_round_trips_through_state() {
    let registry = Arc::new(MockRegistry::new());
    let ext = HttpMockRegistryExt(registry);
    let state = crate::AppState::for_test();
    state.insert_extension(ext);
    let retrieved = state.extension::<HttpMockRegistryExt>();
    assert!(retrieved.is_some());
}

#[test]
fn named_client_resolves_base_url_from_config() {
    let mut base_urls = std::collections::HashMap::new();
    base_urls.insert("stripe".to_owned(), "https://api.stripe.com".to_owned());
    let config = HttpClientConfig {
        timeout_secs: 30,
        max_retries: 3,
        max_retry_after_secs: 10,
        max_backoff_ms: 20_000,
        base_urls,
        ..HttpClientConfig::default()
    };
    let client = Client::from_config(&config);
    let stripe = client.named("stripe");
    assert_eq!(stripe.base_url.as_deref(), Some("https://api.stripe.com"));
    assert_eq!(stripe.alias.as_deref(), Some("stripe"));

    // Unknown alias falls back to client-level base_url (None in this case).
    let other = client.named("sendgrid");
    assert!(other.base_url.is_none());
}

// The breaker is keyed by the expanded destination, not the alias passed to `post`/`get`.
#[test]
fn breaker_scoped_keys_by_resolved_url_not_alias() {
    // `breaker_for_url` creates an entry in the global registry, and other tests assert
    // that a host has none.
    let _lock = crate::circuit_breaker::TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let mut base_urls = std::collections::HashMap::new();
    base_urls.insert(
        "hook-service".to_owned(),
        "http://mock-receiver/base".to_owned(),
    );
    let config = HttpClientConfig {
        timeout_secs: 30,
        max_retries: 3,
        max_retry_after_secs: 10,
        max_backoff_ms: 20_000,
        base_urls,
        ..HttpClientConfig::default()
    };
    let client = Client::from_config(&config);

    let req = client
        .named("hook-service")
        .post("hook-service")
        .ssrf_safe()
        .breaker_scoped();
    assert_eq!(req.url, "http://mock-receiver/base/hook-service");
    assert!(req.breaker_scoped);

    // The bare alias would neither parse as a URL nor name the real host.
    assert!(url::Url::parse("hook-service").is_err());
    let breaker = breaker_for_url(None, &req.url);
    assert_eq!(breaker.name(), "mock-receiver");

    crate::circuit_breaker::global_registry().clear();
}

// No listener needed: `send_ssrf_safe` refuses loopback before dialing, and the breaker
// must count that refusal as it would a 5xx.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn breaker_scoped_custom_path_trips_and_fails_fast() {
    let _lock = crate::circuit_breaker::TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::circuit_breaker::global_registry().clear();

    let mut rc = crate::config::ResilienceConfig::default();
    rc.circuit_breaker.defaults.failure_ratio_threshold = Some(0.5);
    rc.circuit_breaker.defaults.minimum_sample_count = Some(3);
    rc.circuit_breaker.defaults.open_duration_secs = Some(10);
    let client = Client {
        resilience_config: Some(Arc::new(rc)),
        ..Client::new()
    };

    let url = "http://127.0.0.1:1/blocked";

    for _ in 0..3 {
        let res = client.post(url).ssrf_safe().breaker_scoped().send().await;
        assert!(
            matches!(res, Err(ClientError::SsrfBlocked(_))),
            "expected SsrfBlocked, got {res:?}"
        );
    }

    // `CircuitBreakerOpen` rather than `SsrfBlocked` proves `send_custom` never ran.
    let res = client.post(url).ssrf_safe().breaker_scoped().send().await;
    assert!(matches!(res, Err(ClientError::CircuitBreakerOpen)));

    crate::circuit_breaker::global_registry().clear();
}

/// Regression (#3183 review): a fail-fast `CircuitBreakerOpen` call on
/// the breaker-scoped custom path never reaches the host, so the
/// throttle must not count it.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn open_breaker_calls_are_not_charged_to_the_throttle() {
    let _lock = crate::circuit_breaker::TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::circuit_breaker::global_registry().clear();

    let mut rc = crate::config::ResilienceConfig::default();
    rc.circuit_breaker.defaults.failure_ratio_threshold = Some(0.5);
    rc.circuit_breaker.defaults.minimum_sample_count = Some(3);
    rc.circuit_breaker.defaults.open_duration_secs = Some(10);
    let rc = Arc::new(rc);
    let url = "http://127.0.0.1:1/blocked";

    // Trip the breaker with a client that has no throttle.
    let plain = Client {
        resilience_config: Some(Arc::clone(&rc)),
        ..Client::new()
    };
    for _ in 0..3 {
        let _ = plain.post(url).ssrf_safe().breaker_scoped().send().await;
    }

    let throttle = Arc::new(crate::admission::AdaptiveThrottle::new(
        2.0,
        Duration::from_secs(120),
    ));
    let throttled = Client {
        resilience_config: Some(rc),
        throttle: Some(Arc::clone(&throttle)),
        ..Client::new()
    };
    for _ in 0..50 {
        let res = throttled
            .post(url)
            .ssrf_safe()
            .breaker_scoped()
            .send()
            .await;
        assert!(
            matches!(res, Err(ClientError::CircuitBreakerOpen)),
            "an open breaker fails fast, not through the throttle: {res:?}"
        );
    }
    assert!(
        throttle.reject_probability("127.0.0.1:1", crate::time::ambient_instant()) < f64::EPSILON,
        "fail-fast calls must not be counted"
    );
    crate::circuit_breaker::global_registry().clear();
}

// A mocked failure must not open the global breaker for a host another test reuses.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn breaker_scoped_bypassed_for_mocked_client() {
    let _lock = crate::circuit_breaker::TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::circuit_breaker::global_registry().clear();

    let registry = Arc::new(MockRegistry::new());
    let mock = MockSetupBuilder {
        registry: registry.clone(),
        alias: "http://mock-receiver/hook".to_owned(),
        method: None,
        path: None,
    }
    .post("/hook")
    .respond_with(500, serde_json::json!({ "error": "down" }));
    let client = Client::new().with_mock(registry);

    // Enough failures to trip a real breaker at default thresholds.
    for _ in 0..12 {
        let res = client
            .named("http://mock-receiver/hook")
            .post("http://mock-receiver/hook")
            .ssrf_safe()
            .breaker_scoped()
            .send()
            .await;
        let res = res.expect("a mocked client must never see CircuitBreakerOpen");
        assert_eq!(res.status().as_u16(), 500);
    }
    mock.expect_called(12);

    assert!(
        crate::circuit_breaker::global_registry()
            .all_breakers()
            .iter()
            .all(|b| b.name() != "mock-receiver"),
        "a mocked send must never create a real breaker entry"
    );

    crate::circuit_breaker::global_registry().clear();
}

// With no `HttpConfig` extension, `AutumnConfig.http` is used.
#[tokio::test]
async fn client_extracts_from_autumn_config_in_state() {
    use axum::extract::FromRequestParts;
    let mut cfg = crate::config::AutumnConfig::default();
    cfg.http.client.max_retries = 7;
    let state = crate::AppState::for_test();
    state.insert_extension(cfg);

    let mut parts = axum::http::Request::new(axum::body::Body::empty())
        .into_parts()
        .0;
    let client = Client::from_request_parts(&mut parts, &state)
        .await
        .unwrap();
    assert_eq!(client.retry_policy.max_retries, 7);
}

// An empty body, not JSON `null`.
#[tokio::test]
async fn respond_with_status_produces_empty_body() {
    let registry = Arc::new(MockRegistry::new());
    let builder = MockSetupBuilder {
        registry: registry.clone(),
        alias: "svc".to_owned(),
        method: None,
        path: None,
    };
    let _handle = builder.delete("/items/1").respond_with_status(204);

    let client = Client::new().with_mock(registry).named("svc");
    let resp = client
        .delete("https://svc.example.com/items/1")
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status().as_u16(), 204);
    assert_eq!(
        resp.bytes(),
        bytes::Bytes::new(),
        "body must be empty, not \"null\""
    );
}

#[test]
fn retry_after_http_date_parsing() {
    let mut headers = HeaderMap::new();
    // A date far in the future to ensure the computed seconds > 0.
    headers.insert(
        reqwest::header::HeaderName::from_static("retry-after"),
        HeaderValue::from_static("Tue, 01 Jan 2030 00:00:00 GMT"),
    );
    let duration = parse_retry_after(&headers);
    assert!(duration.is_some(), "should parse HTTP-date Retry-After");
    assert!(
        duration.unwrap().as_secs() > 0,
        "future date should yield positive delay"
    );
}

#[test]
fn retry_after_past_http_date_is_zero() {
    let mut headers = HeaderMap::new();
    headers.insert(
        reqwest::header::HeaderName::from_static("retry-after"),
        HeaderValue::from_static("Sun, 06 Nov 1994 08:49:37 GMT"),
    );
    assert_eq!(parse_retry_after(&headers), Some(Duration::ZERO));
    headers.insert(
        reqwest::header::HeaderName::from_static("retry-after"),
        HeaderValue::from_static("soon"),
    );
    assert_eq!(parse_retry_after(&headers), None);
}

#[tokio::test]
async fn non_idempotent_post_no_retry() {
    let registry = Arc::new(MockRegistry::new());
    let call_count = Arc::new(AtomicUsize::new(0));
    registry.register(MockEntry {
        method: Some(Method::POST),
        path: "/endpoint".to_owned(),
        alias: None,
        status: 503,
        body: None,
        call_count: call_count.clone(),
    });

    // POST is not retried by default.
    let client = Client::new().with_mock(registry);
    let resp = client
        .post("https://example.com/endpoint")
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status().as_u16(), 503);
    assert_eq!(call_count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn mock_strips_query_from_url_before_matching() {
    let registry = Arc::new(MockRegistry::new());
    let call_count = Arc::new(AtomicUsize::new(0));
    registry.register(MockEntry {
        method: Some(Method::GET),
        path: "/v1/charges".to_owned(),
        alias: None,
        status: 200,
        body: Some(serde_json::json!({"ok": true})),
        call_count: call_count.clone(),
    });

    // The URL has a query string; the mock is registered without one.
    let client = Client::new().with_mock(registry);
    let resp = client
        .get("https://api.stripe.com/v1/charges?expand[]=balance_transaction")
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status().as_u16(), 200);
    assert_eq!(call_count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn mock_suffix_match_with_leading_slash_path() {
    let registry = Arc::new(MockRegistry::new());
    let call_count = Arc::new(AtomicUsize::new(0));
    registry.register(MockEntry {
        method: Some(Method::POST),
        path: "/charges".to_owned(),
        alias: None,
        status: 201,
        body: Some(serde_json::json!({"matched": true})),
        call_count: call_count.clone(),
    });

    let client = Client::new().with_mock(registry);
    // Full URL path is /v1/charges; mock path is /charges.
    let resp = client
        .post("https://api.stripe.com/v1/charges")
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status().as_u16(), 201);
    assert_eq!(call_count.load(Ordering::SeqCst), 1);
}

// `retries()` sets only the count; POST retries need `retry_non_idempotent()` (#3054).
#[test]
fn retries_does_not_clear_idempotent_only_flag() {
    let client = Client::new();
    let builder = client.post("https://example.com").retries(2);
    assert_eq!(builder.retry_policy.max_retries, 2);
    assert!(builder.retry_policy.retry_idempotent_only);
    assert_eq!(builder.max_attempts(false), 1, "POST must not retry");

    let builder = builder.retry_non_idempotent();
    assert!(!builder.retry_policy.retry_idempotent_only);
    assert_eq!(builder.max_attempts(false), 3);
}

#[test]
fn idempotency_key_is_added_only_for_opted_in_unsafe_retries() {
    let client = Client::new();
    let key_of = |builder: &RequestBuilder| {
        builder
            .extra_headers
            .get(IDEMPOTENCY_KEY)
            .map(|value| value.to_str().unwrap().to_owned())
    };

    let mut post = client.post("https://example.com").retry_non_idempotent();
    post.ensure_idempotency_key();
    let first = key_of(&post).expect("an opted-in POST gets a key");
    post.ensure_idempotency_key();
    assert_eq!(key_of(&post), Some(first), "the key does not change");

    let mut caller = client
        .post("https://example.com")
        .header("Idempotency-Key", "mine")
        .retry_non_idempotent();
    caller.ensure_idempotency_key();
    assert_eq!(key_of(&caller).as_deref(), Some("mine"));

    for mut builder in [
        client.post("https://example.com").retries(3),
        client
            .post("https://example.com")
            .retry_non_idempotent()
            .no_retry(),
        client.get("https://example.com").retry_non_idempotent(),
    ] {
        builder.ensure_idempotency_key();
        assert_eq!(key_of(&builder), None);
    }
}

#[test]
fn retry_delay_is_jittered_and_capped() {
    let entropy = crate::entropy::SeededEntropy::new(9);
    let policy = RetryPolicy {
        max_backoff: Duration::from_secs(1),
        ..RetryPolicy::default()
    };
    for attempt in 0..40 {
        let delay = policy.retry_delay(&entropy, attempt, None);
        let ceiling = Duration::from_millis(crate::backoff::ceiling_ms(100, 1_000, attempt));
        assert!(delay <= ceiling, "attempt {attempt}: {delay:?}");
    }
}

#[test]
fn retry_delay_clamps_a_hint_to_the_backoff_window() {
    let entropy = crate::entropy::SeededEntropy::new(10);
    let policy = RetryPolicy::default();
    // First retry: the backoff is in [0, 100 ms], added to the hint.
    let wait = policy.retry_delay(&entropy, 0, Some(Duration::from_secs(2)));
    assert!(wait >= Duration::from_secs(2) && wait <= Duration::from_millis(2_100));
    // The 5 s slack bounds a long hint.
    let wait = policy.retry_delay(&entropy, 0, Some(Duration::from_secs(3_600)));
    assert!(wait >= Duration::from_secs(5) && wait <= Duration::from_millis(5_100));
}

#[test]
fn retry_hint_reads_retry_after_on_429_and_503_only() {
    let mut headers = HeaderMap::new();
    headers.insert("retry-after", HeaderValue::from_static("2"));
    assert_eq!(retry_hint(429, &headers), Some(Duration::from_secs(2)));
    assert_eq!(retry_hint(503, &headers), Some(Duration::from_secs(2)));
    assert_eq!(retry_hint(502, &headers), None);
    let empty = HeaderMap::new();
    assert_eq!(retry_hint(429, &empty), Some(Duration::from_secs(1)));
    assert_eq!(retry_hint(503, &empty), None);
}

#[test]
fn log_request_completes_with_sensitive_headers() {
    let url = reqwest::Url::parse("https://api.example.com/v1/resource?q=1").unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(
        HeaderName::from_static("content-type"),
        HeaderValue::from_static("application/json"),
    );
    headers.insert(
        HeaderName::from_static("authorization"),
        HeaderValue::from_static("Bearer sk_test_xxx"),
    );
    // Only checks that redacting `authorization` completes without panicking.
    log_request("POST", &url, 201, Duration::from_millis(12), &headers);
}

/// The sim `Host` header keeps IPv6 brackets and the port (issue #2967).
#[test]
fn sim_host_header_keeps_ipv6_brackets() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let echo = axum::Router::new().route(
        "/status",
        axum::routing::get(|headers: HeaderMap| async move {
            headers
                .get(reqwest::header::HOST)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned()
        }),
    );
    runtime.block_on(async {
        for (url, host) in [
            ("http://[::1]:8080/status", "[::1]:8080"),
            ("http://[::1]/status", "[::1]"),
            ("http://payments:8443/status", "payments:8443"),
        ] {
            let request = Client::new().get(url);
            let parsed = reqwest::Url::parse(url).unwrap();
            let seen = serve_sim_host(echo.clone(), &request, parsed, None)
                .await
                .unwrap()
                .text();
            assert_eq!(seen, host, "{url}");
        }
    });
}

/// A sim attempt signs Web Bot Auth again, as the real send path does, so
/// a held builder never sends a stale signature to a simulated host.
#[test]
fn sim_host_gets_a_fresh_web_bot_auth_signature() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let echo = axum::Router::new().fallback(|headers: HeaderMap| async move {
        let count = headers.get_all("signature").iter().count();
        let input = headers
            .get("signature-input")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        format!("{count} {input}")
    });
    let key = crate::aeo::web_bot_auth::WebBotAuthKey::from_seed_b64(
        "nWGxne_9WmC6hEr0kuwsxERJxWl7MmkZcDusAxyuf2A",
    )
    .unwrap();
    let signer = crate::aeo::web_bot_auth::WebBotAuthSigner::new(key, "https://bot.example");
    let created = |input: &str| -> u64 {
        input
            .split(";created=")
            .nth(1)
            .and_then(|r| r.split(';').next())
            .and_then(|v| v.parse().ok())
            .unwrap()
    };
    let url = "https://payments/charge";
    let first = created(&signer.sign_url(url).unwrap().signature_input);
    let request = Client::new().get(url).sign_web_bot_auth(&signer);
    std::thread::sleep(Duration::from_millis(1100));
    let parsed = reqwest::Url::parse(url).unwrap();
    let seen = runtime.block_on(async {
        serve_sim_host(echo, &request, parsed, None)
            .await
            .unwrap()
            .text()
    });
    let (count, input) = seen.split_once(' ').unwrap();
    assert_eq!(count, "1", "{seen}");
    assert!(created(input) > first, "{seen}");
}

/// A sim request with a body carries its `Content-Length`, as the real
/// client's does, and a caller value wins (issue #2967).
#[test]
fn sim_host_receives_content_length() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let echo = axum::Router::new().fallback(|headers: HeaderMap| async move {
        headers
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("none")
            .to_owned()
    });
    let url = "http://payments/charge";
    let parsed = reqwest::Url::parse(url).unwrap();
    runtime.block_on(async {
        for (request, expected) in [
            (Client::new().post(url).text_body("hello"), "5"),
            (
                Client::new().post(url).json(&serde_json::json!({"a": 1})),
                "7",
            ),
            (Client::new().post(url).bytes_body(Bytes::new()), "0"),
            (Client::new().get(url), "none"),
        ] {
            let seen = serve_sim_host(echo.clone(), &request, parsed.clone(), None)
                .await
                .unwrap()
                .text();
            assert_eq!(seen, expected);
        }
    });
}

/// A sim host sees the active span's `traceparent`, as a real upstream
/// does, and a caller header of the same name wins (issue #2967).
#[cfg(feature = "telemetry-otlp")]
#[test]
fn sim_host_receives_trace_context() {
    use opentelemetry::trace::TracerProvider as _;
    use opentelemetry_sdk::propagation::TraceContextPropagator;
    use opentelemetry_sdk::trace::SdkTracerProvider;
    use tracing_subscriber::prelude::*;

    opentelemetry::global::set_text_map_propagator(TraceContextPropagator::new());
    let provider = SdkTracerProvider::builder().build();
    let subscriber = tracing_subscriber::registry()
        .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("test")));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let echo = || {
        axum::Router::new().route(
            "/echo",
            axum::routing::get(|headers: HeaderMap| async move {
                headers
                    .get("traceparent")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_owned()
            }),
        )
    };
    let url = reqwest::Url::parse("http://payments/echo").unwrap();

    tracing::subscriber::with_default(subscriber, || {
        let span = tracing::info_span!("sim_trace_test");
        let _guard = span.enter();
        runtime.block_on(async {
            let request = Client::new().get("http://payments/echo");
            let traceparent = serve_sim_host(echo(), &request, url.clone(), None)
                .await
                .unwrap()
                .text();
            assert!(traceparent.starts_with("00-"), "{traceparent}");

            let request = Client::new()
                .get("http://payments/echo")
                .header("traceparent", "caller-value");
            let response = serve_sim_host(echo(), &request, url.clone(), None)
                .await
                .unwrap();
            assert_eq!(response.text(), "caller-value");
        });
    });
}

#[test]
fn no_request_id_outside_a_request() {
    let mut headers = HeaderMap::new();
    add_current_request_id(&mut headers);
    assert!(headers.is_empty());
}

#[tokio::test]
async fn current_request_id_is_added() {
    let ctx = crate::log::context::LogContext::new(Some("rid-1".to_owned()));
    let mut headers = HeaderMap::new();
    crate::log::context::scope(ctx, async { add_current_request_id(&mut headers) }).await;
    assert_eq!(headers.get("x-request-id").unwrap(), "rid-1");
}

#[tokio::test]
async fn caller_request_id_is_kept() {
    let ctx = crate::log::context::LogContext::new(Some("rid-1".to_owned()));
    let mut headers = HeaderMap::new();
    headers.insert("x-request-id", HeaderValue::from_static("mine"));
    crate::log::context::scope(ctx, async { add_current_request_id(&mut headers) }).await;
    assert_eq!(headers.get_all("x-request-id").iter().count(), 1);
    assert_eq!(headers.get("x-request-id").unwrap(), "mine");
}

/// `traceparent` and `tracestate` are one W3C context. A caller value for
/// either one drops both injected headers, so the request never mixes two
/// contexts.
#[test]
fn caller_trace_header_drops_the_whole_injected_pair() {
    let injected = || {
        vec![
            ("traceparent".to_owned(), HeaderValue::from_static("ours-p")),
            ("tracestate".to_owned(), HeaderValue::from_static("ours-s")),
            ("baggage".to_owned(), HeaderValue::from_static("ours-b")),
        ]
    };
    let names = |caller: &[&'static str]| {
        let mut headers = HeaderMap::new();
        for name in caller {
            headers.insert(*name, HeaderValue::from_static("mine"));
        }
        let mut sent: Vec<String> = trace_headers_to_send(injected(), &headers)
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        sent.sort();
        sent
    };
    assert_eq!(names(&[]), ["baggage", "traceparent", "tracestate"]);
    assert_eq!(names(&["traceparent"]), ["baggage"]);
    assert_eq!(names(&["tracestate"]), ["baggage"]);
    assert_eq!(names(&["baggage"]), ["traceparent", "tracestate"]);
}

#[test]
fn caller_trace_header_suppresses_the_injected_one() {
    let mut caller = HeaderMap::new();
    caller.insert("traceparent", HeaderValue::from_static("mine"));
    let request = inject_trace_context(reqwest::Client::new().get("https://example.com"), &caller)
        .build()
        .unwrap();
    assert!(request.headers().get("traceparent").is_none());
}

// A request built with `without_request_id` sends no id.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn without_request_id_sends_no_id() {
    use axum::{Router, http::HeaderMap as AxumHeaders, routing::get};

    let _lock = crate::circuit_breaker::TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::circuit_breaker::global_registry().clear();

    let app = Router::new().route(
        "/echo",
        get(|headers: AxumHeaders| async move {
            headers
                .get("x-request-id")
                .map_or_else(|| "none".to_owned(), |v| v.to_str().unwrap().to_owned())
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let ctx = crate::log::context::LogContext::new(Some("rid-1".to_owned()));
    let url = format!("http://{addr}/echo");
    let (forwarded, opted_out) = crate::log::context::scope(ctx, async {
        let forwarded = Client::new().get(&url).send().await.unwrap().text();
        let opted_out = Client::new()
            .get(&url)
            .without_request_id()
            .send()
            .await
            .unwrap()
            .text();
        (forwarded, opted_out)
    })
    .await;
    assert_eq!(forwarded, "rid-1");
    assert_eq!(opted_out, "none");

    crate::circuit_breaker::global_registry().clear();
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn real_get_request_covers_network_path() {
    use axum::{Router, routing::get};

    let _lock = crate::circuit_breaker::TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::circuit_breaker::global_registry().clear();

    let app = Router::new().route("/ping", get(|| async { "pong" }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let client = Client::new();
    let resp = client
        .get(format!("http://127.0.0.1:{}/ping", addr.port()))
        .header("x-request-id", "test-35")
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status().as_u16(), 200);
    assert!(resp.url().is_some());
    assert_eq!(resp.text(), "pong");

    crate::circuit_breaker::global_registry().clear();
}

/// Records each `http.client.request` span and the fields set on it.
#[derive(Clone, Default)]
struct ClientSpanCapture {
    spans: std::sync::Arc<
        std::sync::Mutex<
            std::collections::HashMap<u64, std::collections::BTreeMap<String, String>>,
        >,
    >,
}

struct SpanFieldVisitor<'a>(&'a mut std::collections::BTreeMap<String, String>);

impl tracing::field::Visit for SpanFieldVisitor<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.insert(
            field.name().to_owned(),
            format!("{value:?}").trim_matches('"').to_owned(),
        );
    }
}

impl<S> tracing_subscriber::Layer<S> for ClientSpanCapture
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
{
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        id: &tracing::span::Id,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if attrs.metadata().name() != "http.client.request" {
            return;
        }
        let mut fields = std::collections::BTreeMap::new();
        attrs.record(&mut SpanFieldVisitor(&mut fields));
        self.spans.lock().unwrap().insert(id.into_u64(), fields);
    }

    fn on_record(
        &self,
        id: &tracing::span::Id,
        values: &tracing::span::Record<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if let Some(fields) = self.spans.lock().unwrap().get_mut(&id.into_u64()) {
            values.record(&mut SpanFieldVisitor(fields));
        }
    }
}

/// Records how long each `http.client.request` span stays open.
#[derive(Clone, Default)]
struct ClientSpanDurations {
    opened: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<u64, Instant>>>,
    closed: std::sync::Arc<std::sync::Mutex<Vec<Duration>>>,
}

impl<S> tracing_subscriber::Layer<S> for ClientSpanDurations
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
{
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        id: &tracing::span::Id,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if attrs.metadata().name() == "http.client.request" {
            self.opened
                .lock()
                .unwrap()
                .insert(id.into_u64(), Instant::now());
        }
    }

    fn on_close(&self, id: tracing::span::Id, _ctx: tracing_subscriber::layer::Context<'_, S>) {
        let start = self.opened.lock().unwrap().remove(&id.into_u64());
        if let Some(start) = start {
            self.closed.lock().unwrap().push(start.elapsed());
        }
    }
}

/// Install both span capture layers on this thread, warm up the callsite,
/// and return them.
fn capture_client_spans() -> (
    ClientSpanCapture,
    ClientSpanDurations,
    tracing::subscriber::DefaultGuard,
) {
    use tracing_subscriber::layer::SubscriberExt as _;

    let fields = ClientSpanCapture::default();
    let durations = ClientSpanDurations::default();
    let guard = tracing::subscriber::set_default(
        tracing_subscriber::registry()
            .with(fields.clone())
            .with(durations.clone()),
    );
    drop(client_attempt_span(&Method::GET, "http://warm.up/", 0));
    tracing::callsite::rebuild_interest_cache();
    fields.spans.lock().unwrap().clear();
    durations.closed.lock().unwrap().clear();
    (fields, durations, guard)
}

// The attempt span stays open while the body streams, and records a body
// read failure.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn attempt_span_covers_the_response_body() {
    use axum::{Router, body::Body, routing::get};
    use futures::StreamExt as _;

    let _lock = crate::circuit_breaker::TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::circuit_breaker::global_registry().clear();

    let app = Router::new()
        .route(
            "/slow",
            get(|| async {
                let stream = futures::stream::once(async {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    Ok::<_, std::io::Error>(Bytes::from_static(b"late"))
                });
                Body::from_stream(stream)
            }),
        )
        .route(
            "/broken",
            get(|| async {
                // Headers and one chunk go out, then the body fails.
                let stream = futures::stream::iter([
                    Ok(Bytes::from_static(b"partial")),
                    Err(std::io::Error::other("cut")),
                ])
                .then(|item| async move {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    item
                });
                Body::from_stream(stream)
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    for custom_path in [false, true] {
        let (fields, durations, _guard) = capture_client_spans();
        let mut slow = Client::new().get(format!("http://{addr}/slow"));
        let mut broken = Client::new().get(format!("http://{addr}/broken"));
        if custom_path {
            slow = slow.no_redirect();
            broken = broken.no_redirect();
        }
        assert_eq!(slow.send().await.unwrap().text(), "late");
        let closed = durations.closed.lock().unwrap().clone();
        assert_eq!(closed.len(), 1, "custom={custom_path}: {closed:?}");
        assert!(
            closed[0] >= Duration::from_millis(250),
            "custom={custom_path}: the span ended before the body: {closed:?}"
        );

        fields.spans.lock().unwrap().clear();
        assert!(broken.send().await.is_err());
        let spans: Vec<_> = fields.spans.lock().unwrap().values().cloned().collect();
        assert_eq!(spans.len(), 1, "custom={custom_path}: {spans:?}");
        assert_eq!(
            spans[0].get("error.type").map(String::as_str),
            Some("body"),
            "custom={custom_path}: {spans:?}"
        );
        assert_eq!(
            spans[0].get("otel.status_code").map(String::as_str),
            Some("ERROR"),
            "custom={custom_path}: {spans:?}"
        );

        // A 4xx response is an error span too.
        fields.spans.lock().unwrap().clear();
        let mut missing = Client::new().get(format!("http://{addr}/missing"));
        if custom_path {
            missing = missing.no_redirect();
        }
        assert_eq!(missing.send().await.unwrap().status().as_u16(), 404);
        let spans: Vec<_> = fields.spans.lock().unwrap().values().cloned().collect();
        assert_eq!(spans.len(), 1, "custom={custom_path}: {spans:?}");
        assert_eq!(
            spans[0].get("otel.status_code").map(String::as_str),
            Some("ERROR"),
            "custom={custom_path}: {spans:?}"
        );
    }

    crate::circuit_breaker::global_registry().clear();
}

// A sim attempt opens a CLIENT span too, one per attempt.
#[tokio::test]
async fn sim_attempts_open_client_spans() {
    use axum::{Router, http::StatusCode, routing::get};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (fields, _durations, _guard) = capture_client_spans();
    let calls = std::sync::Arc::new(AtomicUsize::new(0));
    let payments = Router::new().route(
        "/charge",
        get(move || {
            let calls = std::sync::Arc::clone(&calls);
            async move {
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    StatusCode::SERVICE_UNAVAILABLE
                } else {
                    StatusCode::OK
                }
            }
        }),
    );
    let mut client = Client::new();
    client.sim_net = Some(Arc::new(
        crate::sim::SimNet::new().host("payments", payments),
    ));

    let response = client.get("http://payments/charge").send().await.unwrap();
    assert_eq!(response.status().as_u16(), 200);

    let mut attempts: Vec<_> = fields.spans.lock().unwrap().values().cloned().collect();
    attempts.sort_by_key(|f| f.get("http.request.resend_count").cloned());
    assert_eq!(attempts.len(), 2, "{attempts:?}");
    assert_eq!(
        attempts[0].get("server.address").map(String::as_str),
        Some("payments")
    );
    assert_eq!(
        attempts[0]
            .get("http.response.status_code")
            .map(String::as_str),
        Some("503")
    );
    assert_eq!(
        attempts[1]
            .get("http.response.status_code")
            .map(String::as_str),
        Some("200")
    );
    // A 5xx attempt is an error span; a 2xx attempt has no status.
    assert_eq!(
        attempts[0].get("otel.status_code").map(String::as_str),
        Some("ERROR"),
        "{attempts:?}"
    );
    assert_eq!(attempts[1].get("otel.status_code"), None, "{attempts:?}");
}

// A 429 attempt span ends before the `Retry-After` sleep, so its duration
// is the HTTP exchange only, on the plain and the custom send paths.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn attempt_span_ends_before_the_retry_after_sleep() {
    use axum::{Router, http::StatusCode, response::IntoResponse as _, routing::get};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tracing_subscriber::layer::SubscriberExt as _;

    let _lock = crate::circuit_breaker::TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::circuit_breaker::global_registry().clear();

    for custom_path in [false, true] {
        let durations = ClientSpanDurations::default();
        let _guard = tracing::subscriber::set_default(
            tracing_subscriber::registry().with(durations.clone()),
        );
        drop(client_attempt_span(&Method::GET, "http://warm.up/", 0));
        tracing::callsite::rebuild_interest_cache();
        durations.closed.lock().unwrap().clear();

        // The first call answers 429 with `Retry-After: 1`, the next 200.
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let app = Router::new().route(
            "/limited",
            get(move || {
                let calls = std::sync::Arc::clone(&calls);
                async move {
                    if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                        (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "1")]).into_response()
                    } else {
                        StatusCode::OK.into_response()
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let mut request = Client::new().get(format!("http://{addr}/limited"));
        if custom_path {
            request = request.no_redirect();
        }
        assert_eq!(request.send().await.unwrap().status().as_u16(), 200);

        let closed = durations.closed.lock().unwrap().clone();
        assert_eq!(closed.len(), 2, "custom={custom_path}: {closed:?}");
        assert!(
            closed[0] < Duration::from_millis(500),
            "custom={custom_path}: the 429 attempt span held the 1s sleep: {closed:?}"
        );
    }

    crate::circuit_breaker::global_registry().clear();
}

// One CLIENT span per outbound attempt (issue #3064), on the plain and
// the custom send paths.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn each_attempt_opens_one_client_span() {
    use axum::{Router, http::StatusCode, routing::get};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tracing_subscriber::layer::SubscriberExt as _;

    let _lock = crate::circuit_breaker::TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::circuit_breaker::global_registry().clear();

    for custom_path in [false, true] {
        let capture = ClientSpanCapture::default();
        let _guard =
            tracing::subscriber::set_default(tracing_subscriber::registry().with(capture.clone()));
        // Another test can register this callsite on a thread with no
        // subscriber, and cache it as "never". Register it here first,
        // rebuild the cache, then discard the warm-up span.
        drop(client_attempt_span(&Method::GET, "http://warm.up/", 0));
        tracing::callsite::rebuild_interest_cache();
        capture.spans.lock().unwrap().clear();

        // The first call answers 503, the next 200: two attempts.
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let app = Router::new().route(
            "/flaky",
            get(move || {
                let calls = std::sync::Arc::clone(&calls);
                async move {
                    if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                        StatusCode::SERVICE_UNAVAILABLE
                    } else {
                        StatusCode::OK
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let mut request = Client::new().get(format!("http://{addr}/flaky"));
        if custom_path {
            request = request.no_redirect();
        }
        let response = request.send().await.unwrap();
        assert_eq!(response.status().as_u16(), 200);

        let mut attempts: Vec<_> = capture.spans.lock().unwrap().values().cloned().collect();
        attempts.sort_by_key(|f| f.get("http.request.resend_count").cloned());
        assert_eq!(attempts.len(), 2, "custom={custom_path}: {attempts:?}");
        for (n, fields) in attempts.iter().enumerate() {
            assert_eq!(fields.get("otel.kind").map(String::as_str), Some("client"));
            assert_eq!(
                fields.get("http.request.method").map(String::as_str),
                Some("GET")
            );
            assert_eq!(
                fields.get("server.address").map(String::as_str),
                Some("127.0.0.1")
            );
            let resend = fields.get("http.request.resend_count");
            assert_eq!(resend, (n > 0).then(|| n.to_string()).as_ref());
        }
        assert_eq!(
            attempts[0]
                .get("http.response.status_code")
                .map(String::as_str),
            Some("503")
        );
        assert_eq!(
            attempts[1]
                .get("http.response.status_code")
                .map(String::as_str),
            Some("200")
        );
    }

    crate::circuit_breaker::global_registry().clear();
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn real_post_with_json_body_covers_body_path() {
    use axum::{Json, Router, routing::post};
    use serde_json::Value;

    let _lock = crate::circuit_breaker::TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::circuit_breaker::global_registry().clear();

    let app = Router::new().route(
        "/echo",
        post(|Json(body): Json<Value>| async move { Json(body) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let client = Client::new();
    let resp = client
        .post(format!("http://127.0.0.1:{}/echo", addr.port()))
        .json(&serde_json::json!({"hello": "world"}))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status().as_u16(), 200);
    let body: Value = resp.json().unwrap();
    assert_eq!(body["hello"], "world");

    crate::circuit_breaker::global_registry().clear();
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn real_get_retries_on_503_then_succeeds() {
    use axum::{Router, routing::get};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering as SeqOrdering};

    let _lock = crate::circuit_breaker::TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::circuit_breaker::global_registry().clear();

    let hit = Arc::new(AtomicU32::new(0));
    let hit2 = hit.clone();
    let app = Router::new().route(
        "/flaky",
        get(move || {
            let c = hit2.clone();
            async move {
                if c.fetch_add(1, SeqOrdering::SeqCst) == 0 {
                    axum::http::StatusCode::SERVICE_UNAVAILABLE
                } else {
                    axum::http::StatusCode::OK
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    // retries(1): 2 total attempts, a 0-100 ms jittered sleep between them.
    let resp = Client::new()
        .get(format!("http://127.0.0.1:{}/flaky", addr.port()))
        .retries(1)
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status().as_u16(), 200);
    assert_eq!(hit.load(SeqOrdering::SeqCst), 2);

    crate::circuit_breaker::global_registry().clear();
}

/// Serve `503` + `Retry-After: 1` once, then `200`. Returns the address
/// and the hit counter.
async fn serve_down_once_with_retry_after() -> (SocketAddr, Arc<AtomicUsize>) {
    use axum::{Router, response::IntoResponse as _, routing::get};
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let app = Router::new().route(
        "/down",
        get(move || {
            let counter = counter.clone();
            async move {
                if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                    (
                        axum::http::StatusCode::SERVICE_UNAVAILABLE,
                        [("retry-after", "1")],
                    )
                        .into_response()
                } else {
                    axum::http::StatusCode::OK.into_response()
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, hits)
}

/// Issue #3054 on the real network path (`send_inner`) and the custom
/// path (`send_one`, via `no_redirect`): a 503 with `Retry-After: 1`
/// waits at least 1 s.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn real_paths_honour_retry_after_on_503() {
    let _lock = crate::circuit_breaker::TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::circuit_breaker::global_registry().clear();

    for custom_path in [false, true] {
        let (addr, hits) = serve_down_once_with_retry_after().await;
        let mut request = Client::new()
            .get(format!("http://127.0.0.1:{}/down", addr.port()))
            .retries(1);
        if custom_path {
            request = request.no_redirect();
        }
        let start = std::time::Instant::now();
        let response = request.send().await.unwrap();
        let waited = start.elapsed();
        assert_eq!(response.status().as_u16(), 200, "custom_path={custom_path}");
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert!(
            waited >= Duration::from_secs(1),
            "custom_path={custom_path}: waited only {waited:?}"
        );
    }

    crate::circuit_breaker::global_registry().clear();
}

#[test]
fn from_config_reads_max_backoff_ms() {
    let config = HttpClientConfig {
        max_backoff_ms: 1_500,
        ..Default::default()
    };
    assert_eq!(
        Client::from_config(&config).retry_policy.max_backoff,
        Duration::from_millis(1_500)
    );
    assert_eq!(RetryPolicy::default().max_backoff, Duration::from_secs(20));
}

#[test]
fn text_body_sets_body() {
    let client = Client::new();
    let builder = client.post("https://example.com").text_body("hello");
    assert_eq!(builder.body, Some(bytes::Bytes::from_static(b"hello")));
}

#[test]
fn client_error_display() {
    let err = ClientError::NoMock("GET".to_owned(), "/path".to_owned());
    assert!(err.to_string().contains("GET"));
    assert!(err.to_string().contains("/path"));
}

/// Capsule replay is offline by construction (issue #1598, AC4): a capsule
/// records the request, the clock and the database, and nothing about the
/// services the handler called. The block is process-wide and one-way, so
/// this checks the predicate's default and the message an operator sees —
/// the wiring itself is pinned by `app::tests::replay_reaches_nothing_outside_the_capsule`,
/// which cannot be expressed here without blocking the whole test binary.
#[test]
fn outbound_is_open_until_a_replay_blocks_it() {
    assert!(
        !outbound_blocked_for_replay(),
        "a serving process must never start out blocked"
    );
    let error = ClientError::BlockedDuringReplay(
        "GET".to_owned(),
        "https://payments.example/charge".to_owned(),
    )
    .to_string();
    assert!(
        error.contains("blocked during replay") && error.contains("not recorded"),
        "the error must say why the call did not happen, got {error}"
    );
    assert!(
        error.contains("GET") && error.contains("https://payments.example/charge"),
        "and which call it was, got {error}"
    );
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn test_http_client_circuit_breaker_integration() {
    use axum::{Router, routing::get};
    use std::sync::atomic::{AtomicU32, Ordering as SeqOrdering};

    let _lock = crate::circuit_breaker::TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::circuit_breaker::global_registry().clear();

    let hit = Arc::new(AtomicU32::new(0));
    let hit2 = hit.clone();
    let app = Router::new().route(
        "/flaky",
        get(move || {
            let c = hit2.clone();
            async move {
                c.fetch_add(1, SeqOrdering::SeqCst);
                axum::http::StatusCode::INTERNAL_SERVER_ERROR
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let mut rc = crate::config::ResilienceConfig::default();
    rc.circuit_breaker.defaults.failure_ratio_threshold = Some(0.5);
    rc.circuit_breaker.defaults.minimum_sample_count = Some(3);
    rc.circuit_breaker.defaults.open_duration_secs = Some(10);

    let client = Client::new();
    let client = Client {
        resilience_config: Some(Arc::new(rc)),
        ..client
    };

    let url = format!("http://127.0.0.1:{}/flaky", addr.port());

    for _ in 0..3 {
        let res = client.get(&url).send().await;
        let res = res.unwrap();
        assert_eq!(res.status().as_u16(), 500);
    }

    let res = client.get(&url).send().await;
    assert!(matches!(res, Err(ClientError::CircuitBreakerOpen)));

    assert_eq!(hit.load(SeqOrdering::SeqCst), 3);
    crate::circuit_breaker::global_registry().clear();
}

#[test]
fn shared_reqwest_client_ext_round_trips() {
    let ext = SharedReqwestClient {
        client: reqwest::Client::new(),
        timeout_secs: 30,
    };
    let state = crate::AppState::for_test();
    state.insert_extension(ext);
    let retrieved = state.extension::<SharedReqwestClient>();
    assert!(retrieved.is_some());
}

#[test]
fn client_head_method_builds_request_builder() {
    let client = Client::new();
    let _builder = client.head("https://example.com/resource");
}

// The server echoes the User-Agent, so the shared client's distinctive agent proves
// `from_state` reused it rather than building a fresh default.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn from_state_reuses_shared_client() {
    use axum::{Router, routing::get};

    let _lock = crate::circuit_breaker::TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::circuit_breaker::global_registry().clear();

    let app = Router::new().route(
        "/ua",
        get(|req: axum::http::Request<axum::body::Body>| async move {
            req.headers()
                .get("user-agent")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let distinctive_inner = reqwest::ClientBuilder::new()
        .user_agent("autumn-shared-pool-test")
        .build()
        .expect("failed to build inner client");
    let state = crate::AppState::for_test();
    state.insert_extension(SharedReqwestClient {
        client: distinctive_inner,
        timeout_secs: 30,
    });

    let client = Client::from_state(&state);
    let resp = client
        .get(format!("http://127.0.0.1:{}/ua", addr.port()))
        .send()
        .await
        .expect("request should succeed");

    assert_eq!(resp.text(), "autumn-shared-pool-test");
    crate::circuit_breaker::global_registry().clear();
}

#[cfg(feature = "http-client")]
#[test]
fn from_state_falls_back_when_timeout_mismatches_shared_client() {
    // The shared client's timeout differs from the config's, so `from_state` builds a
    // fresh one.
    use crate::config::{AutumnConfig, HttpClientConfig};
    use std::sync::Arc;

    let mut config = AutumnConfig::default();
    config.http.client = HttpClientConfig {
        timeout_secs: 10,
        ..Default::default()
    };

    let state = crate::AppState::for_test();
    state.insert_extension(SharedReqwestClient {
        client: reqwest::Client::new(),
        timeout_secs: 5, // deliberately different from config
    });
    state.insert_extension(Arc::new(config));

    let _client = Client::from_state(&state);
}

#[cfg(feature = "http-client")]
#[test]
fn from_state_reuses_shared_client_when_no_config() {
    // No config in state, only a shared client: the `(None, Some(inner))` arm.
    let state = crate::AppState::for_test();
    // The default timeout matches, so the shared client is reused.
    let default_timeout = crate::config::HttpClientConfig::default().timeout_secs;
    state.insert_extension(SharedReqwestClient {
        client: reqwest::Client::new(),
        timeout_secs: default_timeout,
    });

    let _client = Client::from_state(&state);
}

// ── Security-hardening tests (#1238 redirects, #1239 SSRF/pinning) ────────

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

#[test]
fn ssrf_policy_blocks_private_and_reserved_ipv4() {
    let blocked = [
        "0.0.0.0",
        "10.1.2.3",
        "100.64.0.1",      // CGNAT
        "127.0.0.1",       // loopback
        "169.254.169.254", // cloud metadata
        "172.16.5.4",      // private
        "192.0.0.1",       // IETF
        "192.0.2.5",       // TEST-NET-1
        "192.88.99.1",     // 6to4 anycast relay
        "192.168.1.1",     // private
        "198.18.0.1",      // benchmarking
        "198.51.100.7",    // TEST-NET-2
        "203.0.113.9",     // TEST-NET-3
        "224.0.0.1",       // multicast
        "240.0.0.1",       // reserved
        "255.255.255.255", // broadcast
    ];
    for s in blocked {
        let ip: IpAddr = s.parse().unwrap();
        assert!(is_blocked_ip(ip), "{s} should be blocked");
        assert!(!is_public_ip(ip), "{s} should not be public");
    }
}

#[test]
fn ssrf_policy_allows_public_ipv4() {
    for s in ["1.1.1.1", "8.8.8.8", "93.184.216.34"] {
        let ip: IpAddr = s.parse().unwrap();
        assert!(is_public_ip(ip), "{s} should be public");
        assert!(!is_blocked_ip(ip), "{s} should not be blocked");
    }
}

#[test]
fn ssrf_policy_ipv6_and_mapped_forms() {
    let blocked = [
        "::",                     // unspecified
        "::1",                    // loopback
        "fe80::1",                // link-local
        "fc00::1",                // ULA
        "ff02::1",                // multicast
        "2001:db8::1",            // documentation
        "fec0::1",                // deprecated site-local
        "::ffff:169.254.169.254", // IPv4-mapped metadata
        "::ffff:127.0.0.1",       // IPv4-mapped loopback
        // Remaining IANA special-purpose prefixes (Globally Reachable = False).
        "100::1",          // Discard-Only 100::/64 (RFC 6666)
        "100::dead:beef",  // Discard-Only 100::/64 (RFC 6666)
        "2001:2::1",       // Benchmarking 2001:2::/48 (RFC 5180)
        "2001:10::1",      // ORCHID 2001:10::/28 (RFC 4843)
        "2001:20::1",      // ORCHIDv2 2001:20::/28 (RFC 7343)
        "2001:20:abcd::1", // ORCHIDv2 within /28 (RFC 7343)
        "2001:2f::1",      // ORCHIDv2 top of /28 (s[1]=0x002f, RFC 7343)
        "3fff::1",         // Documentation 3fff::/20 (RFC 9637)
        "3fff:0fff::1",    // Documentation top of /20 (s[1]=0x0fff, RFC 9637)
        "5f00::1",         // SRv6 SIDs 5f00::/16 (RFC 9602)
        "5f00:1234::1",    // SRv6 SIDs within /16 (RFC 9602)
        "2620:4f:8000::1", // Direct Delegation AS112 (RFC 7534)
    ];
    for s in blocked {
        let ip: IpAddr = s.parse().unwrap();
        assert!(is_blocked_ip(ip), "{s} should be blocked");
    }
    // IPv4-compatible ::7f00:1 == 127.0.0.1 (deprecated form) is blocked.
    let compat = IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0, 0x7f00, 0x0001));
    assert!(
        is_blocked_ip(compat),
        "::7f00:1 (127.0.0.1) should be blocked"
    );

    // A real public IPv6 (Cloudflare DNS) is allowed.
    let public: IpAddr = "2606:4700:4700::1111".parse().unwrap();
    assert!(
        is_public_ip(public),
        "2606:4700:4700::1111 should be public"
    );

    // Public addresses next to the blocked special-purpose prefixes stay allowed.
    let public_addrs = [
        "2001:4860:4860::8888", // Google DNS
        "2606:4700:4700::1111", // Cloudflare DNS
        "2400:cb00:2048::1",    // public 2400 (Cloudflare)
        "2620:0:2d0:200::7",    // public 2620 NOT in AS112 2620:4f:8000::/48
        "2001:2:1::1",          // just outside benchmarking /48 (s[2]=1, not ORCHID)
        "3fff:abcd::1",         // outside documentation /20 (s[1]=0xabcd > 0x0fff)
        "4000::1",              // outside documentation 3fff::/20
        "5e00::1",              // outside SRv6 5f00::/16
        "6000::1",              // outside SRv6 5f00::/16
    ];
    for s in public_addrs {
        let ip: IpAddr = s.parse().unwrap();
        assert!(is_public_ip(ip), "{s} should be public");
        assert!(!is_blocked_ip(ip), "{s} should not be blocked");
    }
}

// A public IPv4 tunnelled inside IPv6 stays public; a private one is blocked.
#[test]
fn ssrf_policy_blocks_tunnelled_ipv4() {
    let blocked = [
        "64:ff9b::a9fe:a9fe", // NAT64 → 169.254.169.254 (cloud metadata)
        "64:ff9b::7f00:1",    // NAT64 → 127.0.0.1 (loopback)
        // RFC 8215 local-use NAT64 `64:ff9b:1::/48` is denied outright.
        "64:ff9b:1::a9fe:a9fe", // local-use NAT64 → 169.254.169.254
        "64:ff9b:1::7f00:1",    // local-use NAT64 → 127.0.0.1
        "64:ff9b:1::808:808",   // local-use NAT64 embedding public 8.8.8.8: still blocked
        "2002:a9fe:a9fe::",     // 6to4  → 169.254.169.254
        "2002:7f00:1::",        // 6to4  → 127.0.0.1
        "2002:0a00:0001::",     // 6to4  → 10.0.0.1
        // SIIT IPv4-translated `::ffff:0:0:0/96` (RFC 6052), distinct from IPv4-mapped.
        "::ffff:0:169.254.169.254", // SIIT → 169.254.169.254 (cloud metadata)
        "::ffff:0:127.0.0.1",       // SIIT → 127.0.0.1 (loopback)
    ];
    for s in blocked {
        let ip: IpAddr = s.parse().unwrap();
        assert!(is_blocked_ip(ip), "{s} should be blocked");
        assert!(!is_public_ip(ip), "{s} should not be public");
    }

    // 192.88.99.0/24 (6to4 anycast relay) is blocked as a plain IPv4 literal.
    let anycast: IpAddr = "192.88.99.1".parse().unwrap();
    assert!(is_blocked_ip(anycast), "192.88.99.1 should be blocked");

    // 6to4 and SIIT addresses embedding the public 8.8.8.8 fall through to the native v6
    // checks and stay public, as does a native public v6.
    for s in ["2002:0808:0808::", "2606:4700::1111", "::ffff:0:8.8.8.8"] {
        let ip: IpAddr = s.parse().unwrap();
        assert!(is_public_ip(ip), "{s} should be public");
        assert!(!is_blocked_ip(ip), "{s} should not be blocked");
    }
}

// The `url` crate normalises decimal/hex IP-literal hosts, so `http://2130706433/`
// (127.0.0.1) is a blocked IP.
#[test]
fn ssrf_policy_decimal_encoded_host_is_blocked() {
    for raw in [
        "http://2130706433/",
        "http://0x7f000001/",
        "http://127.0.0.1/",
    ] {
        let parsed = url::Url::parse(raw).unwrap();
        match parsed.host() {
            Some(url::Host::Ipv4(v4)) => {
                assert_eq!(
                    v4,
                    Ipv4Addr::LOCALHOST,
                    "{raw} should normalise to 127.0.0.1"
                );
                assert!(
                    is_blocked_ip(IpAddr::V4(v4)),
                    "{raw} host should be blocked"
                );
            }
            other => panic!("{raw} did not parse to an Ipv4 host: {other:?}"),
        }
    }
}

// Serves `app` on an ephemeral 127.0.0.1 port.
async fn spawn(app: axum::Router) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

fn redirect_302(location: String) -> axum::response::Response {
    axum::response::Response::builder()
        .status(302)
        .header("location", location)
        .body(axum::body::Body::empty())
        .unwrap()
}

fn redirect_307(location: String) -> axum::response::Response {
    axum::response::Response::builder()
        .status(307)
        .header("location", location)
        .body(axum::body::Body::empty())
        .unwrap()
}

// For proving that non-followable statuses (304, 300, …) with a `Location` are not
// redirects.
fn response_with_location(status: u16, location: String) -> axum::response::Response {
    axum::response::Response::builder()
        .status(status)
        .header("location", location)
        .body(axum::body::Body::empty())
        .unwrap()
}

#[tokio::test]
async fn no_redirect_returns_3xx_unfollowed() {
    use axum::{Router, routing::get};
    let addr = spawn(Router::new().route(
        "/start",
        get(|| async { redirect_302("http://127.0.0.1:1/never".to_owned()) }),
    ))
    .await;

    let resp = Client::new()
        .get(format!("http://127.0.0.1:{}/start", addr.port()))
        .no_redirect()
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status().as_u16(), 302);
    assert_eq!(
        resp.headers().get("location").and_then(|v| v.to_str().ok()),
        Some("http://127.0.0.1:1/never")
    );
}

// `no_redirect()` never parses `Location`, so a malformed one cannot turn the 3xx into an
// error. The SSRF-safe path keeps the same contract but cannot be tested here: it refuses
// loopback before any response arrives.
#[tokio::test]
async fn no_redirect_returns_3xx_with_malformed_location() {
    use axum::{Router, routing::get};
    let addr = spawn(Router::new().route(
        "/start",
        // `ht!tp://\bad` is not a parseable absolute URL (invalid scheme),
        // but it is a valid HTTP header value, so the server can emit it.
        get(|| async { redirect_302("ht!tp://\\bad".to_owned()) }),
    ))
    .await;

    let resp = Client::new()
        .get(format!("http://127.0.0.1:{}/start", addr.port()))
        .no_redirect()
        .send()
        .await
        .expect("no_redirect() must return the 3xx even with a malformed Location");

    assert_eq!(resp.status().as_u16(), 302);
    assert_eq!(
        resp.headers().get("location").and_then(|v| v.to_str().ok()),
        Some("ht!tp://\\bad")
    );
}

#[tokio::test]
async fn follow_redirects_valid_chain_calls_validator() {
    use axum::{Router, routing::get};

    let b_addr = spawn(Router::new().route("/final", get(|| async { "final-body" }))).await;
    let b_port = b_addr.port();
    let a_addr = spawn(Router::new().route(
        "/start",
        get(move || async move { redirect_302(format!("http://127.0.0.1:{b_port}/final")) }),
    ))
    .await;

    let calls = Arc::new(AtomicUsize::new(0));
    let calls2 = calls.clone();
    let resp = Client::new()
        .get(format!("http://127.0.0.1:{}/start", a_addr.port()))
        .follow_redirects(5, move |_loc| {
            calls2.fetch_add(1, Ordering::SeqCst);
            true
        })
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status().as_u16(), 200);
    assert_eq!(resp.text(), "final-body");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "validator called once per hop"
    );
}

// A redirect to a blocked target is rejected without connecting to it. The validator is
// the SSRF IP policy, the guard `get_ssrf_safe` applies per hop.
#[tokio::test]
async fn follow_redirects_rejects_private_target() {
    use axum::{Router, routing::get};
    use std::sync::atomic::AtomicBool;

    // A "private" server that must never be reached.
    let touched = Arc::new(AtomicBool::new(false));
    let touched2 = touched.clone();
    let priv_addr = spawn(Router::new().route(
        "/secret",
        get(move || {
            let t = touched2.clone();
            async move {
                t.store(true, Ordering::SeqCst);
                "SECRET"
            }
        }),
    ))
    .await;
    let priv_port = priv_addr.port();

    // Public-ish entrypoint that 302s to the private loopback target.
    let a_addr = spawn(Router::new().route(
        "/start",
        get(move || async move { redirect_302(format!("http://127.0.0.1:{priv_port}/secret")) }),
    ))
    .await;

    let validator = |u: &str| -> bool {
        let Ok(p) = url::Url::parse(u) else {
            return false;
        };
        match p.host() {
            Some(url::Host::Ipv4(v4)) => is_public_ip(IpAddr::V4(v4)),
            Some(url::Host::Ipv6(v6)) => is_public_ip(IpAddr::V6(v6)),
            _ => true,
        }
    };

    let result = Client::new()
        .get(format!("http://127.0.0.1:{}/start", a_addr.port()))
        .follow_redirects(5, validator)
        .send()
        .await;

    assert!(
        matches!(result, Err(ClientError::RedirectRejected(_))),
        "expected RedirectRejected, got {result:?}"
    );
    assert!(
        !touched.load(Ordering::SeqCst),
        "the private target must never be connected to"
    );
}

#[tokio::test]
async fn follow_redirects_cap_exceeded() {
    use axum::{Router, routing::get};

    // /loop always redirects back to itself → infinite chain.
    let addr =
        spawn(Router::new().route("/loop", get(|| async { redirect_302("/loop".to_owned()) })))
            .await;

    let result = Client::new()
        .get(format!("http://127.0.0.1:{}/loop", addr.port()))
        .follow_redirects(2, |_| true)
        .send()
        .await;

    assert!(
        matches!(result, Err(ClientError::TooManyRedirects(2))),
        "expected TooManyRedirects(2), got {result:?}"
    );
}

#[tokio::test]
async fn follow_redirects_zero_max_errors_on_first_3xx() {
    use axum::{Router, routing::get};
    let addr = spawn(Router::new().route(
        "/start",
        get(|| async { redirect_302("http://127.0.0.1:1/x".to_owned()) }),
    ))
    .await;

    let result = Client::new()
        .get(format!("http://127.0.0.1:{}/start", addr.port()))
        .follow_redirects(0, |_| true)
        .send()
        .await;

    assert!(matches!(result, Err(ClientError::TooManyRedirects(0))));
}

// `pinned.invalid` never resolves, so reaching the listener proves DNS was bypassed. The
// pin names port 1, so reaching the listener also proves reqwest uses the URL's port.
#[tokio::test]
async fn pin_to_bypasses_dns_and_uses_url_port() {
    use axum::{Router, routing::get};
    let addr = spawn(Router::new().route("/ping", get(|| async { "pong" }))).await;
    let listener_port = addr.port();

    let resp = Client::new()
        .get(format!("http://pinned.invalid:{listener_port}/ping"))
        // Deliberately-wrong port (1) to probe reqwest's port handling.
        .pin_to(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1))
        .send()
        .await
        .expect("pinned request should reach the loopback listener");

    assert_eq!(resp.status().as_u16(), 200);
    assert_eq!(resp.text(), "pong");
}

// `pin_to_addrs` hands the whole set to one request, so a refused first
// address falls back inside reqwest instead of re-sending the body.
#[tokio::test]
async fn pin_to_addrs_falls_back_to_the_next_address_on_connect_failure() {
    use axum::{Router, routing::get};
    let addr = spawn(Router::new().route("/ping", get(|| async { "pong" }))).await;
    let port = addr.port();

    let resp = Client::new()
        .get(format!("http://pinned.invalid:{port}/ping"))
        .pin_to_addrs([
            // The listener is IPv4 only, so this address refuses at once.
            // `127.0.0.2` is not portable: macOS does not route it.
            SocketAddr::new(IpAddr::V6(std::net::Ipv6Addr::LOCALHOST), port),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
        ])
        .send()
        .await
        .expect("the second pinned address must serve the request");

    assert_eq!(resp.text(), "pong");
}

#[tokio::test]
async fn pin_to_addrs_with_no_address_fails_instead_of_sending_unpinned() {
    let result = Client::new()
        .get("http://pinned.invalid:9/ping")
        .pin_to_addrs([])
        .send()
        .await;
    assert!(
        matches!(result, Err(ClientError::InvalidUrl(_))),
        "{result:?}"
    );
}

// A pinned send used to build a new reqwest client, so every request opened a new
// connection. The client's pinned clients keep it: the receiver sees one peer port.
#[tokio::test]
async fn pinned_sends_of_one_client_reuse_the_connection() {
    use axum::extract::ConnectInfo;
    use axum::{Router, routing::post};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route(
        "/hook",
        post(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move { peer.port().to_string() }),
    );
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let client = Client::new();
    let mut peers = Vec::new();
    for _ in 0..3 {
        let resp = client
            .post(format!("http://hooks.invalid:{}/hook", addr.port()))
            .pin_to(addr)
            .text_body("{}")
            .send()
            .await
            .expect("the pinned send reaches the listener");
        peers.push(resp.text());
    }
    assert!(
        peers.iter().all(|p| p == &peers[0]),
        "peer ports: {peers:?}"
    );

    // Another pin for the same host is another client, so another connection.
    let other = client
        .post(format!("http://hooks.invalid:{}/hook", addr.port()))
        .pin_to_addrs([
            SocketAddr::new(IpAddr::V6(std::net::Ipv6Addr::LOCALHOST), addr.port()),
            addr,
        ])
        .text_body("{}")
        .send()
        .await
        .expect("the pinned send reaches the listener");
    assert_ne!(other.text(), peers[0]);
}

#[test]
fn pinned_clients_are_keyed_by_host_addresses_and_timeout() {
    let clients = PinnedClients::default();
    let a = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(93, 184, 215, 14)), 443);
    let b = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(93, 184, 215, 15)), 443);
    let host = || "hooks.example.com".to_owned();
    let len = || clients.0.lock().unwrap().len();

    clients.client(Some((host(), vec![a])), None).unwrap();
    clients.client(Some((host(), vec![a])), None).unwrap();
    assert_eq!(len(), 1, "one key, one client");
    clients.client(Some((host(), vec![b])), None).unwrap();
    clients.client(Some((host(), vec![a, b])), None).unwrap();
    clients
        .client(Some(("other.example.com".to_owned(), vec![a])), None)
        .unwrap();
    clients
        .client(Some((host(), vec![a])), Some(Duration::from_secs(5)))
        .unwrap();
    assert_eq!(len(), 5, "every part of the key makes a new client");

    // No pin, or an empty one, has no key: those clients are not kept.
    clients.client(None, None).unwrap();
    clients.client(Some((host(), Vec::new())), None).unwrap();
    assert_eq!(len(), 5);
}

#[test]
fn pinned_clients_stay_bounded() {
    let clients = PinnedClients::default();
    for port in 0..=u16::try_from(MAX_PINNED_CLIENTS).unwrap() {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(93, 184, 215, 14)), 1000 + port);
        clients
            .client(Some(("hooks.example.com".to_owned(), vec![addr])), None)
            .unwrap();
        assert!(clients.0.lock().unwrap().len() <= MAX_PINNED_CLIENTS);
    }
    assert_eq!(
        clients.0.lock().unwrap().len(),
        1,
        "the full map was dropped"
    );
}

// `localhost` resolves to 127.0.0.1 and/or ::1, both blocked.
#[tokio::test]
async fn get_ssrf_safe_rejects_loopback_host_before_connecting() {
    use axum::{Router, routing::get};
    use std::sync::atomic::AtomicBool;

    let touched = Arc::new(AtomicBool::new(false));
    let touched2 = touched.clone();
    let addr = spawn(Router::new().route(
        "/x",
        get(move || {
            let t = touched2.clone();
            async move {
                t.store(true, Ordering::SeqCst);
                "reached"
            }
        }),
    ))
    .await;

    let result = Client::new()
        .get_ssrf_safe(format!("http://localhost:{}/x", addr.port()))
        .send()
        .await;

    assert!(
        matches!(result, Err(ClientError::SsrfBlocked(_))),
        "expected SsrfBlocked, got {result:?}"
    );
    assert!(
        !touched.load(Ordering::SeqCst),
        "SSRF guard must reject before any connection"
    );
}

#[tokio::test]
async fn get_ssrf_safe_rejects_decimal_encoded_loopback() {
    let result = Client::new()
        .get_ssrf_safe("http://2130706433/")
        .send()
        .await;
    assert!(
        matches!(result, Err(ClientError::SsrfBlocked(_))),
        "expected SsrfBlocked, got {result:?}"
    );
}

// The connect to a real public host cannot run in tests; the `pin_to` and
// `follow_redirects` tests cover that half.
#[tokio::test]
async fn resolve_and_validate_accepts_public_rejects_blocked() {
    let ok = resolve_and_validate("http://8.8.8.8:8080/path")
        .await
        .unwrap();
    assert_eq!(
        ok,
        vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), 8080)]
    );

    // https default port is inferred.
    let ok_https = resolve_and_validate("https://1.1.1.1/").await.unwrap();
    assert_eq!(ok_https.len(), 1);
    assert_eq!(ok_https[0].port(), 443);

    for raw in [
        "http://127.0.0.1/",
        "http://169.254.169.254/latest/meta-data/",
        "http://10.0.0.1/",
        "http://2130706433/",
    ] {
        let err = resolve_and_validate(raw).await;
        assert!(
            matches!(err, Err(ClientError::SsrfBlocked(_))),
            "{raw} should be SsrfBlocked, got {err:?}"
        );
    }
}

// Covers the multi-record DNS path without real multi-record DNS.
#[test]
fn validate_resolved_addrs_returns_all_public_rejects_any_blocked() {
    let v4 = |a, b, c, d, p| SocketAddr::new(IpAddr::V4(Ipv4Addr::new(a, b, c, d)), p);

    let two = vec![v4(1, 1, 1, 1, 443), v4(8, 8, 8, 8, 443)];
    assert_eq!(validate_resolved_addrs(two.clone()).unwrap(), two);

    let mixed = vec![v4(1, 1, 1, 1, 443), v4(10, 0, 0, 1, 443)];
    assert!(
        matches!(
            validate_resolved_addrs(mixed),
            Err(ClientError::SsrfBlocked(_))
        ),
        "a set containing a blocked address must be rejected"
    );

    let v6 = SocketAddr::new(
        IpAddr::V6(Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111)),
        443,
    );
    let mix = vec![v6, v4(8, 8, 8, 8, 443)];
    assert_eq!(validate_resolved_addrs(mix.clone()).unwrap(), mix);
}

// Following the redirect would re-resolve the new host via DNS and escape the pin.
#[tokio::test]
async fn pin_to_does_not_follow_redirect_unpinned() {
    use axum::{Router, routing::get};
    use std::sync::atomic::AtomicBool;

    // The redirect target that must never be reached.
    let touched = Arc::new(AtomicBool::new(false));
    let touched2 = touched.clone();
    let onward = spawn(Router::new().route(
        "/onward",
        get(move || {
            let t = touched2.clone();
            async move {
                t.store(true, Ordering::SeqCst);
                "REACHED"
            }
        }),
    ))
    .await;
    let onward_port = onward.port();

    let start = spawn(Router::new().route(
        "/start",
        get(move || async move { redirect_302(format!("http://127.0.0.1:{onward_port}/onward")) }),
    ))
    .await;
    let start_port = start.port();

    // A domain host, since `pin_to` refuses an IP literal. It reaches the listener only via
    // the pin.
    let resp = Client::new()
        .get(format!("http://pinned.invalid:{start_port}/start"))
        .pin_to(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), start_port))
        .send()
        .await
        .expect("pinned request should return the 302 unfollowed");

    assert_eq!(
        resp.status().as_u16(),
        302,
        "pin_to must return the redirect unfollowed"
    );
    assert!(
        !touched.load(Ordering::SeqCst),
        "pin_to must not silently follow the redirect onward"
    );
}

#[tokio::test]
async fn get_ssrf_safe_rejects_non_http_scheme() {
    for raw in ["ftp://public.example/resource", "gopher://public.example/"] {
        let result = Client::new().get_ssrf_safe(raw).send().await;
        assert!(
            matches!(result, Err(ClientError::InvalidUrl(_))),
            "{raw} should be rejected with InvalidUrl, got {result:?}"
        );
    }
}

// The manual redirect loop strips credentials across origins, as reqwest's own does.
#[tokio::test]
async fn follow_redirects_strips_sensitive_headers_cross_origin() {
    use axum::{Router, routing::get};

    let seen: Arc<Mutex<Option<HeaderMap>>> = Arc::new(Mutex::new(None));
    let seen2 = seen.clone();
    // B records the headers it received. A different port is a different origin.
    let b_addr = spawn(Router::new().route(
        "/dst",
        get(move |headers: HeaderMap| {
            let slot = seen2.clone();
            async move {
                *slot.lock().unwrap() = Some(headers);
                "ok"
            }
        }),
    ))
    .await;
    let b_port = b_addr.port();

    // Listener A 302-redirects onto B.
    let a_addr = spawn(Router::new().route(
        "/",
        get(move || async move { redirect_302(format!("http://127.0.0.1:{b_port}/dst")) }),
    ))
    .await;

    let resp = Client::new()
        .get(format!("http://127.0.0.1:{}/", a_addr.port()))
        .header("authorization", "secret")
        .header("cookie", "session=abc")
        .header("proxy-authorization", "Basic zzz")
        .follow_redirects(3, |_| true)
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status().as_u16(), 200);
    let headers = seen
        .lock()
        .unwrap()
        .clone()
        .expect("listener B must have been reached");
    assert!(
        headers.get("authorization").is_none(),
        "authorization must be stripped on a cross-origin redirect"
    );
    assert!(
        headers.get("cookie").is_none(),
        "cookie must be stripped on a cross-origin redirect"
    );
    assert!(
        headers.get("proxy-authorization").is_none(),
        "proxy-authorization must be stripped on a cross-origin redirect"
    );
}

// A Web Bot Auth signature is a credential: on the default send path a
// cross-origin redirect must not carry it to the next host.
#[tokio::test]
async fn default_redirects_strip_message_signatures_cross_origin() {
    use axum::{Router, routing::get};

    let seen: Arc<Mutex<Option<HeaderMap>>> = Arc::new(Mutex::new(None));
    let seen2 = seen.clone();
    let b_addr = spawn(Router::new().route(
        "/dst",
        get(move |headers: HeaderMap| {
            let slot = seen2.clone();
            async move {
                *slot.lock().unwrap() = Some(headers);
                "ok"
            }
        }),
    ))
    .await;
    let b_port = b_addr.port();
    let a_addr = spawn(Router::new().route(
        "/",
        get(move || async move { redirect_302(format!("http://127.0.0.1:{b_port}/dst")) }),
    ))
    .await;

    let resp = Client::new()
        .get(format!("http://127.0.0.1:{}/", a_addr.port()))
        .header("signature-agent", "\"https://bot.example\"")
        .header("signature-input", "sig1=(\"@authority\")")
        .header("signature", "sig1=:AAAA:")
        .send()
        .await
        .unwrap();

    assert_eq!(
        resp.status().as_u16(),
        200,
        "the redirect is still followed"
    );
    let headers = seen.lock().unwrap().clone().expect("B reached");
    for name in ["signature", "signature-input", "signature-agent"] {
        assert!(headers.get(name).is_none(), "{name} must be stripped");
    }
}

// A Web Bot Auth signature is made when the request is sent, not when
// the builder is configured, so a held builder never sends a stale one.
#[tokio::test]
async fn web_bot_auth_signs_at_send_time() {
    use axum::{Router, routing::get};

    let seen: Arc<Mutex<Option<HeaderMap>>> = Arc::new(Mutex::new(None));
    let seen2 = seen.clone();
    let addr = spawn(Router::new().route(
        "/",
        get(move |headers: HeaderMap| {
            let slot = seen2.clone();
            async move {
                *slot.lock().unwrap() = Some(headers);
                "ok"
            }
        }),
    ))
    .await;
    let key = crate::aeo::web_bot_auth::WebBotAuthKey::from_seed_b64(
        "nWGxne_9WmC6hEr0kuwsxERJxWl7MmkZcDusAxyuf2A",
    )
    .unwrap();
    let signer = crate::aeo::web_bot_auth::WebBotAuthSigner::new(key, "https://bot.example");
    let created = |input: &str| -> u64 {
        input
            .split(";created=")
            .nth(1)
            .and_then(|r| r.split(';').next())
            .and_then(|v| v.parse().ok())
            .unwrap()
    };
    let url = format!("http://127.0.0.1:{}/", addr.port());
    let first = created(&signer.sign_url(&url).unwrap().signature_input);
    let builder = Client::new().get(&url).sign_web_bot_auth(&signer);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    builder.send().await.unwrap();

    let headers = seen.lock().unwrap().clone().expect("reached");
    let sent = headers.get("signature-input").unwrap().to_str().unwrap();
    assert!(created(sent) > first, "{sent}");
    assert_eq!(headers.get_all("signature").iter().count(), 1);
}

// A failure capsule matches a replayed call on the headers the handler
// chose. A Web Bot Auth signature is made new for each send, so it is
// left out, or no replay of a signed call would ever match.
#[cfg(feature = "reporting")]
#[test]
fn capsule_matching_skips_the_web_bot_auth_signature() {
    let key = crate::aeo::web_bot_auth::WebBotAuthKey::from_seed_b64(
        "nWGxne_9WmC6hEr0kuwsxERJxWl7MmkZcDusAxyuf2A",
    )
    .unwrap();
    let signer = crate::aeo::web_bot_auth::WebBotAuthSigner::new(key, "https://bot.example");
    let builder = Client::new()
        .get("https://api.example/x")
        .header("x-kept", "1")
        .sign_web_bot_auth(&signer);
    let names: Vec<String> = caller_headers(&builder)
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert!(names.contains(&"x-kept".to_owned()), "{names:?}");
    assert!(names.contains(&"signature-agent".to_owned()), "{names:?}");
    assert!(!names.contains(&"signature".to_owned()), "{names:?}");
    assert!(!names.contains(&"signature-input".to_owned()), "{names:?}");

    // A handler's own `Signature` header, with no signer, still counts.
    let plain = Client::new()
        .get("https://api.example/x")
        .header("signature", "mine");
    assert_eq!(
        caller_headers(&plain),
        vec![("signature".to_owned(), "mine".to_owned())]
    );
}

#[tokio::test]
async fn follow_redirects_keeps_sensitive_headers_same_origin() {
    use axum::{Router, routing::get};

    let seen: Arc<Mutex<Option<HeaderMap>>> = Arc::new(Mutex::new(None));
    let seen2 = seen.clone();
    let addr = spawn(
        Router::new()
            .route("/", get(|| async { redirect_302("/next".to_owned()) }))
            .route(
                "/next",
                get(move |headers: HeaderMap| {
                    let slot = seen2.clone();
                    async move {
                        *slot.lock().unwrap() = Some(headers);
                        "ok"
                    }
                }),
            ),
    )
    .await;

    let resp = Client::new()
        .get(format!("http://127.0.0.1:{}/", addr.port()))
        .header("authorization", "secret")
        .follow_redirects(3, |_| true)
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status().as_u16(), 200);
    let headers = seen
        .lock()
        .unwrap()
        .clone()
        .expect("/next must have been reached");
    assert_eq!(
        headers.get("authorization").and_then(|v| v.to_str().ok()),
        Some("secret"),
        "authorization must be preserved on a same-origin redirect"
    );
}

// RFC 7231 §6.4.3: a 302 to a POST makes the next hop a bodyless GET.
#[tokio::test]
async fn follow_redirects_302_post_becomes_get() {
    use axum::{
        Router,
        routing::{any, post},
    };

    let seen: Arc<Mutex<Option<(String, HeaderMap, Bytes)>>> = Arc::new(Mutex::new(None));
    let seen2 = seen.clone();
    // B records the method + headers + body it actually received, for any verb.
    let b_addr = spawn(Router::new().route(
        "/dst",
        any(move |method: Method, headers: HeaderMap, body: Bytes| {
            let slot = seen2.clone();
            async move {
                *slot.lock().unwrap() = Some((method.to_string(), headers, body));
                "ok"
            }
        }),
    ))
    .await;
    let b_port = b_addr.port();

    let a_addr = spawn(Router::new().route(
        "/",
        post(move || async move { redirect_302(format!("http://127.0.0.1:{b_port}/dst")) }),
    ))
    .await;

    // `.json(..)` also sets `Content-Type`, which must go with the dropped body.
    let resp = Client::new()
        .post(format!("http://127.0.0.1:{}/", a_addr.port()))
        .json(&serde_json::json!({"payload": true}))
        .follow_redirects(3, |_| true)
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status().as_u16(), 200);
    let (method, headers, body) = seen
        .lock()
        .unwrap()
        .clone()
        .expect("listener B must have been reached");
    assert_eq!(method, "GET", "302 must rewrite POST → GET");
    assert!(body.is_empty(), "302 POST→GET must drop the request body");
    assert!(
        !headers.contains_key(reqwest::header::CONTENT_TYPE),
        "302 POST→GET must drop the Content-Type payload header"
    );
    assert!(
        !headers.contains_key(reqwest::header::CONTENT_LENGTH),
        "302 POST→GET must drop the Content-Length payload header"
    );
}

// RFC 7231 §6.4.7: a 307 keeps both the method and the body.
#[tokio::test]
async fn follow_redirects_307_preserves_method_and_body() {
    use axum::{
        Router,
        routing::{any, post},
    };

    let seen: Arc<Mutex<Option<(String, Bytes)>>> = Arc::new(Mutex::new(None));
    let seen2 = seen.clone();
    let b_addr = spawn(Router::new().route(
        "/dst",
        any(move |method: Method, body: Bytes| {
            let slot = seen2.clone();
            async move {
                *slot.lock().unwrap() = Some((method.to_string(), body));
                "ok"
            }
        }),
    ))
    .await;
    let b_port = b_addr.port();

    let a_addr = spawn(Router::new().route(
        "/",
        post(move || async move { redirect_307(format!("http://127.0.0.1:{b_port}/dst")) }),
    ))
    .await;

    let resp = Client::new()
        .post(format!("http://127.0.0.1:{}/", a_addr.port()))
        .text_body("payload")
        .follow_redirects(3, |_| true)
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status().as_u16(), 200);
    let (method, body) = seen
        .lock()
        .unwrap()
        .clone()
        .expect("listener B must have been reached");
    assert_eq!(method, "POST", "307 must preserve the POST method");
    assert_eq!(
        &body[..],
        b"payload",
        "307 must preserve the request body verbatim"
    );
}

// Tests the plan rather than the network: the only reachable test server is loopback,
// which `get_ssrf_safe` refuses.
#[test]
fn ssrf_redirect_plan_honours_chained_override() {
    let client = Client::new();

    let default = client.get_ssrf_safe("https://example.com/");
    assert_eq!(
        default.ssrf_redirect_plan(),
        (true, SSRF_SAFE_MAX_REDIRECTS),
        "default SSRF-safe path follows up to SSRF_SAFE_MAX_REDIRECTS"
    );

    let none = client.get_ssrf_safe("https://example.com/").no_redirect();
    let (follow, _max) = none.ssrf_redirect_plan();
    assert!(
        !follow,
        "no_redirect() must disable following on the safe path"
    );

    let follow3 = client
        .get_ssrf_safe("https://example.com/")
        .follow_redirects(3, |_| true);
    assert_eq!(
        follow3.ssrf_redirect_plan(),
        (true, 3),
        "follow_redirects(3, ..) must cap the safe path at 3 hops"
    );
}

#[tokio::test]
async fn pin_then_follow_redirects_is_rejected() {
    let result = Client::new()
        .get("http://example.com/")
        .pin_to(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080))
        .follow_redirects(2, |_| true)
        .send()
        .await;

    assert!(
        matches!(result, Err(ClientError::IncompatiblePinRedirect(_))),
        "expected IncompatiblePinRedirect, got {result:?}"
    );
}

// Chaining order does not matter.
#[tokio::test]
async fn follow_redirects_then_pin_is_rejected() {
    let result = Client::new()
        .get("http://example.com/")
        .follow_redirects(2, |_| true)
        .pin_to(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080))
        .send()
        .await;

    assert!(
        matches!(result, Err(ClientError::IncompatiblePinRedirect(_))),
        "expected IncompatiblePinRedirect, got {result:?}"
    );
}

#[tokio::test]
async fn pin_with_no_redirect_is_allowed() {
    use axum::{Router, routing::get};

    let addr = spawn(Router::new().route(
        "/start",
        get(|| async { redirect_302("http://127.0.0.1:1/onward".to_owned()) }),
    ))
    .await;
    let port = addr.port();

    // A domain host, since `pin_to` refuses an IP literal.
    let resp = Client::new()
        .get(format!("http://pinned.invalid:{port}/start"))
        .pin_to(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port))
        .no_redirect()
        .send()
        .await
        .expect("pin_to + no_redirect must return the 3xx unfollowed, not error");

    assert_eq!(
        resp.status().as_u16(),
        302,
        "pin_to + no_redirect returns the redirect verbatim"
    );
}

// Unguarded, the socket would connect to the literal 198.51.100.1, not the pinned
// 127.0.0.1.
#[tokio::test]
async fn pin_to_ipv4_literal_host_is_rejected() {
    let result = Client::new()
        .get("http://198.51.100.1:8080/")
        .pin_to(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080))
        .send()
        .await;

    assert!(
        matches!(result, Err(ClientError::PinRequiresDomainHost(_))),
        "expected PinRequiresDomainHost, got {result:?}"
    );
}

#[tokio::test]
async fn pin_to_ipv6_literal_host_is_rejected() {
    let result = Client::new()
        .get("http://[2606:4700::1111]/")
        .pin_to(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080))
        .send()
        .await;

    assert!(
        matches!(result, Err(ClientError::PinRequiresDomainHost(_))),
        "expected PinRequiresDomainHost, got {result:?}"
    );
}

#[tokio::test]
async fn get_ssrf_safe_with_pin_to_is_rejected() {
    let result = Client::new()
        .get_ssrf_safe("http://example.com/")
        .pin_to(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080))
        .send()
        .await;

    assert!(
        matches!(result, Err(ClientError::PinNotAllowedWithSsrfSafe(_))),
        "expected PinNotAllowedWithSsrfSafe, got {result:?}"
    );
}

// reqwest follows only 301/302/303/307/308, so a 304 with `Location` is returned as is.
#[tokio::test]
async fn follow_redirects_does_not_follow_304_with_location() {
    use axum::{Router, routing::get};
    use std::sync::atomic::AtomicBool;

    // Listener B must never be reached.
    let touched = Arc::new(AtomicBool::new(false));
    let touched2 = touched.clone();
    let b_addr = spawn(Router::new().route(
        "/dst",
        get(move || {
            let t = touched2.clone();
            async move {
                t.store(true, Ordering::SeqCst);
                "SHOULD-NOT-BE-HIT"
            }
        }),
    ))
    .await;
    let b_port = b_addr.port();

    // Listener A returns 304 + Location pointing at B.
    let a_addr = spawn(Router::new().route(
        "/start",
        get(move || async move {
            response_with_location(304, format!("http://127.0.0.1:{b_port}/dst"))
        }),
    ))
    .await;

    let resp = Client::new()
        .get(format!("http://127.0.0.1:{}/start", a_addr.port()))
        .follow_redirects(5, |_| true)
        .send()
        .await
        .unwrap();

    assert_eq!(
        resp.status().as_u16(),
        304,
        "a 304 with a Location header must be returned verbatim, not followed"
    );
    assert!(
        !touched.load(Ordering::SeqCst),
        "the 304 Location target must never be requested"
    );
}

#[tokio::test]
async fn follow_redirects_does_not_follow_300_with_location() {
    use axum::{Router, routing::get};
    use std::sync::atomic::AtomicBool;

    let touched = Arc::new(AtomicBool::new(false));
    let touched2 = touched.clone();
    let b_addr = spawn(Router::new().route(
        "/dst",
        get(move || {
            let t = touched2.clone();
            async move {
                t.store(true, Ordering::SeqCst);
                "SHOULD-NOT-BE-HIT"
            }
        }),
    ))
    .await;
    let b_port = b_addr.port();

    let a_addr = spawn(Router::new().route(
        "/start",
        get(move || async move {
            response_with_location(300, format!("http://127.0.0.1:{b_port}/dst"))
        }),
    ))
    .await;

    let resp = Client::new()
        .get(format!("http://127.0.0.1:{}/start", a_addr.port()))
        .follow_redirects(5, |_| true)
        .send()
        .await
        .unwrap();

    assert_eq!(
        resp.status().as_u16(),
        300,
        "a 300 with a Location header must be returned verbatim, not followed"
    );
    assert!(
        !touched.load(Ordering::SeqCst),
        "the 300 Location target must never be requested"
    );
}

// ── Issue #3058: deadline and retry budget on the real send paths ────────
#[allow(clippy::large_futures, reason = "test futures, awaited once")]
mod deadline_and_budget {
    use super::super::*;
    use super::{
        Arc, AtomicBool, Bytes, DEADLINE_HEADER, Deadline, Duration, HeaderMap, Method, Mutex,
        Ordering, RetryBudget, RetryBudgetConfig, RetryBudgets, RetryGate, RetryKind, SendOptions,
        send_one, set_referer, throttle_host, url_host,
    };
    use std::sync::atomic::AtomicU32;

    /// A server that counts hits on `/x`. It answers with `status` and
    /// `headers`, or never when `status` is `None`.
    async fn counting(
        status: Option<u16>,
        headers: &'static [(&'static str, &'static str)],
    ) -> (String, Arc<AtomicU32>) {
        let hits = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&hits);
        let app = axum::Router::new().route(
            "/x",
            axum::routing::get(move || {
                counter.fetch_add(1, Ordering::SeqCst);
                async move {
                    let Some(code) = status else {
                        return std::future::pending().await;
                    };
                    let mut response = axum::response::Response::builder().status(code);
                    for (name, value) in headers {
                        response = response.header(*name, *value);
                    }
                    response.body(axum::body::Body::empty()).unwrap()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://127.0.0.1:{}/x", addr.port()), hits)
    }

    /// A client whose budget allows one transient retry and never refills.
    fn one_retry_client() -> Client {
        let mut config = crate::config::HttpClientConfig::default();
        config.retry_budget.capacity = 14;
        config.retry_budget.retry_ratio = 0.0;
        Client::from_config(&config)
    }

    /// Run `send` under a deadline `after` from now, with a 5 s safety
    /// limit.
    async fn with_deadline(
        after: Duration,
        send: impl std::future::Future<Output = Result<Response, ClientError>>,
    ) -> Result<Response, ClientError> {
        tokio::time::timeout(Duration::from_secs(5), Deadline::after(after).scope(send))
            .await
            .expect("the deadline must stop the call")
    }

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        let guard = crate::circuit_breaker::TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::circuit_breaker::global_registry().clear();
        guard
    }

    /// A server where `/r` waits `delay`, then redirects to `/t`. Both
    /// record the deadline header they get.
    async fn redirecting(delay: Duration) -> (String, Arc<Mutex<Vec<(String, u64)>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = |path: &'static str, seen: Arc<Mutex<Vec<(String, u64)>>>| {
            move |headers: HeaderMap| {
                let millis = headers
                    .get(DEADLINE_HEADER)
                    .and_then(|value| value.to_str().ok()?.parse().ok())
                    .unwrap_or(u64::MAX);
                seen.lock().unwrap().push((path.to_owned(), millis));
            }
        };
        let at_r = record("/r", Arc::clone(&seen));
        let at_t = record("/t", Arc::clone(&seen));
        let app = axum::Router::new()
            .route(
                "/r",
                axum::routing::get(move |headers: HeaderMap| async move {
                    at_r(headers);
                    tokio::time::sleep(delay).await;
                    axum::response::Redirect::temporary("/t")
                }),
            )
            .route(
                "/t",
                axum::routing::get(move |headers: HeaderMap| async move {
                    at_t(headers);
                    "done"
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://127.0.0.1:{}/r", addr.port()), seen)
    }

    #[tokio::test]
    async fn plain_path_sends_a_fresh_deadline_header_after_a_redirect() {
        let (url, seen) = redirecting(Duration::from_millis(500)).await;
        let response = with_deadline(Duration::from_secs(3), Client::new().get(&url).send())
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 200);
        let seen = seen.lock().unwrap().clone();
        let [(first, at_origin), (second, at_target)] = seen.as_slice() else {
            panic!("two hops: {seen:?}");
        };
        assert_eq!((first.as_str(), second.as_str()), ("/r", "/t"));
        assert!(*at_origin <= 3_000, "{seen:?}");
        assert!(
            *at_target + 400 <= *at_origin,
            "the target gets the time left after the redirect: {seen:?}"
        );
    }

    #[tokio::test]
    async fn a_redirected_connect_error_charges_the_destination_budget() {
        // A port with nothing listening on it.
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_port = closed.local_addr().unwrap().port();
        drop(closed);
        let target = format!("http://127.0.0.1:{dead_port}/t");
        let app = axum::Router::new().route(
            "/r",
            axum::routing::get(move || {
                let target = target.clone();
                async move { axum::response::Redirect::temporary(&target) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin_port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let client = Client::from_config(&crate::config::HttpClientConfig::default());
        let budgets = client.retry.budgets.clone().unwrap();
        let result = client
            .get(format!("http://127.0.0.1:{origin_port}/r"))
            .retries(1)
            .send()
            .await;
        assert!(result.is_err(), "{result:?}");
        let full = f64::from(RetryBudgetConfig::default().capacity);
        let origin = budgets.for_host(&format!("127.0.0.1:{origin_port}"));
        let destination = budgets.for_host(&format!("127.0.0.1:{dead_port}"));
        assert!((origin.available() - full).abs() < f64::EPSILON, "origin");
        assert!(destination.available() < full, "the destination paid");
    }

    #[tokio::test]
    async fn a_redirect_under_a_deadline_sets_referer() {
        let seen = Arc::new(Mutex::new(None));
        let record = Arc::clone(&seen);
        let app = axum::Router::new()
            .route(
                "/r",
                axum::routing::get(|| async { axum::response::Redirect::temporary("/t") }),
            )
            .route(
                "/t",
                axum::routing::get(move |headers: HeaderMap| async move {
                    *record.lock().unwrap() = headers
                        .get(reqwest::header::REFERER)
                        .map(|value| value.to_str().unwrap().to_owned());
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let origin = format!("http://127.0.0.1:{port}/r");
        let response = with_deadline(Duration::from_secs(3), Client::new().get(&origin).send())
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 200);
        assert_eq!(seen.lock().unwrap().as_deref(), Some(origin.as_str()));
    }

    #[test]
    fn referer_drops_credentials_and_is_not_sent_on_a_downgrade() {
        let mut headers = HeaderMap::new();
        set_referer(&mut headers, "https://b/x", "https://u:p@a/y#frag");
        assert_eq!(headers[reqwest::header::REFERER], "https://a/y");
        set_referer(&mut headers, "http://c/z", "https://b/x");
        assert!(!headers.contains_key(reqwest::header::REFERER));
    }

    #[test]
    fn every_host_of_a_redirect_chain_is_refilled() {
        let budgets = Arc::new(RetryBudgets::new(&RetryBudgetConfig::default()));
        let middle = budgets.for_host("b:443");
        let last = budgets.for_host("c:443");
        while middle.try_acquire(RetryKind::Transient) {}
        while last.try_acquire(RetryKind::Transient) {}
        let (middle_before, last_before) = (middle.available(), last.available());
        let gate = RetryGate::with_deadline(None, Some(Arc::clone(&budgets)), Some("a:443"), true);
        let mut seen = std::collections::HashSet::new();
        gate.record_destinations(
            &[
                "https://b/1".to_owned(),
                "https://c/2".to_owned(),
                "https://c/3".to_owned(),
            ],
            &mut seen,
        );
        assert!(middle.available() > middle_before, "the middle host");
        let one_refill = middle.available() - middle_before;
        assert!(
            (last.available() - last_before - one_refill).abs() < f64::EPSILON,
            "one refill per host"
        );
    }

    /// A server whose `/r` answers 302 with `location`, and whose `/t`
    /// answers 200. With `endless`, the 302 body never ends.
    async fn redirect_server(location: &'static str, endless: bool) -> String {
        let app = axum::Router::new()
            .route(
                "/r",
                axum::routing::get(move || async move {
                    let body = if endless {
                        axum::body::Body::from_stream(futures::stream::pending::<
                            Result<Bytes, std::io::Error>,
                        >())
                    } else {
                        axum::body::Body::empty()
                    };
                    axum::response::Response::builder()
                        .status(302)
                        .header("location", location)
                        .body(body)
                        .unwrap()
                }),
            )
            .route("/t", axum::routing::get(|| async { "done" }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://127.0.0.1:{port}/r")
    }

    #[tokio::test]
    async fn a_redirect_under_a_deadline_does_not_read_the_redirect_body() {
        let url = redirect_server("/t", true).await;
        let response = with_deadline(Duration::from_secs(3), Client::new().get(&url).send())
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 200);
        assert_eq!(response.text(), "done");
    }

    #[tokio::test]
    async fn a_bad_location_under_a_deadline_returns_the_redirect() {
        let url = redirect_server("http://[::1", false).await;
        let response = with_deadline(Duration::from_secs(3), Client::new().get(&url).send())
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 302);
        let plain = Client::new().get(&url).send().await.unwrap();
        assert_eq!(
            plain.status().as_u16(),
            302,
            "the same as without a deadline"
        );
    }

    #[tokio::test]
    async fn a_redirect_chain_under_a_deadline_shares_one_retry_count() {
        use axum::response::IntoResponse;
        let origin_hits = Arc::new(AtomicU32::new(0));
        let target_hits = Arc::new(AtomicU32::new(0));
        let (origin, target) = (Arc::clone(&origin_hits), Arc::clone(&target_hits));
        // Each hop fails once, then works.
        let app = axum::Router::new()
            .route(
                "/r",
                axum::routing::get(move || async move {
                    if origin.fetch_add(1, Ordering::SeqCst) == 0 {
                        axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response()
                    } else {
                        axum::response::Redirect::temporary("/t").into_response()
                    }
                }),
            )
            .route(
                "/t",
                axum::routing::get(move || async move {
                    if target.fetch_add(1, Ordering::SeqCst) == 0 {
                        axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response()
                    } else {
                        "done".into_response()
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let url = format!("http://127.0.0.1:{port}/r");
        let response = with_deadline(
            Duration::from_secs(3),
            Client::new().get(&url).retries(1).send(),
        )
        .await
        .unwrap();
        assert_eq!(response.status().as_u16(), 503, "the one retry is spent");
        assert_eq!(origin_hits.load(Ordering::SeqCst), 2);
        assert_eq!(target_hits.load(Ordering::SeqCst), 1);
    }

    /// Entropy that always draws one value.
    #[derive(Debug)]
    struct FixedDraw(u64);

    impl crate::entropy::Entropy for FixedDraw {
        fn next_u64(&self) -> u64 {
            self.0
        }
        fn fill_bytes(&self, dest: &mut [u8]) {
            dest.fill(0);
        }
    }

    #[tokio::test]
    async fn a_cross_origin_redirect_under_a_deadline_strips_what_reqwest_strips() {
        let seen: Arc<std::sync::Mutex<Option<HeaderMap>>> = Arc::new(std::sync::Mutex::new(None));
        let slot = Arc::clone(&seen);
        let target = super::spawn(axum::Router::new().route(
            "/dst",
            axum::routing::get(move |headers: HeaderMap| {
                let slot = Arc::clone(&slot);
                async move {
                    *slot.lock().unwrap() = Some(headers);
                    "ok"
                }
            }),
        ))
        .await;
        let target_port = target.port();
        let origin = super::spawn(axum::Router::new().route(
            "/",
            axum::routing::get(move || async move {
                super::redirect_302(format!("http://127.0.0.1:{target_port}/dst"))
            }),
        ))
        .await;
        let response = with_deadline(
            Duration::from_secs(3),
            Client::new()
                .get(format!("http://127.0.0.1:{}/", origin.port()))
                .header("authorization", "secret")
                .header("cookie", "a=b")
                .header("cookie2", "c=d")
                .header("proxy-authorization", "Basic zzz")
                .header("www-authenticate", "Basic realm=x")
                .send(),
        )
        .await
        .unwrap();
        assert_eq!(response.status().as_u16(), 200);
        let headers = seen.lock().unwrap().clone().expect("target reached");
        for name in [
            "authorization",
            "cookie",
            "cookie2",
            "proxy-authorization",
            "www-authenticate",
        ] {
            assert!(headers.get(name).is_none(), "{name} reached the target");
        }
    }

    #[tokio::test]
    async fn a_retry_cancelled_during_its_backoff_gives_its_tokens_back() {
        let (url, hits) = counting(Some(502), &[]).await;
        let host = url_host(&url).unwrap();
        // The first retry waits 100 % 101 = 100 ms.
        let mut client = Client::new();
        client.entropy = Arc::new(FixedDraw(100));
        let budget = client.retry.budgets.clone().unwrap().for_host(&host);
        let full = f64::from(RetryBudgetConfig::default().capacity);
        // Cancel once the retry's tokens are taken: that happens when the
        // first attempt has failed and the backoff starts, however long
        // the first attempt took. A fixed wall-clock timeout fired before
        // the first attempt finished on a slow runner.
        let in_backoff = async {
            loop {
                if (budget.available() - full).abs() >= f64::EPSILON {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        tokio::select! {
            result = client.get(&url).retries(3).send() => {
                panic!("the send finished instead of being cancelled: {result:?}");
            }
            () = in_backoff => {}
        }
        assert_eq!(hits.load(Ordering::SeqCst), 1, "cancelled in the backoff");
        assert!(
            (budget.available() - full).abs() < f64::EPSILON,
            "no retry ran, so none is paid for: {}",
            budget.available()
        );
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_deadline_stop_on_the_custom_path_is_not_a_throttle_reject() {
        let _lock = crate::circuit_breaker::TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::circuit_breaker::global_registry().clear();
        let (url, _hits) = counting(None, &[]).await;
        let throttle = Arc::new(crate::admission::AdaptiveThrottle::new(
            2.0,
            Duration::from_secs(120),
        ));
        let client = Client {
            resilience_config: Some(Arc::new(crate::config::ResilienceConfig::default())),
            throttle: Some(Arc::clone(&throttle)),
            ..Client::new()
        };
        for _ in 0..10 {
            let result = with_deadline(
                Duration::from_millis(30),
                client.get(&url).no_redirect().breaker_scoped().send(),
            )
            .await;
            assert!(
                matches!(result, Err(ClientError::DeadlineExceeded)),
                "{result:?}"
            );
        }
        let host = throttle_host(&url).unwrap();
        assert!(
            throttle.reject_probability(&host, crate::time::ambient_instant()) < f64::EPSILON,
            "the caller's deadline is not the host's reject"
        );
        crate::circuit_breaker::global_registry().clear();
    }

    #[tokio::test]
    async fn the_throttle_applies_under_a_deadline() {
        let (url, hits) = counting(Some(503), &[]).await;
        let throttle = Arc::new(crate::admission::AdaptiveThrottle::new(
            2.0,
            Duration::from_secs(120),
        ));
        // The lowest draw: the throttle rejects every attempt whose reject
        // probability is above 0. With OS entropy the count depended on
        // the draws, and on whether the host's circuit breaker opened
        // first and took the calls before the throttle saw them.
        let mut client = Client {
            throttle: Some(Arc::clone(&throttle)),
            ..Client::new()
        };
        client.entropy = Arc::new(FixedDraw(0));
        let mut throttled = 0;
        for _ in 0..100 {
            let result =
                with_deadline(Duration::from_secs(5), client.get(&url).no_retry().send()).await;
            if matches!(result, Err(ClientError::ThrottledLocally { .. })) {
                throttled += 1;
            }
        }
        // The first call has nothing to go on and reaches the host; its
        // 503 makes every later attempt's probability above 0.
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "only the first call is sent"
        );
        assert_eq!(throttled, 99, "the deadline path must use the throttle");
    }

    #[tokio::test]
    async fn each_retry_under_a_deadline_is_a_throttle_attempt() {
        use axum::response::IntoResponse;
        // Each call gets 503, 503, then 200.
        let hits = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&hits);
        let upstream = super::spawn(axum::Router::new().route(
            "/x",
            axum::routing::get(move || {
                let status = if counter.fetch_add(1, Ordering::SeqCst) % 3 < 2 {
                    axum::http::StatusCode::SERVICE_UNAVAILABLE
                } else {
                    axum::http::StatusCode::OK
                };
                async move { status.into_response() }
            }),
        ))
        .await;
        let url = format!("http://127.0.0.1:{}/x", upstream.port());
        let throttle = Arc::new(crate::admission::AdaptiveThrottle::new(
            2.0,
            Duration::from_secs(120),
        ));
        // The highest draw: the throttle never rejects, so every call
        // runs its three attempts.
        let mut client = Client {
            throttle: Some(Arc::clone(&throttle)),
            ..Client::new()
        };
        client.entropy = Arc::new(FixedDraw(u64::MAX));
        for _ in 0..10 {
            let response =
                with_deadline(Duration::from_secs(4), client.get(&url).retries(2).send())
                    .await
                    .unwrap();
            assert_eq!(response.status().as_u16(), 200);
        }
        assert_eq!(hits.load(Ordering::SeqCst), 30);
        // 30 attempts, 10 accepts: below 1/K, as on the path without a
        // deadline. One count per call would hide the 503s.
        let host = throttle_host(&url).unwrap();
        assert!(
            throttle.reject_probability(&host, crate::time::ambient_instant()) > 0.3,
            "each attempt counts"
        );
    }

    #[tokio::test]
    async fn a_retry_sends_what_is_left_of_the_callers_deadline_header() {
        use axum::response::IntoResponse;
        // The first attempt takes 60 ms and fails; the retry works.
        let seen: Arc<std::sync::Mutex<Vec<u64>>> = Arc::default();
        let slot = Arc::clone(&seen);
        let upstream = super::spawn(axum::Router::new().route(
            "/x",
            axum::routing::get(move |headers: HeaderMap| {
                let slot = Arc::clone(&slot);
                async move {
                    let value = headers
                        .get(DEADLINE_HEADER)
                        .and_then(|v| v.to_str().ok()?.parse().ok())
                        .unwrap_or(u64::MAX);
                    let first = {
                        let mut seen = slot.lock().unwrap();
                        seen.push(value);
                        seen.len() == 1
                    };
                    if first {
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        axum::http::StatusCode::BAD_GATEWAY.into_response()
                    } else {
                        axum::http::StatusCode::OK.into_response()
                    }
                }
            }),
        ))
        .await;
        // A zero draw: the retry starts at once.
        let mut client = Client::new();
        client.entropy = Arc::new(FixedDraw(0));
        let response = with_deadline(
            Duration::from_secs(4),
            client
                .get(format!("http://127.0.0.1:{}/x", upstream.port()))
                .header(DEADLINE_HEADER, "200")
                .retries(1)
                .send(),
        )
        .await
        .unwrap();
        assert_eq!(response.status().as_u16(), 200);
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 2);
        assert!(seen[0] <= 200, "{seen:?}");
        // 60 ms of the caller's 200 ms are gone.
        assert!(
            seen[1] <= 140,
            "the retry re-extended the deadline: {seen:?}"
        );
    }

    #[tokio::test]
    async fn a_redirect_chain_under_a_deadline_keeps_the_client_timeout() {
        use axum::response::IntoResponse;
        // Each hop takes 200 ms: 400 ms in all, over the 300 ms timeout.
        let app = axum::Router::new()
            .route(
                "/a",
                axum::routing::get(|| async {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    axum::response::Redirect::temporary("/b").into_response()
                }),
            )
            .route(
                "/b",
                axum::routing::get(|| async {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    "ok"
                }),
            );
        let upstream = super::spawn(app).await;
        let mut client = Client::new();
        client.retry_policy.request_timeout = Some(Duration::from_millis(300));
        let result = with_deadline(
            Duration::from_secs(4),
            client
                .get(format!("http://127.0.0.1:{}/a", upstream.port()))
                .no_retry()
                .send(),
        )
        .await;
        // Without a deadline, reqwest's one timeout covers the redirects.
        assert!(
            matches!(&result, Err(ClientError::Request(e)) if e.is_timeout()),
            "the chain must not get a new timeout per hop: {result:?}"
        );
    }

    #[tokio::test]
    async fn without_a_deadline_a_retry_sends_what_is_left_of_the_callers_header() {
        use axum::response::IntoResponse;
        // The first attempt takes 60 ms and fails; the retry works.
        let seen: Arc<std::sync::Mutex<Vec<u64>>> = Arc::default();
        let slot = Arc::clone(&seen);
        let upstream = super::spawn(axum::Router::new().route(
            "/x",
            axum::routing::get(move |headers: HeaderMap| {
                let slot = Arc::clone(&slot);
                async move {
                    let first = {
                        let mut seen = slot.lock().unwrap();
                        seen.push(header_millis(&headers));
                        seen.len() == 1
                    };
                    if first {
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        axum::http::StatusCode::BAD_GATEWAY.into_response()
                    } else {
                        axum::http::StatusCode::OK.into_response()
                    }
                }
            }),
        ))
        .await;
        let mut client = Client::new();
        client.entropy = Arc::new(FixedDraw(0));
        // No task deadline: only the caller's header.
        let response = client
            .get(format!("http://127.0.0.1:{}/x", upstream.port()))
            .header(DEADLINE_HEADER, "200")
            .retries(1)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 200);
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen[0], 200, "{seen:?}");
        assert!(seen[1] <= 140, "the retry re-extended the header: {seen:?}");
    }

    #[tokio::test]
    async fn without_a_deadline_a_redirect_hop_sends_what_is_left_of_the_callers_header() {
        use axum::response::IntoResponse;
        let seen: Arc<std::sync::Mutex<Vec<u64>>> = Arc::default();
        let (at_a, at_b) = (Arc::clone(&seen), Arc::clone(&seen));
        let app = axum::Router::new()
            .route(
                "/a",
                axum::routing::get(move |headers: HeaderMap| async move {
                    at_a.lock().unwrap().push(header_millis(&headers));
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    axum::response::Redirect::temporary("/b").into_response()
                }),
            )
            .route(
                "/b",
                axum::routing::get(move |headers: HeaderMap| async move {
                    at_b.lock().unwrap().push(header_millis(&headers));
                    "ok"
                }),
            );
        let upstream = super::spawn(app).await;
        let response = Client::new()
            .get(format!("http://127.0.0.1:{}/a", upstream.port()))
            .header(DEADLINE_HEADER, "200")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 200);
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 2, "{seen:?}");
        assert_eq!(seen[0], 200, "{seen:?}");
        assert!(seen[1] <= 140, "the hop re-extended the header: {seen:?}");
    }

    /// The [`DEADLINE_HEADER`] value of a request, or `u64::MAX`.
    fn header_millis(headers: &HeaderMap) -> u64 {
        headers
            .get(DEADLINE_HEADER)
            .and_then(|v| v.to_str().ok()?.parse().ok())
            .unwrap_or(u64::MAX)
    }

    #[tokio::test]
    async fn a_redirect_hop_continues_the_chain_backoff() {
        use axum::response::IntoResponse;
        let origin_hits = Arc::new(AtomicU32::new(0));
        let target_hits = Arc::new(AtomicU32::new(0));
        let (origin, target) = (Arc::clone(&origin_hits), Arc::clone(&target_hits));
        // Each hop fails once, then works.
        let app = axum::Router::new()
            .route(
                "/r",
                axum::routing::get(move || async move {
                    if origin.fetch_add(1, Ordering::SeqCst) == 0 {
                        axum::http::StatusCode::BAD_GATEWAY.into_response()
                    } else {
                        axum::response::Redirect::temporary("/t").into_response()
                    }
                }),
            )
            .route(
                "/t",
                axum::routing::get(move || async move {
                    if target.fetch_add(1, Ordering::SeqCst) == 0 {
                        axum::http::StatusCode::BAD_GATEWAY.into_response()
                    } else {
                        "done".into_response()
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let url = format!("http://127.0.0.1:{port}/r");
        // 20_099 = 101 × 199: the first retry waits 20_099 % 101 = 0 ms,
        // the second 20_099 % 201 = 200 ms.
        let mut client = Client::new();
        client.entropy = Arc::new(FixedDraw(20_099));
        let start = std::time::Instant::now();
        let response = with_deadline(Duration::from_secs(5), client.get(&url).retries(2).send())
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 200);
        assert_eq!(origin_hits.load(Ordering::SeqCst), 2);
        assert_eq!(target_hits.load(Ordering::SeqCst), 2);
        assert!(
            start.elapsed() >= Duration::from_millis(200),
            "the hop's retry is the chain's second: {:?}",
            start.elapsed()
        );
    }

    #[tokio::test]
    async fn a_post_redirected_to_get_under_a_deadline_gets_no_retry() {
        use axum::response::IntoResponse;
        let target_hits = Arc::new(AtomicU32::new(0));
        let target = Arc::clone(&target_hits);
        let app = axum::Router::new()
            .route(
                "/r",
                axum::routing::post(|| async { axum::response::Redirect::to("/t") }),
            )
            .route(
                "/t",
                axum::routing::get(move || async move {
                    if target.fetch_add(1, Ordering::SeqCst) == 0 {
                        axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response()
                    } else {
                        "done".into_response()
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let url = format!("http://127.0.0.1:{port}/r");
        let response = with_deadline(
            Duration::from_secs(3),
            Client::new().post(&url).retries(3).send(),
        )
        .await
        .unwrap();
        assert_eq!(response.status().as_u16(), 503, "as without a deadline");
        assert_eq!(target_hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_backoff_past_the_hop_deadline_returns_the_response() {
        let (url, hits) = counting(Some(502), &[]).await;
        let policy = RetryPolicy {
            max_retries: 20,
            ..RetryPolicy::default()
        };
        let gate = RetryGate::with_deadline(None, None, None, true);
        // Warm the connection. A cold first connect on a slow runner
        // must not use up the hop deadline.
        let client = reqwest::Client::new();
        let _ = client.get(&url).send().await;
        let result = send_one(
            &client,
            &Method::GET,
            &url,
            &HeaderMap::new(),
            None,
            &policy, // A fixed draw gives the backoffs 97, 199, 400 and 400 ms. The
            // fourth passes the 1 s deadline, and the last retry starts
            // with about 300 ms left. A random draw can start a last retry
            // with only `MIN_ATTEMPT` left, and a Windows timer can use
            // all of it.
            &FixedDraw(400),
            SendOptions {
                discard_response_body: false,
                suppress_retries: false,
                skip_redirect_body: false,
            },
            Some(crate::time::ambient_instant() + Duration::from_secs(1)),
            &gate,
            None,
            None,
        )
        .await;
        assert_eq!(
            result.map(|response| response.status().as_u16()).ok(),
            Some(502),
            "the last response, not a deadline error"
        );
        // The warm-up request, the first attempt and at least one retry.
        assert!(hits.load(Ordering::SeqCst) >= 3, "no retry ran");
    }

    #[tokio::test]
    async fn a_transport_retry_past_the_hop_deadline_is_not_charged() {
        let app = axum::Router::new().route(
            "/hang",
            axum::routing::get(|| async {
                std::future::pending::<()>().await;
                ""
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let host = format!("127.0.0.1:{port}");
        let budgets = Arc::new(RetryBudgets::new(&RetryBudgetConfig::default()));
        let gate = RetryGate::with_deadline(None, Some(Arc::clone(&budgets)), Some(&host), true);
        // The attempt uses up the hop: no retry can follow it.
        let result = send_one(
            &reqwest::Client::new(),
            &Method::GET,
            &format!("http://{host}/hang"),
            &HeaderMap::new(),
            None,
            &RetryPolicy::default(),
            &crate::entropy::SeededEntropy::new(1),
            SendOptions::default(),
            Some(crate::time::ambient_instant() + Duration::from_millis(200)),
            &gate,
            None,
            None,
        )
        .await;
        assert!(result.is_err(), "{result:?}");
        let full = f64::from(RetryBudgetConfig::default().capacity);
        let available = budgets.for_host(&host).available();
        assert!(
            (full - available).abs() < f64::EPSILON,
            "no tokens for a retry that cannot run: {available}"
        );
    }

    #[tokio::test]
    async fn a_retry_needs_a_minimum_attempt_before_the_hop_deadline() {
        let (url, hits) = counting(Some(502), &[]).await;
        let gate = RetryGate::with_deadline(None, None, None, true);
        // The 100 ms backoff ends before the hop deadline, but leaves less
        // than `MIN_ATTEMPT` for the retry.
        let result = send_one(
            &reqwest::Client::new(),
            &Method::GET,
            &url,
            &HeaderMap::new(),
            None,
            &RetryPolicy::default(),
            &FixedDraw(100),
            SendOptions {
                discard_response_body: false,
                suppress_retries: false,
                skip_redirect_body: false,
            },
            Some(crate::time::ambient_instant() + Duration::from_millis(105)),
            &gate,
            None,
            None,
        )
        .await;
        assert_eq!(
            result.map(|response| response.status().as_u16()).ok(),
            Some(502),
            "the response, not a retry that cannot run"
        );
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn an_origin_failure_after_a_redirect_charges_the_origin() {
        // The first request redirects to a dead port; later ones hang.
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_port = closed.local_addr().unwrap().port();
        drop(closed);
        let target = format!("http://127.0.0.1:{dead_port}/t");
        let hits = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&hits);
        let app = axum::Router::new().route(
            "/r",
            axum::routing::get(move || {
                let target = target.clone();
                let first = counter.fetch_add(1, Ordering::SeqCst) == 0;
                async move {
                    if !first {
                        std::future::pending::<()>().await;
                    }
                    axum::response::Redirect::temporary(&target)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin_port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let client = Client::with_timeout(Duration::from_millis(300));
        let budgets = client.retry.budgets.clone().unwrap();
        let result = client
            .get(format!("http://127.0.0.1:{origin_port}/r"))
            .retries(2)
            .send()
            .await;
        assert!(result.is_err(), "{result:?}");
        let full = f64::from(RetryBudgetConfig::default().capacity);
        let cost = f64::from(RetryBudgetConfig::default().transient_cost);
        let origin = budgets.for_host(&format!("127.0.0.1:{origin_port}"));
        let dead = budgets.for_host(&format!("127.0.0.1:{dead_port}"));
        assert!(
            (full - dead.available() - cost).abs() < f64::EPSILON,
            "the dead target pays its one retry: {}",
            dead.available()
        );
        assert!(
            (full - origin.available() - cost).abs() < f64::EPSILON,
            "the origin pays the retry after its own timeout: {}",
            origin.available()
        );
    }

    #[tokio::test]
    async fn a_redirect_host_is_refilled_when_the_final_body_fails() {
        // The target's body fails after the head.
        let target_app = axum::Router::new().route(
            "/t",
            axum::routing::get(|| async {
                axum::body::Body::from_stream(futures::stream::once(async {
                    Err::<Bytes, _>(std::io::Error::other("broken body"))
                }))
            }),
        );
        let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_port = target_listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(target_listener, target_app).await.unwrap() });
        let target = format!("http://127.0.0.1:{target_port}/t");
        let origin_app = axum::Router::new().route(
            "/r",
            axum::routing::get(move || {
                let target = target.clone();
                async move { axum::response::Redirect::temporary(&target) }
            }),
        );
        let origin_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin_port = origin_listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(origin_listener, origin_app).await.unwrap() });

        let client = Client::new();
        let budgets = client.retry.budgets.clone().unwrap();
        let drained = budgets.for_host(&format!("127.0.0.1:{target_port}"));
        while drained.try_acquire(RetryKind::Transient) {}
        let before = drained.available();
        let result = client
            .get(format!("http://127.0.0.1:{origin_port}/r"))
            .send()
            .await;
        assert!(result.is_err(), "{result:?}");
        assert!(drained.available() > before, "the target got its refill");
    }

    #[tokio::test]
    async fn ten_redirects_are_followed_with_and_without_a_deadline() {
        // `/r/{n}` redirects to `/r/{n - 1}`; `/r/0` answers.
        let app = axum::Router::new().route(
            "/r/{n}",
            axum::routing::get(
                |axum::extract::Path(n): axum::extract::Path<u32>| async move {
                    use axum::response::IntoResponse;
                    if n == 0 {
                        "done".into_response()
                    } else {
                        axum::response::Redirect::temporary(&format!("/r/{}", n - 1))
                            .into_response()
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let ten = format!("http://127.0.0.1:{port}/r/10");
        let eleven = format!("http://127.0.0.1:{port}/r/11");

        let plain = Client::new().get(&ten).send().await.unwrap();
        assert_eq!(plain.status().as_u16(), 200, "as reqwest's own limit");
        let timed = with_deadline(Duration::from_secs(3), Client::new().get(&ten).send())
            .await
            .unwrap();
        assert_eq!(timed.status().as_u16(), 200);

        assert!(Client::new().get(&eleven).send().await.is_err());
        assert!(
            with_deadline(Duration::from_secs(3), Client::new().get(&eleven).send())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_caller_deadline_header_is_capped_at_the_time_left() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&seen);
        let app = axum::Router::new().route(
            "/x",
            axum::routing::get(move |headers: HeaderMap| async move {
                let values: Vec<String> = headers
                    .get_all(DEADLINE_HEADER)
                    .iter()
                    .map(|value| value.to_str().unwrap().to_owned())
                    .collect();
                record.lock().unwrap().push(values);
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let url = format!("http://127.0.0.1:{port}/x");

        // A larger caller value is cut to the time left.
        let send = Client::new()
            .get(&url)
            .header(DEADLINE_HEADER, "5000")
            .send();
        with_deadline(Duration::from_secs(1), send).await.unwrap();
        // A smaller caller value is kept.
        let send = Client::new()
            .get(&url)
            .header(DEADLINE_HEADER, "200")
            .send();
        with_deadline(Duration::from_secs(3), send).await.unwrap();
        // With no deadline, the caller's value goes as is.
        Client::new()
            .get(&url)
            .header(DEADLINE_HEADER, "5000")
            .send()
            .await
            .unwrap();

        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[0].len(), 1, "one header: {seen:?}");
        assert!(seen[0][0].parse::<u64>().unwrap() <= 1_000, "{seen:?}");
        assert_eq!(seen[1], vec!["200".to_owned()]);
        assert_eq!(seen[2], vec!["5000".to_owned()]);
    }

    #[tokio::test]
    async fn plain_path_follows_a_redirect_without_a_deadline() {
        let (url, seen) = redirecting(Duration::ZERO).await;
        let response = Client::new().get(&url).send().await.unwrap();
        assert_eq!(response.status().as_u16(), 200);
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn plain_path_stops_a_hanging_call_at_the_deadline() {
        let _lock = lock();
        let (url, hits) = counting(None, &[]).await;
        let result =
            with_deadline(Duration::from_millis(300), Client::new().get(&url).send()).await;
        assert!(
            matches!(result, Err(ClientError::DeadlineExceeded)),
            "{result:?}"
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "no retry after the deadline"
        );
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn plain_path_does_not_start_a_retry_that_cannot_fit() {
        let _lock = lock();
        let (url, hits) = counting(Some(503), &[]).await;
        // 50 retries with jittered backoff need far more than 700 ms; the
        // deadline stops them, and the last 503 comes back.
        let response = with_deadline(
            Duration::from_millis(700),
            Client::new().get(&url).retries(50).send(),
        )
        .await
        .unwrap();
        assert_eq!(response.status().as_u16(), 503);
        let made = hits.load(Ordering::SeqCst);
        assert!(
            (2..51).contains(&made),
            "retries stop at the deadline: {made}"
        );
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn plain_path_skips_a_retry_after_wait_past_the_deadline() {
        let _lock = lock();
        let (url, hits) = counting(Some(429), &[("retry-after", "10")]).await;
        let response = with_deadline(Duration::from_secs(2), Client::new().get(&url).send())
            .await
            .unwrap();
        assert_eq!(
            response.status().as_u16(),
            429,
            "the 429 comes back at once"
        );
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn plain_path_obeys_the_retry_budget() {
        let _lock = lock();
        let (url, hits) = counting(Some(503), &[]).await;
        let client = one_retry_client();
        let first = client.get(&url).send().await.unwrap();
        assert_eq!(first.status().as_u16(), 503);
        assert_eq!(hits.load(Ordering::SeqCst), 2, "one retry from the budget");
        let second = client.get(&url).send().await.unwrap();
        assert_eq!(second.status().as_u16(), 503);
        assert_eq!(
            hits.load(Ordering::SeqCst),
            3,
            "the empty budget blocks retries"
        );
    }

    #[tokio::test]
    async fn custom_path_obeys_the_deadline_and_the_budget() {
        let (url, hits) = counting(Some(503), &[]).await;
        let result = with_deadline(
            Duration::from_millis(700),
            Client::new().get(&url).retries(50).no_redirect().send(),
        )
        .await;
        // A retry whose wait fits ends with the last 503. An attempt still in
        // flight when the deadline passes ends with `DeadlineExceeded`. A slow
        // runner can take either path.
        match result {
            Ok(response) => assert_eq!(response.status().as_u16(), 503),
            Err(error) => assert!(matches!(error, ClientError::DeadlineExceeded), "{error:?}"),
        }
        let made = hits.load(Ordering::SeqCst);
        assert!(
            (2..51).contains(&made),
            "retries stop at the deadline: {made}"
        );

        let client = one_retry_client();
        client.get(&url).no_redirect().send().await.unwrap();
        assert_eq!(
            hits.load(Ordering::SeqCst),
            made + 2,
            "one retry from the budget"
        );
        client.get(&url).no_redirect().send().await.unwrap();
        assert_eq!(
            hits.load(Ordering::SeqCst),
            made + 3,
            "the empty budget blocks retries"
        );
    }

    #[tokio::test]
    async fn custom_path_reports_a_deadline_timeout_as_deadline_exceeded() {
        let (url, hits) = counting(None, &[]).await;
        let result = with_deadline(
            Duration::from_millis(300),
            Client::new().get(&url).no_redirect().send(),
        )
        .await;
        assert!(
            matches!(result, Err(ClientError::DeadlineExceeded)),
            "{result:?}"
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "no retry after the deadline"
        );
    }

    /// A server whose response head arrives at once and whose body never
    /// ends.
    async fn stalled_body() -> String {
        let app = axum::Router::new().route(
            "/x",
            axum::routing::get(|| async {
                let stream = futures::stream::pending::<Result<bytes::Bytes, std::io::Error>>();
                axum::response::Response::new(axum::body::Body::from_stream(stream))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://127.0.0.1:{}/x", addr.port())
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_body_stalled_past_the_deadline_is_deadline_exceeded() {
        let _lock = lock();
        let url = stalled_body().await;
        let plain = with_deadline(Duration::from_millis(300), Client::new().get(&url).send()).await;
        assert!(
            matches!(plain, Err(ClientError::DeadlineExceeded)),
            "{plain:?}"
        );
        let custom = with_deadline(
            Duration::from_millis(300),
            Client::new().get(&url).no_redirect().send(),
        )
        .await;
        assert!(
            matches!(custom, Err(ClientError::DeadlineExceeded)),
            "{custom:?}"
        );
    }

    #[tokio::test]
    async fn ssrf_safe_path_fails_at_once_when_the_deadline_has_passed() {
        let result = Deadline::at(tokio::time::Instant::now())
            .scope(Client::new().get_ssrf_safe("https://example.com/").send())
            .await;
        assert!(
            matches!(result, Err(ClientError::DeadlineExceeded)),
            "{result:?}"
        );
    }

    #[test]
    fn a_redirect_hop_uses_the_budget_of_its_own_host() {
        let budgets = Arc::new(RetryBudgets::new(&RetryBudgetConfig::default()));
        let origin =
            RetryGate::with_deadline(None, Some(Arc::clone(&budgets)), Some("origin:443"), true);
        let hop = origin.for_hop("https://target/x", &mut std::collections::HashSet::new());
        assert!(Arc::ptr_eq(
            hop.budget.as_ref().unwrap(),
            &budgets.for_host("target:443")
        ));
        assert!(!Arc::ptr_eq(
            hop.budget.as_ref().unwrap(),
            origin.budget.as_ref().unwrap()
        ));
    }

    #[test]
    fn a_redirect_chain_refills_each_host_once() {
        let budgets = Arc::new(RetryBudgets::new(&RetryBudgetConfig::default()));
        let origin_budget = budgets.for_host("a:443");
        let target_budget = budgets.for_host("b:443");
        while origin_budget.try_acquire(RetryKind::Transient) {}
        while target_budget.try_acquire(RetryKind::Transient) {}
        let origin =
            RetryGate::with_deadline(None, Some(Arc::clone(&budgets)), Some("a:443"), true);
        let mut refilled = std::collections::HashSet::from(["a:443".to_owned()]);
        // a -> b -> a -> b
        origin.check().unwrap();
        let after_first = origin_budget.available();
        let before_b = target_budget.available();
        origin
            .for_hop("https://b/1", &mut refilled)
            .check()
            .unwrap();
        let after_b = target_budget.available();
        assert!(after_b > before_b, "the first visit to b refills it");
        origin
            .for_hop("https://a/2", &mut refilled)
            .check()
            .unwrap();
        origin
            .for_hop("https://b/3", &mut refilled)
            .check()
            .unwrap();
        assert!(
            (origin_budget.available() - after_first).abs() < f64::EPSILON,
            "the origin is not credited again"
        );
        assert!(
            (target_budget.available() - after_b).abs() < f64::EPSILON,
            "the target is credited once"
        );
    }

    #[test]
    fn rekey_moves_to_the_budget_of_the_answering_host() {
        let budgets = Arc::new(RetryBudgets::new(&RetryBudgetConfig::default()));
        let mut gate =
            RetryGate::with_deadline(None, Some(Arc::clone(&budgets)), Some("origin:443"), true);
        let origin = Arc::clone(gate.budget.as_ref().unwrap());
        gate.rekey("https://origin/x");
        assert!(
            Arc::ptr_eq(gate.budget.as_ref().unwrap(), &origin),
            "same host"
        );
        gate.rekey("https://target/x");
        assert!(Arc::ptr_eq(
            gate.budget.as_ref().unwrap(),
            &budgets.for_host("target:443")
        ));
    }

    #[test]
    fn a_redirected_answer_refills_the_destination_budget() {
        let budgets = Arc::new(RetryBudgets::new(&RetryBudgetConfig::default()));
        let target = budgets.for_host("target:443");
        while target.try_acquire(RetryKind::Transient) {}
        let gate =
            RetryGate::with_deadline(None, Some(Arc::clone(&budgets)), Some("origin:443"), true);
        let origin = Arc::clone(gate.budget.as_ref().unwrap());
        let (before, origin_before) = (target.available(), origin.available());

        gate.record_destination("https://origin/x");
        assert!(
            (target.available() - before).abs() < f64::EPSILON,
            "same host"
        );

        gate.record_destination("https://target/x");
        assert!(target.available() > before, "the destination is refilled");
        assert!(
            (origin.available() - origin_before).abs() < f64::EPSILON,
            "the origin budget is unchanged"
        );
        assert!(
            Arc::ptr_eq(gate.budget.as_ref().unwrap(), &origin),
            "no rekey"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_expired_deadline_reclassifies_a_hop_error() {
        let gate = Deadline::at(tokio::time::Instant::now())
            .scope(async { RetryGate::start(None, None, true) })
            .await;
        let error = gate.classify(ClientError::InvalidUrl("dns stalled".into()));
        assert!(matches!(error, ClientError::DeadlineExceeded));
        let open = RetryGate::start(None, None, true);
        let error = open.classify(ClientError::InvalidUrl("dns".into()));
        assert!(matches!(error, ClientError::InvalidUrl(_)));
    }

    #[tokio::test]
    async fn a_rejected_ssrf_safe_host_is_not_refilled() {
        let client = Client::new();
        let budget = client
            .retry
            .budgets
            .clone()
            .unwrap()
            .for_host("127.0.0.1:80");
        while budget.try_acquire(RetryKind::Transient) {}
        let empty = budget.available();
        // Loopback is refused before any HTTP attempt.
        let result = client.get_ssrf_safe("http://127.0.0.1/").send().await;
        assert!(result.is_err(), "{result:?}");
        assert!(
            (budget.available() - empty).abs() < f64::EPSILON,
            "no refill without an attempt: {}",
            budget.available()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_followed_redirect_host_is_refilled_after_the_deadline() {
        let budgets = Arc::new(RetryBudgets::new(&RetryBudgetConfig::default()));
        let target = budgets.for_host("t:80");
        while target.try_acquire(RetryKind::Transient) {}
        let empty = target.available();
        let gate = RetryGate::with_deadline(
            Some(Deadline::after(Duration::from_millis(1))),
            Some(budgets),
            Some("o:80"),
            true,
        );
        // The redirect was followed, then the deadline passed.
        tokio::time::advance(Duration::from_millis(5)).await;
        let mut seen = std::collections::HashSet::from(["o:80".to_owned()]);
        gate.record_destinations(&["http://t/".to_owned()], &mut seen);
        assert!(
            target.available() > empty,
            "the target's attempt started, so it is refilled"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_past_its_deadline_does_not_refill_the_budget() {
        let budgets = Arc::new(RetryBudgets::new(&RetryBudgetConfig::default()));
        let budget = budgets.for_host("h:80");
        while budget.try_acquire(RetryKind::Transient) {}
        let empty = budget.available();
        let late = RetryGate::with_deadline(
            Some(Deadline::at(tokio::time::Instant::now())),
            Some(Arc::clone(&budgets)),
            Some("h:80"),
            true,
        );
        assert!(late.check().is_err());
        assert!(
            (budget.available() - empty).abs() < f64::EPSILON,
            "no refill"
        );

        // Live when built, expired before the first attempt.
        let short = RetryGate::with_deadline(
            Some(Deadline::after(Duration::from_millis(1))),
            Some(Arc::clone(&budgets)),
            Some("h:80"),
            true,
        );
        tokio::time::advance(Duration::from_millis(5)).await;
        assert!(short.check().is_err());
        assert!(
            (budget.available() - empty).abs() < f64::EPSILON,
            "no refill without an attempt"
        );

        let live = RetryGate::with_deadline(None, Some(budgets), Some("h:80"), true);
        assert!(
            (budget.available() - empty).abs() < f64::EPSILON,
            "not when built"
        );
        live.check().unwrap();
        let once = budget.available();
        assert!(once > empty, "a live request refills at its first attempt");
        live.check().unwrap();
        assert!((budget.available() - once).abs() < f64::EPSILON, "once");
    }

    #[test]
    fn budget_keys_keep_the_port() {
        assert_eq!(url_host("http://svc:8001/a").as_deref(), Some("svc:8001"));
        assert_eq!(url_host("https://svc/a").as_deref(), Some("svc:443"));
        assert_eq!(url_host("http://svc/a").as_deref(), Some("svc:80"));
        assert_eq!(url_host("/relative"), None);
    }

    #[test]
    fn a_retry_ending_in_a_client_or_server_error_keeps_its_tokens_spent() {
        let budget = Arc::new(RetryBudget::new(&RetryBudgetConfig::default()));
        let gate = RetryGate {
            deadline: None,
            budgets: None,
            budget: Some(Arc::clone(&budget)),
            host: None,
            send_header: true,
            refill_pending: AtomicBool::new(false),
            pending_retry: std::sync::Mutex::new(None),
            caller_deadline: std::sync::OnceLock::new(),
            signer: None,
        };
        assert!(gate.allow(RetryKind::Transient, Duration::ZERO));
        // The retry starts.
        gate.check().unwrap();
        gate.finish(Some(RetryKind::Transient), 500);
        assert!((budget.available() - 486.0).abs() < f64::EPSILON);
        gate.finish(Some(RetryKind::Transient), 200);
        assert!((budget.available() - 500.0).abs() < f64::EPSILON);
    }
}
