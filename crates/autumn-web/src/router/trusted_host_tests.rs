use super::build::{RouterContext, build_router};
use super::guard_layers::probe_bypass_paths;
#[cfg(test)]
use super::ingress_layers::apply_upload_middleware;
use super::startup_barrier::StartupBarrierState;
use super::static_render::partition_custom_layers_for_static_render;
#[cfg(any(test, feature = "mcp"))]
use super::timeout::apply_request_timeout_middleware;
use super::timeout::{
    RouteTimeoutTable, build_request_timeout_settings, build_route_criticality_table,
    build_route_timeout_table,
};
#[cfg(feature = "iroh")]
use super::trusted_host::TransportVerifiedHost;
use super::trusted_host::{TrustedHostPolicy, normalize_trusted_host};

use super::*;
use axum::body::Body;
use http::Request;
use tower::util::ServiceExt;

#[tokio::test]
async fn trusted_host_allows_matching_and_blocks_nonmatching() {
    let mut cfg = AutumnConfig::default();
    cfg.security.trusted_hosts.hosts = vec!["example.com".into(), ".example.com".into()];
    let state = crate::state::AppState::for_test();
    let router = build_router(vec![], &cfg, state);

    let ok = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/nope")
                .header("host", "api.example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::NOT_FOUND);

    let blocked = router
        .oneshot(
            Request::builder()
                .uri("/nope")
                .header("host", "evil.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(blocked.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn trusted_host_wildcard_allows_any_host() {
    let mut cfg = AutumnConfig::default();
    cfg.security.trusted_hosts.hosts = vec!["*".into()];
    let router = build_router(vec![], &cfg, crate::state::AppState::for_test());
    let response = router
        .oneshot(
            Request::builder()
                .uri("/nope")
                .header("host", "anything.example")
                .body(Body::empty())
                .expect("request should build"),
        )
        .await
        .expect("request should complete");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn trusted_host_bypasses_probe_paths() {
    let mut cfg = AutumnConfig::default();
    cfg.security.trusted_hosts.hosts = vec!["example.com".into()];
    let router = build_router(vec![], &cfg, crate::state::AppState::for_test());
    let response = router
        .oneshot(
            Request::builder()
                .uri("/actuator/health")
                .header("host", "evil.com")
                .body(Body::empty())
                .expect("request should build"),
        )
        .await
        .expect("request should complete");
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn trusted_host_bypasses_actuator_health_path() {
    let mut cfg = AutumnConfig::default();
    cfg.security.trusted_hosts.hosts = vec!["example.com".into()];
    let router = build_router(vec![], &cfg, crate::state::AppState::for_test());
    let response = router
        .oneshot(
            Request::builder()
                .uri("/actuator/health")
                .header("host", "evil.com")
                .body(Body::empty())
                .expect("request should build"),
        )
        .await
        .expect("request should complete");
    assert_eq!(response.status(), StatusCode::OK);
}

/// `probe_bypass_paths()` is meant to be the single canonical definition
/// of "which exact paths bypass admission-style gates" — `TrustedHostPolicy`
/// and `StartupBarrierState` must derive their own bypass sets from it
/// rather than each re-implementing the same list, so a change to
/// `probe_bypass_paths()` (or `config.health.*`) is automatically
/// reflected in both without touching either of them directly.
#[test]
fn probe_bypass_paths_is_the_single_source_for_trusted_host_and_startup_barrier() {
    let mut cfg = AutumnConfig::default();
    cfg.health.path = "/custom-health-check".into();
    let expected = probe_bypass_paths(&cfg);
    assert!(expected.contains(&"/custom-health-check".to_string()));

    let trusted_host = TrustedHostPolicy::from_config(&cfg);
    for path in &expected {
        assert!(
            trusted_host.probe_bypass_paths.contains(path),
            "TrustedHostPolicy must derive its bypass set from probe_bypass_paths(): missing {path}"
        );
    }

    let state = crate::state::AppState::for_test();
    let barrier = StartupBarrierState::from_config(&cfg, &state);
    for path in &expected {
        assert!(
            barrier.allows_path(path),
            "StartupBarrierState must derive its bypass set from probe_bypass_paths(): missing {path}"
        );
    }
}

/// Regression guard (#1627): the `StartupBarrierState` allow-list, which is
/// seeded from `actuator_endpoint_paths`, must permit the mutating
/// `POST {prefix}/webhooks/replay` route to bypass the startup barrier. A
/// prior fix removed the path from `actuator_endpoint_paths` to kill a
/// phantom GET in the route listing, which also silently dropped it from
/// this bypass set.
#[cfg(feature = "http-client")]
#[test]
fn startup_barrier_allows_webhook_replay_post_path() {
    let mut cfg = AutumnConfig::default();
    cfg.actuator.sensitive = true;
    let state = crate::state::AppState::for_test();
    let barrier = StartupBarrierState::from_config(&cfg, &state);
    let replay_path =
        crate::actuator::actuator_route_path(&cfg.actuator.prefix, "/webhooks/replay");
    assert!(
        barrier.allows_path(&replay_path),
        "startup barrier must allow {replay_path} to bypass admission"
    );
}

/// `/ready` must keep answering 200 while maintenance mode is ON (issue
/// #1621, T1.25) — this pins an EXISTING, deliberate contract that a fleet
/// deploy depends on, so nobody "fixes" it later.
///
/// [`build_maintenance_layer`] wires `with_probe_paths(probe_bypass_paths(cfg))`,
/// which includes `health.ready_path`. The consequence operators must be told
/// about: **maintenance mode does not drain a host from a load balancer.** The
/// host stays in rotation (its `/ready` is green) and serves 503s with
/// `Retry-After` to real users — by design, because the alternative would make
/// every LB-fronted deployment eject every host the moment maintenance is
/// enabled. `autumn deploy status` therefore reports readiness and maintenance
/// as SEPARATE columns, and `autumn deploy maintenance on` says so out loud.
#[tokio::test]
async fn ready_probe_stays_green_while_maintenance_mode_is_active() {
    let cfg = AutumnConfig::default();
    let state = crate::state::AppState::for_test();
    // Startup must be complete or `/ready` is 503 for an unrelated reason and
    // the assertion below would pass vacuously.
    state.probes().mark_startup_complete();
    let maintenance = crate::maintenance::MaintenanceState::new();
    maintenance.enable(crate::maintenance::MaintenanceConfig::default());
    state.insert_extension(maintenance);
    let router = build_router(vec![], &cfg, state);

    let ready = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(&cfg.health.ready_path)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        ready.status(),
        StatusCode::OK,
        "/ready must BYPASS maintenance mode: it is the load balancer's health \
             signal, and gating it would eject every host from rotation the moment \
             maintenance is enabled (#1621)"
    );

    // …while ordinary traffic IS gated, proving the layer is actually active.
    let app_route = router
        .oneshot(
            Request::builder()
                .uri("/some-app-route")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        app_route.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "maintenance mode must still gate non-probe traffic"
    );
}

#[tokio::test]
async fn trusted_host_release_rejects_loopback_unless_listed() {
    let mut cfg = AutumnConfig {
        profile: Some("prod".into()),
        ..AutumnConfig::default()
    };
    cfg.security.trusted_hosts.hosts = vec!["example.com".into()];
    let router = build_router(vec![], &cfg, crate::state::AppState::for_test());
    let response = router
        .oneshot(
            Request::builder()
                .uri("/nope")
                .header("host", "localhost")
                .body(Body::empty())
                .expect("request should build"),
        )
        .await
        .expect("request should complete");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[cfg(feature = "iroh")]
#[tokio::test]
async fn trusted_host_accepts_a_host_the_transport_verified() {
    let mut cfg = AutumnConfig::default();
    cfg.security.trusted_hosts.hosts = vec!["example.com".into()];
    let router = build_router(vec![], &cfg, crate::state::AppState::for_test());
    let id = "af06a3e3291714e4f356c19c9b15cd1951ec6e6662aa77be07547f289383341d";
    let request = |verified: bool| {
        let mut request = Request::builder()
            .uri(format!("https://{id}/nope"))
            .body(Body::empty())
            .expect("request should build");
        if verified {
            request.extensions_mut().insert(TransportVerifiedHost);
        }
        request
    };
    let verified = router
        .clone()
        .oneshot(request(true))
        .await
        .expect("request should complete");
    assert_eq!(verified.status(), StatusCode::NOT_FOUND);
    let unverified = router
        .oneshot(request(false))
        .await
        .expect("request should complete");
    assert_eq!(unverified.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn trusted_host_uses_uri_authority_when_host_header_missing() {
    let mut cfg = AutumnConfig::default();
    cfg.security.trusted_hosts.hosts = vec!["example.com".into()];
    let router = build_router(vec![], &cfg, crate::state::AppState::for_test());
    let response = router
        .oneshot(
            Request::builder()
                .uri("http://EXAMPLE.COM/nope")
                .body(Body::empty())
                .expect("request should build"),
        )
        .await
        .expect("request should complete");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn trusted_host_accepts_bracketed_ipv6_loopback_in_dev() {
    let cfg = AutumnConfig::default();
    let router = build_router(vec![], &cfg, crate::state::AppState::for_test());
    let response = router
        .oneshot(
            Request::builder()
                .uri("/nope")
                .header("host", "[::1]:3000")
                .body(Body::empty())
                .expect("request should build"),
        )
        .await
        .expect("request should complete");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn trusted_host_matching_is_case_insensitive() {
    let mut cfg = AutumnConfig::default();
    cfg.security.trusted_hosts.hosts = vec!["example.com".into()];
    let router = build_router(vec![], &cfg, crate::state::AppState::for_test());
    let response = router
        .oneshot(
            Request::builder()
                .uri("/nope")
                .header("host", "EXAMPLE.COM")
                .body(Body::empty())
                .expect("request should build"),
        )
        .await
        .expect("request should complete");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn trusted_host_rejects_malformed_port() {
    let mut cfg = AutumnConfig::default();
    cfg.security.trusted_hosts.hosts = vec!["example.com".into()];
    let router = build_router(vec![], &cfg, crate::state::AppState::for_test());
    let response = router
        .oneshot(
            Request::builder()
                .uri("/nope")
                .header("host", "example.com:abc")
                .body(Body::empty())
                .expect("request should build"),
        )
        .await
        .expect("request should complete");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn trusted_host_rejects_empty_port_suffix() {
    let mut cfg = AutumnConfig::default();
    cfg.security.trusted_hosts.hosts = vec!["example.com".into()];
    let router = build_router(vec![], &cfg, crate::state::AppState::for_test());
    let response = router
        .oneshot(
            Request::builder()
                .uri("/nope")
                .header("host", "example.com:")
                .body(Body::empty())
                .expect("request should build"),
        )
        .await
        .expect("request should complete");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn trusted_host_rejects_bracketed_reg_name() {
    let mut cfg = AutumnConfig::default();
    cfg.security.trusted_hosts.hosts = vec!["example.com".into()];
    let router = build_router(vec![], &cfg, crate::state::AppState::for_test());
    let response = router
        .oneshot(
            Request::builder()
                .uri("/nope")
                .header("host", "[example.com]")
                .body(Body::empty())
                .expect("request should build"),
        )
        .await
        .expect("request should complete");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}
#[tokio::test]
async fn trusted_host_configured_trailing_dot_matches_normalized_host() {
    let mut cfg = AutumnConfig::default();
    cfg.security.trusted_hosts.hosts = vec!["example.com.".into()];
    let router = build_router(vec![], &cfg, crate::state::AppState::for_test());
    let response = router
        .oneshot(
            Request::builder()
                .uri("/nope")
                .header("host", "example.com")
                .body(Body::empty())
                .expect("request should build"),
        )
        .await
        .expect("request should complete");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn trusted_host_accepts_trailing_dot_fqdn() {
    let mut cfg = AutumnConfig::default();
    cfg.security.trusted_hosts.hosts = vec!["example.com".into()];
    let router = build_router(vec![], &cfg, crate::state::AppState::for_test());
    let response = router
        .oneshot(
            Request::builder()
                .uri("/nope")
                .header("host", "example.com.")
                .body(Body::empty())
                .expect("request should build"),
        )
        .await
        .expect("request should complete");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

/// The per-request host is borrowed when it is already lowercase and
/// dot-free (what browsers send), and copied only to lowercase it. The
/// text compared is the same either way.
#[test]
fn normalize_trusted_host_borrows_an_already_normal_host() {
    use std::borrow::Cow;

    assert!(matches!(
        normalize_trusted_host("example.com"),
        Some(Cow::Borrowed("example.com"))
    ));
    assert!(matches!(
        normalize_trusted_host("example.com."),
        Some(Cow::Borrowed("example.com"))
    ));
    assert!(matches!(
        normalize_trusted_host("::1"),
        Some(Cow::Borrowed("::1"))
    ));
    assert!(matches!(
        normalize_trusted_host("API.Example.COM"),
        Some(Cow::Owned(_))
    ));
    assert_eq!(
        normalize_trusted_host("API.Example.COM..").as_deref(),
        Some("api.example.com")
    );
    assert!(normalize_trusted_host("...").is_none());
    assert!(normalize_trusted_host("").is_none());
}

#[tokio::test]
async fn trusted_host_mixed_case_trailing_dot_matches_subdomain_rule() {
    let mut cfg = AutumnConfig::default();
    cfg.security.trusted_hosts.hosts = vec![".example.com".into()];
    let router = build_router(vec![], &cfg, crate::state::AppState::for_test());
    let response = router
        .oneshot(
            Request::builder()
                .uri("/nope")
                .header("host", "API.Example.COM.")
                .body(Body::empty())
                .expect("request should build"),
        )
        .await
        .expect("request should complete");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

/// `hosts = ["*"]` still rejects a host that is nothing but dots: a host
/// source is present but normalises to nothing, so there is no host to
/// allow.
#[tokio::test]
async fn trusted_host_wildcard_still_rejects_dots_only_host() {
    let mut cfg = AutumnConfig::default();
    cfg.security.trusted_hosts.hosts = vec!["*".into()];
    let router = build_router(vec![], &cfg, crate::state::AppState::for_test());
    let response = router
        .oneshot(
            Request::builder()
                .uri("/nope")
                .header("host", "...")
                .body(Body::empty())
                .expect("request should build"),
        )
        .await
        .expect("request should complete");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn trusted_host_bypasses_custom_probe_path_only() {
    let mut cfg = AutumnConfig::default();
    cfg.security.trusted_hosts.hosts = vec!["example.com".into()];
    cfg.health.path = "/healthz".into();
    cfg.health.startup_path = "/startupz".into();
    cfg.health.ready_path = "/readyz".into();
    cfg.health.live_path = "/livez".into();
    let router = build_router(vec![], &cfg, crate::state::AppState::for_test());

    let bypassed = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/healthz")
                .header("host", "evil.com")
                .body(Body::empty())
                .expect("request should build"),
        )
        .await
        .expect("request should complete");
    assert_eq!(bypassed.status(), StatusCode::OK);

    let not_bypassed = router
        .oneshot(
            Request::builder()
                .uri("/health")
                .header("host", "evil.com")
                .body(Body::empty())
                .expect("request should build"),
        )
        .await
        .expect("request should complete");
    assert_eq!(not_bypassed.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn trusted_host_does_not_bypass_non_get_probe_path_requests() {
    let mut cfg = AutumnConfig::default();
    cfg.security.trusted_hosts.hosts = vec!["example.com".into()];
    let router = build_router(vec![], &cfg, crate::state::AppState::for_test());
    let response = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/health")
                .header("host", "evil.com")
                .body(Body::empty())
                .expect("request should build"),
        )
        .await
        .expect("request should complete");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

// ── Global body-size limit: DefaultBodyLimit covers all content types ───────

#[tokio::test]
async fn apply_upload_middleware_rejects_oversized_json_body() {
    let mut config = AutumnConfig::default();
    config.security.upload.max_request_size_bytes = 100; // 100-byte limit

    let base: axum::Router<AppState> = axum::Router::new().route(
        "/data",
        axum::routing::post(|_: axum::body::Bytes| async { "ok" }),
    );
    let router =
        apply_upload_middleware(base, &config).with_state(crate::state::AppState::for_test());

    let big_body = "x".repeat(200);
    let response = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/data")
                .header("content-type", "application/json")
                .body(Body::from(big_body))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(
        response.status(),
        StatusCode::PAYLOAD_TOO_LARGE,
        "oversized body must be rejected with 413 regardless of content type"
    );
}

#[tokio::test]
async fn apply_upload_middleware_accepts_body_within_limit() {
    let mut config = AutumnConfig::default();
    config.security.upload.max_request_size_bytes = 1024;

    let base: axum::Router<AppState> = axum::Router::new().route(
        "/data",
        axum::routing::post(|_: axum::body::Bytes| async { "ok" }),
    );
    let router =
        apply_upload_middleware(base, &config).with_state(crate::state::AppState::for_test());

    let response = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/data")
                .header("content-type", "application/json")
                .body(Body::from("hello"))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

// ── Per-request timeout: 503 on timeout, metrics, WARN log ───────────────

/// Empty per-route override table (no route-level overrides).
fn no_route_timeouts() -> RouteTimeoutTable {
    std::sync::Arc::new(std::collections::HashMap::new())
}

/// Build a single-entry override table for `GET <path>` (the method the
/// unit-test routers below register).
fn get_route_timeouts(path: &str, timeout: crate::route::RouteTimeout) -> RouteTimeoutTable {
    let mut by_method = std::collections::HashMap::new();
    by_method.insert(http::Method::GET, timeout);
    let mut table = std::collections::HashMap::new();
    table.insert(path.to_owned(), by_method);
    std::sync::Arc::new(table)
}

#[tokio::test(start_paused = true)]
async fn request_timeout_returns_503_when_exceeded() {
    let mut config = AutumnConfig::default();
    config.server.timeouts.request_timeout_ms = Some(100);

    let state = crate::state::AppState::for_test();
    let router: axum::Router<AppState> = axum::Router::new().route(
        "/slow",
        axum::routing::get(|| async {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            "ok"
        }),
    );

    // Timeout inside RequestIdLayer, as in `apply_middleware`.
    let router =
        apply_request_timeout_middleware(router, &config, &state, no_route_timeouts(), false)
            .layer(RequestIdLayer::default())
            .with_state(state);

    let response = router
        .oneshot(Request::builder().uri("/slow").body(Body::empty()).unwrap())
        .await
        .unwrap();

    assert_eq!(
        response.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "a slow handler must trigger 503"
    );
    assert_eq!(
        response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("application/problem+json"),
        "timeout response must use Problem Details content type"
    );
}

/// `MakeWriter` collecting a scoped `fmt` subscriber's output, so a test
/// can assert on the rendered `autumn::timeout` warn.
#[derive(Clone)]
struct LogBuf(Arc<std::sync::Mutex<Vec<u8>>>);
impl std::io::Write for LogBuf {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if let Ok(mut held) = self.0.lock() {
            held.extend_from_slice(bytes);
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuf {
    type Writer = Self;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}
impl LogBuf {
    /// Install a plain-text `fmt` subscriber writing here, for this thread.
    fn install() -> (Self, tracing::subscriber::DefaultGuard) {
        let buf = Self(Arc::default());
        let subscriber = tracing_subscriber::fmt()
            .with_writer(buf.clone())
            .with_ansi(false)
            .finish();
        (buf, tracing::subscriber::set_default(subscriber))
    }

    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

/// The timeout warn names the matched route template, never the raw path,
/// as a `&str` field (quoted in text output). The layer keeps the
/// `MatchedPath` itself until the deadline passes instead of a copy.
#[tokio::test(start_paused = true)]
async fn request_timeout_warn_names_the_route_template() {
    let (logs, _guard) = LogBuf::install();
    let mut config = AutumnConfig::default();
    config.server.timeouts.request_timeout_ms = Some(100);

    let state = crate::state::AppState::for_test();
    let router: axum::Router<AppState> = axum::Router::new().route(
        "/slow/{id}",
        axum::routing::get(|| async {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            "ok"
        }),
    );
    let router =
        apply_request_timeout_middleware(router, &config, &state, no_route_timeouts(), false)
            .layer(RequestIdLayer::default())
            .with_state(state);

    let response = router
        .oneshot(
            Request::builder()
                .uri("/slow/7")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let request_id = response.headers()["x-request-id"].to_str().unwrap();

    let out = logs.text();
    assert!(out.contains("inbound request exceeded deadline"), "{out}");
    assert!(out.contains(r#"route="/slow/{id}""#), "{out}");
    assert!(
        out.contains(&format!(r#"request_id="{request_id}""#)),
        "{out}"
    );
    assert!(!out.contains("/slow/7"), "{out}");
}

/// A caller deadline of 0 answers before the handler runs, on the other
/// call site of the same warn: it too names the route template.
#[tokio::test(start_paused = true)]
async fn zero_caller_deadline_warn_names_the_route_template() {
    let (logs, _guard) = LogBuf::install();
    let mut config = AutumnConfig::default();
    config.server.timeouts.request_timeout_ms = Some(100);
    config.server.timeouts.accept_deadline_header = true;

    let state = crate::state::AppState::for_test();
    let router: axum::Router<AppState> =
        axum::Router::new().route("/slow/{id}", axum::routing::get(|| async { "ok" }));
    let router =
        apply_request_timeout_middleware(router, &config, &state, no_route_timeouts(), false)
            .with_state(state);

    let response = router
        .oneshot(
            Request::builder()
                .uri("/slow/7")
                .header(crate::deadline::DEADLINE_HEADER, "0")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

    let out = logs.text();
    assert!(out.contains(r#"route="/slow/{id}""#), "{out}");
    assert!(!out.contains("/slow/7"), "{out}");
}

/// In a fault scope, the timeout takes only the time left: a fault wait
/// before this layer (the Redis session load) uses part of it (#3071).
#[tokio::test(start_paused = true)]
async fn request_timeout_takes_the_time_left_in_a_fault_scope() {
    let mut config = AutumnConfig::default();
    config.server.timeouts.request_timeout_ms = Some(1000);

    let state = crate::state::AppState::for_test();
    let router: axum::Router<AppState> = axum::Router::new().route(
        "/slow",
        axum::routing::get(|| async {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            "ok"
        }),
    );
    let router =
        apply_request_timeout_middleware(router, &config, &state, no_route_timeouts(), false)
            .with_state(state);

    let request = Request::builder().uri("/slow").body(Body::empty()).unwrap();
    let response = crate::fault_injection::with_request_budget(
        std::time::Duration::from_millis(200),
        router.oneshot(request),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test(start_paused = true)]
async fn request_timeout_increments_metric() {
    let mut config = AutumnConfig::default();
    config.server.timeouts.request_timeout_ms = Some(100);

    let state = crate::state::AppState::for_test();
    let router: axum::Router<AppState> = axum::Router::new().route(
        "/slow",
        axum::routing::get(|| async {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            "ok"
        }),
    );

    let router =
        apply_request_timeout_middleware(router, &config, &state, no_route_timeouts(), false)
            .layer(RequestIdLayer::default())
            .with_state(state.clone());

    router
        .oneshot(Request::builder().uri("/slow").body(Body::empty()).unwrap())
        .await
        .unwrap();

    let snap = state.metrics.snapshot();
    assert_eq!(
        snap.http.request_timeouts_total, 1,
        "autumn_request_timeouts_total must be incremented on timeout"
    );
}

#[tokio::test(start_paused = true)]
async fn render_deadline_exempt_marker_skips_timeout() {
    let mut config = AutumnConfig::default();
    config.server.timeouts.request_timeout_ms = Some(100);

    let state = crate::state::AppState::for_test();
    let router: axum::Router<AppState> = axum::Router::new().route(
        "/slow",
        axum::routing::get(|| async {
            // The paused clock auto-advances once the task is idle.
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            "ok"
        }),
    );

    let router =
        apply_request_timeout_middleware(router, &config, &state, no_route_timeouts(), false)
            .layer(RequestIdLayer::default())
            .with_state(state);

    let live = router
        .clone()
        .oneshot(Request::builder().uri("/slow").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(
        live.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "a live request to a slow handler must still time out"
    );

    let exempt = router
        .oneshot(
            Request::builder()
                .uri("/slow")
                .extension(crate::static_gen::RenderDeadlineExempt)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        exempt.status(),
        StatusCode::OK,
        "the build/ISR render marker must exempt the request from the deadline"
    );
}

#[tokio::test(start_paused = true)]
async fn request_timeout_503_mirrors_cors_headers() {
    let mut config = AutumnConfig::default();
    config.server.timeouts.request_timeout_ms = Some(100);
    // A concrete allowlist exercises the reflected-origin path.
    config.cors.allowed_origins = vec!["https://app.example.com".to_owned()];
    config.cors.allow_credentials = true;

    let state = crate::state::AppState::for_test();
    let router: axum::Router<AppState> = axum::Router::new().route(
        "/slow",
        axum::routing::get(|| async {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            "ok"
        }),
    );

    // `mirror_cors = true`, matching the main ingress stack where the timeout
    // layer is outside `CorsLayer` and the 503 would otherwise be opaque.
    let router =
        apply_request_timeout_middleware(router, &config, &state, no_route_timeouts(), true)
            .layer(RequestIdLayer::default())
            .with_state(state);

    let response = router
        .oneshot(
            Request::builder()
                .uri("/slow")
                .header("origin", "https://app.example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        response
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("https://app.example.com"),
        "an allowed origin must be reflected on the timeout 503 so browsers can read it"
    );
    assert_eq!(
        response
            .headers()
            .get("access-control-allow-credentials")
            .and_then(|v| v.to_str().ok()),
        Some("true"),
        "credentials flag must be mirrored when configured"
    );
    assert!(
        response
            .headers()
            .get_all("vary")
            .iter()
            .any(|v| v.to_str().is_ok_and(|s| s.eq_ignore_ascii_case("origin"))),
        "a reflected origin must carry Vary: origin"
    );
}

#[tokio::test(start_paused = true)]
async fn request_timeout_503_omits_cors_for_disallowed_origin() {
    let mut config = AutumnConfig::default();
    config.server.timeouts.request_timeout_ms = Some(100);
    config.cors.allowed_origins = vec!["https://app.example.com".to_owned()];

    let state = crate::state::AppState::for_test();
    let router: axum::Router<AppState> = axum::Router::new().route(
        "/slow",
        axum::routing::get(|| async {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            "ok"
        }),
    );

    let router =
        apply_request_timeout_middleware(router, &config, &state, no_route_timeouts(), true)
            .layer(RequestIdLayer::default())
            .with_state(state);

    let response = router
        .oneshot(
            Request::builder()
                .uri("/slow")
                .header("origin", "https://evil.example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        response
            .headers()
            .get("access-control-allow-origin")
            .is_none(),
        "a disallowed origin must not be reflected, mirroring CorsLayer"
    );
}

#[tokio::test(start_paused = true)]
async fn request_timeout_response_includes_request_id_header() {
    let mut config = AutumnConfig::default();
    config.server.timeouts.request_timeout_ms = Some(100);

    let state = crate::state::AppState::for_test();
    let router: axum::Router<AppState> = axum::Router::new().route(
        "/slow",
        axum::routing::get(|| async {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            "ok"
        }),
    );

    let router =
        apply_request_timeout_middleware(router, &config, &state, no_route_timeouts(), false)
            .layer(RequestIdLayer::default())
            .with_state(state);

    let response = router
        .oneshot(Request::builder().uri("/slow").body(Body::empty()).unwrap())
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        response.headers().contains_key("x-request-id"),
        "503 response must carry the X-Request-Id header"
    );

    // The body is a Problem Details document.
    let body_bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
    assert_eq!(body["status"], 503);
}

#[tokio::test]
async fn request_timeout_disabled_when_none() {
    let config = AutumnConfig::default(); // request_timeout_ms = None

    let state = crate::state::AppState::for_test();
    let router: axum::Router<AppState> =
        axum::Router::new().route("/fast", axum::routing::get(|| async { "pong" }));

    let router =
        apply_request_timeout_middleware(router, &config, &state, no_route_timeouts(), false)
            .with_state(state);

    let response = router
        .oneshot(Request::builder().uri("/fast").body(Body::empty()).unwrap())
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn request_timeout_zero_treated_as_disabled() {
    let mut config = AutumnConfig::default();
    config.server.timeouts.request_timeout_ms = Some(0); // 0 = disabled

    let state = crate::state::AppState::for_test();
    let router: axum::Router<AppState> =
        axum::Router::new().route("/fast", axum::routing::get(|| async { "pong" }));

    let router =
        apply_request_timeout_middleware(router, &config, &state, no_route_timeouts(), false)
            .with_state(state);

    let response = router
        .oneshot(Request::builder().uri("/fast").body(Body::empty()).unwrap())
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

// Covers the `request_id: None` warn branch in `RequestTimeoutService`.
#[tokio::test(start_paused = true)]
async fn request_timeout_503_without_request_id_layer() {
    let mut config = AutumnConfig::default();
    config.server.timeouts.request_timeout_ms = Some(100);

    let state = crate::state::AppState::for_test();
    let router: axum::Router<AppState> = axum::Router::new().route(
        "/slow",
        axum::routing::get(|| async {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            "ok"
        }),
    );

    let router =
        apply_request_timeout_middleware(router, &config, &state, no_route_timeouts(), false)
            .with_state(state);

    let response = router
        .oneshot(Request::builder().uri("/slow").body(Body::empty()).unwrap())
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
}

// A per-route `Override` lets a known-slow route outlive a smaller global timeout.
#[tokio::test(start_paused = true)]
async fn request_timeout_per_route_override_extends_deadline() {
    let mut config = AutumnConfig::default();
    config.server.timeouts.request_timeout_ms = Some(100); // tight global

    let state = crate::state::AppState::for_test();
    let router: axum::Router<AppState> = axum::Router::new().route(
        "/export",
        axum::routing::get(|| async {
            // Longer than the 100ms global, shorter than the 10s override.
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            "report"
        }),
    );

    let table = get_route_timeouts(
        "/export",
        crate::route::RouteTimeout::Override(std::time::Duration::from_secs(10)),
    );
    let router =
        apply_request_timeout_middleware(router, &config, &state, table, false).with_state(state);

    let response = router
        .oneshot(
            Request::builder()
                .uri("/export")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the override must let the slow route complete past the global deadline"
    );
}

// A per-route `Disabled` exempts the route from the global timeout.
#[tokio::test(start_paused = true)]
async fn request_timeout_per_route_disabled_exempts_route() {
    let mut config = AutumnConfig::default();
    config.server.timeouts.request_timeout_ms = Some(100);

    let state = crate::state::AppState::for_test();
    let router: axum::Router<AppState> = axum::Router::new().route(
        "/stream",
        axum::routing::get(|| async {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            "done"
        }),
    );

    let table = get_route_timeouts("/stream", crate::route::RouteTimeout::Disabled);
    let router = apply_request_timeout_middleware(router, &config, &state, table, false)
        .with_state(state.clone());

    let response = router
        .oneshot(
            Request::builder()
                .uri("/stream")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        state.metrics.snapshot().http.request_timeouts_total,
        0,
        "an exempt route must not record a timeout"
    );
}

// An `Override` enables the layer even when the global timeout is off.
#[tokio::test(start_paused = true)]
async fn request_timeout_override_active_when_global_disabled() {
    let config = AutumnConfig::default(); // global timeout disabled (None)

    let state = crate::state::AppState::for_test();
    let router: axum::Router<AppState> = axum::Router::new().route(
        "/export",
        axum::routing::get(|| async {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            "report"
        }),
    );

    let table = get_route_timeouts(
        "/export",
        crate::route::RouteTimeout::Override(std::time::Duration::from_millis(100)),
    );
    let router =
        apply_request_timeout_middleware(router, &config, &state, table, false).with_state(state);

    let response = router
        .oneshot(
            Request::builder()
                .uri("/export")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(
        response.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "a per-route override must be enforced even with the global timeout off"
    );
}

#[test]
fn build_route_timeout_table_is_empty_without_routes() {
    // Keying is covered end to end by the `request_timeout` integration tests.
    let table = build_route_timeout_table(&[], &[], &AutumnConfig::default());
    assert!(table.is_empty(), "no routes ⇒ empty override table");
}

/// Build a minimal `Route` carrying just the fields `build_route_timeout_table`
/// reads (method, path, timeout); the handler is a no-op.
fn timeout_route(
    method: http::Method,
    path: &'static str,
    timeout: crate::route::RouteTimeout,
) -> Route {
    async fn noop() -> &'static str {
        "ok"
    }
    Route {
        method,
        path,
        handler: axum::routing::get(noop),
        name: "noop",
        api_doc: crate::openapi::ApiDoc::default(),
        repository: None,
        idempotency: crate::route::RouteIdempotency::Direct,
        timeout,
        criticality: crate::admission::Criticality::Default,
        api_version: None,
        sunset_opt_out: false,
        seo: crate::seo::SeoRouteDefaults::EMPTY,
        group: None,
    }
}

#[test]
fn build_route_timeout_table_normalizes_method_aliases() {
    let override_10s = crate::route::RouteTimeout::Override(std::time::Duration::from_secs(10));
    let routes = vec![
        // A GET handler also serves HEAD in axum.
        timeout_route(http::Method::GET, "/export", override_10s),
        // A `#[ws]` route records the synthetic `WS` method but the upgrade
        // arrives as GET.
        timeout_route(
            http::Method::from_bytes(b"WS").unwrap(),
            "/live",
            crate::route::RouteTimeout::Disabled,
        ),
        // A non-aliased method keys only itself.
        timeout_route(http::Method::POST, "/submit", override_10s),
    ];

    let table = build_route_timeout_table(&routes, &[], &AutumnConfig::default());

    let export = table.get("/export").expect("/export keyed");
    assert_eq!(export.get(&http::Method::GET), Some(&override_10s));
    assert_eq!(
        export.get(&http::Method::HEAD),
        Some(&override_10s),
        "a GET override must also cover the HEAD alias axum serves"
    );

    let live = table.get("/live").expect("/live keyed");
    assert_eq!(
        live.get(&http::Method::GET),
        Some(&crate::route::RouteTimeout::Disabled),
        "a WS override must be keyed under the GET the upgrade arrives as"
    );
    assert!(
        live.get(&http::Method::from_bytes(b"WS").unwrap())
            .is_none(),
        "the synthetic WS method is never seen at lookup time"
    );

    let submit = table.get("/submit").expect("/submit keyed");
    assert_eq!(submit.get(&http::Method::POST), Some(&override_10s));
    assert!(submit.get(&http::Method::HEAD).is_none());
}

#[test]
fn build_route_timeout_table_keys_scoped_root_by_axum_matched_path() {
    // axum mounts a `/` child of prefix "/api/" at "/api/", so the override must be keyed
    // there or the `MatchedPath` lookup misses and the timeout is never enforced.
    let override_5s = crate::route::RouteTimeout::Override(std::time::Duration::from_secs(5));
    let make_group = |prefix: &str| crate::app::ScopedGroup {
        prefix: prefix.to_owned(),
        routes: vec![timeout_route(http::Method::GET, "/", override_5s)],
        source: crate::route_listing::RouteSource::User,
        layer_guarded: false,
        apply_layer: Box::new(|r| r),
    };

    let table = build_route_timeout_table(&[], &[make_group("/api/")], &AutumnConfig::default());
    assert_eq!(
        table.get("/api/").and_then(|m| m.get(&http::Method::GET)),
        Some(&override_5s),
        "trailing-slash scoped root must key the override at /api/"
    );
    assert!(
        table.get("/api").is_none(),
        "the stripped /api key would never match the runtime lookup"
    );

    let table = build_route_timeout_table(&[], &[make_group("/api")], &AutumnConfig::default());
    assert_eq!(
        table.get("/api").and_then(|m| m.get(&http::Method::GET)),
        Some(&override_5s),
    );
}

#[test]
fn build_route_criticality_table_keys_scoped_routes_and_head() {
    let mut shed = timeout_route(
        http::Method::GET,
        "/export",
        crate::route::RouteTimeout::Inherit,
    );
    shed.criticality = crate::admission::Criticality::Sheddable;
    let plain = timeout_route(
        http::Method::POST,
        "/export",
        crate::route::RouteTimeout::Inherit,
    );
    let group = crate::app::ScopedGroup {
        prefix: "/admin".to_owned(),
        routes: vec![{
            let mut r = timeout_route(
                http::Method::POST,
                "/pay",
                crate::route::RouteTimeout::Inherit,
            );
            r.criticality = crate::admission::Criticality::Critical;
            r
        }],
        source: crate::route_listing::RouteSource::User,
        layer_guarded: false,
        apply_layer: Box::new(|r| r),
    };
    let table = build_route_criticality_table(&[shed, plain], &[group], &AutumnConfig::default());
    let get = |p: &str, m: http::Method| table.get(p).and_then(|t| t.get(&m)).copied();
    assert_eq!(
        get("/export", http::Method::GET),
        Some(crate::admission::Criticality::Sheddable)
    );
    assert_eq!(
        get("/export", http::Method::HEAD),
        Some(crate::admission::Criticality::Sheddable),
        "a GET route is also served for HEAD"
    );
    assert_eq!(
        get("/export", http::Method::POST),
        None,
        "default gets no entry"
    );
    assert_eq!(
        get("/admin/pay", http::Method::POST),
        Some(crate::admission::Criticality::Critical)
    );
    assert!(
        build_route_criticality_table(&[], &[], &AutumnConfig::default()).is_empty(),
        "no criticality routes: empty table, so a passive layer"
    );
}

/// Regression (#3183 review): with the global timeout off, a table of only
/// `timeout = "off"` routes still installs the timeout service under
/// adaptive admission, so those routes get `InboundDeadline::Off` and give
/// no latency sample.
#[test]
fn timeout_off_only_routes_install_the_service_for_adaptive_admission() {
    let mut by_method = std::collections::HashMap::new();
    by_method.insert(http::Method::GET, crate::route::RouteTimeout::Disabled);
    let mut table = std::collections::HashMap::new();
    table.insert("/poll".to_owned(), by_method);
    let table: RouteTimeoutTable = Arc::new(table);
    let state = AppState::for_test();
    let build = |config: &AutumnConfig| {
        build_request_timeout_settings(config, &state, table.clone(), false).is_some()
    };

    let mut config = AutumnConfig::default();
    config.server.timeouts.request_timeout_ms = None;
    assert!(!build(&config), "static admission: nothing to do");

    config.server.admission.mode = crate::config::AdmissionMode::Adaptive;
    assert!(build(&config), "adaptive admission needs the Off marker");
}

/// Codex review (P1): `Router::nest("/{locale}", ...)` mounts each locale
/// under a literal segment, so a locale-prefixed request's `MatchedPath`
/// is `/{locale}{path}` verbatim — the timeout table must carry an entry
/// there too, or a `timeout = "off"` long-poll route gets silently
/// cancelled by the global deadline once locale-prefix routing is on.
#[cfg(feature = "i18n")]
#[test]
fn build_route_timeout_table_expands_entries_under_each_locale_prefix() {
    let disabled = crate::route::RouteTimeout::Disabled;
    let routes = vec![timeout_route(http::Method::GET, "/events", disabled)];
    let mut config = AutumnConfig::default();
    config.i18n.locale_prefix_enabled = true;
    config.i18n.supported_locales = vec!["en".to_owned(), "es".to_owned()];

    let table = build_route_timeout_table(&routes, &[], &config);

    for path in ["/events", "/en/events", "/es/events"] {
        assert_eq!(
            table.get(path).and_then(|m| m.get(&http::Method::GET)),
            Some(&disabled),
            "expected a timeout override at {path}"
        );
    }
}

/// A route excluded from locale-prefix routing never gets nested under
/// `/{locale}`, so its timeout table entry must stay bare-path only.
#[cfg(feature = "i18n")]
#[test]
fn build_route_timeout_table_does_not_expand_excluded_routes() {
    let override_5s = crate::route::RouteTimeout::Override(std::time::Duration::from_secs(5));
    let routes = vec![timeout_route(http::Method::GET, "/api/keys", override_5s)];
    let mut config = AutumnConfig::default();
    config.i18n.locale_prefix_enabled = true;
    config.i18n.supported_locales = vec!["en".to_owned(), "es".to_owned()];
    config.i18n.locale_prefix_exclude = vec!["/api".to_owned()];

    let table = build_route_timeout_table(&routes, &[], &config);

    assert_eq!(
        table
            .get("/api/keys")
            .and_then(|m| m.get(&http::Method::GET)),
        Some(&override_5s)
    );
    assert!(
        table.get("/en/api/keys").is_none(),
        "an excluded route must not gain a locale-prefixed timeout entry"
    );
}

/// Locale-prefix routing off (the default) must never expand the table,
/// regardless of what `supported_locales` happens to contain.
#[cfg(feature = "i18n")]
#[test]
fn build_route_timeout_table_does_not_expand_when_locale_prefix_disabled() {
    let override_5s = crate::route::RouteTimeout::Override(std::time::Duration::from_secs(5));
    let routes = vec![timeout_route(http::Method::GET, "/events", override_5s)];
    let mut config = AutumnConfig::default();
    assert!(!config.i18n.locale_prefix_enabled);
    config.i18n.supported_locales = vec!["en".to_owned(), "es".to_owned()];

    let table = build_route_timeout_table(&routes, &[], &config);

    assert_eq!(table.len(), 1, "only the bare-path entry should exist");
    assert!(table.get("/en/events").is_none());
}

// ----------------------------------------------------------------------
// static_gate: middleware that runs before the static cache lookup (#848)
// ----------------------------------------------------------------------

/// Build a `CustomLayerRegistration` wrapping a `from_fn` gate that
/// redirects (302 → /login) any request lacking an `x-authed` header.
fn redirect_gate_registration() -> crate::app::CustomLayerRegistration {
    let gate = axum::middleware::from_fn(
        |req: axum::extract::Request, next: axum::middleware::Next| async move {
            if req.headers().contains_key("x-authed") {
                next.run(req).await
            } else {
                http::Response::builder()
                    .status(StatusCode::FOUND)
                    .header(http::header::LOCATION, "/login")
                    .body(Body::empty())
                    .unwrap()
            }
        },
    );
    crate::app::CustomLayerRegistration {
        type_id: std::any::TypeId::of::<()>(),
        type_name: "redirect_gate",
        layer: tower::util::BoxCloneSyncServiceLayer::new(gate),
    }
}

// ----------------------------------------------------------------------
// #2405: the static render path drains user layers
// ----------------------------------------------------------------------

/// A plain user layer must drain out of the static render entirely: the
/// build and ISR regeneration both render through the pre-layer router,
/// so the recorded Content-Type and the body on disk are the handler's
/// own.
#[test]
fn static_render_partition_drains_user_layers() {
    let (kept, drained) =
        partition_custom_layers_for_static_render(vec![redirect_gate_registration()]);
    assert!(
        kept.is_empty(),
        "user layers must not survive the static-render drain"
    );
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].type_name, "redirect_gate");
}

/// The ambient-locale layer reads the session, so it must stay on the
/// inner (pre-layer) router even though every other custom layer drains
/// (#1384). The i18n bundle `Extension` must stay too:
/// `Locale::from_request_parts` reads the bundle from that extension
/// exclusively, and the static build drops the drained set outright, so
/// draining it would make translated `#[static_get]` handlers write raw
/// translation keys into `dist`. Only the `TypeId`s matter to the
/// partition.
#[cfg(feature = "i18n")]
#[test]
fn static_render_partition_keeps_the_ambient_locale_layer() {
    let ambient = crate::app::CustomLayerRegistration {
        type_id: std::any::TypeId::of::<crate::i18n::AmbientLocaleLayer>(),
        type_name: "ambient_locale",
        layer: tower::util::BoxCloneSyncServiceLayer::new(axum::middleware::from_fn(
            |req: axum::extract::Request, next: axum::middleware::Next| async move {
                next.run(req).await
            },
        )),
    };
    let bundle_ext = crate::app::CustomLayerRegistration {
        type_id: std::any::TypeId::of::<axum::Extension<Arc<crate::i18n::Bundle>>>(),
        type_name: "i18n_bundle_extension",
        layer: tower::util::BoxCloneSyncServiceLayer::new(axum::middleware::from_fn(
            |req: axum::extract::Request, next: axum::middleware::Next| async move {
                next.run(req).await
            },
        )),
    };
    let (kept, drained) = partition_custom_layers_for_static_render(vec![
        redirect_gate_registration(),
        bundle_ext,
        ambient,
    ]);
    assert_eq!(
        kept.len(),
        2,
        "the ambient-locale layer and the i18n bundle extension must stay"
    );
    assert_eq!(kept[0].type_name, "i18n_bundle_extension");
    assert_eq!(kept[1].type_name, "ambient_locale");
    assert_eq!(drained.len(), 1, "the user layer must drain");
    assert_eq!(drained[0].type_name, "redirect_gate");
}

/// Create a minimal dist dir with `manifest.json` mapping `/` → an
/// `index.html` containing the marker text, and return the temp handle
/// plus the dist path.
fn build_cached_dist(marker: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dist = tmp.path().join("dist");
    std::fs::create_dir_all(&dist).expect("create dist");
    std::fs::write(dist.join("index.html"), marker).expect("write index.html");
    let mut routes = std::collections::HashMap::new();
    routes.insert(
        "/".to_owned(),
        crate::static_gen::ManifestEntry::new("index.html".to_owned()),
    );
    let manifest = crate::static_gen::StaticManifest {
        generated_at: "2026-06-14T00:00:00Z".to_owned(),
        autumn_version: "0.3.0".to_owned(),
        routes,
    };
    std::fs::write(
        dist.join("manifest.json"),
        serde_json::to_string(&manifest).expect("serialize manifest"),
    )
    .expect("write manifest");
    (tmp, dist)
}

fn ctx_with_static_gate(gate: crate::app::CustomLayerRegistration) -> RouterContext {
    RouterContext {
        exception_filters: Vec::new(),
        scoped_groups: Vec::new(),
        merge_routers: Vec::new(),
        nest_routers: Vec::new(),
        declared_routes: Vec::new(),
        custom_layers: Vec::new(),
        static_gate_layers: vec![gate],
        #[cfg(feature = "maud")]
        error_page_renderer: None,
        session_store: None,
        #[cfg(feature = "openapi")]
        openapi: None,
        #[cfg(feature = "mcp")]
        mcp: None,
        #[cfg(feature = "webmcp")]
        webmcp: None,
    }
}

/// A role mount drops the pre-rendered pages of its unmounted routes
/// (#3544): the request falls through to the router, which 404s.
#[tokio::test]
async fn static_pages_follow_the_role_mount() {
    let (_tmp, dist) = build_cached_dist("<h1>cached</h1>");
    let config = AutumnConfig::default();
    let get_root = |app: axum::Router| async move {
        app.oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    };
    let empty_ctx = || RouterContext {
        static_gate_layers: Vec::new(),
        ..ctx_with_static_gate(redirect_gate_registration())
    };

    let served = super::try_build_router_with_static_pages(
        Vec::new(),
        &config,
        crate::state::AppState::for_test(),
        Some(dist.as_path()),
        empty_ctx(),
        Some(&|_: &str| true),
    )
    .expect("router builds");
    assert_eq!(get_root(served).await, StatusCode::OK);

    let dropped = super::try_build_router_with_static_pages(
        Vec::new(),
        &config,
        crate::state::AppState::for_test(),
        Some(dist.as_path()),
        empty_ctx(),
        Some(&|path: &str| path != "/"),
    )
    .expect("router builds");
    assert_eq!(get_root(dropped).await, StatusCode::NOT_FOUND);
}

/// #3071: on the SSG/ISG path the fault layers go outside the static
/// cache, so a route fault reaches a cached page, and only once.
#[tokio::test]
async fn route_fault_reaches_a_cached_static_page() {
    let (_tmp, dist) = build_cached_dist("<h1>cached</h1>");
    let mut config = AutumnConfig {
        profile: Some("staging".to_owned()),
        ..AutumnConfig::default()
    };
    config.fault_injection.enabled = true;
    config.fault_injection.faults = vec![crate::fault_injection::FaultRule::new(
        crate::fault_injection::FaultTarget::Route,
        crate::fault_injection::FaultKind::Error,
        1.0,
    )];
    let state = crate::state::AppState::for_test();
    let app = super::try_build_router_with_static_inner(
        Vec::new(),
        &config,
        state.clone(),
        Some(dist.as_path()),
        ctx_with_static_gate(redirect_gate_registration()),
    )
    .expect("router builds");

    let response = app
        .oneshot(
            Request::builder()
                .uri("/")
                .header("x-authed", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let faults = state
        .extension::<crate::fault_injection::FaultInjection>()
        .expect("the handle is installed");
    assert_eq!(faults.snapshot().injected, 1, "one fault, not two");
}

#[tokio::test]
async fn static_gate_runs_before_cached_static_page() {
    let (_tmp, dist) = build_cached_dist("<h1>cached</h1>");
    let config = AutumnConfig::default();
    let ctx = ctx_with_static_gate(redirect_gate_registration());

    let app = super::try_build_router_with_static_inner(
        Vec::new(),
        &config,
        crate::state::AppState::for_test(),
        Some(dist.as_path()),
        ctx,
    )
    .expect("router builds");

    let unauthed = app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(
        unauthed.status(),
        StatusCode::FOUND,
        "static_gate must redirect before the cached page is served"
    );
    assert_eq!(
        unauthed.headers().get(http::header::LOCATION).unwrap(),
        "/login"
    );

    let authed = app
        .oneshot(
            Request::builder()
                .uri("/")
                .header("x-authed", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(authed.status(), StatusCode::OK);
    let body = axum::body::to_bytes(authed.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(
        String::from_utf8_lossy(&body).contains("cached"),
        "authenticated request should receive the cached page"
    );
}

#[tokio::test]
async fn static_gate_runs_in_dynamic_mode() {
    // With no dist dir the gate still runs outermost, so auth gating works the same in SSG and
    // dynamic modes.
    async fn dynamic_handler() -> &'static str {
        "dynamic"
    }
    let route = Route {
        method: http::Method::GET,
        path: "/",
        handler: axum::routing::get(dynamic_handler),
        name: "root",
        api_doc: crate::openapi::ApiDoc {
            method: "GET",
            path: "/",
            operation_id: "root",
            success_status: 200,
            ..Default::default()
        },
        repository: None,
        idempotency: crate::route::RouteIdempotency::Direct,
        timeout: crate::route::RouteTimeout::Inherit,
        criticality: crate::admission::Criticality::Default,
        seo: crate::seo::SeoRouteDefaults::EMPTY,
        api_version: None,
        sunset_opt_out: false,
        group: None,
    };
    let config = AutumnConfig::default();
    let ctx = ctx_with_static_gate(redirect_gate_registration());

    let app = super::try_build_router_with_static_inner(
        vec![route],
        &config,
        crate::state::AppState::for_test(),
        None,
        ctx,
    )
    .expect("router builds");

    let unauthed = app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(unauthed.status(), StatusCode::FOUND);

    let authed = app
        .oneshot(
            Request::builder()
                .uri("/")
                .header("x-authed", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(authed.status(), StatusCode::OK);
    let body = axum::body::to_bytes(authed.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&body), "dynamic");
}

/// Build a `CustomLayerRegistration` — the runtime shape of an
/// `AppBuilder::layer(...)` registration — wrapping a `from_fn` gate that
/// rejects a request to `/secret` lacking the `x-api-key: secret123`
/// credential, but lets every other path (crucially, `/mcp` itself)
/// through unconditionally. Stands in for a real, realistic global
/// auth layer scoped by path prefix (protect `/admin/*`+`/secret/*`,
/// leave `/mcp` and public routes alone) — exactly the shape that makes
/// the outer `/mcp` envelope request itself pass the layer while the
/// route the layer actually protects would not.
#[cfg(feature = "mcp")]
fn deny_unless_api_key_for_secret_path_registration() -> crate::app::CustomLayerRegistration {
    let gate = axum::middleware::from_fn(
        |req: axum::extract::Request, next: axum::middleware::Next| async move {
            let protected = req.uri().path() == "/secret";
            let has_credential =
                req.headers().get("x-api-key").and_then(|v| v.to_str().ok()) == Some("secret123");
            if !protected || has_credential {
                next.run(req).await
            } else {
                http::Response::builder()
                    .status(StatusCode::UNAUTHORIZED)
                    .body(Body::empty())
                    .unwrap()
            }
        },
    );
    crate::app::CustomLayerRegistration {
        type_id: std::any::TypeId::of::<()>(),
        type_name: "deny_unless_api_key_for_secret_path",
        layer: tower::util::BoxCloneSyncServiceLayer::new(gate),
    }
}

/// A `dist` dir with a valid but empty manifest: enough to route through
/// the SSG/ISG branch of `try_build_router_with_static_inner` without any
/// route actually being served from the static cache.
#[cfg(feature = "mcp")]
fn build_empty_dist() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dist = tmp.path().join("dist");
    std::fs::create_dir_all(&dist).expect("create dist");
    let manifest = crate::static_gen::StaticManifest {
        generated_at: "2026-09-07T00:00:00Z".to_owned(),
        autumn_version: "0.3.0".to_owned(),
        routes: std::collections::HashMap::new(),
    };
    std::fs::write(
        dist.join("manifest.json"),
        serde_json::to_string(&manifest).expect("serialize manifest"),
    )
    .expect("write manifest");
    (tmp, dist)
}

/// 🛡 Warden (2026-09-07): regression test for an MCP authn-bypass —
/// see the ledger at
/// `docs/security/2026-09-07-mcp-custom-layer-static-mode/README.md`.
///
/// Threat model: against an app that authenticates a path with a global
/// `AppBuilder::layer(...)` Tower layer scoped by request path — a real,
/// unrestricted, documented way to add a runtime check ("wrap every
/// request... cross-cutting concerns that genuinely apply everywhere",
/// `docs/guide/middleware.md`; nothing in the type system distinguishes
/// "auth" from "cross-cutting concern") — and separately opts into
/// SSG/ISR (`autumn build`, i.e. a `dist` manifest is present when the
/// app serves) and exposes the same route over MCP, an MCP client with no
/// credential at all (not even a session, not an API token — nothing)
/// could reach the handler by calling the tool instead of the route,
/// while the identical direct HTTP request is correctly rejected. The app
/// author did nothing the docs warn against: `docs/guide/mcp.md` promises
/// `tools/call` "runs through the real handler pipeline... the same
/// in-process path, ... #[secured], authorization, tenancy, rate limits,
/// and validation all apply identically to an agent call and an ordinary
/// HTTP call" with no static-mode carve-out, and the one documented
/// exception (`static_gate` "is never applied to MCP `tools/call`
/// dispatch anyway") names a different, narrower registration.
///
/// Root cause: `try_build_router_with_static_inner` used to drain
/// `custom_layers` out of `RouterContext` and reapply them *outside* the
/// static-first middleware — but only after `build_router_pre_state` had
/// already taken the MCP dispatch clone (see the `mcp_prepared` comment
/// near `build_router_pre_state`'s call site). A direct request
/// traversed the reapplied layer; a `tools/call` replay dispatched
/// against the pre-drain clone and never saw it.
///
/// Fix: `try_build_router_with_static_inner` now clones the drained
/// `custom_layers` set and hands the clone to `build_router_pre_state` as
/// `mcp_dispatch_extra_layers`, applied only to the MCP dispatch clone —
/// restoring parity with the fully-dynamic path (where these layers were
/// always baked into the clone) without touching how the original set
/// wraps the live-serving router (no double-application, no ordering
/// change for direct requests).
#[cfg(feature = "mcp")]
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn custom_layer_protects_mcp_dispatch_in_static_mode() {
    async fn secret_handler() -> StatusCode {
        StatusCode::NO_CONTENT
    }
    let route = Route {
        method: http::Method::GET,
        path: "/secret",
        handler: axum::routing::get(secret_handler),
        name: "secret_tool",
        api_doc: crate::openapi::ApiDoc {
            method: "GET",
            path: "/secret",
            operation_id: "secret_tool",
            success_status: 204,
            ..Default::default()
        },
        repository: None,
        idempotency: crate::route::RouteIdempotency::Direct,
        timeout: crate::route::RouteTimeout::Inherit,
        criticality: crate::admission::Criticality::Default,
        seo: crate::seo::SeoRouteDefaults::EMPTY,
        api_version: None,
        sunset_opt_out: false,
        group: None,
    };

    let mut config = AutumnConfig::default();
    config.security.trusted_hosts.hosts = vec!["app.example".to_owned()];

    let ctx = RouterContext {
        exception_filters: Vec::new(),
        scoped_groups: Vec::new(),
        merge_routers: Vec::new(),
        nest_routers: Vec::new(),
        declared_routes: Vec::new(),
        custom_layers: vec![deny_unless_api_key_for_secret_path_registration()],
        static_gate_layers: Vec::new(),
        #[cfg(feature = "maud")]
        error_page_renderer: None,
        session_store: None,
        #[cfg(feature = "openapi")]
        openapi: None,
        #[cfg(feature = "mcp")]
        mcp: Some(crate::mcp::McpRuntime {
            expose_all: true,
            ..crate::mcp::McpRuntime::new("/mcp")
        }),
        #[cfg(feature = "webmcp")]
        webmcp: None,
    };

    let (_tmp, dist) = build_empty_dist();

    let app = super::try_build_router_with_static_inner(
        vec![route],
        &config,
        crate::state::AppState::for_test(),
        Some(dist.as_path()),
        ctx,
    )
    .expect("router builds");

    // The custom layer has the runtime shape of `AppBuilder::layer(...)`.
    let direct = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/secret")
                .header("host", "app.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        direct.status(),
        StatusCode::UNAUTHORIZED,
        "a direct request without the credential must be rejected by the custom layer"
    );

    // The same call via MCP `tools/call` must be rejected too. `tools/call` always returns 200
    // with a JSON-RPC envelope, so the layer's 401 surfaces as `isError: true` in the result.
    let mcp_resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("host", "app.example")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "tools/call",
                        "params": {"name": "secret_tool", "arguments": {}}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(mcp_resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(mcp_resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        json["result"]["isError"], true,
        "the custom AppBuilder::layer() gate that protects the direct route \
             must also protect the MCP tools/call replay in static/ISR mode — an \
             unauthenticated tool call must not reach the handler: {json}"
    );
    let text = json["result"]["content"][0]["text"].as_str().unwrap_or("");
    assert!(
        text.contains("401") || text.to_ascii_lowercase().contains("unauthorized"),
        "the tool error should surface the layer's 401 rejection: {json}"
    );
}

/// 🛡 Warden (2026-09-07 review round 2, Codex P2): the fix above closes
/// the bypass, but the naive version of it — merging `mcp_router` inside
/// `build_router_pre_state` as before, with only the dispatch clone
/// getting `mcp_dispatch_extra_layers` on top — introduced a *different*
/// bug: since `/mcp` is nested inside the router that
/// `try_build_router_with_static_inner`'s own `custom_layers`
/// reapplication wraps, a single `tools/call` would run every custom
/// layer TWICE — once for the live `/mcp` POST (the envelope), once for
/// the dispatch replay. Harmless for an idempotent layer (security
/// headers), but a stateful one (a rate limiter, a counter, an audit
/// logger) gets charged twice per call — effectively halving its
/// configured limit for MCP traffic relative to direct HTTP. This test
/// locks in the fix: `build_router_pre_state` now hands the `/mcp`
/// router back to the caller instead of merging it in immediately in
/// SSG/ISG mode, and the caller merges it in *after* the `custom_layers`
/// reapplication, so the live envelope never traverses them — matching
/// the fully-dynamic path, where `/mcp` structurally never does either.
#[cfg(feature = "mcp")]
#[tokio::test]
async fn custom_layer_runs_exactly_once_per_tools_call_in_static_mode() {
    async fn secret_handler() -> StatusCode {
        StatusCode::NO_CONTENT
    }
    use std::sync::atomic::{AtomicUsize, Ordering};
    let counter = std::sync::Arc::new(AtomicUsize::new(0));
    let counter2 = counter.clone();
    let gate = axum::middleware::from_fn(
        move |req: axum::extract::Request, next: axum::middleware::Next| {
            let counter = counter2.clone();
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                next.run(req).await
            }
        },
    );
    let registration = crate::app::CustomLayerRegistration {
        type_id: std::any::TypeId::of::<()>(),
        type_name: "counter",
        layer: tower::util::BoxCloneSyncServiceLayer::new(gate),
    };
    let route = Route {
        method: http::Method::GET,
        path: "/secret",
        handler: axum::routing::get(secret_handler),
        name: "secret_tool",
        api_doc: crate::openapi::ApiDoc {
            method: "GET",
            path: "/secret",
            operation_id: "secret_tool",
            success_status: 204,
            ..Default::default()
        },
        repository: None,
        idempotency: crate::route::RouteIdempotency::Direct,
        timeout: crate::route::RouteTimeout::Inherit,
        criticality: crate::admission::Criticality::Default,
        seo: crate::seo::SeoRouteDefaults::EMPTY,
        api_version: None,
        sunset_opt_out: false,
        group: None,
    };
    let mut config = AutumnConfig::default();
    config.security.trusted_hosts.hosts = vec!["app.example".to_owned()];
    let ctx = RouterContext {
        exception_filters: Vec::new(),
        scoped_groups: Vec::new(),
        merge_routers: Vec::new(),
        nest_routers: Vec::new(),
        declared_routes: Vec::new(),
        custom_layers: vec![registration],
        static_gate_layers: Vec::new(),
        #[cfg(feature = "maud")]
        error_page_renderer: None,
        session_store: None,
        #[cfg(feature = "openapi")]
        openapi: None,
        #[cfg(feature = "mcp")]
        mcp: Some(crate::mcp::McpRuntime {
            expose_all: true,
            ..crate::mcp::McpRuntime::new("/mcp")
        }),
        #[cfg(feature = "webmcp")]
        webmcp: None,
    };
    let (_tmp, dist) = build_empty_dist();
    let app = super::try_build_router_with_static_inner(
        vec![route],
        &config,
        crate::state::AppState::for_test(),
        Some(dist.as_path()),
        ctx,
    )
    .expect("router builds");

    let _resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("host", "app.example")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "tools/call",
                        "params": {"name": "secret_tool", "arguments": {}}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(
        counter.load(Ordering::SeqCst),
        1,
        "a custom layer protecting a route must run exactly once per \
             tools/call, matching a direct HTTP request — not once for the \
             live /mcp envelope and once again for the dispatch replay"
    );
}

#[tokio::test]
async fn static_gate_redirect_carries_security_headers_ssg() {
    let (_tmp, dist) = build_cached_dist("<h1>cached</h1>");
    let config = AutumnConfig::default();
    let ctx = ctx_with_static_gate(redirect_gate_registration());

    let app = super::try_build_router_with_static_inner(
        Vec::new(),
        &config,
        crate::state::AppState::for_test(),
        Some(dist.as_path()),
        ctx,
    )
    .expect("router builds");

    let unauthed = app
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(unauthed.status(), StatusCode::FOUND);
    // `SecurityHeadersLayer` sets nosniff by default, so its presence proves the layer wraps
    // the gate.
    assert_eq!(
        unauthed
            .headers()
            .get("x-content-type-options")
            .expect("gate redirect must carry security headers"),
        "nosniff"
    );
}

#[tokio::test]
async fn static_gate_redirect_carries_security_headers_dynamic() {
    // Same contract with no dist: `SecurityHeadersLayer` is outermost in dynamic mode too.
    async fn dynamic_handler() -> &'static str {
        "dynamic"
    }
    let route = Route {
        method: http::Method::GET,
        path: "/",
        handler: axum::routing::get(dynamic_handler),
        name: "root",
        api_doc: crate::openapi::ApiDoc {
            method: "GET",
            path: "/",
            operation_id: "root",
            success_status: 200,
            ..Default::default()
        },
        repository: None,
        idempotency: crate::route::RouteIdempotency::Direct,
        timeout: crate::route::RouteTimeout::Inherit,
        criticality: crate::admission::Criticality::Default,
        seo: crate::seo::SeoRouteDefaults::EMPTY,
        api_version: None,
        sunset_opt_out: false,
        group: None,
    };
    let config = AutumnConfig::default();
    let ctx = ctx_with_static_gate(redirect_gate_registration());

    let app = super::try_build_router_with_static_inner(
        vec![route],
        &config,
        crate::state::AppState::for_test(),
        None,
        ctx,
    )
    .expect("router builds");

    let unauthed = app
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(unauthed.status(), StatusCode::FOUND);
    assert_eq!(
        unauthed
            .headers()
            .get("x-content-type-options")
            .expect("dynamic gate redirect must carry security headers"),
        "nosniff"
    );
}

#[test]
fn static_gate_layer_requires_fail_closed_idempotency() {
    // A gate (e.g. JWT auth) is opaque to idempotency, so replay must fail closed: a cached
    // mutation must not reach a different principal sharing an Idempotency-Key.
    let gate = vec![redirect_gate_registration()];
    assert!(super::custom_layers_require_fail_closed_idempotency(&gate));
    assert!(!super::custom_layers_require_fail_closed_idempotency(&[]));
}

// ----------------------------------------------------------------------
// #2214: the ingress stack's middleware futures must stay unboxed
// ----------------------------------------------------------------------

/// The structural half of issue #2214's fix, in one assertion per converted
/// middleware.
///
/// Each of these layers used to be an `axum::middleware::from_fn`, whose
/// `FromFn::call` must `Box::pin` the async block it generates — the block's
/// type cannot be named, so there is nowhere else for it to live. That was
/// one heap allocation per request per call site, 19.57% of every byte the
/// `request_pipeline` benchmark allocated.
///
/// A hand-rolled `tower::Service` fixes it only if its `Future` associated
/// type is genuinely named all the way down. Writing one that still returns
/// `Pin<Box<dyn Future>>` — the shape `RequireAuthService` keeps, because it
/// must wait for the session before it calls the inner service — would
/// satisfy every behavioural test in the suite while allocating exactly as
/// much as before. This test is what
/// makes that impossible to do by accident: the sibling allocation gate in
/// `tests/config_alloc_gate.rs` pins the *total*, and this pins *where* the
/// total comes from.
///
/// What this pins precisely: that the associated `Future` type is not
/// literally a `Pin<Box<dyn Future>>`. `std::any::type_name` prints a type's
/// path and generic arguments, never its fields, so it cannot see a box
/// hidden inside a variant of an otherwise-named future — which is exactly
/// what `WebhookReplayCleanupFuture`'s rare `Releasing` branch is, and why
/// that one is pinned by the sibling test below (on size) instead of here.
#[test]
fn converted_ingress_middleware_futures_are_never_boxed() {
    /// The inner service every layer under test is stacked on: its own
    /// future is a named `Ready`, so any `Box` in the resulting type name
    /// was contributed by the layer.
    type Inner = tower::util::ServiceFn<
        fn(
            axum::extract::Request,
        )
            -> std::future::Ready<Result<axum::response::Response, std::convert::Infallible>>,
    >;
    type Fut<Svc> = <Svc as tower::Service<axum::extract::Request>>::Future;

    fn assert_unboxed<Svc: tower::Service<axum::extract::Request>>(what: &str) {
        let name = std::any::type_name::<Fut<Svc>>();
        assert!(
            !name.contains("Box"),
            "{what} must return a named, unboxed future — an \
                 `axum::middleware::from_fn`-shaped `Box::pin` here is one heap \
                 allocation on every request (issue #2214). Got: {name}"
        );
    }

    assert_unboxed::<super::TrustedHostService<Inner>>("TrustedHostService");
    assert_unboxed::<super::StartupBarrierService<Inner>>("StartupBarrierService");
    assert_unboxed::<super::RequestTimeoutService<Inner>>("RequestTimeoutService");
    assert_unboxed::<crate::assets::AssetCacheControlService<Inner>>("AssetCacheControlService");
    assert_unboxed::<crate::events::EventAppContextService<Inner>>("EventAppContextService");
    assert_unboxed::<crate::read_your_writes::ReadYourWritesService<Inner>>(
        "ReadYourWritesService",
    );
    assert_unboxed::<crate::middleware::method_override::MethodOverrideRejectionService<Inner>>(
        "MethodOverrideRejectionService",
    );
    assert_unboxed::<crate::aeo::negotiate::NegotiateService<Inner>>("NegotiateService");
    // Converted in #2830.
    assert_unboxed::<crate::middleware::LogContextService<Inner>>("LogContextService");
    assert_unboxed::<crate::session::SessionService<crate::session::MemoryStore, Inner>>(
        "SessionService",
    );
    assert_unboxed::<crate::security::trusted_proxies::TrustedProxiesService<Inner>>(
        "TrustedProxiesService",
    );
    #[cfg(feature = "idempotency")]
    assert_unboxed::<crate::idempotency::IdempotencyReplayService<Inner>>(
        "IdempotencyReplayService",
    );
    #[cfg(feature = "db")]
    assert_unboxed::<crate::db::TxTimeoutsService<Inner>>("TxTimeoutsService");
    #[cfg(feature = "oauth2")]
    assert_unboxed::<super::HttpInterceptorService<Inner>>("HttpInterceptorService");
}

/// `WebhookReplayCleanupFuture` is the one converted middleware that still
/// boxes, and that is deliberate: releasing the replay keys a failed webhook
/// delivery registered is genuinely async work that has to run *after* the
/// inner future resolves, so it cannot be folded into the inner service's
/// own future.
///
/// The box lives in the `Releasing` variant, which is only ever constructed
/// for a `5xx` response that actually registered keys — so the happy path
/// (and every request that is not a webhook delivery at all) never takes it.
/// The sibling test above cannot pin that, because `type_name` does not
/// print field types; this one does, by size. `Serving` stores the scoped
/// inner future, the replay cell and the drop guard **inline**, so the enum
/// must be at least as large as all three together. Move the box to
/// `Serving` and the enum collapses to roughly a pointer plus the response,
/// and this fails.
#[test]
fn webhook_replay_cleanup_boxes_only_its_rare_release_branch() {
    use std::mem::size_of;

    type Ready = std::future::Ready<Result<axum::response::Response, std::convert::Infallible>>;
    type Scoped = tokio::task::futures::TaskLocalFuture<crate::webhook::ReplayStoreCell, Ready>;

    let serving_inline = size_of::<Scoped>()
        + size_of::<crate::webhook::ReplayStoreCell>()
        + size_of::<crate::webhook::ReplayKeyGuard>();
    let whole = size_of::<crate::webhook::WebhookReplayCleanupFuture<Ready>>();
    assert!(
        whole >= serving_inline,
        "WebhookReplayCleanupFuture must hold the scoped inner future, the \
             replay cell and the drop guard inline in its `Serving` variant \
             ({serving_inline} bytes together), but the whole future is only \
             {whole} bytes — the inner future has been boxed, which costs an \
             allocation on every request rather than only on a failed webhook \
             delivery (issue #2214)"
    );
}

// ----------------------------------------------------------------------
// #2830: no boxed future and no deep clone of the inner service
// ----------------------------------------------------------------------

/// A ready future that holds 1 KiB. A future that holds it inline is at
/// least 1 KiB. A boxed future is only a pointer.
struct LargeFuture(#[allow(dead_code)] [u8; LARGE_FUTURE_BYTES]);

const LARGE_FUTURE_BYTES: usize = 1024;

impl std::future::Future for LargeFuture {
    type Output = Result<axum::response::Response, std::convert::Infallible>;

    fn poll(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        std::task::Poll::Ready(Ok(axum::response::Response::new(Body::empty())))
    }
}

/// An inner service that returns a [`LargeFuture`] and counts its clones.
struct LargeFutureService {
    clones: Arc<std::sync::atomic::AtomicUsize>,
}

impl LargeFutureService {
    fn new() -> (Self, Arc<std::sync::atomic::AtomicUsize>) {
        let clones = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        (
            Self {
                clones: Arc::clone(&clones),
            },
            clones,
        )
    }
}

impl Clone for LargeFutureService {
    fn clone(&self) -> Self {
        self.clones
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self {
            clones: Arc::clone(&self.clones),
        }
    }
}

impl tower::Service<axum::extract::Request> for LargeFutureService {
    type Response = axum::response::Response;
    type Error = std::convert::Infallible;
    type Future = LargeFuture;

    fn poll_ready(
        &mut self,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn call(&mut self, _req: axum::extract::Request) -> Self::Future {
        LargeFuture([0; LARGE_FUTURE_BYTES])
    }
}

/// The future of `Svc` must hold the inner future inline.
///
/// A `type_name` check does not see a box in a private field. This check
/// does: a boxed inner future makes the future smaller than the inner one.
fn assert_inner_future_inline<Svc>(what: &str)
where
    Svc: tower::Service<axum::extract::Request>,
{
    let size = std::mem::size_of::<Svc::Future>();
    assert!(
        size >= LARGE_FUTURE_BYTES,
        "{what} must hold the inner future inline, but its future is only \
             {size} bytes. A boxed future is one heap allocation on each \
             request (issue #2830)."
    );
}

/// The ingress services of issue #2830 hold the inner future inline.
#[test]
fn ingress_services_hold_the_inner_future_inline() {
    type Inner = LargeFutureService;

    assert_inner_future_inline::<crate::middleware::LogContextService<Inner>>("LogContextService");
    assert_inner_future_inline::<crate::session::SessionService<crate::session::MemoryStore, Inner>>(
        "SessionService",
    );
    assert_inner_future_inline::<crate::security::trusted_proxies::TrustedProxiesService<Inner>>(
        "TrustedProxiesService",
    );
    assert_inner_future_inline::<crate::middleware::MethodOverrideService<Inner>>(
        "MethodOverrideService",
    );
    assert_inner_future_inline::<
        crate::middleware::error_page_filter::ErrorPageContextService<Inner>,
    >("ErrorPageContextService");
    #[cfg(feature = "idempotency")]
    {
        assert_inner_future_inline::<crate::idempotency::IdempotencyReplayService<Inner>>(
            "IdempotencyReplayService",
        );
        assert_inner_future_inline::<crate::security::submit_token::SubmitTokenService<Inner>>(
            "SubmitTokenService",
        );
    }
}

/// Calls `svc` once with `req`, then returns the clones of the inner
/// service that the call made.
async fn inner_clones_for_one_call<Svc>(
    mut svc: Svc,
    clones: &std::sync::atomic::AtomicUsize,
    req: axum::extract::Request,
) -> usize
where
    Svc: tower::Service<axum::extract::Request>,
    Svc::Error: std::fmt::Debug,
{
    use tower::ServiceExt as _;

    svc.ready().await.expect("service is ready");
    let before = clones.load(std::sync::atomic::Ordering::Relaxed);
    let _response = svc.call(req).await.expect("infallible");
    clones.load(std::sync::atomic::Ordering::Relaxed) - before
}

fn get_request() -> axum::extract::Request {
    axum::extract::Request::builder()
        .uri("/")
        .body(Body::empty())
        .expect("request builds")
}

fn json_post_request() -> axum::extract::Request {
    axum::extract::Request::builder()
        .method("POST")
        .uri("/users")
        .header("content-type", "application/json")
        .header("content-length", "2")
        .body(Body::from("{}"))
        .expect("request builds")
}

/// A clone of the erased seed of the merged stack must not clone the
/// services below it. Each outer `Route` level clones the stack on each
/// request, so a deep clone here repeats once for each level.
#[tokio::test]
async fn erased_seed_clone_stops_at_a_shared_pointer() {
    use tower::Layer as _;

    let (inner, clones) = LargeFutureService::new();
    let seed = super::ComposedRegisteredLayers::new(Vec::new()).layer(inner);
    let copies: Vec<_> = (0..5).map(|_| seed.clone()).collect();
    assert_eq!(
        clones.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "a clone of the erased seed must not clone the inner service"
    );

    let per_call = inner_clones_for_one_call(seed, &clones, get_request()).await;
    assert!(
        per_call <= 1,
        "one call through the erased seed may clone the inner service once, \
             not {per_call} times"
    );
    drop(copies);
}

/// A session request without a cookie does not wait before it calls the
/// inner service. Thus it must not clone the inner service.
#[tokio::test]
async fn session_does_not_clone_the_inner_service_without_a_cookie() {
    use tower::Layer as _;

    let (inner, clones) = LargeFutureService::new();
    let layer = crate::session::SessionLayer::new(
        crate::session::MemoryStore::new(),
        crate::session::SessionConfig::default(),
    );
    let without_cookie =
        inner_clones_for_one_call(layer.layer(inner.clone()), &clones, get_request()).await;
    assert_eq!(
        without_cookie, 0,
        "no cookie: no clone of the inner service"
    );

    // A cookie makes the layer load the session first. That path clones.
    let mut with_cookie = get_request();
    with_cookie.headers_mut().insert(
        axum::http::header::COOKIE,
        axum::http::HeaderValue::from_static("autumn.sid=unknown-id"),
    );
    let with_cookie = inner_clones_for_one_call(layer.layer(inner), &clones, with_cookie).await;
    assert_eq!(with_cookie, 1, "a cookie: one clone, for the load");
}

/// Outside body capture, the error-page context does not wait before it
/// calls the inner service. Thus it must not clone the inner service.
#[tokio::test]
async fn error_page_context_does_not_clone_the_inner_service() {
    use tower::Layer as _;

    let layer = crate::middleware::error_page_filter::ErrorPageContextLayer { is_dev: false };
    for (name, req) in [("GET", get_request()), ("POST", json_post_request())] {
        let (inner, clones) = LargeFutureService::new();
        let per_call = inner_clones_for_one_call(layer.layer(inner), &clones, req).await;
        assert_eq!(per_call, 0, "{name}: no clone of the inner service");
    }
}

/// The error-page context boxes its future only when dev mode reads the
/// request body. Each other request holds the inner future inline.
#[test]
fn error_page_context_boxes_only_for_dev_body_capture() {
    use tower::{Layer as _, Service as _};

    /// Dev mode, method, request, and if the future is boxed.
    type Case = (bool, &'static str, fn() -> axum::extract::Request, bool);

    let cases: [Case; 4] = [
        (false, "GET", get_request, false),
        (false, "POST", json_post_request, false),
        (true, "GET", get_request, false),
        (true, "POST", json_post_request, true),
    ];
    for (is_dev, name, request, boxed) in cases {
        let (inner, _) = LargeFutureService::new();
        let mut svc =
            crate::middleware::error_page_filter::ErrorPageContextLayer { is_dev }.layer(inner);
        let future = svc.call(request());
        assert_eq!(
            matches!(future, futures::future::Either::Right(_)),
            boxed,
            "is_dev = {is_dev}, {name}: only a dev body capture takes the box"
        );
    }
}

/// A request that is not a form has no submit token to read. Thus the
/// submit-token layer must not clone the inner service for it.
#[cfg(feature = "idempotency")]
#[tokio::test]
async fn submit_token_does_not_clone_the_inner_service_without_a_form() {
    use tower::Layer as _;

    let layer = crate::security::SubmitTokenLayer::new(
        Arc::new(crate::idempotency::MemoryIdempotencyStore::new(
            std::time::Duration::from_secs(60),
        )),
        &crate::security::config::SubmitTokenConfig::default(),
    );
    for (name, req) in [("GET", get_request()), ("JSON POST", json_post_request())] {
        let (inner, clones) = LargeFutureService::new();
        let per_call = inner_clones_for_one_call(layer.layer(inner), &clones, req).await;
        assert_eq!(per_call, 0, "{name}: no clone of the inner service");
    }
}

/// The request transaction timeouts were an `axum::middleware::from_fn`.
/// It cloned the inner service and boxed a future on each request.
#[cfg(feature = "db")]
#[tokio::test]
async fn tx_timeouts_layer_does_not_box_or_clone() {
    use tower::Layer as _;

    assert_inner_future_inline::<crate::db::TxTimeoutsService<LargeFutureService>>(
        "TxTimeoutsService",
    );
    let (inner, clones) = LargeFutureService::new();
    let svc = crate::db::TxTimeoutsLayer::new(crate::db::TxTimeouts::default()).layer(inner);
    let per_call = inner_clones_for_one_call(svc, &clones, get_request()).await;
    assert_eq!(per_call, 0, "no clone of the inner service");
}

/// The startup barrier's short-circuit branch: until the app reports startup
/// complete, a request to a non-exempt path is refused with `503`.
///
/// Driven directly over a stub inner service because `apply_startup_barrier`
/// is production-only — `TestApp::build` deliberately mirrors just its two
/// response-side fallbacks (see `crate::test`), so no end-to-end test in the
/// suite can reach this branch.
#[tokio::test]
async fn startup_barrier_refuses_requests_until_startup_completes() {
    use tower::{Layer, ServiceExt};

    fn ok_service() -> impl tower::Service<
        axum::extract::Request,
        Response = axum::response::Response,
        Error = std::convert::Infallible,
    > + Clone {
        tower::service_fn(|_req: axum::extract::Request| async move {
            Ok::<_, std::convert::Infallible>("handler ran".into_response())
        })
    }

    // `service_fn`'s closure is not `Sync`, so this future is `!Send`. It only runs on a
    // current-thread test runtime, which never moves it.
    #[allow(clippy::future_not_send)]
    async fn status_for(startup_complete: bool, path: &str) -> (StatusCode, String) {
        let state = AppState::for_test().with_startup_complete(startup_complete);
        let config = AutumnConfig::default();
        let layer = super::StartupBarrierLayer::new(super::StartupBarrierState::from_config(
            &config, &state,
        ));
        let response = layer
            .layer(ok_service())
            .oneshot(
                axum::extract::Request::builder()
                    .uri(path)
                    .body(Body::empty())
                    .expect("request builds"),
            )
            .await
            .expect("infallible");
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .expect("body collects");
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    let (status, body) = status_for(false, "/anything").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body, "Service is still starting up");

    // Control: the same request once startup has completed reaches the
    // handler, so the 503 above is the barrier and not a broken stub.
    let (status, body) = status_for(true, "/anything").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "handler ran");

    // Probe/actuator paths are exempt even before startup completes, so a
    // platform readiness check can still reach them.
    let (status, _) = status_for(false, "/actuator/health").await;
    assert_ne!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "probe paths must bypass the startup barrier"
    );
}
