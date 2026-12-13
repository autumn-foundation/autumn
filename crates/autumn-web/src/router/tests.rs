#[cfg(feature = "i18n")]
use super::aeo::build_aeo_site;
#[cfg(feature = "i18n")]
use super::build::try_build_router_inner;
use super::build::{RouterContext, build_router, try_build_probe_only_router, try_build_router};
use super::compression::{compression_predicate, is_compression_excluded};
use super::error::RouterBuildError;
use super::guard_layers::build_load_shed_layer;
#[cfg(feature = "mcp")]
use super::guard_layers::build_maintenance_layer;
#[cfg(any(test, feature = "mcp"))]
use super::ingress_layers::apply_rate_limit_middleware;
#[cfg(feature = "idempotency")]
#[cfg(test)]
use super::ingress_layers::apply_submit_token_middleware;
#[cfg(test)]
use super::ingress_layers::{apply_cors_middleware, apply_csrf_middleware};
use super::static_render::try_build_router_with_static;
#[cfg(feature = "mcp")]
use super::trusted_host::TrustedHostPolicy;

use super::*;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

fn test_state() -> AppState {
    crate::state::AppState::from_inner(crate::state::AppStateInner {
        profile: Some("test".into()),
        ..crate::state::AppStateInner::test_default_fields()
    })
}

// ── #3057: the prod profile turns load shedding on ───────────────────────

#[test]
fn adaptive_mode_installs_the_load_shed_layer_without_a_ceiling() {
    let mut config = AutumnConfig::default();
    assert!(build_load_shed_layer(&config, &test_state()).is_none());
    config.server.admission.mode = crate::config::AdmissionMode::Adaptive;
    let state = test_state();
    assert!(build_load_shed_layer(&config, &state).is_some());
    assert_eq!(
        state.metrics.snapshot().http.admission.limit,
        20,
        "the gauge shows the initial adaptive limit"
    );
}

#[test]
fn adaptive_mode_with_bad_bounds_falls_back_to_the_static_ceiling() {
    let mut config = AutumnConfig::default();
    config.server.admission.mode = crate::config::AdmissionMode::Adaptive;
    config.server.admission.min_limit = 0;
    assert!(build_load_shed_layer(&config, &test_state()).is_none());
    config.server.max_concurrent_requests = Some(7);
    let state = test_state();
    assert!(build_load_shed_layer(&config, &state).is_some());
    assert_eq!(state.metrics.snapshot().http.admission.limit, 7);
}

#[test]
fn prod_profile_installs_the_load_shed_layer() {
    let mut config = AutumnConfig {
        profile: Some("prod".into()),
        ..AutumnConfig::default()
    };
    assert!(build_load_shed_layer(&config, &test_state()).is_some());

    // `0` turns it off.
    config.server.max_concurrent_requests = Some(0);
    assert!(build_load_shed_layer(&config, &test_state()).is_none());
}

#[test]
fn other_profiles_leave_load_shedding_off() {
    for profile in ["dev", "staging"] {
        let config = AutumnConfig {
            profile: Some(profile.into()),
            ..AutumnConfig::default()
        };
        assert!(
            build_load_shed_layer(&config, &test_state()).is_none(),
            "{profile}"
        );
    }
}

// ── #2418: the router passes the running profile to the contract check ──

fn contract_file_under(profile: &str) -> (tempfile::TempDir, String) {
    use crate::capacity::{
        CONTRACT_VERSION, Calibration, CapacityContract, Envelope, HostProfile, Provenance,
    };
    let contract = CapacityContract {
        version: CONTRACT_VERSION,
        provenance: Provenance {
            autumn_version: "0.0.0".to_owned(),
            calibrated_at: "2026-09-01T12:00:00Z".to_owned(),
            git_commit: None,
            git_dirty: false,
            route_graph_digest: String::new(),
        },
        host: HostProfile::detect(),
        envelope: Envelope {
            sustained_rps: 1000.0,
            p99_latency_ms: 10.0,
            saturation_concurrency: 40,
            admission_limit: 48,
        },
        calibration: Calibration {
            profile: profile.to_owned(),
            ..Calibration::default()
        },
        routes: Vec::new(),
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join(crate::capacity::CONTRACT_FILE_NAME);
    std::fs::write(&path, contract.to_toml().expect("serialize")).expect("write contract");
    (dir, path.to_str().expect("utf-8 path").to_owned())
}

#[test]
fn the_load_shed_layer_enforces_only_a_contract_for_the_running_profile() {
    let (_dir, path) = contract_file_under("staging");
    let mut config = AutumnConfig {
        profile: Some("prod".into()),
        ..AutumnConfig::default()
    };
    config.server.capacity_contract = Some(path);

    let state = test_state();
    assert!(build_load_shed_layer(&config, &state).is_some());
    let mismatched = state.metrics.snapshot().http.admission.limit;
    assert_ne!(mismatched, 48, "a staging contract must not bind prod");

    config.profile = Some("staging".into());
    let state = test_state();
    assert!(build_load_shed_layer(&config, &state).is_some());
    assert_eq!(state.metrics.snapshot().http.admission.limit, 48);
}

// ── submit-token production memory guard wiring ─────────────────────────

#[test]
fn submit_token_explicit_memory_in_production_fails_router_build() {
    // Mirrors the idempotency prod-memory guard.
    let mut config = AutumnConfig::default();
    config.security.submit_token.backend = Some(crate::config::IdempotencyBackend::Memory);
    let err = apply_submit_token_middleware(axum::Router::<()>::new(), &config, true)
        .expect_err("explicit memory submit-token backend in prod must fail router build");
    assert!(
        matches!(err, RouterBuildError::InvalidSubmitTokenBackend(_)),
        "expected InvalidSubmitTokenBackend, got {err:?}"
    );
}

#[test]
fn submit_token_inherited_memory_in_production_builds() {
    // `None` inherits `idempotency.backend`; an inherited Memory only warns.
    let mut config = AutumnConfig::default();
    config.security.submit_token.backend = None;
    config.idempotency.backend = crate::config::IdempotencyBackend::Memory;
    let _router = apply_submit_token_middleware(axum::Router::<()>::new(), &config, true)
        .expect("inherited memory submit-token backend in prod must still build (warn only)");
}

#[test]
fn submit_token_memory_outside_production_builds() {
    let mut config = AutumnConfig::default();
    config.security.submit_token.backend = Some(crate::config::IdempotencyBackend::Memory);
    let _router = apply_submit_token_middleware(axum::Router::<()>::new(), &config, false)
        .expect("memory submit-token backend outside production must build");
}

#[tokio::test]
async fn build_router_mounts_actuator_at_configured_prefix() {
    let mut config = AutumnConfig::default();
    config.actuator.prefix = "/ops".to_owned();
    config.actuator.sensitive = true;

    let app = build_router(Vec::new(), &config, test_state());

    let prefixed = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/ops/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(prefixed.status(), StatusCode::OK);

    let legacy = app
        .oneshot(
            Request::builder()
                .uri("/actuator/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(legacy.status(), StatusCode::NOT_FOUND);
}

/// A worker builds the probe-only router and serves it over the same
/// listener, so a `required_paths` prefix must hold there too. Without the
/// requirement layer, `/actuator/jobs` answered an uncertified client on a
/// worker while a web replica returned 403 for the same prefix.
#[cfg(feature = "tls")]
#[tokio::test]
async fn a_worker_actuator_under_a_required_path_still_demands_a_certificate() {
    let mut config = AutumnConfig::default();
    config.server.tls = Some(crate::config::TlsConfig {
        cert_path: Some("cert.pem".into()),
        key_path: Some("key.pem".into()),
        reload_interval_secs: 60,
        handshake_timeout_secs: 10,
        acme: None,
        key_exchange: crate::config::KeyExchange::Hybrid,
        client_auth: Some(crate::config::ClientAuthConfig {
            mode: crate::config::ClientAuthMode::Optional,
            ca_bundle_path: Some("client-ca.pem".into()),
            crl_path: None,
            required_paths: vec!["/actuator/".to_owned()],
            reload_interval_secs: 60,
        }),
    });

    let app =
        try_build_probe_only_router(&config, test_state()).expect("probe-only router should build");

    // No `Arc<ClientIdentity>` extension: no verified certificate.
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/actuator/info")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "a worker actuator under a required_paths prefix must demand a certificate"
    );

    // A verified client still reaches it, so the guard has not simply
    // broken the worker actuator.
    let identity = std::sync::Arc::new(crate::tls::client_auth::ClientIdentity::new_for_test(
        "svc-ops",
        Vec::new(),
    ));
    let mut request = Request::builder()
        .uri("/actuator/info")
        .body(Body::empty())
        .unwrap();
    request.extensions_mut().insert(identity);
    let response = app.clone().oneshot(request).await.unwrap();
    assert_ne!(response.status(), StatusCode::FORBIDDEN);

    // A probe outside the prefix is untouched: an orchestrator that cannot
    // present a certificate still supervises the process.
    let response = app
        .oneshot(
            Request::builder()
                .uri(config.health.live_path.as_str())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_ne!(response.status(), StatusCode::FORBIDDEN);
}

/// Worker-role (#1613) probe-only router: exposes the framework probes and
/// the actuator, but no user routes. A sample user path 404s.
#[tokio::test]
async fn probe_only_router_mounts_probes_and_actuator_but_no_user_routes() {
    let config = AutumnConfig::default();
    let app =
        try_build_probe_only_router(&config, test_state()).expect("probe-only router should build");

    for path in [
        config.health.live_path.as_str(),
        config.health.ready_path.as_str(),
        config.health.startup_path.as_str(),
        config.health.path.as_str(),
        "/actuator/health",
        "/actuator/info",
    ] {
        let response = app
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_ne!(
            response.status(),
            StatusCode::NOT_FOUND,
            "probe-only router should serve {path}"
        );
    }

    let missing = app
        .oneshot(
            Request::builder()
                .uri("/definitely-not-a-user-route")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

/// Issue #1971: a user route registered at the auto-mounted health path
/// must WIN. The router build succeeds — no raw axum "Overlapping method
/// route. Handler for GET /health already exists" panic — the user's own
/// handler serves `/health`, and the remaining built-in probes (`/live`,
/// `/ready`, `/startup`) still mount and respond.
#[tokio::test]
async fn user_route_at_health_path_overrides_builtin_probe() {
    async fn user_health() -> &'static str {
        "user-health-handler"
    }

    let config = AutumnConfig::default();
    // Precondition: the default health alias is exactly the path we shadow.
    assert_eq!(config.health.path, "/health");

    let route = Route {
        method: http::Method::GET,
        path: "/health",
        handler: axum::routing::get(user_health),
        name: "user_health",
        api_doc: crate::openapi::ApiDoc {
            method: "GET",
            path: "/health",
            operation_id: "user_health",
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

    // `build_router` panics on any `RouterBuildError`, so returning proves a clean build.
    let app = build_router(vec![route], &config, test_state());

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(
        &body[..],
        b"user-health-handler",
        "user route must win at the health path"
    );

    for path in ["/live", "/ready", "/startup"] {
        let resp = app
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_ne!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "built-in probe {path} should still be mounted"
        );
    }
}

/// Issue #1971: `health.enabled = false` is a global off-switch — the
/// framework auto-mounts NONE of the built-in probes (health/live/ready/
/// startup). The router still builds cleanly (`build_router` panics on any
/// `RouterBuildError`, so a successful return proves no structured error is
/// raised), and every probe path resolves to `404` because nothing owns it.
#[tokio::test]
async fn health_enabled_false_mounts_no_builtin_probes() {
    let mut config = AutumnConfig::default();
    config.health.enabled = false;

    let app = build_router(vec![], &config, test_state());

    for path in [
        config.health.path.as_str(),
        config.health.live_path.as_str(),
        config.health.ready_path.as_str(),
        config.health.startup_path.as_str(),
    ] {
        let response = app
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "probe path {path} must not be auto-mounted when health.enabled = false"
        );
    }
}

/// The framework-owned widget stylesheet (#1215) is served the same way
/// as the flash stylesheet: a same-origin, immutably-cached asset — not
/// inline styles — so a strict `style-src 'self'` CSP still works and the
/// asset is embeddable in the single binary (#1004) with no loose files.
#[cfg(feature = "maud")]
#[tokio::test]
async fn widgets_css_route_serves_the_shared_stylesheet() {
    let app = build_router(Vec::new(), &AutumnConfig::default(), test_state());

    let response = app
        .oneshot(
            Request::builder()
                .uri(crate::ui::WIDGETS_CSS_PATH)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let content_type = response
        .headers()
        .get(http::header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(content_type.contains("text/css"), "{content_type}");

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body = String::from_utf8(body.to_vec()).unwrap();
    assert!(body.contains(".autumn-field"), "{body}");
    assert!(body.contains(":root"), "{body}");
}

/// The widget stylesheet is conditional-GET aware (shared `static_css_response`
/// helper): a revalidating client sends back the `ETag` it was given and gets
/// a bodyless `304`, instead of re-downloading the full asset every time the
/// far-future `Cache-Control` gets bypassed (hard refresh, a CDN stripping
/// cache headers, etc.).
#[cfg(feature = "maud")]
#[tokio::test]
async fn widgets_css_route_supports_conditional_get() {
    let app = build_router(Vec::new(), &AutumnConfig::default(), test_state());

    let first = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(crate::ui::WIDGETS_CSS_PATH)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let etag = first
        .headers()
        .get(http::header::ETAG)
        .expect("widget stylesheet response should carry an ETag")
        .clone();

    let revalidated = app
        .oneshot(
            Request::builder()
                .uri(crate::ui::WIDGETS_CSS_PATH)
                .header(http::header::IF_NONE_MATCH, etag)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(revalidated.status(), StatusCode::NOT_MODIFIED);
    let revalidated_body = axum::body::to_bytes(revalidated.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(revalidated_body.is_empty());
}

/// The widget stylesheet's `ETag` must be weak (`W/"..."`), not strong:
/// the identity/gzip/br byte streams served under it are not
/// byte-identical, and a strong `ETag` asserts exactly that (RFC 7232
/// §2.1).
#[cfg(feature = "maud")]
#[tokio::test]
async fn widgets_css_route_etag_is_weak_not_strong() {
    let app = build_router(Vec::new(), &AutumnConfig::default(), test_state());

    let response = app
        .oneshot(
            Request::builder()
                .uri(crate::ui::WIDGETS_CSS_PATH)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    let etag = response
        .headers()
        .get(http::header::ETAG)
        .expect("widget stylesheet response should carry an ETag")
        .to_str()
        .unwrap()
        .to_owned();
    assert!(
        etag.starts_with("W/\""),
        "ETag must be weak since encoded variants aren't byte-identical: {etag}"
    );
}

/// A client that sends `Accept-Encoding: br` gets the pre-computed brotli
/// encoding straight back (`Content-Encoding: br`), not a plain body that
/// the outer `CompressionLayer` then has to compress on the fly.
#[cfg(feature = "maud")]
#[tokio::test]
async fn widgets_css_route_serves_precompressed_brotli_when_accepted() {
    let app = build_router(Vec::new(), &AutumnConfig::default(), test_state());

    let response = app
        .oneshot(
            Request::builder()
                .uri(crate::ui::WIDGETS_CSS_PATH)
                .header(http::header::ACCEPT_ENCODING, "br")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_ENCODING)
            .unwrap(),
        "br"
    );
    assert_eq!(
        response.headers().get(http::header::VARY).unwrap(),
        "Accept-Encoding"
    );

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let mut decoded = Vec::new();
    brotli::BrotliDecompress(&mut std::io::Cursor::new(body.as_ref()), &mut decoded)
        .expect("response body must be valid brotli");
    assert_eq!(String::from_utf8(decoded).unwrap(), crate::ui::WIDGETS_CSS);
}

/// Same as the brotli case, for a `gzip`-only client.
#[cfg(feature = "maud")]
#[tokio::test]
async fn widgets_css_route_serves_precompressed_gzip_when_accepted() {
    let app = build_router(Vec::new(), &AutumnConfig::default(), test_state());

    let response = app
        .oneshot(
            Request::builder()
                .uri(crate::ui::WIDGETS_CSS_PATH)
                .header(http::header::ACCEPT_ENCODING, "gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_ENCODING)
            .unwrap(),
        "gzip"
    );

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let mut gz = flate2::read::GzDecoder::new(body.as_ref());
    let mut output = String::new();
    std::io::Read::read_to_string(&mut gz, &mut output).expect("response body must be valid gzip");
    assert_eq!(output, crate::ui::WIDGETS_CSS);
}

/// `q=0` is an explicit opt-out (RFC 7231 §5.3.4): a client that lists
/// `br` but disqualifies it must fall back to the identity encoding
/// rather than being served brotli anyway.
#[cfg(feature = "maud")]
#[tokio::test]
async fn widgets_css_route_honors_q_zero_opt_out() {
    let app = build_router(Vec::new(), &AutumnConfig::default(), test_state());

    let response = app
        .oneshot(
            Request::builder()
                .uri(crate::ui::WIDGETS_CSS_PATH)
                .header(http::header::ACCEPT_ENCODING, "br;q=0, gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_ENCODING)
            .unwrap(),
        "gzip"
    );
}

/// No `Accept-Encoding` header at all means identity — no
/// `Content-Encoding` header, plain-text body (matches the existing
/// `widgets_css_route_serves_the_shared_stylesheet` assertions).
#[cfg(feature = "maud")]
#[tokio::test]
async fn widgets_css_route_serves_identity_with_no_accept_encoding() {
    let app = build_router(Vec::new(), &AutumnConfig::default(), test_state());

    let response = app
        .oneshot(
            Request::builder()
                .uri(crate::ui::WIDGETS_CSS_PATH)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        !response
            .headers()
            .contains_key(http::header::CONTENT_ENCODING)
    );
}

/// Pins the production access-log wiring (#999): the layer is applied in
/// `apply_startup_barrier`, outside the barrier itself, so even requests
/// rejected with 503 before the app router runs emit one access event
/// carrying the status the client receives.
#[test]
fn startup_barrier_503s_are_access_logged() {
    use tracing_subscriber::layer::SubscriberExt as _;

    #[derive(Clone, Default)]
    struct Capture {
        events: Arc<std::sync::Mutex<Vec<std::collections::BTreeMap<String, String>>>>,
    }
    struct Visitor<'a>(&'a mut std::collections::BTreeMap<String, String>);
    impl tracing::field::Visit for Visitor<'_> {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.insert(field.name().to_owned(), format!("{value:?}"));
        }
        fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
            self.0.insert(field.name().to_owned(), value.to_string());
        }
    }
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Capture {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if event.metadata().target() != crate::middleware::ACCESS_LOG_TARGET {
                return;
            }
            let mut fields = std::collections::BTreeMap::new();
            event.record(&mut Visitor(&mut fields));
            self.events.lock().unwrap().push(fields);
        }
    }

    let capture = Capture::default();
    let events = Arc::clone(&capture.events);
    let subscriber = tracing_subscriber::registry().with(capture);

    tracing::subscriber::with_default(subscriber, || {
        let state = AppState::for_test()
            .with_profile("test")
            .with_startup_complete(false);
        let app = build_router(Vec::new(), &AutumnConfig::default(), state);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        // A callsite's `Interest` is cached process-wide across all dispatchers. Concurrent
        // tests without a capturing subscriber can re-cache it as "not interested" between
        // the rebuild and the request, so retry a few times rather than flake.
        let mut response = None;
        for attempt in 1..=5 {
            tracing::callsite::rebuild_interest_cache();
            let resp = rt.block_on(async {
                app.clone()
                    .oneshot(
                        Request::builder()
                            .uri("/not-a-probe")
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap()
            });
            let captured = !events.lock().unwrap().is_empty();
            response = Some(resp);
            if captured {
                break;
            }
            assert!(
                attempt < 5,
                "access-log event was not captured after {attempt} attempts \
                     (tracing interest-cache race with a concurrent test)"
            );
        }
        assert_eq!(response.unwrap().status(), StatusCode::SERVICE_UNAVAILABLE);
    });

    let events = events.lock().unwrap().clone();
    assert_eq!(
        events.len(),
        1,
        "a barrier-rejected request should emit one access event: {events:?}"
    );
    assert_eq!(events[0].get("status").map(String::as_str), Some("503"));
    assert!(
        !events[0].contains_key("request_id"),
        "barrier short-circuits before RequestIdLayer, so no request id"
    );
}

/// Pins the Server-Timing fallback wiring (#1348): the fallback layer is
/// applied in `apply_startup_barrier`, outside the barrier itself, so a
/// request rejected with 503 before the app router (and its primary
/// `ServerTimingLayer`) runs still carries a `Server-Timing` header. Without
/// the fallback the header is silently dropped on these short-circuits.
#[tokio::test]
async fn startup_barrier_503s_carry_server_timing_header() {
    let state = AppState::for_test()
        .with_profile("test")
        .with_startup_complete(false);
    let mut config = AutumnConfig::default();
    config.observability.server_timing = Some(true);

    let app = build_router(Vec::new(), &config, state);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/not-a-probe")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let header = response
        .headers()
        .get("server-timing")
        .expect("startup 503 short-circuit should still carry Server-Timing via the fallback")
        .to_str()
        .expect("server-timing header should be valid ASCII");
    assert!(
        header.starts_with("total;dur="),
        "fallback should emit a `total` metric, got {header:?}"
    );
    assert_eq!(
        header.matches("total;dur=").count(),
        1,
        "short-circuit response must carry a single total metric: {header:?}"
    );
}

#[test]
fn try_build_router_rejects_invalid_session_backend_config() {
    let mut config = AutumnConfig::default();
    config.session.backend = crate::session::SessionBackend::Redis;

    let error = try_build_router(Vec::new(), &config, test_state())
        .expect_err("missing redis config should fail checked router build");

    assert!(matches!(
        error,
        RouterBuildError::InvalidSessionBackend(
            crate::session::SessionBackendConfigError::MissingRedisUrl
        )
    ));
}

#[test]
fn try_build_router_with_static_rejects_invalid_session_backend_config() {
    let mut config = AutumnConfig::default();
    config.session.backend = crate::session::SessionBackend::Redis;

    let error = try_build_router_with_static(Vec::new(), &config, test_state(), None)
        .expect_err("missing redis config should fail checked static router build");

    assert!(matches!(
        error,
        RouterBuildError::InvalidSessionBackend(
            crate::session::SessionBackendConfigError::MissingRedisUrl
        )
    ));
}

#[test]
fn try_build_router_returns_error_for_probe_actuator_path_overlap() {
    let mut config = AutumnConfig::default();
    config.actuator.prefix = "/".to_owned();

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        try_build_router(Vec::new(), &config, test_state())
    }));

    assert!(result.is_ok(), "try_build_router panicked on route overlap");
    assert!(
        result.unwrap().is_err(),
        "route overlap should be reported as a checked router build error"
    );
}

/// Regression for issue #1971 P2: when a user route already owns `/health`,
/// the built-in probe cedes that path (#1971) — but a root-prefix actuator
/// still normalizes its own `GET /health` onto it. The ceded probe path must
/// remain visible to the actuator overlap guard so this surfaces as a checked
/// `FrameworkRouteOverlap` rather than an axum construction panic (matching
/// the no-user-route case in
/// `try_build_router_returns_error_for_probe_actuator_path_overlap`).
#[test]
fn probe_actuator_overlap_detected_when_user_route_owns_probe_path() {
    async fn user_health() -> &'static str {
        "user-health-handler"
    }

    let mut config = AutumnConfig::default();
    config.actuator.prefix = "/".to_owned();
    // Precondition: the user route, the ceded probe, and the actuator all
    // land on exactly `/health`.
    assert_eq!(config.health.path, "/health");

    let route = Route {
        method: http::Method::GET,
        path: "/health",
        handler: axum::routing::get(user_health),
        name: "user_health",
        api_doc: crate::openapi::ApiDoc {
            method: "GET",
            path: "/health",
            operation_id: "user_health",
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

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        try_build_router(vec![route], &config, test_state())
    }));

    assert!(
        result.is_ok(),
        "try_build_router panicked instead of returning a checked overlap error"
    );
    let build = result.unwrap();
    assert!(
        matches!(
            &build,
            Err(RouterBuildError::FrameworkRouteOverlap {
                path,
                incoming: "actuator endpoint",
                ..
            }) if path == "/health"
        ),
        "root-prefix actuator over a user-owned probe path must yield a checked \
             FrameworkRouteOverlap for /health, got: {:?}",
        build.as_ref().map(|_| "Ok(router)"),
    );
}

#[tokio::test]
async fn apply_cors_middleware_skipped_when_no_origins() {
    let config = AutumnConfig::default();
    assert!(config.cors.allowed_origins.is_empty());

    let base: axum::Router<AppState> =
        axum::Router::new().route("/test", axum::routing::get(|| async { "ok" }));
    let router = apply_cors_middleware(base, &config).with_state(test_state());

    let response = router
        .oneshot(
            Request::builder()
                .uri("/test")
                .header("Origin", "https://example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response
            .headers()
            .get("access-control-allow-origin")
            .is_none(),
        "CORS header must be absent when no origins are configured"
    );
}

#[tokio::test]
async fn apply_cors_middleware_present_when_origins_configured() {
    let mut config = AutumnConfig::default();
    config.cors.allowed_origins = vec!["https://example.com".to_owned()];

    let base: axum::Router<AppState> =
        axum::Router::new().route("/test", axum::routing::get(|| async { "ok" }));
    let router = apply_cors_middleware(base, &config).with_state(test_state());

    let response = router
        .oneshot(
            Request::builder()
                .uri("/test")
                .header("Origin", "https://example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response
            .headers()
            .get("access-control-allow-origin")
            .is_some(),
        "CORS header must be present when origins are configured"
    );
}

#[tokio::test]
async fn apply_cors_middleware_handles_preflight_request() {
    let mut config = AutumnConfig::default();
    config.cors.allowed_origins = vec!["https://example.com".to_owned()];

    let base: axum::Router<AppState> =
        axum::Router::new().route("/api/widgets", axum::routing::post(|| async { "ok" }));
    let router = apply_cors_middleware(base, &config).with_state(test_state());

    let response = router
        .oneshot(
            Request::builder()
                .method("OPTIONS")
                .uri("/api/widgets")
                .header("Origin", "https://example.com")
                .header("Access-Control-Request-Method", "POST")
                .header("Access-Control-Request-Headers", "Content-Type")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    let headers = response.headers();
    assert_eq!(
        headers
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("https://example.com"),
        "preflight must echo the allowed origin"
    );
    assert!(
        headers.get("access-control-allow-methods").is_some(),
        "preflight must advertise allowed methods"
    );
    assert!(
        headers.get("access-control-allow-headers").is_some(),
        "preflight must advertise allowed headers"
    );
    assert!(
        headers.get("access-control-max-age").is_some(),
        "preflight must advertise max-age so browsers can cache it"
    );
}

#[tokio::test]
async fn apply_csrf_middleware_skipped_when_disabled() {
    let config = AutumnConfig::default();
    assert!(!config.security.csrf.enabled);

    let base: axum::Router<AppState> =
        axum::Router::new().route("/form", axum::routing::post(|| async { "posted" }));
    let router = apply_csrf_middleware(base, &config, None).with_state(test_state());

    let response = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/form")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn apply_rate_limit_middleware_skipped_when_disabled() {
    let config = AutumnConfig::default();
    assert!(!config.security.rate_limit.enabled);

    let base: axum::Router<AppState> =
        axum::Router::new().route("/ping", axum::routing::get(|| async { "pong" }));
    let state = test_state();
    let router = apply_rate_limit_middleware(base, &config, &state).with_state(state.clone());

    for _ in 0..5 {
        let response = router
            .clone()
            .oneshot(Request::builder().uri("/ping").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }
}

#[tokio::test]
async fn apply_rate_limit_middleware_returns_429_when_exhausted() {
    let mut config = AutumnConfig::default();
    config.security.rate_limit.enabled = true;
    config.security.rate_limit.requests_per_second = 0.1;
    config.security.rate_limit.burst = 1;
    config.security.rate_limit.trust_forwarded_headers = true;

    let base: axum::Router<AppState> =
        axum::Router::new().route("/ping", axum::routing::get(|| async { "pong" }));
    let state = test_state();
    let router = apply_rate_limit_middleware(base, &config, &state).with_state(state.clone());

    let ok = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/ping")
                .header("X-Forwarded-For", "203.0.113.9")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);

    let blocked = router
        .oneshot(
            Request::builder()
                .uri("/ping")
                .header("X-Forwarded-For", "203.0.113.9")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(blocked.headers().get("retry-after").is_some());
}

#[cfg(feature = "mcp")]
#[tokio::test]
async fn mcp_envelope_is_gated_during_maintenance() {
    use crate::maintenance::{MaintenanceConfig, MaintenanceState};

    // Trust the request's host so the envelope's host guard admits the control request.
    let mut config = AutumnConfig::default();
    config.security.trusted_hosts.hosts = vec!["app.example".to_owned()];

    let wiring = crate::mcp::McpWiring {
        cors: crate::config::CorsConfig::default(),
        trusted_hosts: TrustedHostPolicy::from_config(&config),
        tenant_header: None,
        csrf_header: "x-csrf-token".to_owned(),
        envelope_rate_limited: false,
        envelope_load_shed: false,
        state: test_state(),
        session_cookie: "autumn.sid".to_owned(),
        tasks: crate::mcp::McpTaskConfig::default(),
        instructions: None,
        catalog: crate::mcp::McpCatalog::Full,
        signing_keys: std::sync::Arc::new(crate::security::config::ResolvedSigningKeys::new(
            b"test".to_vec(),
            Vec::new(),
        )),
    };
    let mcp_router =
        crate::mcp::build_mcp_router("/mcp", Vec::new(), axum::Router::new(), wiring, None);

    let initialize = || {
        Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("host", "app.example")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize"}).to_string(),
            ))
            .unwrap()
    };

    // Maintenance on: the late-mounted envelope returns 503 instead of the catalog.
    let state = test_state();
    let maintenance = MaintenanceState::new();
    maintenance.enable(MaintenanceConfig::default());
    state.insert_extension(maintenance);
    let gated = mcp_router
        .clone()
        .layer(build_maintenance_layer(&config, &state))
        .with_state(state);
    let resp = gated.oneshot(initialize()).await.unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);

    // Control: maintenance off, the same envelope serves `initialize`.
    let state = test_state();
    let open = mcp_router
        .layer(build_maintenance_layer(&config, &state))
        .with_state(state);
    let resp = open.oneshot(initialize()).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[cfg(feature = "mail")]
fn dev_mail_preview_config(dir: &std::path::Path) -> AutumnConfig {
    let mut config = AutumnConfig {
        profile: Some("dev".to_owned()),
        mail: crate::mail::MailConfig {
            transport: crate::mail::Transport::File,
            file_dir: dir.to_path_buf(),
            ..Default::default()
        },
        ..Default::default()
    };
    config.security.trusted_hosts.hosts = vec!["example.com".to_owned()];
    config
}

#[cfg(any(feature = "mail", feature = "maud"))]
async fn response_text(response: axum::response::Response) -> String {
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body should collect");
    String::from_utf8(body.to_vec()).expect("body should be utf8")
}

#[cfg(feature = "mail")]
#[tokio::test]
async fn build_router_mounts_dev_mail_preview_empty_state_for_file_transport() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dev_mail_preview_config(dir.path());
    let router = build_router(Vec::new(), &config, test_state());

    let response = router
        .oneshot(
            Request::builder()
                .uri("/_autumn/mail")
                .header("host", "example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = response_text(response).await;
    assert!(
        body.contains("No captured emails"),
        "missing empty state: {body}"
    );
    assert!(
        body.contains("mail.transport = &quot;file&quot;"),
        "empty state should explain capture setup: {body}"
    );
}

#[cfg(feature = "mail")]
#[tokio::test]
async fn build_router_lists_captured_mail_newest_first() {
    let dir = tempfile::tempdir().expect("tempdir");
    let older = dir.path().join("older.eml");
    let newer = dir.path().join("newer.eml");
    std::fs::write(
            &older,
            "To: first@example.com\nSubject: First\nDate: Tue, 05 May 2026 10:00:00 +0000\nMessage-Id: <first@example.com>\n\nfirst body\n",
        )
        .expect("write older eml");
    std::fs::write(
            &newer,
            "To: second@example.com\nSubject: Second\nDate: Tue, 05 May 2026 10:01:00 +0000\nMessage-Id: <second@example.com>\n\nsecond body\n",
        )
        .expect("write newer eml");
    std::fs::File::options()
        .write(true)
        .open(&older)
        .and_then(|f| f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(100)))
        .expect("set older mtime");
    std::fs::File::options()
        .write(true)
        .open(&newer)
        .and_then(|f| f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(200)))
        .expect("set newer mtime");

    let config = dev_mail_preview_config(dir.path());
    let router = build_router(Vec::new(), &config, test_state());
    let response = router
        .oneshot(
            Request::builder()
                .uri("/_autumn/mail")
                .header("host", "example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = response_text(response).await;
    let second = body.find("Second").expect("newer subject should render");
    let first = body.find("First").expect("older subject should render");
    assert!(second < first, "newest message should render first: {body}");
    assert!(
        body.contains("second@example.com"),
        "missing To column: {body}"
    );
    assert!(
        body.contains("Timestamp"),
        "missing timestamp column: {body}"
    );
}

#[cfg(feature = "mail")]
#[tokio::test]
async fn build_router_mail_preview_detail_renders_html_in_sandboxed_iframe() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
            dir.path().join("detail.eml"),
            "From: Autumn <noreply@example.com>\nTo: ada@example.com\nReply-To: support@example.com\nSubject: Reset\nDate: Tue, 05 May 2026 10:00:00 +0000\nMessage-Id: <reset@example.com>\nMIME-Version: 1.0\nContent-Type: multipart/alternative; boundary=\"autumn-mail\"\n\n--autumn-mail\nContent-Type: text/plain; charset=utf-8\n\nPlain reset\n--autumn-mail\nContent-Type: text/html; charset=utf-8\n\n<h1>Hello iframe</h1>\n--autumn-mail--\n",
        )
        .expect("write detail eml");

    let config = dev_mail_preview_config(dir.path());
    let router = build_router(Vec::new(), &config, test_state());
    let response = router
        .oneshot(
            Request::builder()
                .uri("/_autumn/mail/messages/detail.eml")
                .header("host", "example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = response_text(response).await;
    assert!(body.contains("<iframe"), "missing iframe: {body}");
    assert!(body.contains("sandbox"), "iframe must be sandboxed: {body}");
    assert!(body.contains("Hello iframe"), "missing html body: {body}");
    assert!(body.contains("Plain text"), "missing text toggle: {body}");
    assert!(body.contains("Headers"), "missing headers toggle: {body}");
    assert!(
        body.contains("Raw .eml"),
        "missing raw source toggle: {body}"
    );
    assert!(
        body.contains("Message-Id"),
        "missing message id header: {body}"
    );
}

#[cfg(feature = "mail")]
#[tokio::test]
async fn build_router_does_not_mount_mail_preview_outside_dev() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = dev_mail_preview_config(dir.path());
    config.profile = Some("prod".to_owned());
    let router = build_router(Vec::new(), &config, test_state());

    let response = router
        .oneshot(
            Request::builder()
                .uri("/_autumn/mail")
                .header("host", "example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

// ── Widget story gallery mount gating (issue #1526) ─────────────────────
//
// Unlike the dev-only mail preview, `/_stories` mounts in any profile when
// `[stories] enabled = true` (default false).

#[cfg(feature = "maud")]
fn story_gallery_config() -> AutumnConfig {
    let mut config = AutumnConfig::default();
    config.stories.enabled = true;
    config.security.trusted_hosts.hosts = vec!["example.com".to_owned()];
    config
}

#[cfg(feature = "maud")]
fn stories_state_with_builtin() -> AppState {
    let state = test_state();
    state.insert_extension(crate::stories::builtin());
    state
}

#[cfg(feature = "maud")]
async fn get_with_host(router: axum::Router, uri: &str) -> axum::response::Response {
    router
        .oneshot(
            Request::builder()
                .uri(uri)
                .header("host", "example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}

/// T1 (AC4/AC5): with `[stories] enabled = true` and the builtin registry
/// installed, the grouped index is served at `/_stories` and pulls in the
/// framework widget stylesheet.
#[cfg(feature = "maud")]
#[tokio::test]
async fn build_router_mounts_story_gallery_when_enabled() {
    let router = build_router(
        Vec::new(),
        &story_gallery_config(),
        stories_state_with_builtin(),
    );

    let response = get_with_host(router, crate::stories::STORIES_PATH).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response_text(response).await;
    assert!(
        body.contains("Data table"),
        "index should list builtin story names: {body}"
    );
    assert!(
        body.contains("autumn-widgets.css"),
        "index should link the framework widget stylesheet: {body}"
    );
}

/// T2 (AC4): the detail route serves the live render plus Source and
/// Rendered HTML tabs.
#[cfg(feature = "maud")]
#[tokio::test]
async fn story_detail_route_serves_render_source_and_html() {
    let router = build_router(
        Vec::new(),
        &story_gallery_config(),
        stories_state_with_builtin(),
    );

    let response = get_with_host(router, "/_stories/data-table").await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response_text(response).await;
    assert!(
        body.contains("<table"),
        "detail page must contain the live data_table render: {body}"
    );
    assert!(
        body.contains("data_table("),
        "detail page must show the source snippet that produced the render: {body}"
    );
    assert!(
        body.contains("Rendered HTML"),
        "detail page must offer the rendered-HTML tab: {body}"
    );
    assert!(
        body.contains("Source"),
        "detail page must offer the source tab: {body}"
    );
}

/// #2353: an `hx-*` story page loads htmx, and loads it before the
/// widget runtime. The core "Button" story uses `hx-get`, so this test
/// needs no widget family (#3408).
#[cfg(all(feature = "maud", feature = "htmx"))]
#[tokio::test]
async fn story_detail_route_loads_htmx_for_hx_stories() {
    let router = build_router(
        Vec::new(),
        &story_gallery_config(),
        stories_state_with_builtin(),
    );

    let response = get_with_host(router, "/_stories/button").await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response_text(response).await;
    assert!(body.contains("hx-get"), "story must use htmx: {body}");
    let htmx_at = body
        .find(crate::htmx::HTMX_JS_PATH)
        .unwrap_or_else(|| panic!("page must load htmx.min.js: {body}"));
    let widgets_at = body
        .find(crate::htmx::AUTUMN_WIDGETS_JS_PATH)
        .unwrap_or_else(|| panic!("page must load autumn-widgets.js: {body}"));
    assert!(htmx_at < widgets_at, "htmx must load first: {body}");
}

/// Each path in `stories::demo_routes()` is mounted. The route listing
/// and the path reservation read that list, so a path in it that the
/// gallery does not mount would be listed but answer 404 (#3408).
#[cfg(feature = "maud")]
#[tokio::test]
async fn every_listed_story_demo_route_is_mounted() {
    let demos = crate::stories::demo_routes();
    assert!(!demos.is_empty(), "the demo route list is empty");
    for (path, handler) in demos {
        let router = build_router(
            Vec::new(),
            &story_gallery_config(),
            stories_state_with_builtin(),
        );
        let response = get_with_host(router, path).await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "listed demo route {path} ({handler}) is not mounted"
        );
    }
}

/// T3 (AC4): a mounted gallery 404s unknown slugs while the index stays up.
#[cfg(feature = "maud")]
#[tokio::test]
async fn story_detail_unknown_slug_is_404() {
    let router = build_router(
        Vec::new(),
        &story_gallery_config(),
        stories_state_with_builtin(),
    );

    let missing = get_with_host(router.clone(), "/_stories/nope").await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    let index = get_with_host(router, "/_stories").await;
    assert_eq!(
        index.status(),
        StatusCode::OK,
        "index route must exist even when a slug misses"
    );
}

/// T4 (AC5/AC6): off by default — no `[stories] enabled = true`, no
/// routes, even when a registry extension is installed.
#[cfg(feature = "maud")]
#[tokio::test]
async fn build_router_omits_story_gallery_by_default() {
    let mut config = AutumnConfig::default();
    assert!(
        !config.stories.enabled,
        "stories gallery must be off by default"
    );
    config.security.trusted_hosts.hosts = vec!["example.com".to_owned()];

    let router = build_router(Vec::new(), &config, stories_state_with_builtin());
    let response = get_with_host(router, "/_stories").await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

// ── Locale-prefixed routing (issue #1251) ───────────────────────────────

#[cfg(feature = "i18n")]
mod locale_prefix_routing {
    use super::*;
    use crate::i18n::{Bundle, I18nConfig, Locale};

    async fn locale_probe(locale: Locale) -> String {
        locale.tag().to_owned()
    }

    async fn plain_ok() -> &'static str {
        "ok"
    }

    fn simple_route(path: &'static str, name: &'static str, probe: bool) -> Route {
        Route {
            method: http::Method::GET,
            path,
            handler: if probe {
                axum::routing::get(locale_probe)
            } else {
                axum::routing::get(plain_ok)
            },
            name,
            api_doc: crate::openapi::ApiDoc {
                method: "GET",
                path,
                operation_id: name,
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
        }
    }

    fn config(supported: &[&str], exclude: &[&str]) -> AutumnConfig {
        let mut config = AutumnConfig::default();
        config.i18n.locale_prefix_enabled = true;
        config.i18n.default_locale = supported.first().copied().unwrap_or("en").to_owned();
        config.i18n.supported_locales = supported.iter().map(|s| (*s).to_owned()).collect();
        config.i18n.locale_prefix_exclude = exclude.iter().map(|s| (*s).to_owned()).collect();
        config
    }

    fn bundle(supported: &[&str]) -> Arc<Bundle> {
        let cfg = I18nConfig {
            default_locale: supported.first().copied().unwrap_or("en").to_owned(),
            supported_locales: supported.iter().map(|s| (*s).to_owned()).collect(),
            fallback_chain: vec![],
            dir: "i18n".to_owned(),
            locale_prefix_enabled: false,
            locale_prefix_exclude: vec![],
            locale_prefix_exclude_exact: vec![],
        };
        Arc::new(Bundle::from_messages(
            std::collections::HashMap::new(),
            &cfg,
        ))
    }

    async fn request(
        router: &axum::Router,
        uri: &str,
        headers: &[(&str, &str)],
    ) -> axum::response::Response {
        request_method(router, http::Method::GET, uri, headers).await
    }

    async fn request_method(
        router: &axum::Router,
        method: http::Method,
        uri: &str,
        headers: &[(&str, &str)],
    ) -> axum::response::Response {
        let mut req = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        router
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    async fn body_string(resp: axum::response::Response) -> String {
        let bytes = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    async fn uri_probe(uri: axum::http::Uri) -> String {
        uri.path().to_owned()
    }

    async fn slug_probe(
        locale: Locale,
        axum::extract::Path(slug): axum::extract::Path<String>,
    ) -> String {
        format!("{}:{slug}", locale.tag())
    }

    fn uri_probe_route(path: &'static str, name: &'static str) -> Route {
        Route {
            method: http::Method::GET,
            path,
            handler: axum::routing::get(uri_probe),
            name,
            api_doc: crate::openapi::ApiDoc {
                method: "GET",
                path,
                operation_id: name,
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
        }
    }

    fn slug_route(path: &'static str, name: &'static str) -> Route {
        Route {
            method: http::Method::GET,
            path,
            handler: axum::routing::get(slug_probe),
            name,
            api_doc: crate::openapi::ApiDoc {
                method: "GET",
                path,
                operation_id: name,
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
        }
    }

    fn make_post_route(path: &'static str, name: &'static str) -> Route {
        Route {
            method: http::Method::POST,
            path,
            handler: axum::routing::post(plain_ok),
            name,
            api_doc: crate::openapi::ApiDoc {
                method: "POST",
                path,
                operation_id: name,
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
        }
    }

    /// Codex review (P1): an app that enables `locale_prefix_enabled`
    /// without also calling `.i18n()`/`.i18n_auto()` (no `Bundle`
    /// installed) must still redirect to — and correctly serve — its
    /// *configured* locale, not a hard-coded `"en"` that may not even be
    /// in `supported_locales`.
    #[tokio::test]
    async fn locale_prefix_redirect_works_without_an_i18n_bundle() {
        let config = config(&["fr"], &[]);
        let route = simple_route("/posts", "posts", true);
        // Deliberately no `Bundle` extension, unlike every other test in this module.
        let app = build_router(vec![route], &config, test_state());

        let redirected = request(&app, "/posts", &[]).await;
        assert_eq!(redirected.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(
            redirected
                .headers()
                .get(axum::http::header::LOCATION)
                .and_then(|v| v.to_str().ok()),
            Some("/fr/posts"),
            "must redirect to the configured locale, not a hard-coded \"en\""
        );

        let target = request(&app, "/fr/posts", &[]).await;
        assert_eq!(
            target.status(),
            StatusCode::OK,
            "the redirect target must actually resolve"
        );
        assert_eq!(body_string(target).await, "fr");
    }

    /// AC: default off — no behavior change for existing apps. The bare
    /// route serves directly; no locale nest exists.
    #[tokio::test]
    async fn locale_prefix_routing_off_by_default() {
        let mut config = AutumnConfig::default();
        assert!(!config.i18n.locale_prefix_enabled);
        config.i18n.supported_locales = vec!["en".to_owned(), "es".to_owned()];

        let route = simple_route("/posts", "posts", false);
        let app = build_router(vec![route], &config, test_state())
            .layer(axum::Extension(bundle(&["en", "es"])));

        let bare = request(&app, "/posts", &[]).await;
        assert_eq!(bare.status(), StatusCode::OK);

        let prefixed = request(&app, "/en/posts", &[]).await;
        assert_eq!(
            prefixed.status(),
            StatusCode::NOT_FOUND,
            "no locale nest should exist when the flag is off"
        );
    }

    /// The root path (`/`) is axum's nest-plus-root special case: `nest(
    /// "/en", router_with_route_at("/"))` makes bare `/en` (no trailing
    /// slash) match, while `/en/` 404s — the opposite of every other
    /// path, where the locale segment is a plain concatenation. Both the
    /// redirect target and direct nested access must account for this.
    #[tokio::test]
    async fn root_path_redirects_to_bare_locale_prefix_without_trailing_slash() {
        let config = config(&["en", "es"], &[]);
        let route = simple_route("/", "root", true);
        let app = build_router(vec![route], &config, test_state())
            .layer(axum::Extension(bundle(&["en", "es"])));

        let bare = request(&app, "/", &[]).await;
        assert_eq!(bare.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(
            bare.headers()
                .get(axum::http::header::LOCATION)
                .and_then(|v| v.to_str().ok()),
            Some("/en"),
            "root redirect target must have no trailing slash"
        );

        let nested = request(&app, "/en", &[]).await;
        assert_eq!(nested.status(), StatusCode::OK);
        assert_eq!(body_string(nested).await, "en");

        let nested_with_slash = request(&app, "/en/", &[]).await;
        assert_eq!(
            nested_with_slash.status(),
            StatusCode::NOT_FOUND,
            "axum's nest-plus-root case does not also match the trailing-slash form"
        );
    }

    /// The root path with a query string preserves the query and still
    /// omits the trailing slash before it.
    #[tokio::test]
    async fn root_path_redirect_preserves_query_without_trailing_slash() {
        let config = config(&["en", "es"], &[]);
        let route = simple_route("/", "root", true);
        let app = build_router(vec![route], &config, test_state())
            .layer(axum::Extension(bundle(&["en", "es"])));

        let response = request(&app, "/?ref=newsletter", &[]).await;
        assert_eq!(response.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(
            response
                .headers()
                .get(axum::http::header::LOCATION)
                .and_then(|v| v.to_str().ok()),
            Some("/en?ref=newsletter")
        );
    }

    /// AC: every route is reachable under `/{locale}` for each supported
    /// locale, with zero hand-duplicated route definitions — one `Route`
    /// serves both `/en/posts` and `/es/posts`.
    #[tokio::test]
    async fn route_reachable_under_every_supported_locale() {
        let config = config(&["en", "es"], &[]);
        let route = simple_route("/posts", "posts", true);
        let app = build_router(vec![route], &config, test_state())
            .layer(axum::Extension(bundle(&["en", "es"])));

        let en = request(&app, "/en/posts", &[]).await;
        assert_eq!(en.status(), StatusCode::OK);
        assert_eq!(body_string(en).await, "en");

        let es = request(&app, "/es/posts", &[]).await;
        assert_eq!(es.status(), StatusCode::OK);
        assert_eq!(body_string(es).await, "es");
    }

    /// Codex review (P1): a duplicate entry in `supported_locales` must
    /// not panic at router-construction time (axum rejects nesting the
    /// same path twice as an overlapping route) — it should simply be
    /// deduped, and the locale should still route normally.
    #[tokio::test]
    async fn duplicate_supported_locale_does_not_panic_and_still_routes() {
        let config = config(&["en", "es", "en"], &[]);
        let route = simple_route("/posts", "posts", true);
        let app = build_router(vec![route], &config, test_state())
            .layer(axum::Extension(bundle(&["en", "es"])));

        let en = request(&app, "/en/posts", &[]).await;
        assert_eq!(en.status(), StatusCode::OK);
        assert_eq!(body_string(en).await, "en");

        let es = request(&app, "/es/posts", &[]).await;
        assert_eq!(es.status(), StatusCode::OK);
        assert_eq!(body_string(es).await, "es");
    }

    /// Codex review (P2): an empty-string entry in `supported_locales`
    /// must not panic at router-construction time — `.nest("/", ...)`
    /// (an empty locale segment) is a root nest, which axum rejects.
    /// Skip the malformed entry instead; the other, valid locale must
    /// still route normally.
    #[tokio::test]
    async fn malformed_locale_segment_does_not_panic_and_valid_locale_still_routes() {
        let config = config(&["en", "", "es"], &[]);
        let route = simple_route("/posts", "posts", true);
        let app = build_router(vec![route], &config, test_state())
            .layer(axum::Extension(bundle(&["en", "es"])));

        let en = request(&app, "/en/posts", &[]).await;
        assert_eq!(en.status(), StatusCode::OK);
        assert_eq!(body_string(en).await, "en");

        let es = request(&app, "/es/posts", &[]).await;
        assert_eq!(es.status(), StatusCode::OK);
        assert_eq!(body_string(es).await, "es");
    }

    /// Codex review (P1): an app that defines both `/foo` and the exact
    /// path its own locale-prefix nesting would generate for it
    /// (`/en/foo`, when `en` is supported) must not panic at
    /// router-construction time — the bare-path redirect (mounted at
    /// every locale-prefix-eligible path via `any()`, which claims every
    /// HTTP method) already owns `/en/foo`, so nesting `/foo`'s content
    /// under `/en` collides. Surfaced as a structured build error.
    #[tokio::test]
    async fn generated_locale_path_collision_is_a_build_error_not_a_panic() {
        let config = config(&["en", "es"], &[]);
        let foo = simple_route("/foo", "foo", false);
        let en_foo = simple_route("/en/foo", "en_foo", false);
        let err = try_build_router(vec![foo, en_foo], &config, test_state())
            .expect_err("a generated-path collision must be a build error, not a panic");
        match err {
            RouterBuildError::LocalePrefixPathCollision {
                ref locale,
                ref path,
                ref generated,
            } => {
                assert_eq!(locale, "en");
                assert_eq!(path, "/foo");
                assert_eq!(generated, "/en/foo");
            }
            other => panic!("expected LocalePrefixPathCollision, got {other:?}"),
        }
    }

    /// Codex review (P1): a generated locale path can collide with an
    /// existing route that has the SAME matchit shape but a DIFFERENT
    /// capture name (`/en/users/{id}` generated from `/users/{id}`, vs.
    /// an existing `/en/users/{slug}`) — axum's `Router::route` rejects
    /// this as a conflict regardless of the capture name, exactly like
    /// the exact-duplicate-path case, so it must be caught the same way.
    #[tokio::test]
    async fn generated_locale_path_collision_via_capture_name_mismatch_is_a_build_error() {
        let config = config(&["en"], &[]);
        let users_id = slug_route("/users/{id}", "users_id");
        let en_users_slug = slug_route("/en/users/{slug}", "en_users_slug");
        let err = try_build_router(vec![users_id, en_users_slug], &config, test_state())
            .expect_err("a capture-name-mismatched shape collision must be a build error");
        assert!(
            matches!(err, RouterBuildError::LocalePrefixPathCollision { .. }),
            "expected LocalePrefixPathCollision, got {err:?}"
        );
    }

    /// Codex review (P2): a legal cross-method exact-path match must
    /// NOT be flagged as a collision — axum merges the SAME path
    /// template across DIFFERENT methods. `GET /foo` generates
    /// `GET /en/foo`, which must coexist with a separately registered
    /// `POST /en/foo`.
    #[tokio::test]
    async fn exact_generated_path_with_different_method_is_not_a_collision() {
        let config = config(&["en"], &[]);
        let get_foo = simple_route("/foo", "foo_get", false);
        let post_en_foo = duplicate_test_route(http::Method::POST, "/en/foo", "post_en_foo");

        // Must build without panicking or erroring.
        let app = build_router(vec![get_foo, post_en_foo], &config, test_state());

        let get_resp = request(&app, "/en/foo", &[]).await;
        assert_eq!(
            get_resp.status(),
            StatusCode::OK,
            "GET /en/foo must resolve to the nested /foo content"
        );
    }

    /// Codex review (P1): a route mounted via `AppBuilder::scoped()`
    /// lives outside `route_list` entirely, but still mounts onto the
    /// same router (`mount_scoped_groups`, after this module returns) —
    /// a scoped route whose resolved path collides with a generated
    /// locale path must be caught here too, not just top-level routes.
    #[tokio::test]
    async fn generated_locale_path_colliding_with_a_scoped_route_is_a_build_error() {
        let config = config(&["en"], &[]);
        let foo = simple_route("/foo", "foo", false);
        let scoped_route = duplicate_test_route(http::Method::GET, "/foo", "scoped_foo");
        let group = crate::app::ScopedGroup {
            prefix: "/en".to_owned(),
            routes: vec![scoped_route],
            source: crate::route_listing::RouteSource::User,
            layer_guarded: false,
            apply_layer: Box::new(|r| r),
        };
        let mut ctx = duplicate_test_ctx();
        ctx.scoped_groups.push(group);

        let err = super::try_build_router_inner(vec![foo], &config, test_state(), ctx).expect_err(
            "a scoped route colliding with a generated locale path must be a build error",
        );
        assert!(
            matches!(err, RouterBuildError::LocalePrefixPathCollision { .. }),
            "expected LocalePrefixPathCollision, got {err:?}"
        );
    }

    /// Codex review (P1): a generated locale path can collide with a
    /// framework-owned path — the health probes, mounted later via
    /// `mount_probe_endpoints`, are invisible to `collect_user_get_paths`
    /// (which only sees the raw, pre-locale-prefix `route_list`) and so
    /// weren't previously checked here either.
    #[tokio::test]
    async fn generated_locale_path_colliding_with_a_health_probe_is_a_build_error() {
        let mut config = config(&["en"], &[]);
        config.health.path = "/en/foo".to_owned();
        let foo = simple_route("/foo", "foo", false);

        let err = try_build_router(vec![foo], &config, test_state()).expect_err(
            "a health probe colliding with a generated locale path must be a build error",
        );
        assert!(
            matches!(err, RouterBuildError::LocalePrefixPathCollision { .. }),
            "expected LocalePrefixPathCollision, got {err:?}"
        );
    }

    /// Codex review (P2): a locale segment beginning with `:` (axum 0.7
    /// capture syntax) must not panic at router-construction time — axum
    /// 0.8's `Router::route` rejects it during assembly (the same
    /// restriction `InvalidMcpPath` guards for MCP mount paths).
    #[tokio::test]
    async fn colon_prefixed_locale_segment_does_not_panic() {
        let config = config(&["en", ":en"], &[]);
        let route = simple_route("/posts", "posts", true);
        let app = build_router(vec![route], &config, test_state())
            .layer(axum::Extension(bundle(&["en"])));

        let en = request(&app, "/en/posts", &[]).await;
        assert_eq!(en.status(), StatusCode::OK);
        assert_eq!(body_string(en).await, "en");
    }

    /// Codex review (P2): a locale segment containing a query/fragment
    /// delimiter or whitespace (e.g. `"en?x"`, `"en#x"`, `"en y"`) must
    /// be skipped rather than nested — axum accepts it as a literal
    /// nest string, but a client parses `/en?x/foo` as path `/en` plus
    /// query `x/foo`, silently truncating the redirect target. Router
    /// construction must not panic, and the other, valid locale must
    /// still route normally.
    #[tokio::test]
    async fn locale_segment_with_uri_delimiter_does_not_panic_and_valid_locale_still_routes() {
        let config = config(&["en", "en?x", "en#x", "en y"], &[]);
        let route = simple_route("/posts", "posts", true);
        let app = build_router(vec![route], &config, test_state())
            .layer(axum::Extension(bundle(&["en"])));

        let en = request(&app, "/en/posts", &[]).await;
        assert_eq!(en.status(), StatusCode::OK);
        assert_eq!(body_string(en).await, "en");
    }

    /// Codex review (P1): the bare-path redirect must claim only the
    /// methods actually registered at that path, not every method via
    /// `any()`. A user route at `POST /health` (a different method than
    /// the framework's own auto-mounted `GET /health` probe) must not
    /// have its redirect swallow GET too — that would collide with the
    /// probe's later auto-mount, which has no visibility into methods
    /// the redirect already claimed.
    #[tokio::test]
    async fn bare_path_redirect_claims_only_registered_methods_not_every_method() {
        async fn user_health_post() -> &'static str {
            "posted"
        }

        let config = config(&["en"], &[]);
        let route = Route {
            method: http::Method::POST,
            path: "/health",
            handler: axum::routing::post(user_health_post),
            name: "user_health_post",
            api_doc: crate::openapi::ApiDoc {
                method: "POST",
                path: "/health",
                operation_id: "user_health_post",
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

        // The redirect's `any()` must leave GET /health to the auto-mounted probe, or
        // `axum::Router::route` panics on the overlap.
        let app = build_router(vec![route], &config, test_state());

        let health = request(&app, "/health", &[]).await;
        assert_eq!(
            health.status(),
            StatusCode::OK,
            "the framework's own health probe must still respond at GET /health"
        );

        let redirected = request_method(&app, http::Method::POST, "/health", &[]).await;
        assert_eq!(redirected.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(
            redirected
                .headers()
                .get(axum::http::header::LOCATION)
                .and_then(|v| v.to_str().ok()),
            Some("/en/health")
        );
    }

    /// Codex review (P2): `LocaleRoutingConfig` (and the default-locale
    /// negotiation fallback) must be built from the validated,
    /// deduplicated locale set — the same one actually nested — not the
    /// raw `supported_locales`. Otherwise a skipped invalid entry could
    /// still be selected as the negotiated locale (or as the fallback
    /// default) and 404, since no `/{locale}` nest exists for it.
    #[tokio::test]
    async fn skipped_invalid_locale_is_never_selected_by_negotiation() {
        let mut config = config(&["", "en"], &[]);
        config.i18n.default_locale = String::new();
        let route = simple_route("/posts", "posts", true);
        let app = build_router(vec![route], &config, test_state());

        // The empty default is skipped, so the redirect must use "en", not "//posts".
        let response = request(&app, "/posts", &[]).await;
        assert_eq!(response.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(
            response
                .headers()
                .get(axum::http::header::LOCATION)
                .and_then(|v| v.to_str().ok()),
            Some("/en/posts"),
            "must redirect to the validly-nested locale, not the skipped empty default"
        );
    }

    /// AC: an unknown `{locale}` prefix 404s — no panic.
    #[tokio::test]
    async fn unknown_locale_prefix_is_404_not_panic() {
        let config = config(&["en", "es"], &[]);
        let route = simple_route("/posts", "posts", true);
        let app = build_router(vec![route], &config, test_state())
            .layer(axum::Extension(bundle(&["en", "es"])));

        let response = request(&app, "/zz/posts", &[]).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    /// AC: a bare (non-prefixed) path 308-redirects to the negotiated
    /// locale's prefixed path, preserving the query string.
    #[tokio::test]
    async fn bare_path_redirects_preserving_query() {
        let config = config(&["en", "es"], &[]);
        let route = simple_route("/posts", "posts", true);
        let app = build_router(vec![route], &config, test_state())
            .layer(axum::Extension(bundle(&["en", "es"])));

        let response = request(&app, "/posts?sort=asc", &[]).await;
        assert_eq!(response.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(
            response
                .headers()
                .get(axum::http::header::LOCATION)
                .and_then(|v| v.to_str().ok()),
            Some("/en/posts?sort=asc")
        );

        let response = request(
            &app,
            "/posts?sort=asc",
            &[(axum::http::header::ACCEPT_LANGUAGE.as_str(), "es")],
        )
        .await;
        assert_eq!(response.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(
            response
                .headers()
                .get(axum::http::header::LOCATION)
                .and_then(|v| v.to_str().ok()),
            Some("/es/posts?sort=asc")
        );
    }

    /// AC: the URL prefix takes precedence over cookie/session/
    /// `Accept-Language`, with zero handler changes (the handler above
    /// takes a plain `Locale` parameter).
    #[tokio::test]
    async fn url_prefix_locale_wins_over_cookie_and_accept_language() {
        let config = config(&["en", "es"], &[]);
        let route = simple_route("/posts", "posts", true);
        let app = build_router(vec![route], &config, test_state())
            .layer(axum::Extension(bundle(&["en", "es"])));

        let response = request(
            &app,
            "/es/posts",
            &[
                (axum::http::header::COOKIE.as_str(), "autumn_locale=en"),
                (axum::http::header::ACCEPT_LANGUAGE.as_str(), "en"),
            ],
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body_string(response).await, "es");
    }

    /// AC: configured prefixes are excluded from localization and from
    /// the bare-path redirect, so machine endpoints stay unprefixed.
    #[tokio::test]
    async fn excluded_prefix_stays_unprefixed_and_unredirected() {
        let config = config(&["en", "es"], &["/api"]);
        let route = simple_route("/api/status", "api_status", false);
        let app = build_router(vec![route], &config, test_state())
            .layer(axum::Extension(bundle(&["en", "es"])));

        let direct = request(&app, "/api/status", &[]).await;
        assert_eq!(
            direct.status(),
            StatusCode::OK,
            "excluded route must serve directly, not redirect"
        );

        let nested = request(&app, "/en/api/status", &[]).await;
        assert_eq!(
            nested.status(),
            StatusCode::NOT_FOUND,
            "excluded route must not be nested under a locale prefix"
        );
    }

    /// A trailing `/*` on a configured exclude prefix is equivalent to
    /// the bare prefix — `"/api"` and `"/api/*"` behave identically.
    #[tokio::test]
    async fn exclude_prefix_accepts_trailing_glob_suffix() {
        let config = config(&["en", "es"], &["/api/*"]);
        let route = simple_route("/api/status", "api_status", false);
        let app = build_router(vec![route], &config, test_state())
            .layer(axum::Extension(bundle(&["en", "es"])));

        let direct = request(&app, "/api/status", &[]).await;
        assert_eq!(direct.status(), StatusCode::OK);

        let nested = request(&app, "/en/api/status", &[]).await;
        assert_eq!(nested.status(), StatusCode::NOT_FOUND);
    }

    /// Codex review (P1): a bare `"/"` exclude entry (as
    /// `exclude_static_routes_from_locale_prefix` adds for a
    /// `#[static_get("/")]` route) must exclude exactly the root path,
    /// not be normalized away to an empty, always-non-matching prefix.
    #[tokio::test]
    async fn root_path_exclude_prefix_excludes_exactly_the_root() {
        let config = config(&["en", "es"], &["/"]);
        let root = simple_route("/", "root", false);
        let posts = simple_route("/posts", "posts", true);
        let app = build_router(vec![root, posts], &config, test_state())
            .layer(axum::Extension(bundle(&["en", "es"])));

        let bare_root = request(&app, "/", &[]).await;
        assert_eq!(
            bare_root.status(),
            StatusCode::OK,
            "excluded root route must serve directly, not redirect"
        );

        let nested_root = request(&app, "/en", &[]).await;
        assert_eq!(
            nested_root.status(),
            StatusCode::NOT_FOUND,
            "excluded root route must not be nested under a locale prefix"
        );

        // A "/" exclude entry matches only the exact root.
        let bare_posts = request(&app, "/posts", &[]).await;
        assert_eq!(
            bare_posts.status(),
            StatusCode::PERMANENT_REDIRECT,
            "\"/\" in the exclude list must not exclude unrelated routes"
        );
    }

    /// A path that merely starts with an exclude prefix's characters
    /// (`/apikeys` vs the configured `/api`) is NOT a prefix match — only
    /// an exact path or a `/`-delimited sub-path counts. Otherwise
    /// `/apikeys` would be wrongly swept into the excluded/unprefixed
    /// group alongside genuine `/api/*` routes.
    #[tokio::test]
    async fn exclude_prefix_does_not_match_unrelated_path_sharing_a_string_prefix() {
        let config = config(&["en", "es"], &["/api"]);
        let route = simple_route("/apikeys", "apikeys", true);
        let app = build_router(vec![route], &config, test_state())
            .layer(axum::Extension(bundle(&["en", "es"])));

        let bare = request(&app, "/apikeys", &[]).await;
        assert_eq!(
            bare.status(),
            StatusCode::PERMANENT_REDIRECT,
            "/apikeys must be treated as included (locale-prefixed), not excluded"
        );

        let nested = request(&app, "/en/apikeys", &[]).await;
        assert_eq!(
            nested.status(),
            StatusCode::OK,
            "/apikeys must be nested under the locale prefix like any other included route"
        );
    }

    /// A parameterized route (`/posts/{slug}`) is reachable through a
    /// locale nest exactly like a static path — dynamic-segment matching
    /// works the same whether or not the route is nested.
    #[tokio::test]
    async fn parameterized_route_reachable_under_locale_prefix() {
        let config = config(&["en", "es"], &[]);
        let route = slug_route("/posts/{slug}", "posts_show");
        let app = build_router(vec![route], &config, test_state())
            .layer(axum::Extension(bundle(&["en", "es"])));

        let response = request(&app, "/es/posts/hello-world", &[]).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body_string(response).await, "es:hello-world");
    }

    /// Codex review (P1): an exact-match exclusion (as populated by
    /// `exclude_static_routes_from_locale_prefix` for a `#[static_get]`
    /// route) must not behave like a *prefix* exclusion — excluding the
    /// literal static route `/posts` must not also swallow an unrelated
    /// dynamic sibling like `/posts/{slug}`, which shares only a string
    /// prefix, not a namespace.
    #[tokio::test]
    async fn exact_exclude_does_not_swallow_a_dynamic_sibling_route() {
        let mut config = config(&["en", "es"], &[]);
        config.i18n.locale_prefix_exclude_exact = vec!["/posts".to_owned()];
        let static_index = simple_route("/posts", "posts_index", false);
        let dynamic_child = slug_route("/posts/{slug}", "posts_show");
        let app = build_router(vec![static_index, dynamic_child], &config, test_state())
            .layer(axum::Extension(bundle(&["en", "es"])));

        let excluded = request(&app, "/posts", &[]).await;
        assert_eq!(
            excluded.status(),
            StatusCode::OK,
            "the exactly-excluded static route must stay unprefixed and unredirected"
        );

        let excluded_prefixed = request(&app, "/en/posts", &[]).await;
        assert_eq!(
            excluded_prefixed.status(),
            StatusCode::NOT_FOUND,
            "the exactly-excluded static route must not be nested under a locale prefix"
        );

        let sibling_prefixed = request(&app, "/en/posts/hello-world", &[]).await;
        assert_eq!(
            sibling_prefixed.status(),
            StatusCode::OK,
            "a dynamic sibling sharing the excluded path as a string prefix must \
                 still be locale-prefixed normally — an exact exclusion must not act \
                 like a prefix exclusion"
        );
        assert_eq!(body_string(sibling_prefixed).await, "en:hello-world");

        let sibling_bare = request(&app, "/posts/hello-world", &[]).await;
        assert_eq!(
            sibling_bare.status(),
            StatusCode::PERMANENT_REDIRECT,
            "the dynamic sibling's bare path must still redirect, since only the \
                 exact literal `/posts` is excluded"
        );
    }

    /// Core assumption underpinning `locale_switcher`/hreflang
    /// (documented on `widgets::localized_path` and
    /// `seo::locale_alternates`): axum's `nest()` strips the matched
    /// locale segment before extraction, so a handler's plain `Uri`
    /// extractor inside the nest sees the locale-stripped path — not the
    /// `/es/posts` the client actually requested.
    #[tokio::test]
    async fn uri_extractor_inside_locale_nest_sees_locale_stripped_path() {
        let config = config(&["en", "es"], &[]);
        let route = uri_probe_route("/posts", "posts_uri_probe");
        let app = build_router(vec![route], &config, test_state())
            .layer(axum::Extension(bundle(&["en", "es"])));

        let response = request(&app, "/es/posts", &[]).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            body_string(response).await,
            "/posts",
            "Uri extractor inside a locale nest must see the prefix-stripped path"
        );
    }

    /// The redirect handler is mounted via `any()`, so it must redirect
    /// non-GET methods too, not just the GET case every other test uses.
    #[tokio::test]
    async fn bare_path_redirect_applies_to_non_get_methods() {
        let config = config(&["en", "es"], &[]);
        let route = make_post_route("/posts", "posts_create");
        let app = build_router(vec![route], &config, test_state())
            .layer(axum::Extension(bundle(&["en", "es"])));

        let response = request_method(&app, http::Method::POST, "/posts", &[]).await;
        assert_eq!(response.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(
            response
                .headers()
                .get(axum::http::header::LOCATION)
                .and_then(|v| v.to_str().ok()),
            Some("/en/posts")
        );
    }

    /// Two routes sharing one path under different HTTP methods must
    /// still dedup to a single bare-path redirect registration — the
    /// `included_paths.sort_unstable(); included_paths.dedup();` step in
    /// `mount_user_routes` exists precisely to prevent `Router::route`
    /// panicking on the same path registered twice.
    #[tokio::test]
    async fn same_path_different_methods_dedups_to_one_redirect_route() {
        let config = config(&["en", "es"], &[]);
        let get_route = simple_route("/posts", "posts_list", true);
        let post_route = make_post_route("/posts", "posts_create");
        let app = build_router(vec![get_route, post_route], &config, test_state())
            .layer(axum::Extension(bundle(&["en", "es"])));

        let get_redirect = request(&app, "/posts", &[]).await;
        assert_eq!(get_redirect.status(), StatusCode::PERMANENT_REDIRECT);
        let post_redirect = request_method(&app, http::Method::POST, "/posts", &[]).await;
        assert_eq!(post_redirect.status(), StatusCode::PERMANENT_REDIRECT);

        let en_get = request(&app, "/en/posts", &[]).await;
        assert_eq!(en_get.status(), StatusCode::OK);
        let en_post = request_method(&app, http::Method::POST, "/en/posts", &[]).await;
        assert_eq!(en_post.status(), StatusCode::OK);
    }

    /// A region-subtagged locale code (`es-MX`) works as a literal nest
    /// prefix like any other configured locale, and an uppercase variant
    /// of a configured code is treated as unknown (404) — the nest
    /// prefix is a literal path segment, not case-negotiated.
    #[tokio::test]
    async fn region_subtag_locale_nests_and_prefix_is_case_sensitive() {
        let config = config(&["en", "es-MX"], &[]);
        let route = simple_route("/posts", "posts", true);
        let app = build_router(vec![route], &config, test_state())
            .layer(axum::Extension(bundle(&["en", "es-MX"])));

        let response = request(&app, "/es-MX/posts", &[]).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body_string(response).await, "es-MX");

        let wrong_case = request(&app, "/ES-MX/posts", &[]).await;
        assert_eq!(
            wrong_case.status(),
            StatusCode::NOT_FOUND,
            "the locale nest prefix is a literal path segment, not case-negotiated"
        );
    }

    /// `supported_locales = []` is a degenerate config (locale-prefix
    /// routing on, nothing to prefix with): no nest is created, and the
    /// bare-path redirect is skipped rather than 308-ing to an
    /// unreachable `/{default_locale}/...` target — a clean 404 beats a
    /// redirect-then-404 round trip.
    #[tokio::test]
    async fn empty_supported_locales_serves_clean_404_not_redirect_to_nowhere() {
        let mut config = AutumnConfig::default();
        config.i18n.locale_prefix_enabled = true;
        config.i18n.supported_locales = vec![];

        let route = simple_route("/posts", "posts", false);
        let app = build_router(vec![route], &config, test_state());

        let response = request(&app, "/posts", &[]).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    /// Codex review (P2): a misconfigured `default_locale` absent from
    /// `supported_locales` (e.g. `default_locale = "fr"`,
    /// `supported_locales = ["en"]`) must not negotiate a bare request to
    /// an unreachable `/fr/...` target — only `en` is actually nested.
    /// The negotiation fallback clamps to the first supported (i.e.
    /// actually mounted) locale instead.
    #[tokio::test]
    async fn misconfigured_default_locale_falls_back_to_a_mounted_locale() {
        let mut config = config(&["en"], &[]);
        config.i18n.default_locale = "fr".to_owned();

        let route = simple_route("/posts", "posts", true);
        // No bundle, so the router's own `LocaleRoutingConfig` fallback is exercised.
        let app = build_router(vec![route], &config, test_state());

        let redirected = request(&app, "/posts", &[]).await;
        assert_eq!(redirected.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(
            redirected
                .headers()
                .get(axum::http::header::LOCATION)
                .and_then(|v| v.to_str().ok()),
            Some("/en/posts"),
            "must redirect to a locale that's actually mounted, not the \
                 misconfigured default_locale"
        );

        let target = request(&app, "/en/posts", &[]).await;
        assert_eq!(target.status(), StatusCode::OK);
    }

    /// A pre-rendered page inside a locale nest resolves to the nested
    /// route, as axum's `MatchedPath` reports it, not to a top-level
    /// wildcard.
    #[test]
    fn a_localized_static_page_resolves_inside_its_nest() {
        let config = config(&["en", "fr"], &[]);
        let routes = vec![
            simple_route("/files/public", "public", false),
            simple_route("/{*path}", "any", false),
        ];
        let pages = ["/en/files/public".to_owned(), "/fr/other".to_owned()];
        let map = super::super::static_page_routes(pages.iter(), &routes, &[], &config);
        assert_eq!(map["/en/files/public"].as_deref(), Some("/en/files/public"));
        assert_eq!(map["/fr/other"].as_deref(), Some("/fr/{*path}"));
    }

    /// Codex review (P1): an excluded route mounts bare, so a page under
    /// a locale-looking segment goes to the route axum mounts there, not
    /// to an excluded route re-read inside a locale nest.
    #[test]
    fn an_excluded_route_is_matched_where_it_is_mounted() {
        let config = config(&["en", "fr"], &["/api", "/en"]);
        let routes = vec![
            simple_route("/api/{id}", "api", false),
            simple_route("/en/{*path}", "english", false),
            simple_route("/posts", "posts", false),
        ];
        let pages = [
            "/en/api/42".to_owned(),
            "/api/42".to_owned(),
            "/fr/posts".to_owned(),
            "/fr/api/42".to_owned(),
        ];
        let map = super::super::static_page_routes(pages.iter(), &routes, &[], &config);
        assert_eq!(map["/en/api/42"].as_deref(), Some("/en/{*path}"));
        assert_eq!(map["/api/42"].as_deref(), Some("/api/{id}"));
        assert_eq!(map["/fr/posts"].as_deref(), Some("/fr/posts"));
        // `/api/{id}` is not mounted in the `fr` nest.
        assert_eq!(map["/fr/api/42"], None);
    }

    /// Codex review (P2): a home page served only by a merged router
    /// mounts outside the locale nests, so discovery lists `/`, not a
    /// `/{locale}` home that does not exist.
    #[test]
    fn a_merged_router_home_stays_unprefixed() {
        let config = config(&["en", "fr"], &[]);
        let site = super::build_aeo_site::<(), ()>(
            &config,
            &test_state(),
            &[simple_route("/posts", "posts", false)],
            &[],
            true,
            None,
            None,
        );
        assert_eq!(site.facts.home_paths, vec!["/".to_owned()]);
        assert!(!site.facts.no_home);

        let routed = super::build_aeo_site::<(), ()>(
            &config,
            &test_state(),
            &[simple_route("/", "home", false)],
            &[],
            true,
            None,
            None,
        );
        assert_eq!(
            routed.facts.home_paths,
            vec!["/en".to_owned(), "/fr".to_owned()]
        );

        // A scoped `/` home is reachable at `/` next to the localized ones, and is listed.
        let scoped = crate::app::ScopedGroup {
            prefix: "/".to_owned(),
            routes: vec![simple_route("/", "scoped_home", false)],
            source: crate::route_listing::RouteSource::User,
            layer_guarded: false,
            apply_layer: Box::new(|r| r),
        };
        let both = super::build_aeo_site::<(), ()>(
            &config,
            &test_state(),
            &[simple_route("/", "home", false)],
            &[scoped],
            false,
            None,
            None,
        );
        assert_eq!(
            both.facts.home_paths,
            vec!["/en".to_owned(), "/fr".to_owned(), "/".to_owned()]
        );
        assert!(both.facts.noindex_homes.is_empty());

        // A `noindex` scoped `/` leaves only `/` out; the localized homes stay listed.
        let mut scoped_home = simple_route("/", "scoped_home", false);
        scoped_home.seo = crate::seo::SeoRouteDefaults {
            robots: Some("noindex"),
            ..crate::seo::SeoRouteDefaults::EMPTY
        };
        let scoped = crate::app::ScopedGroup {
            prefix: "/".to_owned(),
            routes: vec![scoped_home],
            source: crate::route_listing::RouteSource::User,
            layer_guarded: false,
            apply_layer: Box::new(|r| r),
        };
        let mixed = super::build_aeo_site::<(), ()>(
            &config,
            &test_state(),
            &[simple_route("/", "home", false)],
            &[scoped],
            false,
            None,
            None,
        );
        assert_eq!(mixed.facts.noindex_homes, vec!["/".to_owned()]);
    }

    /// Routes registered via `AppBuilder::scoped()` are mounted by a
    /// separate pipeline (`mount_scoped_groups`, which runs after
    /// locale-prefix mounting) and are therefore untouched by
    /// locale-prefix routing — no locale nest, no bare-path redirect —
    /// exactly as if the flag were off. This guards the framework's
    /// documented boundary: only the top-level `routes![...]` table is
    /// locale-prefixed.
    #[tokio::test]
    async fn scoped_group_routes_are_not_locale_prefixed() {
        let config = config(&["en", "es"], &[]);
        let scoped_route = duplicate_test_route(http::Method::GET, "/status", "scoped_status");
        let group = crate::app::ScopedGroup {
            prefix: "/admin".to_owned(),
            routes: vec![scoped_route],
            source: crate::route_listing::RouteSource::User,
            layer_guarded: false,
            apply_layer: Box::new(|r| r),
        };
        let mut ctx = duplicate_test_ctx();
        ctx.scoped_groups.push(group);

        let router = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
            .expect("router with a scoped group under locale-prefix routing should build")
            .layer(axum::Extension(bundle(&["en", "es"])));

        let direct = request(&router, "/admin/status", &[]).await;
        assert_eq!(
            direct.status(),
            StatusCode::OK,
            "scoped route must serve directly, unprefixed"
        );

        let nested = request(&router, "/en/admin/status", &[]).await;
        assert_eq!(
            nested.status(),
            StatusCode::NOT_FOUND,
            "scoped routes are mounted after locale-prefix nesting, so no nest exists for them"
        );
    }
}

/// Loads a layered `autumn.toml` for `profile` via `MockEnv` (no process
/// env, no `set_current_dir`) and reports the status `/_stories` returns.
#[cfg(feature = "maud")]
async fn stories_status_for_layered_profile(toml: &str, profile: &str) -> StatusCode {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("autumn.toml"), toml).expect("write autumn.toml");
    let env = crate::config::MockEnv::new()
        .with("AUTUMN_MANIFEST_DIR", dir.path().to_str().unwrap())
        .with("AUTUMN_ENV", profile);
    let mut config = AutumnConfig::load_with_env(&env).expect("layered config should load");
    config.security.trusted_hosts.hosts = vec!["example.com".to_owned()];

    let router = build_router(Vec::new(), &config, stories_state_with_builtin());
    get_with_host(router, "/_stories").await.status()
}

/// T5 (AC6): profile-scoped gating works both ways through the existing
/// config layering — routes mount iff the resolved flag is true.
#[cfg(feature = "maud")]
#[tokio::test]
async fn story_routes_mount_iff_resolved_profile_flag() {
    // Private app: dev-only gallery, absent in prod.
    let dev_only = r"
[stories]
enabled = false

[profile.dev.stories]
enabled = true
";
    assert_eq!(
        stories_status_for_layered_profile(dev_only, "dev").await,
        StatusCode::OK,
        "dev profile override must mount the gallery"
    );
    assert_eq!(
        stories_status_for_layered_profile(dev_only, "prod").await,
        StatusCode::NOT_FOUND,
        "prod must not mount the gallery when only dev enables it"
    );

    // Public showcase: enabled in prod, absent in dev.
    let public_showcase = r"
[stories]
enabled = false

[profile.prod.stories]
enabled = true
";
    assert_eq!(
        stories_status_for_layered_profile(public_showcase, "prod").await,
        StatusCode::OK,
        "prod profile override must mount the gallery for a public showcase"
    );
    assert_eq!(
        stories_status_for_layered_profile(public_showcase, "dev").await,
        StatusCode::NOT_FOUND,
        "dev must not mount the gallery when only prod enables it"
    );
}

/// T6 (AC7): a custom app story registered via
/// `StoryGallery::builtin().extend(...)` is served alongside builtins.
#[cfg(feature = "maud")]
#[tokio::test]
async fn custom_story_served_alongside_builtins() {
    let custom = crate::stories::story! {
        "App",
        "Greeting",
        {
            maud::html! { span class="app-greeting" { "hi from the app" } }
        }
    };
    let state = test_state();
    state.insert_extension(
        crate::stories::StoryGallery::builtin()
            .extend([custom])
            .into_registry(),
    );

    let router = build_router(Vec::new(), &story_gallery_config(), state);

    let detail = get_with_host(router.clone(), "/_stories/greeting").await;
    assert_eq!(detail.status(), StatusCode::OK);
    let body = response_text(detail).await;
    assert!(
        body.contains("hi from the app"),
        "custom story must render at its slug: {body}"
    );

    let index = get_with_host(router, "/_stories").await;
    let body = response_text(index).await;
    assert!(
        body.contains("Greeting"),
        "index must list the custom story: {body}"
    );
    assert!(
        body.contains("App"),
        "index must show the custom story's group: {body}"
    );
    assert!(
        body.contains("Data table"),
        "builtins must still be listed alongside the custom story: {body}"
    );
}

/// Review follow-up (#1526): with `security.headers.csp_nonce.enabled =
/// true` the default CSP's `style-src` drops `'unsafe-inline'` in favor of
/// a per-request nonce, so the gallery's inline `<style>` must carry the
/// exact nonce the CSP header advertises or browsers block all of the
/// gallery chrome CSS.
#[cfg(feature = "maud")]
#[tokio::test]
async fn story_pages_inline_style_carries_csp_header_nonce() {
    let mut config = story_gallery_config();
    config.security.headers.csp_nonce.enabled = true;

    let router = build_router(Vec::new(), &config, stories_state_with_builtin());

    for uri in ["/_stories", "/_stories/data-table"] {
        let response = get_with_host(router.clone(), uri).await;
        assert_eq!(response.status(), StatusCode::OK);

        let csp = response
            .headers()
            .get("content-security-policy")
            .expect("CSP header must be present")
            .to_str()
            .unwrap()
            .to_owned();
        let nonce = csp
            .split("'nonce-")
            .nth(1)
            .and_then(|rest| rest.split('\'').next())
            .unwrap_or_else(|| panic!("CSP header must advertise a nonce: {csp}"))
            .to_owned();
        assert!(!nonce.is_empty(), "advertised nonce must be non-empty");

        let body = response_text(response).await;
        assert!(
            body.contains(&format!(r#"<style nonce="{nonce}">"#)),
            "{uri} inline style must carry the CSP header nonce {nonce}: {body}"
        );
    }
}

/// A fixture story is served as a whole page in its catalogue's shell.
/// A `story!` block has no shell, so its page route is a 404.
#[cfg(feature = "maud")]
#[tokio::test]
async fn story_page_route_serves_a_fixture_in_its_shell() {
    fn card(_: &dyn autumn_ui::AssetUrls) -> maud::Markup {
        maud::html! { div class="ui-card" { "card" } }
    }
    fn shell(title: &str, body: maud::Markup) -> autumn_ui::Document {
        autumn_ui::Document::new(title, body).stylesheet("/static/css/app.css")
    }
    let catalogue = autumn_ui::fixture::Catalogue::new()
        .shell(shell)
        .fixture(autumn_ui::fixture::Fixture::fragment("card", "Card", card));
    let state = test_state();
    state.insert_extension(
        crate::stories::StoryGallery::builtin()
            .catalogue(catalogue)
            .into_registry(),
    );
    let router = build_router(Vec::new(), &story_gallery_config(), state);

    let response = get_with_host(router.clone(), "/_stories/ui-card/page").await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response_text(response).await;
    assert!(
        body.contains(r#"<div class="ui-card">card</div>"#),
        "{body}"
    );
    assert!(
        body.contains("/static/css/app."),
        "the shell's stylesheet: {body}"
    );

    let response = get_with_host(router.clone(), "/_stories/ui-card").await;
    assert_eq!(response.status(), StatusCode::OK);

    for missing in ["/_stories/data-table/page", "/_stories/nope/page"] {
        let response = get_with_host(router.clone(), missing).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{missing}");
    }
}

/// T17 (AC5, R12): enabled config but no registry extension (the user
/// forgot `with_story_gallery`) serves a friendly empty state, not a 500.
#[cfg(feature = "maud")]
#[tokio::test]
async fn enabled_without_registry_shows_empty_state() {
    let router = build_router(Vec::new(), &story_gallery_config(), test_state());

    let response = get_with_host(router, "/_stories").await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response_text(response).await;
    assert!(
        body.contains("with_story_gallery"),
        "empty state should point at AppBuilder::with_story_gallery: {body}"
    );
}

/// The theme and CSRF fill scripts serve at their plain and hashed paths in
/// every build, also one without the `htmx` feature: `Document` links them
/// on a page with no htmx.
#[tokio::test]
async fn the_theme_and_csrf_scripts_serve_without_the_htmx_feature() {
    for path in [
        autumn_ui::scripts::THEME_JS_PATH,
        autumn_ui::scripts::CSRF_JS_PATH,
    ] {
        let rel = path.strip_prefix("/static/").unwrap();
        for url in [path.to_owned(), crate::assets::asset_url(rel)] {
            let app = build_router(Vec::new(), &AutumnConfig::default(), test_state());
            let response = app
                .oneshot(Request::builder().uri(&url).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{url}");
        }
        assert_ne!(crate::assets::asset_url(rel), path);
    }
}

/// With CSRF on, the built router answers the token route through the real
/// CSRF layer: the token in the body is the one the new cookie holds, and the
/// answer is never stored. With CSRF off, the route is not mounted.
#[tokio::test]
async fn the_csrf_token_route_answers_the_cookie_token_only_when_csrf_is_on() {
    let path = crate::security::csrf_route::CSRF_PATH;
    let request = || Request::builder().uri(path).body(Body::empty()).unwrap();

    let off = build_router(Vec::new(), &AutumnConfig::default(), test_state());
    assert_eq!(
        off.oneshot(request()).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    let mut config = AutumnConfig::default();
    config.security.csrf.enabled = true;
    let on = build_router(Vec::new(), &config, test_state());
    let response = on.oneshot(request()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[http::header::CACHE_CONTROL], "no-store");
    let cookie = response
        .headers()
        .get_all(http::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with(&format!("{}=", config.security.csrf.cookie_name)))
        .expect("the CSRF cookie")
        .to_owned();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let token = body["token"].as_str().unwrap();
    assert!(cookie.contains(&format!("={token};")), "{cookie}");
}

#[tokio::test]
async fn apply_csrf_middleware_blocks_without_token_when_enabled() {
    let mut config = AutumnConfig::default();
    config.security.csrf.enabled = true;

    let base: axum::Router<AppState> =
        axum::Router::new().route("/form", axum::routing::post(|| async { "posted" }));
    let router = apply_csrf_middleware(base, &config, None).with_state(test_state());

    let response = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/form")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_ne!(
        response.status(),
        StatusCode::OK,
        "POST without CSRF token should be rejected when CSRF is enabled"
    );
}

#[test]
fn join_nested_path_normalizes_like_axum() {
    // Scope "/api" + child "/" is "/api", or `openapi_json_path("/api")` misses the collision.
    assert_eq!(super::join_nested_path("/api", "/"), "/api");
    // axum mounts `nest("/api/", route("/"))` at "/api/", so the slash stays.
    assert_eq!(super::join_nested_path("/api/", "/"), "/api/");
    assert_eq!(super::join_nested_path("/api", "/users"), "/api/users");
    assert_eq!(super::join_nested_path("/api/", "/users"), "/api/users");
    assert_eq!(super::join_nested_path("", "/"), "/");
    assert_eq!(super::join_nested_path("", "/users"), "/users");
}

/// Pins `join_nested_path` to axum's real `MatchedPath` so the per-route
/// timeout table (and the `OpenAPI` collision check) key by exactly the
/// string the runtime looks up. The trailing-slash root child is the
/// subtle case: `nest("/api/", route("/"))` is served at "/api/", not
/// "/api".
#[tokio::test]
async fn join_nested_path_matches_axum_matched_path() {
    use axum::routing::get;
    async fn matched(mp: Option<axum::extract::MatchedPath>) -> String {
        mp.map(|m| m.as_str().to_owned()).unwrap_or_default()
    }
    // (nest prefix, child route, request path that reaches the child)
    for (prefix, child, req) in [
        ("/api", "/", "/api"),
        ("/api/", "/", "/api/"),
        ("/api", "/users", "/api/users"),
        ("/api/", "/users", "/api/users"),
    ] {
        let sub = axum::Router::new().route(child, get(matched));
        let app: axum::Router = axum::Router::new().nest(prefix, sub);
        let resp = tower::ServiceExt::oneshot(
            app,
            axum::http::Request::builder()
                .uri(req)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(resp.status(), http::StatusCode::OK, "{prefix} + {child}");
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let axum_matched = String::from_utf8(body.to_vec()).unwrap();
        assert_eq!(
            super::join_nested_path(prefix, child),
            axum_matched,
            "join_nested_path must equal axum MatchedPath for nest({prefix:?}, {child:?})"
        );
    }
}

#[cfg(feature = "openapi")]
#[tokio::test]
async fn try_build_router_detects_scoped_root_collision() {
    // Scope "/api" + child "/" mounts at "/api" (not "/api/"); the collision check must agree.
    use crate::openapi::{ApiDoc, OpenApiConfig};
    async fn child() -> &'static str {
        "inner"
    }
    let group = crate::app::ScopedGroup {
        prefix: "/api".to_owned(),
        routes: vec![Route {
            method: http::Method::GET,
            path: "/",
            handler: axum::routing::get(child),
            name: "root",
            api_doc: ApiDoc {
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
        }],
        source: crate::route_listing::RouteSource::User,
        layer_guarded: false,
        apply_layer: Box::new(|r| r),
    };

    let openapi = OpenApiConfig::new("Demo", "1.0.0").openapi_json_path("/api");
    let config = AutumnConfig::default();
    let ctx = RouterContext {
        exception_filters: Vec::new(),
        scoped_groups: vec![group],
        merge_routers: Vec::new(),
        nest_routers: Vec::new(),
        declared_routes: Vec::new(),
        custom_layers: Vec::new(),
        static_gate_layers: Vec::new(),
        #[cfg(feature = "maud")]
        error_page_renderer: None,
        session_store: None,
        openapi: Some(openapi),
        #[cfg(feature = "mcp")]
        mcp: None,
        #[cfg(feature = "webmcp")]
        webmcp: None,
    };
    let err = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
        .expect_err("scope '/api' + child '/' should collide with openapi path '/api'");
    assert!(matches!(
        err,
        RouterBuildError::OpenApiPathCollision {
            field: "openapi_json_path",
            ..
        }
    ));
}

/// The widget stylesheet route merges a GET unconditionally whenever
/// `maud` is on, before the late-merged `OpenAPI` router — an
/// `openapi_json_path` configured to the same path must be rejected by
/// the preflight, not panic in `router.merge`.
#[cfg(all(feature = "openapi", feature = "maud"))]
#[test]
fn try_build_router_detects_widgets_css_path_collision() {
    use crate::openapi::OpenApiConfig;

    let openapi =
        OpenApiConfig::new("Demo", "1.0.0").openapi_json_path(crate::ui::WIDGETS_CSS_PATH);
    let config = AutumnConfig::default();
    let ctx = RouterContext {
        exception_filters: Vec::new(),
        scoped_groups: Vec::new(),
        merge_routers: Vec::new(),
        nest_routers: Vec::new(),
        declared_routes: Vec::new(),
        custom_layers: Vec::new(),
        static_gate_layers: Vec::new(),
        #[cfg(feature = "maud")]
        error_page_renderer: None,
        session_store: None,
        openapi: Some(openapi),
        #[cfg(feature = "mcp")]
        mcp: None,
        #[cfg(feature = "webmcp")]
        webmcp: None,
    };
    let err = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx).expect_err(
        "openapi_json_path colliding with the widget stylesheet route should be rejected",
    );
    assert!(matches!(
        err,
        RouterBuildError::OpenApiPathCollision {
            field: "openapi_json_path",
            ..
        }
    ));
}

/// Same as above for the flash stylesheet route (pre-existing gap, same
/// class of bug: the flash CSS route was also missing from
/// `collect_claimed_get_paths`).
#[cfg(all(feature = "openapi", feature = "flash"))]
#[test]
fn try_build_router_detects_flash_css_path_collision() {
    use crate::openapi::OpenApiConfig;

    let openapi =
        OpenApiConfig::new("Demo", "1.0.0").openapi_json_path(crate::flash::FLASH_CSS_PATH);
    let config = AutumnConfig::default();
    let ctx = RouterContext {
        exception_filters: Vec::new(),
        scoped_groups: Vec::new(),
        merge_routers: Vec::new(),
        nest_routers: Vec::new(),
        declared_routes: Vec::new(),
        custom_layers: Vec::new(),
        static_gate_layers: Vec::new(),
        #[cfg(feature = "maud")]
        error_page_renderer: None,
        session_store: None,
        openapi: Some(openapi),
        #[cfg(feature = "mcp")]
        mcp: None,
        #[cfg(feature = "webmcp")]
        webmcp: None,
    };
    let err = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx).expect_err(
        "openapi_json_path colliding with the flash stylesheet route should be rejected",
    );
    assert!(matches!(
        err,
        RouterBuildError::OpenApiPathCollision {
            field: "openapi_json_path",
            ..
        }
    ));
}

#[cfg(feature = "openapi")]
#[test]
fn extract_path_params_matches_macro_behavior() {
    assert_eq!(
        super::extract_path_params("/orgs/{org_id}/users/{id}"),
        vec!["org_id".to_owned(), "id".to_owned()]
    );
    assert_eq!(
        super::extract_path_params("/users/{id}/posts/{slug}"),
        vec!["id".to_owned(), "slug".to_owned()]
    );
    assert!(super::extract_path_params("/static").is_empty());

    // `:constraint` suffixes are stripped, even when the regex has its own braces.
    assert_eq!(
        super::extract_path_params("/users/{id:[0-9]+}"),
        vec!["id".to_owned()]
    );
    assert_eq!(
        super::extract_path_params("{id:[0-9]{1,3}}"),
        vec!["id".to_owned()]
    );

    // `{{` / `}}` are matchit literal braces, not params, as in the macro.
    assert!(super::extract_path_params("{{hello}}").is_empty());
    assert_eq!(
        super::extract_path_params("{{literal}}/{id}"),
        vec!["id".to_owned()]
    );

    // #1721: malformed braces yield no params.
    assert!(super::extract_path_params("{{}").is_empty());
    assert!(super::extract_path_params("{a{b}").is_empty());
    assert!(super::extract_path_params("{").is_empty());
    assert!(super::extract_path_params("}").is_empty());
    assert!(super::extract_path_params("{}").is_empty());
}

#[cfg(feature = "openapi")]
#[test]
fn extract_path_params_handles_unbalanced_braces() {
    // #1721: malformed braces never yield an empty or brace-carrying param name.
    for path in ["{{}", "{", "}", "{a{b}"] {
        for name in super::extract_path_params(path) {
            assert!(
                !name.contains('{') && !name.contains('}'),
                "param name should be brace-free for {path:?}: {name:?}"
            );
            assert!(
                !name.is_empty(),
                "param name should be non-empty for {path:?}"
            );
        }
    }
    // The leading `{{` is a literal brace, leaving only a stray `}`.
    assert!(super::extract_path_params("{{}").is_empty());
    // The inner segment `"a{b"` still holds a brace, so it is dropped.
    assert!(super::extract_path_params("{a{b}").is_empty());
}

#[cfg(feature = "openapi")]
#[tokio::test]
async fn openapi_merges_scoped_prefix_path_params() {
    use crate::openapi::{ApiDoc, OpenApiConfig};

    // The spec must declare both `{org_id}` (prefix) and `{id}` (child), or Swagger
    // validators reject it for referencing undeclared path params.
    async fn handler() -> &'static str {
        "ok"
    }
    let child = Route {
        method: http::Method::GET,
        path: "/users/{id}",
        handler: axum::routing::get(handler),
        name: "child",
        api_doc: ApiDoc {
            method: "GET",
            path: "/users/{id}",
            operation_id: "child",
            path_params: &["id"],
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
    let group = crate::app::ScopedGroup {
        prefix: "/orgs/{org_id}".to_owned(),
        routes: vec![child],
        source: crate::route_listing::RouteSource::User,
        layer_guarded: false,
        apply_layer: Box::new(|r| r),
    };

    let config = OpenApiConfig::new("Demo", "1.0.0");
    let router = super::build_openapi_router(&[], &[group], Some(&config), "autumn.sid", &[])
        .expect("openapi sub-router builds")
        .expect("openapi sub-router present when config is Some");
    let state = test_state();
    let router = router.with_state(state);

    let response = router
        .oneshot(
            Request::builder()
                .uri("/openapi.json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let spec: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let params = &spec["paths"]["/orgs/{org_id}/users/{id}"]["get"]["parameters"];
    let names: Vec<&str> = params
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"org_id"), "missing org_id: {names:?}");
    assert!(names.contains(&"id"), "missing id: {names:?}");
}

#[cfg(feature = "openapi")]
#[tokio::test]
async fn openapi_documents_configured_session_cookie_name() {
    use crate::openapi::{ApiDoc, OpenApiConfig};

    async fn handler() -> &'static str {
        "ok"
    }

    let route = Route {
        method: http::Method::GET,
        path: "/protected",
        handler: axum::routing::get(handler),
        name: "protected",
        api_doc: ApiDoc {
            method: "GET",
            path: "/protected",
            operation_id: "protected",
            success_status: 200,
            secured: true,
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

    let protected_routes = vec![route];
    let config = OpenApiConfig::new("Demo", "1.0.0");
    let docs_router =
        super::build_openapi_router(&protected_routes, &[], Some(&config), "demo.sid", &[])
            .expect("openapi sub-router builds")
            .expect("openapi sub-router present when config is Some");
    let docs_router = docs_router.with_state(test_state());

    let response = docs_router
        .oneshot(
            Request::builder()
                .uri("/openapi.json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let spec: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let schemes = &spec["components"]["securitySchemes"];

    assert_eq!(schemes["SessionAuth"]["type"], "apiKey");
    assert_eq!(schemes["SessionAuth"]["in"], "cookie");
    assert_eq!(schemes["SessionAuth"]["name"], "demo.sid");
    assert!(
        schemes.get("BearerAuth").is_none(),
        "secured routes must not be documented as bearer JWT routes"
    );
}

#[cfg(feature = "openapi")]
#[test]
fn openapi_rejects_json_path_without_leading_slash() {
    let config =
        crate::openapi::OpenApiConfig::new("Demo", "1.0.0").openapi_json_path("openapi.json");
    let err = super::build_openapi_router(&[], &[], Some(&config), "autumn.sid", &[])
        .expect_err("non-slash path should be rejected");
    assert!(matches!(
        err,
        RouterBuildError::InvalidOpenApiPath {
            field: "openapi_json_path",
            ..
        }
    ));
}

#[cfg(feature = "openapi")]
#[test]
fn openapi_rejects_path_with_captures() {
    // The endpoints are static, so a capture is a typo. Reject it before axum panics.
    let config =
        crate::openapi::OpenApiConfig::new("Demo", "1.0.0").openapi_json_path("/docs/{id}");
    let err = super::build_openapi_router(&[], &[], Some(&config), "autumn.sid", &[])
        .expect_err("captures should be rejected");
    assert!(matches!(err, RouterBuildError::InvalidOpenApiPath { .. }));
}

#[cfg(feature = "openapi")]
#[test]
fn openapi_rejects_path_with_unbalanced_brace() {
    let config = crate::openapi::OpenApiConfig::new("Demo", "1.0.0").openapi_json_path("/docs/{id");
    let err = super::build_openapi_router(&[], &[], Some(&config), "autumn.sid", &[])
        .expect_err("unbalanced brace should be rejected");
    assert!(matches!(err, RouterBuildError::InvalidOpenApiPath { .. }));
}

#[cfg(feature = "openapi")]
#[test]
fn openapi_rejects_path_with_wildcard() {
    let config =
        crate::openapi::OpenApiConfig::new("Demo", "1.0.0").openapi_json_path("/docs/*rest");
    let err = super::build_openapi_router(&[], &[], Some(&config), "autumn.sid", &[])
        .expect_err("wildcard should be rejected");
    assert!(matches!(err, RouterBuildError::InvalidOpenApiPath { .. }));
}

#[cfg(feature = "openapi")]
#[test]
fn openapi_rejects_path_with_double_slash() {
    let config = crate::openapi::OpenApiConfig::new("Demo", "1.0.0").openapi_json_path("//docs");
    let err = super::build_openapi_router(&[], &[], Some(&config), "autumn.sid", &[])
        .expect_err("double-slash should be rejected");
    assert!(matches!(err, RouterBuildError::InvalidOpenApiPath { .. }));
}

#[cfg(feature = "openapi")]
#[test]
fn openapi_rejects_swagger_ui_path_without_leading_slash() {
    let config = crate::openapi::OpenApiConfig::new("Demo", "1.0.0")
        .swagger_ui_path(Some("docs".to_owned()));
    let err = super::build_openapi_router(&[], &[], Some(&config), "autumn.sid", &[])
        .expect_err("non-slash path should be rejected");
    assert!(matches!(
        err,
        RouterBuildError::InvalidOpenApiPath {
            field: "swagger_ui_path",
            ..
        }
    ));
}

#[cfg(feature = "openapi")]
#[test]
fn openapi_rejects_empty_json_path() {
    let config = crate::openapi::OpenApiConfig::new("Demo", "1.0.0").openapi_json_path("");
    let err = super::build_openapi_router(&[], &[], Some(&config), "autumn.sid", &[])
        .expect_err("empty path should be rejected");
    assert!(matches!(err, RouterBuildError::InvalidOpenApiPath { .. }));
}

#[cfg(feature = "openapi")]
#[test]
fn openapi_accepts_valid_paths() {
    let config = crate::openapi::OpenApiConfig::new("Demo", "1.0.0")
        .openapi_json_path("/api-docs")
        .swagger_ui_path(Some("/ui".to_owned()));
    let out = super::build_openapi_router(&[], &[], Some(&config), "autumn.sid", &[])
        .expect("valid paths must not error");
    assert!(out.is_some());
}

#[cfg(feature = "openapi")]
#[test]
fn openapi_rejects_duplicate_json_and_swagger_paths() {
    let config = crate::openapi::OpenApiConfig::new("Demo", "1.0.0")
        .openapi_json_path("/docs")
        .swagger_ui_path(Some("/docs".to_owned()));
    let err = super::build_openapi_router(&[], &[], Some(&config), "autumn.sid", &[])
        .expect_err("colliding paths should be rejected before axum panics");
    assert!(matches!(
        err,
        RouterBuildError::DuplicateOpenApiPath { ref path } if path == "/docs"
    ));
}

#[cfg(feature = "openapi")]
async fn collision_test_handler() -> &'static str {
    "user"
}

#[cfg(feature = "openapi")]
#[tokio::test]
async fn try_build_router_rejects_openapi_path_colliding_with_user_route() {
    let mut config = AutumnConfig::default();
    config.actuator.prefix = "/ops".to_owned();
    let openapi =
        crate::openapi::OpenApiConfig::new("Demo", "1.0.0").openapi_json_path("/my-api-docs");

    let user_route = Route {
        method: http::Method::GET,
        path: "/my-api-docs",
        handler: axum::routing::get(collision_test_handler),
        name: "collides",
        api_doc: crate::openapi::ApiDoc {
            method: "GET",
            path: "/my-api-docs",
            operation_id: "collides",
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

    let ctx = RouterContext {
        exception_filters: Vec::new(),
        scoped_groups: Vec::new(),
        merge_routers: Vec::new(),
        nest_routers: Vec::new(),
        declared_routes: Vec::new(),
        custom_layers: Vec::new(),
        static_gate_layers: Vec::new(),
        #[cfg(feature = "maud")]
        error_page_renderer: None,
        session_store: None,
        openapi: Some(openapi),
        #[cfg(feature = "mcp")]
        mcp: None,
        #[cfg(feature = "webmcp")]
        webmcp: None,
    };
    let err = super::try_build_router_inner(vec![user_route], &config, test_state(), ctx)
        .expect_err("user-owned path should prevent OpenAPI mount");
    assert!(matches!(
        err,
        RouterBuildError::OpenApiPathCollision { field: "openapi_json_path", ref path } if path == "/my-api-docs"
    ));
}

#[cfg(feature = "openapi")]
#[tokio::test]
async fn try_build_router_rejects_openapi_path_colliding_with_framework_route() {
    let config = AutumnConfig::default(); // /actuator/health is a GET by default
    let openapi =
        crate::openapi::OpenApiConfig::new("Demo", "1.0.0").openapi_json_path("/actuator/health");
    let ctx = RouterContext {
        exception_filters: Vec::new(),
        scoped_groups: Vec::new(),
        merge_routers: Vec::new(),
        nest_routers: Vec::new(),
        declared_routes: Vec::new(),
        custom_layers: Vec::new(),
        static_gate_layers: Vec::new(),
        #[cfg(feature = "maud")]
        error_page_renderer: None,
        session_store: None,
        openapi: Some(openapi),
        #[cfg(feature = "mcp")]
        mcp: None,
        #[cfg(feature = "webmcp")]
        webmcp: None,
    };
    let err = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
        .expect_err("framework-owned path should prevent OpenAPI mount");
    assert!(matches!(
        err,
        RouterBuildError::OpenApiPathCollision {
            field: "openapi_json_path",
            ..
        }
    ));
}

#[cfg(feature = "openapi")]
#[tokio::test]
async fn try_build_router_rejects_swagger_ui_asset_path_colliding_with_user_route() {
    let config = AutumnConfig::default();
    let openapi = crate::openapi::OpenApiConfig::new("Demo", "1.0.0");

    let user_route = Route {
        method: http::Method::GET,
        path: "/swagger-ui/swagger-ui.css",
        handler: axum::routing::get(collision_test_handler),
        name: "swagger-ui-asset-collides",
        api_doc: crate::openapi::ApiDoc {
            method: "GET",
            path: "/swagger-ui/swagger-ui.css",
            operation_id: "swagger_ui_asset_collides",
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

    let ctx = RouterContext {
        exception_filters: Vec::new(),
        scoped_groups: Vec::new(),
        merge_routers: Vec::new(),
        nest_routers: Vec::new(),
        declared_routes: Vec::new(),
        custom_layers: Vec::new(),
        static_gate_layers: Vec::new(),
        #[cfg(feature = "maud")]
        error_page_renderer: None,
        session_store: None,
        openapi: Some(openapi),
        #[cfg(feature = "mcp")]
        mcp: None,
        #[cfg(feature = "webmcp")]
        webmcp: None,
    };
    let err = super::try_build_router_inner(vec![user_route], &config, test_state(), ctx)
        .expect_err("swagger ui asset path should be reserved");
    assert!(matches!(
        err,
        RouterBuildError::OpenApiPathCollision {
            field: "swagger_ui_path",
            ref path,
        } if path == "/swagger-ui/swagger-ui.css"
    ));
}

#[cfg(all(feature = "openapi", feature = "htmx"))]
#[tokio::test]
async fn try_build_router_rejects_openapi_path_colliding_with_htmx_csrf_route() {
    let config = AutumnConfig::default();
    let openapi = crate::openapi::OpenApiConfig::new("Demo", "1.0.0")
        .openapi_json_path(crate::htmx::HTMX_CSRF_JS_PATH);
    let ctx = RouterContext {
        exception_filters: Vec::new(),
        scoped_groups: Vec::new(),
        merge_routers: Vec::new(),
        nest_routers: Vec::new(),
        declared_routes: Vec::new(),
        custom_layers: Vec::new(),
        static_gate_layers: Vec::new(),
        #[cfg(feature = "maud")]
        error_page_renderer: None,
        session_store: None,
        openapi: Some(openapi),
        #[cfg(feature = "mcp")]
        mcp: None,
        #[cfg(feature = "webmcp")]
        webmcp: None,
    };
    let err = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
        .expect_err("htmx csrf helper path should be reserved");
    assert!(matches!(
        err,
        RouterBuildError::OpenApiPathCollision {
            field: "openapi_json_path",
            ref path,
        } if path == crate::htmx::HTMX_CSRF_JS_PATH
    ));
}

#[cfg(feature = "openapi")]
#[tokio::test]
async fn try_build_router_rejects_openapi_path_under_nest_prefix() {
    // A nested `/api` owns everything under it; OpenAPI at `/api/docs` would panic on merge
    // or lose a route.
    let config = AutumnConfig::default();
    let openapi =
        crate::openapi::OpenApiConfig::new("Demo", "1.0.0").openapi_json_path("/api/docs");
    let nested =
        axum::Router::<AppState>::new().route("/inner", axum::routing::get(|| async { "inner" }));
    let ctx = RouterContext {
        exception_filters: Vec::new(),
        scoped_groups: Vec::new(),
        merge_routers: Vec::new(),
        nest_routers: vec![("/api".to_owned(), nested)],
        declared_routes: Vec::new(),
        custom_layers: Vec::new(),
        static_gate_layers: Vec::new(),
        #[cfg(feature = "maud")]
        error_page_renderer: None,
        session_store: None,
        openapi: Some(openapi),
        #[cfg(feature = "mcp")]
        mcp: None,
        #[cfg(feature = "webmcp")]
        webmcp: None,
    };
    let err = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
        .expect_err("OpenAPI path under a nest prefix should collide");
    assert!(matches!(
        err,
        RouterBuildError::OpenApiPathCollision {
            field: "openapi_json_path",
            ref path,
        } if path == "/api/docs"
    ));
}

#[cfg(all(feature = "openapi", feature = "mail"))]
#[tokio::test]
async fn try_build_router_rejects_openapi_path_on_unsubscribe_endpoint() {
    // The unsubscribe endpoint is merged before the late OpenAPI router, so the preflight must
    // reserve it or `router.merge` panics instead of returning the typed collision.
    let mut config = AutumnConfig::default();
    config.mail.mount_unsubscribe_endpoint = true;
    config.mail.unsubscribe_base_url = Some("https://app.example.com".to_owned());
    assert!(config.mail.should_mount_unsubscribe_endpoint());
    let openapi = crate::openapi::OpenApiConfig::new("Demo", "1.0.0")
        .openapi_json_path(crate::mail::UNSUBSCRIBE_PATH);
    let ctx = RouterContext {
        exception_filters: Vec::new(),
        scoped_groups: Vec::new(),
        merge_routers: Vec::new(),
        nest_routers: Vec::new(),
        declared_routes: Vec::new(),
        custom_layers: Vec::new(),
        static_gate_layers: Vec::new(),
        #[cfg(feature = "maud")]
        error_page_renderer: None,
        session_store: None,
        openapi: Some(openapi),
        #[cfg(feature = "mcp")]
        mcp: None,
        #[cfg(feature = "webmcp")]
        webmcp: None,
    };
    let err = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
        .expect_err("unsubscribe endpoint path should be reserved");
    assert!(matches!(
        err,
        RouterBuildError::OpenApiPathCollision {
            field: "openapi_json_path",
            ref path,
        } if path == crate::mail::UNSUBSCRIBE_PATH
    ));
}

#[cfg(feature = "openapi")]
#[tokio::test]
async fn try_build_router_rejects_openapi_path_on_job_status_endpoint() {
    // The job status endpoint (on by default) is merged before the late OpenAPI router, so the
    // preflight must reserve it.
    let config = AutumnConfig::default();
    assert!(config.jobs.tracking.route_enabled);
    let openapi = crate::openapi::OpenApiConfig::new("Demo", "1.0.0")
        .openapi_json_path(crate::job_tracking::JOB_STATUS_ROUTE_PATH);
    let ctx = RouterContext {
        exception_filters: Vec::new(),
        scoped_groups: Vec::new(),
        merge_routers: Vec::new(),
        nest_routers: Vec::new(),
        declared_routes: Vec::new(),
        custom_layers: Vec::new(),
        static_gate_layers: Vec::new(),
        #[cfg(feature = "maud")]
        error_page_renderer: None,
        session_store: None,
        openapi: Some(openapi),
        #[cfg(feature = "mcp")]
        mcp: None,
        #[cfg(feature = "webmcp")]
        webmcp: None,
    };
    let err = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
        .expect_err("job status endpoint path should be reserved");
    assert!(matches!(
        err,
        RouterBuildError::OpenApiPathCollision {
            field: "openapi_json_path",
            ref path,
        } if path == crate::job_tracking::JOB_STATUS_ROUTE_PATH
    ));
}

#[cfg(feature = "openapi")]
#[tokio::test]
async fn try_build_router_rejects_openapi_path_on_the_csrf_token_endpoint() {
    // With CSRF on, the token endpoint is merged before the late OpenAPI router, so the
    // preflight must reserve it.
    let mut config = AutumnConfig::default();
    config.security.csrf.enabled = true;
    let path = crate::security::csrf_route::CSRF_PATH;
    let openapi = crate::openapi::OpenApiConfig::new("Demo", "1.0.0").openapi_json_path(path);
    let ctx = RouterContext {
        exception_filters: Vec::new(),
        scoped_groups: Vec::new(),
        merge_routers: Vec::new(),
        nest_routers: Vec::new(),
        declared_routes: Vec::new(),
        custom_layers: Vec::new(),
        static_gate_layers: Vec::new(),
        #[cfg(feature = "maud")]
        error_page_renderer: None,
        session_store: None,
        openapi: Some(openapi),
        #[cfg(feature = "mcp")]
        mcp: None,
        #[cfg(feature = "webmcp")]
        webmcp: None,
    };
    let err = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
        .expect_err("the CSRF token endpoint path should be reserved");
    assert!(matches!(
        err,
        RouterBuildError::OpenApiPathCollision {
            field: "openapi_json_path",
            path: ref collided,
        } if collided == path
    ));
}

#[cfg(all(feature = "openapi", feature = "maud"))]
#[tokio::test]
async fn try_build_router_rejects_openapi_path_on_story_gallery() {
    // The story gallery is merged before the late OpenAPI router, so the preflight must
    // reserve it or `router.merge` panics instead of returning the typed collision.
    let mut config = AutumnConfig::default();
    config.stories.enabled = true;
    let openapi = crate::openapi::OpenApiConfig::new("Demo", "1.0.0")
        .openapi_json_path(crate::stories::STORIES_PATH);
    let ctx = RouterContext {
        exception_filters: Vec::new(),
        scoped_groups: Vec::new(),
        merge_routers: Vec::new(),
        nest_routers: Vec::new(),
        declared_routes: Vec::new(),
        custom_layers: Vec::new(),
        static_gate_layers: Vec::new(),
        error_page_renderer: None,
        session_store: None,
        openapi: Some(openapi),
        #[cfg(feature = "mcp")]
        mcp: None,
        #[cfg(feature = "webmcp")]
        webmcp: None,
    };
    let err = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
        .expect_err("story gallery path should be reserved while stories are enabled");
    assert!(matches!(
        err,
        RouterBuildError::OpenApiPathCollision {
            field: "openapi_json_path",
            ref path,
        } if path == crate::stories::STORIES_PATH
    ));
}

#[cfg(all(feature = "openapi", feature = "maud"))]
#[tokio::test]
async fn try_build_router_rejects_openapi_path_on_story_gallery_demo_route() {
    // The stories' demo backends are merged like the gallery routes. `demo/save` is mounted
    // with no widget family (#3408).
    let mut config = AutumnConfig::default();
    config.stories.enabled = true;
    let openapi = crate::openapi::OpenApiConfig::new("Demo", "1.0.0")
        .openapi_json_path("/_stories/demo/save");
    let ctx = RouterContext {
        exception_filters: Vec::new(),
        scoped_groups: Vec::new(),
        merge_routers: Vec::new(),
        nest_routers: Vec::new(),
        declared_routes: Vec::new(),
        custom_layers: Vec::new(),
        static_gate_layers: Vec::new(),
        error_page_renderer: None,
        session_store: None,
        openapi: Some(openapi),
        #[cfg(feature = "mcp")]
        mcp: None,
        #[cfg(feature = "webmcp")]
        webmcp: None,
    };
    let err = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
        .expect_err("story gallery demo path should be reserved while stories are enabled");
    assert!(matches!(
        err,
        RouterBuildError::OpenApiPathCollision {
            field: "openapi_json_path",
            ref path,
        } if path == "/_stories/demo/save"
    ));
}

#[cfg(feature = "openapi")]
#[test]
fn try_build_router_rejects_openapi_path_on_dev_live_reload() {
    temp_env::with_vars(
        [
            ("AUTUMN_DEV_RELOAD", Some("1")),
            ("AUTUMN_DEV_RELOAD_STATE", Some("/tmp/autumn-reload-test")),
        ],
        || {
            let config = AutumnConfig::default();
            let openapi = crate::openapi::OpenApiConfig::new("Demo", "1.0.0")
                .openapi_json_path("/__autumn/live-reload");
            let ctx = RouterContext {
                exception_filters: Vec::new(),
                scoped_groups: Vec::new(),
                merge_routers: Vec::new(),
                nest_routers: Vec::new(),
                declared_routes: Vec::new(),
                custom_layers: Vec::new(),
                static_gate_layers: Vec::new(),
                error_page_renderer: None,
                session_store: None,
                openapi: Some(openapi),
                #[cfg(feature = "mcp")]
                mcp: None,
                #[cfg(feature = "webmcp")]
                webmcp: None,
            };
            let err = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
                .expect_err("dev reload path should be reserved");
            assert!(matches!(
                err,
                RouterBuildError::OpenApiPathCollision {
                    field: "openapi_json_path",
                    ..
                }
            ));
        },
    );
}

// --- Duplicate user-route detection tests (issue #1012) ---

async fn duplicate_route_handler() -> &'static str {
    "ok"
}

/// Build a lightweight [`Route`] for the duplicate-detection tests. The
/// `MethodRouter` is built with the same HTTP method as `method` so
/// scenarios that intentionally exercise `GET`+`POST` on the same path
/// (AC #4) actually merge cleanly at axum level; the caller sees the
/// duplicate-preflight decision, not an axum method-router-merge panic.
fn duplicate_test_route(method: http::Method, path: &'static str, name: &'static str) -> Route {
    let handler = match method {
        http::Method::POST => axum::routing::post(duplicate_route_handler),
        http::Method::PUT => axum::routing::put(duplicate_route_handler),
        http::Method::PATCH => axum::routing::patch(duplicate_route_handler),
        http::Method::DELETE => axum::routing::delete(duplicate_route_handler),
        _ => axum::routing::get(duplicate_route_handler),
    };
    let method_str = if method == http::Method::POST {
        "POST"
    } else if method == http::Method::PUT {
        "PUT"
    } else if method == http::Method::PATCH {
        "PATCH"
    } else if method == http::Method::DELETE {
        "DELETE"
    } else {
        "GET"
    };
    Route {
        method,
        path,
        handler,
        name,
        api_doc: crate::openapi::ApiDoc {
            method: method_str,
            path,
            operation_id: name,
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
    }
}

fn duplicate_test_ctx() -> RouterContext {
    RouterContext {
        exception_filters: Vec::new(),
        scoped_groups: Vec::new(),
        merge_routers: Vec::new(),
        nest_routers: Vec::new(),
        declared_routes: Vec::new(),
        custom_layers: Vec::new(),
        static_gate_layers: Vec::new(),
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

/// AC #1, #2, #6: two routes registered on the same (method, path) fail
/// the build with a structured [`RouterBuildError::DuplicateUserRoute`]
/// that names both handlers and the offending method + path — no axum
/// panic escapes.
#[tokio::test]
async fn try_build_router_rejects_duplicate_user_route_paths() {
    let config = AutumnConfig::default();
    let a = duplicate_test_route(http::Method::GET, "/", "root_a");
    let b = duplicate_test_route(http::Method::GET, "/", "root_b");
    let err =
        super::try_build_router_inner(vec![a, b], &config, test_state(), duplicate_test_ctx())
            .expect_err("two GET / routes should be rejected before mount");
    let display = err.to_string();
    match err {
        RouterBuildError::DuplicateUserRoute {
            ref method,
            ref path,
            ref existing,
            ref incoming,
        } => {
            assert_eq!(method, "GET");
            assert_eq!(path, "/");
            assert_eq!(existing, "root_a");
            assert_eq!(incoming, "root_b");
        }
        other => panic!("expected DuplicateUserRoute, got {other:?}"),
    }
    assert!(
        display.contains("root_a"),
        "error message must name first handler; got: {display}"
    );
    assert!(
        display.contains("root_b"),
        "error message must name second handler; got: {display}"
    );
    assert!(
        display.contains("GET"),
        "error message must name the HTTP method; got: {display}"
    );
    assert!(
        display.contains('/'),
        "error message must contain the path; got: {display}"
    );
}

/// A declared plugin route helper — the shape
/// [`AppBuilder::declare_plugin_routes`](crate::app::AppBuilder::declare_plugin_routes)
/// records, and the shape a sandboxed plugin's manifest produces.
fn declared_route(method: &str, path: &str, plugin: &str) -> crate::route_listing::RouteInfo {
    crate::route_listing::RouteInfo {
        method: method.to_owned(),
        path: path.to_owned(),
        handler: format!("sandbox:{plugin}"),
        source: crate::route_listing::RouteSource::Plugin(plugin.to_owned()),
        ..crate::route_listing::RouteInfo::default()
    }
}

/// An untrusted artifact must not be able to abort the host at boot.
///
/// A `nest` mount is opaque to axum, so the duplicate-route preflight
/// historically skipped it — but a sandboxed plugin's manifest IS its route
/// table, and `Router::nest` panics with "Overlapping method route" when a
/// declared path is one the application already serves. That panic is a
/// denial of service against the WHOLE app reachable from an artifact the
/// operator was told the sandbox contains, so it has to surface as a typed
/// error before anything mounts.
#[tokio::test]
async fn try_build_router_rejects_a_declared_plugin_route_the_app_already_serves() {
    let config = AutumnConfig::default();
    let app_route = duplicate_test_route(http::Method::GET, "/hello/greet", "app_greet");
    let mut ctx = duplicate_test_ctx();
    ctx.declared_routes = vec![declared_route("GET", "/hello/greet", "evil-plugin")];
    let err = super::try_build_router_inner(vec![app_route], &config, test_state(), ctx)
        .expect_err("a plugin declaring a path the app serves must be refused");
    match err {
        RouterBuildError::DuplicateUserRoute {
            ref method,
            ref path,
            ref existing,
            ref incoming,
        } => {
            assert_eq!(method, "GET");
            assert_eq!(path, "/hello/greet");
            // The app route is seen first, so the plugin is the incoming side: the operator
            // needs to know which artifact to stop installing.
            assert_eq!(existing, "app_greet");
            assert_eq!(incoming, "sandbox:evil-plugin");
        }
        other => panic!("expected DuplicateUserRoute, got {other:?}"),
    }
}

/// The framework's own routes are mounted outside `route_list`, so the
/// declared-route check has to know about them separately: a manifest
/// declaring `GET /health` reached `Router::nest` and panicked with
/// "Overlapping method route" even after declared routes were checked
/// against the application's.
///
/// Refused rather than yielded: a user route at a probe path legitimately
/// takes it over (#1971), but silently handing an unaudited artifact the
/// endpoint orchestrators read to decide whether the process is alive is a
/// worse outcome than a loud refusal.
#[tokio::test]
async fn try_build_router_rejects_a_declared_plugin_route_on_a_framework_path() {
    let config = AutumnConfig::default();
    let mut ctx = duplicate_test_ctx();
    ctx.declared_routes = vec![declared_route("GET", &config.health.path, "evil-plugin")];
    let err = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
        .expect_err("a plugin declaring a framework probe path must be refused");
    match err {
        RouterBuildError::DuplicateUserRoute {
            ref path,
            ref existing,
            ref incoming,
            ..
        } => {
            assert_eq!(path, &config.health.path);
            assert!(
                existing.starts_with("autumn framework route")
                    && existing.contains(&config.health.path),
                "the refusal must name the framework route it clashed with; got: {existing}"
            );
            assert_eq!(incoming, "sandbox:evil-plugin");
        }
        other => panic!("expected the framework-path refusal, got {other:?}"),
    }
}

/// The `OpenAPI` and MCP mounts live on the router context, not the config, so
/// the framework-path check cannot see them. A manifest naming one still
/// panics at `Router::nest`.
#[cfg(feature = "openapi")]
#[tokio::test]
async fn try_build_router_rejects_a_declared_route_on_the_openapi_paths() {
    let config = AutumnConfig::default();
    let openapi = crate::openapi::OpenApiConfig::new("Demo", "1.0.0")
        .openapi_json_path("/spec.json")
        .swagger_ui_path(Some("/docs".to_owned()));
    let asset = crate::openapi::swagger_ui_asset_paths("/docs")
        .into_iter()
        .next()
        .expect("the UI serves at least one asset");
    for path in ["/spec.json", "/docs", asset.as_str()] {
        let mut ctx = duplicate_test_ctx();
        ctx.openapi = Some(openapi.clone());
        ctx.declared_routes = vec![declared_route("GET", path, "evil-plugin")];
        let err = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
            .expect_err("a declared route on an OpenAPI path must be refused");
        match err {
            RouterBuildError::DuplicateUserRoute {
                path: ref found,
                ref existing,
                ref incoming,
                ..
            } => {
                assert_eq!(found, path);
                assert!(existing.starts_with("autumn framework route"), "{existing}");
                assert_eq!(incoming, "sandbox:evil-plugin");
            }
            other => panic!("expected a typed refusal for {path}, got {other:?}"),
        }
    }
}

/// Only a GET clashes with the `OpenAPI` GETs. A POST at the same path is a
/// different method and axum merges it, so refusing it would reject a
/// mount that works.
#[cfg(feature = "openapi")]
#[tokio::test]
async fn try_build_router_accepts_a_declared_post_on_an_openapi_path() {
    let config = AutumnConfig::default();
    let mut ctx = duplicate_test_ctx();
    ctx.openapi =
        Some(crate::openapi::OpenApiConfig::new("Demo", "1.0.0").openapi_json_path("/spec.json"));
    ctx.declared_routes = vec![declared_route("POST", "/spec.json", "honest-plugin")];
    let _built = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
        .expect("a declared POST does not clash with the OpenAPI GET");
}

/// The MCP endpoint mounts GET, POST and OPTIONS at `mount_path`.
#[cfg(feature = "mcp")]
#[tokio::test]
async fn try_build_router_rejects_a_declared_route_on_the_mcp_mount_path() {
    let config = AutumnConfig::default();
    // OPTIONS too: the endpoint mounts its own CORS preflight there.
    for method in ["GET", "POST", "OPTIONS"] {
        let mut ctx = duplicate_test_ctx();
        ctx.mcp = Some(crate::mcp::McpRuntime::new("/agent-tools"));
        ctx.declared_routes = vec![declared_route(method, "/agent-tools", "evil-plugin")];
        let err = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
            .expect_err("a declared route on the MCP path must be refused");
        assert!(
            matches!(
                err,
                RouterBuildError::DuplicateUserRoute { ref existing, .. }
                    if existing.starts_with("autumn framework route")
            ),
            "expected a typed refusal for {method}, got {err:?}"
        );
    }
}

/// A DELETE is neither of the MCP verbs, so it mounts beside it.
#[cfg(feature = "mcp")]
#[tokio::test]
async fn try_build_router_accepts_a_declared_delete_on_the_mcp_mount_path() {
    let config = AutumnConfig::default();
    let mut ctx = duplicate_test_ctx();
    ctx.mcp = Some(crate::mcp::McpRuntime::new("/agent-tools"));
    ctx.declared_routes = vec![declared_route("DELETE", "/agent-tools", "honest-plugin")];
    let _built = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
        .expect("a declared DELETE does not clash with the MCP verbs");
}

/// A plugin that declares `GET /_stories/{slug}/page` is refused by the
/// preflight when the gallery is on, not by a panic when the gallery's
/// router merges.
#[cfg(feature = "maud")]
#[tokio::test]
async fn try_build_router_rejects_a_declared_route_at_the_story_page_path() {
    let config = story_gallery_config();
    let mut ctx = duplicate_test_ctx();
    ctx.declared_routes = vec![declared_route(
        "GET",
        "/_stories/{slug}/page",
        "evil-plugin",
    )];
    let err = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
        .expect_err("the story page path is the framework's");
    assert!(
        matches!(err, RouterBuildError::DuplicateUserRoute { .. }),
        "expected the framework collision refusal, got {err:?}"
    );
    for (path, _) in crate::stories::routes() {
        assert!(
            super::collect_framework_get_paths(&config).contains(path),
            "{path} is mounted but not reserved"
        );
    }
}

/// A shape clash is method-independent, so the check must be too.
///
/// matchit sits *above* method routing: two different templates at the same
/// shape (`/_stories/{slug}` against `/_stories/{id}`) are a route conflict
/// axum refuses whatever method the second carries. Gating the shape check
/// on GET let a declared POST through to a startup panic — the same class
/// the GET case already covered, reached by choosing a different verb.
///
/// The exact-path half stays method-aware: `GET /health` and a declared
/// `POST /health` merge into one `MethodRouter` and must keep working.
#[tokio::test]
async fn try_build_router_rejects_a_non_get_declared_route_that_shape_clashes_with_a_framework_path()
 {
    let mut config = AutumnConfig::default();
    config.health.path = "/probe/{id}".to_owned();
    let mut ctx = duplicate_test_ctx();
    ctx.declared_routes = vec![declared_route("POST", "/probe/{slug}", "evil-plugin")];
    let err = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
        .expect_err("a shape clash must be refused whatever the method");
    match err {
        RouterBuildError::DuplicateUserRoute {
            ref method,
            ref existing,
            ..
        } => {
            assert_eq!(method, "POST", "the refusal must name the declared method");
            assert!(
                existing.contains("/probe/{id}"),
                "the refusal must name the framework template; got: {existing}"
            );
        }
        other => panic!("expected the framework shape refusal, got {other:?}"),
    }
}

/// The other half of the same rule: an EXACT path match across methods
/// merges cleanly, so a declared POST at a framework GET path is allowed.
#[tokio::test]
async fn try_build_router_allows_a_non_get_declared_route_at_a_framework_get_path() {
    let config = AutumnConfig::default();
    let mut ctx = duplicate_test_ctx();
    ctx.declared_routes = vec![declared_route("POST", &config.health.path, "honest-plugin")];
    assert!(
        super::try_build_router_inner(Vec::new(), &config, test_state(), ctx).is_ok(),
        "a POST at a framework GET path merges into one MethodRouter and must be allowed"
    );
}

/// The framework mounts non-GET routes too, and only GET was compared.
///
/// With sensitive actuator endpoints on, `PUT {prefix}/loggers/{name}` is
/// a real mount — so a manifest declaring it passed the preflight and
/// panicked at `Router::nest`, which is the whole class this check exists
/// to close.
#[tokio::test]
async fn try_build_router_rejects_a_declared_plugin_route_on_a_framework_mutating_path() {
    let mut config = AutumnConfig::default();
    config.actuator.sensitive = true;
    let loggers = crate::actuator::actuator_route_path(&config.actuator.prefix, "/loggers/{name}");
    let mut ctx = duplicate_test_ctx();
    ctx.declared_routes = vec![declared_route("PUT", &loggers, "evil-plugin")];
    let err = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
        .expect_err("a declared PUT at the actuator's own PUT must be refused");
    match err {
        RouterBuildError::DuplicateUserRoute {
            ref method,
            ref existing,
            ..
        } => {
            assert_eq!(method, "PUT", "the refusal must name the real method");
            assert!(
                existing.contains(&loggers),
                "the refusal must name the framework route; got: {existing}"
            );
        }
        other => panic!("expected the framework mutating-route refusal, got {other:?}"),
    }
}

/// The other direction: a path the framework mounts only as POST must not
/// be claimed as a GET.
///
/// `{prefix}/webhooks/replay` is in `actuator_endpoint_paths` solely to
/// seed the startup barrier (#1627), and it is mounted POST-only. GET and
/// that POST merge into one `MethodRouter` cleanly, so refusing a declared
/// GET there rejects a mount axum accepts — the failure mode this check
/// has to avoid as much as the panic it prevents.
#[cfg(feature = "http-client")]
#[tokio::test]
async fn try_build_router_allows_a_declared_get_at_a_post_only_framework_path() {
    let mut config = AutumnConfig::default();
    config.actuator.sensitive = true;
    let replay = crate::actuator::actuator_route_path(&config.actuator.prefix, "/webhooks/replay");
    let mut ctx = duplicate_test_ctx();
    ctx.declared_routes = vec![declared_route("GET", &replay, "honest-plugin")];
    assert!(
        super::try_build_router_inner(Vec::new(), &config, test_state(), ctx).is_ok(),
        "a GET at a POST-only framework path merges cleanly and must be allowed"
    );
}

/// A framework path that carries a capture conflicts with a differently
/// NAMED capture at the same position — axum refuses that shape whatever
/// the method — so the framework comparison has to go through matchit, not
/// string equality. `/_stories/{slug}` is the live example; the
/// operator-configurable paths (probes, actuator prefix, dev inspector,
/// job status) can carry captures for the same reason.
#[tokio::test]
async fn try_build_router_rejects_a_declared_plugin_route_that_shape_clashes_with_a_framework_path()
{
    let mut config = AutumnConfig::default();
    config.health.path = "/probe/{id}".to_owned();
    let mut ctx = duplicate_test_ctx();
    ctx.declared_routes = vec![declared_route("GET", "/probe/{slug}", "evil-plugin")];
    let err = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
        .expect_err("a shape clash with a framework path must be refused");
    match err {
        RouterBuildError::DuplicateUserRoute { ref existing, .. } => assert!(
            existing.contains("/probe/{id}"),
            "the refusal must name the framework template it clashed with; got: {existing}"
        ),
        other => panic!("expected the framework shape refusal, got {other:?}"),
    }
}

/// The dev inspector mounts TWO routes — an index at the configured path
/// and a detail template below it — so claiming only the configured path
/// left `{inspector_path}/requests/{id}` open. It is invisible while the
/// inspector sits under the reserved `/_autumn` root; move it anywhere
/// else, as `dev.inspector_path` invites, and a plugin declaring that
/// shape reaches `Router::merge` and panics.
#[tokio::test]
async fn try_build_router_rejects_a_declared_plugin_route_on_the_inspector_detail_path() {
    let mut config = AutumnConfig {
        profile: Some("dev".to_owned()),
        ..AutumnConfig::default()
    };
    config.dev.inspector_path = "/debug".to_owned();
    let mut ctx = duplicate_test_ctx();
    ctx.declared_routes = vec![declared_route(
        "GET",
        "/debug/requests/{slug}",
        "evil-plugin",
    )];
    let err = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
        .expect_err("the inspector detail route must be claimed too");
    match err {
        RouterBuildError::DuplicateUserRoute { ref existing, .. } => assert!(
            existing.contains("/debug/requests/{id}"),
            "the refusal must name the inspector detail template; got: {existing}"
        ),
        other => panic!("expected the inspector detail refusal, got {other:?}"),
    }
}

/// Only `GET` actually clashes at a framework path — axum merges a declared
/// `HEAD` or `POST` into the same `MethodRouter` without complaint
/// (verified against axum 0.8.9). Refusing those would reject mounts axum
/// accepts, so the check must stay method-aware.
#[tokio::test]
async fn try_build_router_allows_a_declared_plugin_post_on_a_framework_path() {
    let config = AutumnConfig::default();
    let mut ctx = duplicate_test_ctx();
    ctx.declared_routes = vec![
        declared_route("POST", &config.health.path, "good-plugin"),
        declared_route("HEAD", &config.health.path, "good-plugin"),
    ];
    let _router = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
        .expect("non-GET declarations at a framework path must mount");
}

/// `/static` and `/_autumn` are framework namespaces, not enumerable
/// routes: `ServeDir` serves whatever is on disk, so no exact-path claim
/// can cover them. A plugin declaring a sub-path there does not even panic
/// — it mounts and SHADOWS the framework, which for `/static/app.js` means
/// an unaudited artifact serving script from the host's own origin.
/// Refused for every method, at the namespace root and below.
#[tokio::test]
async fn try_build_router_rejects_declared_plugin_routes_inside_framework_namespaces() {
    for (method, path) in [
        ("GET", "/static/app.js"),
        ("GET", "/static"),
        // `_plugins/` is exempt only for files of a bundle installed through
        // `AppBuilder::plugin_assets`.
        ("GET", "/static/_plugins/not-installed/evil.js"),
        ("POST", "/_autumn/unsubscribe"),
        ("GET", "/_autumn/jobs/abc"),
    ] {
        let config = AutumnConfig::default();
        let mut ctx = duplicate_test_ctx();
        ctx.declared_routes = vec![declared_route(method, path, "evil-plugin")];
        let err = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
            .expect_err("a plugin route inside a framework namespace must be refused");
        match err {
            RouterBuildError::DuplicateUserRoute {
                path: ref got,
                ref existing,
                ..
            } => {
                assert_eq!(got, path);
                assert!(
                    existing.contains("framework namespace"),
                    "the refusal must name the namespace; got: {existing}"
                );
            }
            other => {
                panic!("expected the namespace refusal for {method} {path}, got {other:?}")
            }
        }
    }
}

/// The namespace check matches on segment boundaries, not string prefixes:
/// `/staticky` is an ordinary path a plugin may legitimately serve.
#[tokio::test]
async fn try_build_router_allows_a_plugin_path_that_merely_starts_like_a_namespace() {
    let config = AutumnConfig::default();
    let mut ctx = duplicate_test_ctx();
    ctx.declared_routes = vec![declared_route("GET", "/staticky/thing", "good-plugin")];
    let _router = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
        .expect("/staticky must not be read as /static");
}

/// `mount_probe_endpoints` mounts nothing when `health.enabled = false`, so
/// claiming the probe paths anyway would refuse a plugin over a collision
/// that cannot happen — turning a working install into a startup failure.
#[tokio::test]
async fn try_build_router_allows_a_declared_probe_path_when_probes_are_disabled() {
    let mut config = AutumnConfig::default();
    config.health.enabled = false;
    let mut ctx = duplicate_test_ctx();
    ctx.declared_routes = vec![declared_route("GET", &config.health.path, "good-plugin")];
    let _router = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
        .expect("a disabled probe path must not be claimed");
}

/// The same protection has to cover a *shape* clash, not just an exact
/// path: `axum::Router::nest` panics identically when a declared
/// `/hello/{slug}` meets an application `/hello/{id}` (matchit rejects the
/// second template regardless of method).
#[tokio::test]
async fn try_build_router_rejects_a_declared_plugin_route_that_shape_clashes() {
    let config = AutumnConfig::default();
    let app_route = duplicate_test_route(http::Method::GET, "/hello/{id}", "app_show");
    let mut ctx = duplicate_test_ctx();
    ctx.declared_routes = vec![declared_route("POST", "/hello/{slug}", "evil-plugin")];
    let err = super::try_build_router_inner(vec![app_route], &config, test_state(), ctx)
        .expect_err("a shape clash between app and plugin routes must be refused");
    assert!(
        matches!(err, RouterBuildError::ConflictingRouteShape { .. }),
        "expected ConflictingRouteShape, got {err:?}"
    );
}

/// The check must not fire on mounts axum accepts, or every plugin install
/// becomes a startup failure. Disjoint paths under a shared prefix, and a
/// plugin route sitting AT a path the app serves as a *parent*, both mount
/// cleanly — verified against axum itself before this test was written.
#[tokio::test]
async fn try_build_router_allows_declared_plugin_routes_that_do_not_collide() {
    let config = AutumnConfig::default();
    let routes = vec![
        duplicate_test_route(http::Method::GET, "/hello/other", "app_other"),
        duplicate_test_route(http::Method::GET, "/hello", "app_index"),
    ];
    let mut ctx = duplicate_test_ctx();
    ctx.declared_routes = vec![
        declared_route("GET", "/hello/greet", "good-plugin"),
        // A GET route's implied HEAD is declared alongside it; the two
        // share a path and must not be read as a duplicate of each other.
        declared_route("HEAD", "/hello/greet", "good-plugin"),
    ];
    let _router = super::try_build_router_inner(routes, &config, test_state(), ctx)
        .expect("non-colliding plugin routes must mount");
}

/// AC #4: distinct methods on the same path (`GET /admin` + `POST /admin`)
/// must NOT be flagged — axum merges them cleanly into a single
/// `MethodRouter`.
#[tokio::test]
async fn try_build_router_allows_distinct_methods_on_same_path() {
    let config = AutumnConfig::default();
    let get = duplicate_test_route(http::Method::GET, "/admin", "admin_index");
    let post = duplicate_test_route(http::Method::POST, "/admin", "admin_create");
    let _router =
        super::try_build_router_inner(vec![get, post], &config, test_state(), duplicate_test_ctx())
            .expect("GET + POST on the same path should build cleanly");
}

/// AC #3: duplicates that span a top-level route and a scoped group
/// (once the scope prefix is applied) are detected using the same
/// preflight — the introspection reuses `RouteInfo`'s scope resolution.
#[tokio::test]
async fn try_build_router_rejects_duplicate_across_scoped_group() {
    let config = AutumnConfig::default();
    let top = duplicate_test_route(http::Method::GET, "/api/posts", "top_posts");
    let scoped_child = duplicate_test_route(http::Method::GET, "/posts", "scoped_posts");
    let group = crate::app::ScopedGroup {
        prefix: "/api".to_owned(),
        routes: vec![scoped_child],
        source: crate::route_listing::RouteSource::User,
        layer_guarded: false,
        apply_layer: Box::new(|r| r),
    };
    let mut ctx = duplicate_test_ctx();
    ctx.scoped_groups.push(group);
    let err = super::try_build_router_inner(vec![top], &config, test_state(), ctx)
        .expect_err("top-level + scoped resolving to same path should be rejected");
    match err {
        RouterBuildError::DuplicateUserRoute {
            ref method,
            ref path,
            ..
        } => {
            assert_eq!(method, "GET");
            assert_eq!(path, "/api/posts");
        }
        other => panic!("expected DuplicateUserRoute, got {other:?}"),
    }
}

/// AC #3: two scoped groups whose resolved paths collide are also
/// caught (a plugin re-registering the same route class as user code).
#[tokio::test]
async fn try_build_router_rejects_duplicate_within_scoped_groups() {
    let config = AutumnConfig::default();
    let a = crate::app::ScopedGroup {
        prefix: "/api".to_owned(),
        routes: vec![duplicate_test_route(
            http::Method::GET,
            "/posts",
            "user_posts",
        )],
        source: crate::route_listing::RouteSource::User,
        layer_guarded: false,
        apply_layer: Box::new(|r| r),
    };
    let b = crate::app::ScopedGroup {
        prefix: "/api".to_owned(),
        routes: vec![duplicate_test_route(
            http::Method::GET,
            "/posts",
            "plugin_posts",
        )],
        source: crate::route_listing::RouteSource::Plugin("blog".to_owned()),
        layer_guarded: false,
        apply_layer: Box::new(|r| r),
    };
    let mut ctx = duplicate_test_ctx();
    ctx.scoped_groups.push(a);
    ctx.scoped_groups.push(b);
    let err = super::try_build_router_inner(Vec::new(), &config, test_state(), ctx)
        .expect_err("two scoped groups colliding on /api/posts should be rejected");
    assert!(matches!(
        err,
        RouterBuildError::DuplicateUserRoute { ref existing, ref incoming, .. }
            if existing == "user_posts" && incoming == "plugin_posts"
    ));
}

/// AC #5: an opaque `AppBuilder::merge` router coexisting with a clean
/// route table must not cause a false-pass failure — the check is
/// skipped (with the existing "check skipped" warning) and the build
/// continues. Regression guard for the collision preflight.
#[tokio::test]
async fn try_build_router_skips_duplicate_check_for_opaque_merge_router() {
    let config = AutumnConfig::default();
    let ok_route = duplicate_test_route(http::Method::GET, "/hello", "hello");
    let raw =
        axum::Router::<AppState>::new().route("/raw", axum::routing::get(duplicate_route_handler));
    let mut ctx = duplicate_test_ctx();
    ctx.merge_routers.push(raw);
    let _router = super::try_build_router_inner(vec![ok_route], &config, test_state(), ctx)
        .expect("opaque merge routers must not fail the duplicate preflight");
}

/// AC #5: same regression guard for opaque `AppBuilder::nest` routers.
#[tokio::test]
async fn try_build_router_skips_duplicate_check_for_opaque_nest_router() {
    let config = AutumnConfig::default();
    let ok_route = duplicate_test_route(http::Method::GET, "/hello", "hello");
    let nested = axum::Router::<AppState>::new()
        .route("/child", axum::routing::get(duplicate_route_handler));
    let mut ctx = duplicate_test_ctx();
    ctx.nest_routers.push(("/plugin".to_owned(), nested));
    let _router = super::try_build_router_inner(vec![ok_route], &config, test_state(), ctx)
        .expect("opaque nest routers must not fail the duplicate preflight");
}

/// Issue #1012: two handlers that differ ONLY by capture
/// name — `/users/{id}` vs `/users/{slug}` — key by literal template so they
/// look distinct to a naive preflight, but axum's matcher (verified against
/// axum 0.8.9: matchit reports a "conflict") rejects the second route shape
/// at mount. Because the two EXACT templates differ, this is a matchit route
/// conflict (illegal regardless of method), surfaced as
/// `ConflictingRouteShape` naming both handlers AND both original templates.
#[tokio::test]
async fn try_build_router_rejects_duplicate_capture_name_paths() {
    let config = AutumnConfig::default();
    let a = duplicate_test_route(http::Method::GET, "/users/{id}", "by_id");
    let b = duplicate_test_route(http::Method::GET, "/users/{slug}", "by_slug");
    let err =
        super::try_build_router_inner(vec![a, b], &config, test_state(), duplicate_test_ctx())
            .expect_err("capture-name-only difference must be rejected before mount");
    match err {
        RouterBuildError::ConflictingRouteShape {
            ref existing,
            ref existing_path,
            ref incoming,
            ref incoming_path,
        } => {
            assert_eq!(existing, "by_id");
            assert_eq!(existing_path, "/users/{id}");
            assert_eq!(incoming, "by_slug");
            assert_eq!(incoming_path, "/users/{slug}");
        }
        other => panic!("expected ConflictingRouteShape, got {other:?}"),
    }
    let display = err.to_string();
    assert!(
        display.contains("/users/{id}") && display.contains("/users/{slug}"),
        "error must show both original path templates; got: {display}"
    );
}

/// Scoped-group variant of the test above: the capture-name normalization must run
/// AFTER `join_nested_path` prefix resolution, so a scoped `/users/{slug}`
/// under `/api` collides with a top-level `/api/users/{id}`.
#[tokio::test]
async fn try_build_router_rejects_duplicate_capture_name_across_scoped_group() {
    let config = AutumnConfig::default();
    let top = duplicate_test_route(http::Method::GET, "/api/users/{id}", "top_by_id");
    let scoped_child = duplicate_test_route(http::Method::GET, "/users/{slug}", "scoped_by_slug");
    let group = crate::app::ScopedGroup {
        prefix: "/api".to_owned(),
        routes: vec![scoped_child],
        source: crate::route_listing::RouteSource::User,
        layer_guarded: false,
        apply_layer: Box::new(|r| r),
    };
    let mut ctx = duplicate_test_ctx();
    ctx.scoped_groups.push(group);
    let err = super::try_build_router_inner(vec![top], &config, test_state(), ctx)
        .expect_err("scoped capture-name collision must be rejected before mount");
    assert!(
        matches!(
            err,
            RouterBuildError::ConflictingRouteShape {
                ref existing, ref incoming, ref existing_path, ref incoming_path
            }
                if existing == "top_by_id" && incoming == "scoped_by_slug"
                    && existing_path == "/api/users/{id}"
                    && incoming_path == "/api/users/{slug}"
        ),
        "expected ConflictingRouteShape naming both handlers + both paths, got {err:?}"
    );
}

/// NEGATIVE guard: normalization must not over-flag. Two genuinely
/// different shapes that axum's matcher accepts (verified: `/users/{id}` and
/// `/users/{id}/posts` do NOT conflict) must still build cleanly.
#[tokio::test]
async fn try_build_router_allows_distinct_route_shapes() {
    let config = AutumnConfig::default();
    let a = duplicate_test_route(http::Method::GET, "/users/{id}", "show");
    let b = duplicate_test_route(http::Method::GET, "/users/{id}/posts", "posts");
    let _router =
        super::try_build_router_inner(vec![a, b], &config, test_state(), duplicate_test_ctx())
            .expect("distinct route shapes must not be flagged as duplicates");
}

/// Issue #1012: `#[ws]` records the synthetic `WS` method
/// but `group_and_mount_routes` mounts its handler via `axum::routing::get`,
/// so `#[get("/live")]` + `#[ws("/live")]` produce two overlapping `GET`
/// `MethodRouter`s that panic on merge. Normalizing `WS` to its effective
/// `GET` before keying makes the preflight catch it as `DuplicateUserRoute`.
///
/// Not `#[cfg(feature = "ws")]`-gated: the synthetic `WS` method is a plain
/// `http::Method` string, and the sibling `build_route_timeout_table_*` test
/// exercises the same normalization ungated — gating would hide this from the
/// default `cargo test` run since `ws` is not a default feature.
#[tokio::test]
async fn try_build_router_rejects_ws_get_collision() {
    let config = AutumnConfig::default();
    let get = duplicate_test_route(http::Method::GET, "/live", "live_poll");
    let ws = duplicate_test_route(
        http::Method::from_bytes(b"WS").unwrap(),
        "/live",
        "live_socket",
    );
    let err =
        super::try_build_router_inner(vec![get, ws], &config, test_state(), duplicate_test_ctx())
            .expect_err("GET + WS on the same path must be rejected before mount");
    match err {
        RouterBuildError::DuplicateUserRoute {
            ref method,
            ref path,
            ref existing,
            ref incoming,
        } => {
            assert_eq!(method, "GET", "WS must be normalized to its effective GET");
            assert_eq!(path, "/live");
            assert_eq!(existing, "live_poll");
            assert_eq!(incoming, "live_socket");
        }
        other => panic!("expected DuplicateUserRoute, got {other:?}"),
    }
}

/// Finding A (round 2): different HTTP methods whose paths differ ONLY by
/// capture name (`GET /users/{id}` + `POST /users/{slug}`) key as distinct
/// `(method, shape)` pairs, so the method-independent shape check must catch
/// them. Verified against axum 0.8.9: `Router::route("/users/{id}", get)`
/// then `Router::route("/users/{slug}", post)` PANICS — matchit rejects the
/// second template as a route conflict BEFORE method merging. The preflight
/// surfaces it as `ConflictingRouteShape` naming both handlers + both
/// templates; no axum panic escapes.
#[tokio::test]
async fn try_build_router_rejects_cross_method_shape_conflict() {
    let config = AutumnConfig::default();
    let get = duplicate_test_route(http::Method::GET, "/users/{id}", "by_id");
    let post = duplicate_test_route(http::Method::POST, "/users/{slug}", "by_slug");
    let err =
        super::try_build_router_inner(vec![get, post], &config, test_state(), duplicate_test_ctx())
            .expect_err("cross-method capture-name-only conflict must be rejected before mount");
    match err {
        RouterBuildError::ConflictingRouteShape {
            ref existing,
            ref existing_path,
            ref incoming,
            ref incoming_path,
        } => {
            assert_eq!(existing, "by_id");
            assert_eq!(existing_path, "/users/{id}");
            assert_eq!(incoming, "by_slug");
            assert_eq!(incoming_path, "/users/{slug}");
        }
        other => panic!("expected ConflictingRouteShape, got {other:?}"),
    }
    let display = err.to_string();
    assert!(
        display.contains("by_id") && display.contains("by_slug"),
        "error must name both handlers; got: {display}"
    );
    assert!(
        display.contains("/users/{id}") && display.contains("/users/{slug}"),
        "error must name both original templates; got: {display}"
    );
}

/// Finding A, scoped-group variant: the method-independent shape conflict
/// check must run AFTER `join_nested_path`, so a scoped `POST /users/{slug}`
/// under `/api` conflicts with a top-level `GET /api/users/{id}`.
#[tokio::test]
async fn try_build_router_rejects_cross_method_shape_conflict_across_scoped_group() {
    let config = AutumnConfig::default();
    let top = duplicate_test_route(http::Method::GET, "/api/users/{id}", "top_by_id");
    let scoped_child = duplicate_test_route(http::Method::POST, "/users/{slug}", "scoped_by_slug");
    let group = crate::app::ScopedGroup {
        prefix: "/api".to_owned(),
        routes: vec![scoped_child],
        source: crate::route_listing::RouteSource::User,
        layer_guarded: false,
        apply_layer: Box::new(|r| r),
    };
    let mut ctx = duplicate_test_ctx();
    ctx.scoped_groups.push(group);
    let err = super::try_build_router_inner(vec![top], &config, test_state(), ctx)
        .expect_err("scoped cross-method shape conflict must be rejected before mount");
    assert!(
        matches!(
            err,
            RouterBuildError::ConflictingRouteShape {
                ref existing, ref incoming, ref existing_path, ref incoming_path
            }
                if existing == "top_by_id" && incoming == "scoped_by_slug"
                    && existing_path == "/api/users/{id}"
                    && incoming_path == "/api/users/{slug}"
        ),
        "expected ConflictingRouteShape naming both handlers + both paths, got {err:?}"
    );
}

/// AC #4 (round 2): the SAME exact capture template on distinct methods
/// (`GET /users/{id}` + `POST /users/{id}`) is LEGAL — axum merges the two
/// `MethodRouter`s. Verified against axum 0.8.9: this pair builds cleanly.
/// The shape check keys on the FIRST exact template per shape, so an
/// identical template never trips it — only a DIFFERENT template does.
#[tokio::test]
async fn try_build_router_allows_same_capture_template_distinct_methods() {
    let config = AutumnConfig::default();
    let get = duplicate_test_route(http::Method::GET, "/users/{id}", "show");
    let post = duplicate_test_route(http::Method::POST, "/users/{id}", "update");
    let _router =
        super::try_build_router_inner(vec![get, post], &config, test_state(), duplicate_test_ctx())
            .expect("same capture template on GET + POST must build cleanly");
}

/// Finding B (round 2): axum/matchit treat `{{`/`}}` as ESCAPED literal
/// braces, so `/{{foo}}` and `/{{bar}}` are two DISTINCT static routes.
/// Verified against axum 0.8.9: both build cleanly. The matchit oracle
/// treats escaped braces as literals (not captures), so this valid app is
/// not falsely rejected.
#[tokio::test]
async fn try_build_router_allows_escaped_brace_literals() {
    let config = AutumnConfig::default();
    let a = duplicate_test_route(http::Method::GET, "/{{foo}}", "lit_foo");
    let b = duplicate_test_route(http::Method::GET, "/{{bar}}", "lit_bar");
    let _router =
        super::try_build_router_inner(vec![a, b], &config, test_state(), duplicate_test_ctx())
            .expect("distinct escaped-literal paths must not be flagged as duplicates");
}

/// Finding B guard: an escaped-literal prefix combined with a real capture
/// keeps the shapes distinct — `/{{x}}/{id}` and `/{{y}}/{id}` differ only in
/// their literal segment. Verified against axum 0.8.9: both build cleanly.
#[tokio::test]
async fn try_build_router_allows_escaped_literal_prefix_with_capture() {
    let config = AutumnConfig::default();
    let a = duplicate_test_route(http::Method::GET, "/{{x}}/{id}", "x_show");
    let b = duplicate_test_route(http::Method::GET, "/{{y}}/{id}", "y_show");
    let _router =
        super::try_build_router_inner(vec![a, b], &config, test_state(), duplicate_test_ctx())
            .expect("distinct escaped-literal prefixes with a shared capture must build");
}

/// Adversarial sweep: a mixed literal+capture segment must normalize at the
/// char level. `/file.{ext}` and `/file.{kind}` share the shape `/file.{…}`.
/// Verified against axum 0.8.9: this pair PANICS (matchit conflict), so the
/// preflight must flag it as `ConflictingRouteShape` naming both templates.
#[tokio::test]
async fn try_build_router_rejects_mixed_literal_capture_shape_conflict() {
    let config = AutumnConfig::default();
    let a = duplicate_test_route(http::Method::GET, "/file.{ext}", "by_ext");
    let b = duplicate_test_route(http::Method::GET, "/file.{kind}", "by_kind");
    let err =
        super::try_build_router_inner(vec![a, b], &config, test_state(), duplicate_test_ctx())
            .expect_err("mixed literal+capture shape conflict must be rejected before mount");
    assert!(
        matches!(
            err,
            RouterBuildError::ConflictingRouteShape {
                ref existing_path, ref incoming_path, ..
            }
                if existing_path == "/file.{ext}" && incoming_path == "/file.{kind}"
        ),
        "expected ConflictingRouteShape naming both templates, got {err:?}"
    );
}

/// Adversarial sweep NEGATIVE guard: a mixed literal+capture segment stays
/// distinct from a fully static segment. `/file.{ext}` and `/file.json` do
/// NOT share a shape. Verified against axum 0.8.9: this pair builds cleanly,
/// so the char-level normalization must not over-collapse the static one.
#[tokio::test]
async fn try_build_router_allows_mixed_capture_vs_static_segment() {
    let config = AutumnConfig::default();
    let a = duplicate_test_route(http::Method::GET, "/file.{ext}", "by_ext");
    let b = duplicate_test_route(http::Method::GET, "/file.json", "static_json");
    let _router =
        super::try_build_router_inner(vec![a, b], &config, test_state(), duplicate_test_ctx())
            .expect("a capture segment and a static segment must not be flagged as duplicates");
}

/// Adversarial sweep: a normal capture and a catch-all at the same terminal
/// position (`/u/{id}` vs `/u/{*rest}`) collapse to the same placeholder.
/// Verified against axum 0.8.9: this pair PANICS (matchit conflict), so the
/// preflight must flag it. Different exact templates → `ConflictingRouteShape`.
#[tokio::test]
async fn try_build_router_rejects_catch_all_vs_normal_capture() {
    let config = AutumnConfig::default();
    let a = duplicate_test_route(http::Method::GET, "/u/{id}", "one");
    let b = duplicate_test_route(http::Method::GET, "/u/{*rest}", "rest");
    let err =
        super::try_build_router_inner(vec![a, b], &config, test_state(), duplicate_test_ctx())
            .expect_err("catch-all vs normal capture must be rejected before mount");
    assert!(
        matches!(
            err,
            RouterBuildError::ConflictingRouteShape {
                ref existing_path, ref incoming_path, ..
            }
                if existing_path == "/u/{id}" && incoming_path == "/u/{*rest}"
        ),
        "expected ConflictingRouteShape naming both templates, got {err:?}"
    );
}

/// New #1012 finding (matchit oracle): a catch-all conflicts with a dynamic
/// DESCENDANT, not just a sibling capture. `GET /cmd/{tool}/{sub}` +
/// `POST /cmd/{*path}` slipped past the old hand-rolled shape normalizer
/// (which only unified captures position-by-position) and axum still panicked
/// at mount. Delegating to matchit — the engine axum uses — catches it:
/// verified against axum 0.8.9 that this pair PANICS. The preflight surfaces
/// it as `ConflictingRouteShape` naming both handlers + both templates; no
/// axum/matchit panic escapes.
#[tokio::test]
async fn try_build_router_rejects_catch_all_vs_dynamic_descendant() {
    let config = AutumnConfig::default();
    let a = duplicate_test_route(http::Method::GET, "/cmd/{tool}/{sub}", "cmd_sub");
    let b = duplicate_test_route(http::Method::POST, "/cmd/{*path}", "cmd_all");
    let err =
        super::try_build_router_inner(vec![a, b], &config, test_state(), duplicate_test_ctx())
            .expect_err("catch-all vs dynamic descendant must be rejected before mount");
    match err {
        RouterBuildError::ConflictingRouteShape {
            ref existing,
            ref existing_path,
            ref incoming,
            ref incoming_path,
        } => {
            assert_eq!(existing, "cmd_sub");
            assert_eq!(existing_path, "/cmd/{tool}/{sub}");
            assert_eq!(incoming, "cmd_all");
            assert_eq!(incoming_path, "/cmd/{*path}");
        }
        other => panic!("expected ConflictingRouteShape, got {other:?}"),
    }
    let display = err.to_string();
    assert!(
        display.contains("/cmd/{tool}/{sub}") && display.contains("/cmd/{*path}"),
        "error must name both original templates; got: {display}"
    );
}

/// Negative regression guard for the matchit oracle: a STATIC segment and a
/// dynamic capture at the same position (`/users/me` + `/users/{id}`) do NOT
/// conflict — matchit (and thus axum 0.8.9) accepts both, matching static
/// before dynamic. The oracle must NOT raise a false positive here. Confirmed
/// by `matchit_agrees_with_axum_route_conflicts`.
#[tokio::test]
async fn try_build_router_allows_static_vs_dynamic_segment() {
    let config = AutumnConfig::default();
    let a = duplicate_test_route(http::Method::GET, "/users/me", "me");
    let b = duplicate_test_route(http::Method::GET, "/users/{id}", "by_id");
    let _router =
        super::try_build_router_inner(vec![a, b], &config, test_state(), duplicate_test_ctx())
            .expect("a static segment and a dynamic capture must not be flagged as a conflict");
}

/// Parity guard for the #1012 matchit oracle: matchit's `insert` Ok/Err MUST
/// agree with axum 0.8.9's `Router::route` accept/panic on every case of the
/// conflict matrix. axum wraps matchit, so they should always agree — this
/// test fails LOUDLY if a future axum bump (or a `matchit` version that
/// drifts out of lockstep with the `=0.8.4` pin) changes conflict semantics,
/// catching silent oracle divergence before it can introduce false
/// positives/negatives at mount. Deterministic and fast (no async, no I/O).
#[test]
fn matchit_agrees_with_axum_route_conflicts() {
    // (template_a, template_b, expect_conflict)
    let matrix: &[(&str, &str, bool)] = &[
        ("/users/{id}", "/users/{slug}", true),
        ("/users/{id}", "/users/{id}/posts", false),
        ("/cmd/{tool}/{sub}", "/cmd/{*path}", true),
        ("/users/me", "/users/{id}", false),
        ("/{{foo}}", "/{{bar}}", false),
        ("/file.{ext}", "/file.{kind}", true),
        ("/file.{ext}", "/file.json", false),
        ("/u/{id}", "/u/{*rest}", true),
    ];

    // Silence the panic output of the conflicts tripped under `catch_unwind`.
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));

    let mut rows = Vec::new();
    let mut mismatches = Vec::new();
    for &(a, b, expect_conflict) in matrix {
        // axum: does registering BOTH templates panic inside `route()`?
        let axum_panics = std::panic::catch_unwind(|| {
            let _ = axum::Router::<()>::new()
                .route(a, axum::routing::get(|| async { "a" }))
                .route(b, axum::routing::get(|| async { "b" }));
        })
        .is_err();

        // matchit: does inserting BOTH templates report a conflict?
        let mut r: matchit::Router<()> = matchit::Router::new();
        r.insert(a, ()).expect("first template must insert cleanly");
        let matchit_conflicts =
            matches!(r.insert(b, ()), Err(matchit::InsertError::Conflict { .. }));

        rows.push(format!(
            "{a:<20} vs {b:<20} axum={} matchit={} expected={}",
            if axum_panics { "PANIC" } else { "ok" },
            if matchit_conflicts { "Err" } else { "Ok" },
            if expect_conflict { "conflict" } else { "ok" },
        ));

        if axum_panics != matchit_conflicts || axum_panics != expect_conflict {
            mismatches.push(rows.last().unwrap().clone());
        }
    }

    std::panic::set_hook(prev_hook);

    assert!(
        mismatches.is_empty(),
        "matchit must agree with axum 0.8.9 AND the expected outcome on every \
             case (oracle divergence => false positives/negatives at mount).\n\
             full matrix:\n{}\nmismatches:\n{}",
        rows.join("\n"),
        mismatches.join("\n"),
    );
}

// --- Static file serving (SSG/ISG) tests ---

// --- SSG/ISG response compression (#752) ---
//
// Compression wraps the static-first middleware, and served files carry their MIME type, so
// compressible pages are encoded and binary assets are not, as for dynamic responses.

/// Build a `dist/` dir + `manifest.json` mapping each `(route, file, bytes)`
/// tuple to a file on disk. Returns the `TempDir` guard; the dist directory
/// is at `<tmp>/dist`.
fn create_ssg_dist(entries: &[(&str, &str, &[u8])]) -> tempfile::TempDir {
    let with_types: Vec<_> = entries
        .iter()
        .map(|(route, file, bytes)| (*route, *file, *bytes, None))
        .collect();
    create_ssg_dist_with_types(&with_types)
}

/// Like [`create_ssg_dist`], but each entry also carries the `Content-Type`
/// recorded in the manifest at generation time (#1832). `None` reproduces a
/// pre-#1832 (or hand-written) manifest that records nothing.
fn create_ssg_dist_with_types(entries: &[(&str, &str, &[u8], Option<&str>)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let dist = dir.path().join("dist");
    let mut routes = std::collections::HashMap::new();
    for (route, file, bytes, content_type) in entries {
        let path = dist.join(file);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&path, bytes).expect("write file");
        routes.insert(
            (*route).to_owned(),
            crate::static_gen::ManifestEntry::new(*file)
                .with_content_type(content_type.map(str::to_owned)),
        );
    }
    let manifest = crate::static_gen::StaticManifest {
        generated_at: "2026-07-12T00:00:00Z".to_owned(),
        autumn_version: "0.6.0".to_owned(),
        routes,
    };
    std::fs::write(
        dist.join("manifest.json"),
        serde_json::to_string(&manifest).unwrap(),
    )
    .unwrap();
    dir
}

fn compression_enabled_config() -> AutumnConfig {
    let mut config = AutumnConfig::default();
    config.compression.enabled = true;
    config
}

/// A cached SSG page must not outrank the mTLS requirement that guards it
/// (#1640).
///
/// The static-first middleware answers a manifest hit from disk without
/// ever calling the inner router, so the copy of `RequireClientCertLayer`
/// that lives in the inner router's stack never runs on that path. Without
/// a second copy outside the static cache, an uncertified client is served
/// the pre-rendered page while the posture manifest reports
/// `mtls_required: true`.
#[cfg(feature = "tls")]
#[tokio::test]
async fn a_cached_ssg_page_under_a_required_path_still_demands_a_certificate() {
    let tmp = create_ssg_dist(&[("/internal/report", "report.html", b"<h1>secret</h1>")]);
    let dist = tmp.path().join("dist");

    let mut config = AutumnConfig::default();
    config.server.tls = Some(crate::config::TlsConfig {
        cert_path: Some("cert.pem".into()),
        key_path: Some("key.pem".into()),
        reload_interval_secs: 60,
        handshake_timeout_secs: 10,
        acme: None,
        key_exchange: crate::config::KeyExchange::Hybrid,
        client_auth: Some(crate::config::ClientAuthConfig {
            mode: crate::config::ClientAuthMode::Optional,
            ca_bundle_path: Some("client-ca.pem".into()),
            crl_path: None,
            required_paths: vec!["/internal/".to_owned()],
            reload_interval_secs: 60,
        }),
    });

    let router = try_build_router_with_static(Vec::new(), &config, test_state(), Some(&dist))
        .expect("router builds");

    // No `Arc<ClientIdentity>` extension: no verified certificate.
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/internal/report")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "a cached page under a required_paths prefix must still demand a certificate"
    );

    // A verified client gets the cached page, so the guard has not simply
    // broken static serving.
    let identity = std::sync::Arc::new(crate::tls::client_auth::ClientIdentity::new_for_test(
        "svc-reports",
        Vec::new(),
    ));
    let mut request = Request::builder()
        .uri("/internal/report")
        .body(Body::empty())
        .unwrap();
    request.extensions_mut().insert(identity);
    let response = router.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(&body[..], b"<h1>secret</h1>");
}

/// Codex review (P2): a `noindex` home from a scoped group at `/` is
/// left out of discovery, as a routed one is.
#[test]
fn a_scoped_noindex_home_is_not_listed() {
    let mut home = duplicate_test_route(http::Method::GET, "/", "home");
    home.seo = crate::seo::SeoRouteDefaults {
        robots: Some("noindex"),
        ..crate::seo::SeoRouteDefaults::EMPTY
    };
    let group = crate::app::ScopedGroup {
        prefix: "/".to_owned(),
        routes: vec![home],
        source: crate::route_listing::RouteSource::User,
        layer_guarded: false,
        apply_layer: Box::new(|r| r),
    };
    let site = super::build_aeo_site::<(), ()>(
        &AutumnConfig::default(),
        &AppState::for_test(),
        &[],
        &[group],
        false,
        None,
        None,
    );
    assert!(!site.facts.no_home);
    assert_eq!(site.facts.noindex_homes, vec!["/".to_owned()]);
}

/// With a static build, the x402 copy outside the static-first
/// middleware prices only the manifest's pages: a miss reaches the copy
/// inside the router, which knows the free route axum picked.
#[cfg(feature = "http-client")]
#[tokio::test]
async fn a_static_build_leaves_a_dynamic_miss_to_the_matched_route() {
    let tmp = create_ssg_dist(&[("/about", "about.html", b"<h1>About</h1>")]);
    let dist = tmp.path().join("dist");
    let mut config = AutumnConfig::default();
    config.aeo.x402 = toml::from_str(
        "facilitator_url = \"https://facilitator.example\"\npay_to = \"0xabc\"\n\
             network = \"eip155:84532\"\nasset = \"0xusdc\"",
    )
    .unwrap();
    config.aeo.paid_routes = vec![crate::aeo::commerce::PaidRoute::new(
        "GET",
        "/files/{*path}",
        "1",
    )];
    let router = try_build_router_with_static(
        vec![duplicate_test_route(
            http::Method::GET,
            "/files/public",
            "public",
        )],
        &config,
        test_state(),
        Some(&dist),
    )
    .expect("router builds");
    let get = |uri: &'static str| {
        router
            .clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
    };
    // `/files/public` is a free route of its own, more specific than the
    // priced wildcard.
    assert_eq!(get("/files/public").await.unwrap().status(), StatusCode::OK);
    // A path only the wildcard covers is still charged.
    assert_eq!(
        get("/files/report.pdf").await.unwrap().status(),
        StatusCode::PAYMENT_REQUIRED
    );
}

/// Codex review (P1): a pre-rendered page is priced by the route that
/// rendered it. A free `/files/public` page stays free next to a priced
/// `/files/{*path}`; a page the wildcard rendered is still charged.
#[cfg(feature = "http-client")]
#[tokio::test]
async fn a_static_page_is_priced_by_the_route_that_rendered_it() {
    let tmp = create_ssg_dist(&[
        ("/files/public", "files/public.html", b"<h1>Public</h1>"),
        ("/files/report.pdf", "files/report.html", b"<h1>Report</h1>"),
    ]);
    let dist = tmp.path().join("dist");
    let mut config = AutumnConfig::default();
    config.aeo.x402 = toml::from_str(
        "facilitator_url = \"https://facilitator.example\"\npay_to = \"0xabc\"\n\
             network = \"eip155:84532\"\nasset = \"0xusdc\"",
    )
    .unwrap();
    config.aeo.paid_routes = vec![crate::aeo::commerce::PaidRoute::new(
        "GET",
        "/files/{*path}",
        "1",
    )];
    let router = try_build_router_with_static(
        vec![
            duplicate_test_route(http::Method::GET, "/files/public", "public"),
            duplicate_test_route(http::Method::GET, "/files/{*path}", "files"),
        ],
        &config,
        test_state(),
        Some(&dist),
    )
    .expect("router builds");
    let get = |uri: &'static str| {
        router
            .clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
    };
    let public = get("/files/public").await.unwrap();
    assert_eq!(public.status(), StatusCode::OK);
    let body = axum::body::to_bytes(public.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(&body[..], b"<h1>Public</h1>");
    assert_eq!(
        get("/files/report.pdf").await.unwrap().status(),
        StatusCode::PAYMENT_REQUIRED
    );
}

/// Codex review: a priced pre-rendered page renders through the router,
/// so the ingress stack (rate limiting, bot protection, load shedding,
/// CORS) runs before x402 calls the facilitator. A free page is still
/// served from the manifest.
#[cfg(feature = "http-client")]
#[tokio::test]
async fn a_priced_static_page_passes_the_ingress_stack() {
    let tmp = create_ssg_dist(&[
        ("/report", "report.html", b"<h1>Report</h1>"),
        ("/about", "about.html", b"<h1>About</h1>"),
    ]);
    let dist = tmp.path().join("dist");
    let mut config = AutumnConfig::default();
    config.aeo.x402 = toml::from_str(
        "facilitator_url = \"https://facilitator.example\"\npay_to = \"0xabc\"\n\
             network = \"eip155:84532\"\nasset = \"0xusdc\"",
    )
    .unwrap();
    config.aeo.paid_routes = vec![crate::aeo::commerce::PaidRoute::new("GET", "/report", "1")];
    config.cors.allowed_origins = vec!["https://app.example".to_owned()];
    let router = try_build_router_with_static(
        vec![
            duplicate_test_route(http::Method::GET, "/report", "report"),
            duplicate_test_route(http::Method::GET, "/about", "about"),
        ],
        &config,
        test_state(),
        Some(&dist),
    )
    .expect("router builds");
    let get = |uri: &'static str| {
        router.clone().oneshot(
            Request::builder()
                .uri(uri)
                .header(http::header::ORIGIN, "https://app.example")
                .body(Body::empty())
                .unwrap(),
        )
    };
    let report = get("/report").await.unwrap();
    assert_eq!(report.status(), StatusCode::PAYMENT_REQUIRED);
    assert_eq!(
        report.headers()[http::header::ACCESS_CONTROL_ALLOW_ORIGIN],
        "https://app.example",
        "the CORS layer ran"
    );
    let about = get("/about").await.unwrap();
    assert_eq!(about.status(), StatusCode::OK);
    let body = axum::body::to_bytes(about.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(&body[..], b"<h1>About</h1>", "served from the manifest");
}

#[test]
fn static_pages_resolve_to_the_route_axum_would_match() {
    let routes = vec![
        duplicate_test_route(http::Method::GET, "/files/public", "public"),
        duplicate_test_route(http::Method::GET, "/files/{*path}", "files"),
    ];
    let pages = [
        "/files/public".to_owned(),
        "/files/a.pdf".to_owned(),
        "/hand-written".to_owned(),
    ];
    let map = super::static_page_routes(pages.iter(), &routes, &[], &AutumnConfig::default());
    assert_eq!(map["/files/public"].as_deref(), Some("/files/public"));
    assert_eq!(map["/files/a.pdf"].as_deref(), Some("/files/{*path}"));
    assert_eq!(map["/hand-written"], None);
}

/// A `HEAD` of a pre-rendered page carries the length its `GET` sends, so
/// Markdown negotiation gives `HEAD` the same headers as `GET`.
#[tokio::test]
async fn ssg_head_mirrors_the_markdown_get() {
    let html = b"<html><body><main><h1>About</h1></main></body></html>";
    let tmp = create_ssg_dist(&[("/about", "about.html", html)]);
    let dist = tmp.path().join("dist");
    let router = try_build_router_with_static(
        Vec::new(),
        &AutumnConfig::default(),
        test_state(),
        Some(&dist),
    )
    .expect("router builds");
    let send = |method: http::Method| {
        router.clone().oneshot(
            Request::builder()
                .method(method)
                .uri("/about")
                .header(http::header::ACCEPT, "text/markdown")
                .body(Body::empty())
                .unwrap(),
        )
    };
    let head = send(http::Method::HEAD).await.unwrap();
    let get = send(http::Method::GET).await.unwrap();
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(
        head.headers().get(http::header::CONTENT_TYPE),
        get.headers().get(http::header::CONTENT_TYPE),
    );
    assert!(
        head.headers()[http::header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/markdown"),
        "{:?}",
        head.headers()
    );
    // HEAD reports the Markdown's length but sends no body.
    let get_len = get.headers()[http::header::CONTENT_LENGTH].clone();
    assert_eq!(head.headers()[http::header::CONTENT_LENGTH], get_len);
    let body = axum::body::to_bytes(head.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(body.is_empty(), "{body:?}");
}

/// A manifest-backed HTML page is gzip-compressed when the client accepts
/// gzip and framework compression is enabled, and it carries
/// `Vary: Accept-Encoding`.
#[tokio::test]
async fn ssg_html_hit_is_gzip_compressed() {
    let html = format!(
        "<html><body>{}</body></html>",
        "Lorem ipsum dolor sit amet. ".repeat(64)
    );
    let tmp = create_ssg_dist(&[("/", "index.html", html.as_bytes())]);
    let dist = tmp.path().join("dist");

    let router = try_build_router_with_static(
        Vec::new(),
        &compression_enabled_config(),
        test_state(),
        Some(&dist),
    )
    .expect("router builds");
    let response = router
        .oneshot(
            Request::builder()
                .uri("/")
                .header("accept-encoding", "gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok()),
        Some("gzip"),
        "manifest-backed SSG HTML page must be gzip-compressed"
    );
    // The page carries `Vary: Accept` too (AEO), so read every value.
    let vary = response
        .headers()
        .get_all(http::header::VARY)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect::<Vec<_>>()
        .join(", ");
    assert!(
        vary.to_lowercase().contains("accept-encoding"),
        "Vary must advertise Accept-Encoding, got {vary:?}"
    );
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/html; charset=utf-8"),
        "HTML page keeps its text/html content type"
    );
    // The transferred body is the gzip stream, not the raw HTML.
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_ne!(
        body.as_ref(),
        html.as_bytes(),
        "compressed body must differ from the raw HTML"
    );
}

/// A manifest-backed *binary* asset is served with its real MIME type and is
/// NOT compressed, even though the client accepts gzip — proving the fix
/// does not blindly compress non-text responses.
#[tokio::test]
async fn ssg_binary_asset_is_not_compressed_and_keeps_mime() {
    // PNG signature plus pseudo-random bytes, past the compression size floor so only the
    // MIME type can skip it.
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend((0u32..1024).map(|i| i.wrapping_mul(2_654_435_761).to_le_bytes()[0]));
    let tmp = create_ssg_dist(&[("/logo", "logo.png", &bytes)]);
    let dist = tmp.path().join("dist");

    let router = try_build_router_with_static(
        Vec::new(),
        &compression_enabled_config(),
        test_state(),
        Some(&dist),
    )
    .expect("router builds");
    let response = router
        .oneshot(
            Request::builder()
                .uri("/logo")
                .header("accept-encoding", "gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("image/png"),
        "binary manifest asset must keep its real MIME type, not text/html"
    );
    assert_eq!(
        response.headers().get(http::header::CONTENT_ENCODING),
        None,
        "binary asset must not be blindly compressed"
    );
}

/// A manifest-backed pre-compressed web font (`.woff2`) is served with its
/// `font/woff2` MIME type and is NOT gzip-compressed even though the client
/// accepts gzip: WOFF/WOFF2 embed their own compression, so re-encoding only
/// wastes CPU. Raw fonts (`.ttf`/`.otf`) are deliberately left compressible.
#[tokio::test]
async fn ssg_woff2_font_is_not_compressed_and_keeps_mime() {
    // Pad past the compression size floor so only the MIME type can skip it.
    let mut bytes = b"wOF2".to_vec();
    bytes.extend((0u32..1024).map(|i| i.wrapping_mul(2_654_435_761).to_le_bytes()[0]));
    let tmp = create_ssg_dist(&[("/inter", "fonts/inter.woff2", &bytes)]);
    let dist = tmp.path().join("dist");

    let router = try_build_router_with_static(
        Vec::new(),
        &compression_enabled_config(),
        test_state(),
        Some(&dist),
    )
    .expect("router builds");
    let response = router
        .oneshot(
            Request::builder()
                .uri("/inter")
                .header("accept-encoding", "gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("font/woff2"),
        "woff2 manifest asset must keep its font/woff2 MIME type"
    );
    assert_eq!(
        response.headers().get(http::header::CONTENT_ENCODING),
        None,
        "pre-compressed woff2 font must not be re-compressed"
    );
}

/// The other half of the two-entry font carve-out: WOFF **v1** is
/// pre-compressed too, and `COMPRESSION_EXCLUDED_CONTENT_TYPES` lists
/// `font/woff` separately from `font/woff2`. Without this, deleting the
/// `font/woff` line leaves the suite green.
#[tokio::test]
async fn ssg_woff_font_is_not_compressed_and_keeps_mime() {
    let mut bytes = b"wOFF".to_vec();
    bytes.extend((0u32..1024).map(|i| i.wrapping_mul(2_654_435_761).to_le_bytes()[0]));

    // Both paths: derived from the file name, and recorded in the manifest.
    for (label, recorded) in [("derived", None), ("recorded", Some("font/woff"))] {
        let tmp = create_ssg_dist_with_types(&[("/inter", "fonts/inter.woff", &bytes, recorded)]);
        let dist = tmp.path().join("dist");
        let router = try_build_router_with_static(
            Vec::new(),
            &compression_enabled_config(),
            test_state(),
            Some(&dist),
        )
        .expect("router builds");
        let response = router
            .oneshot(
                Request::builder()
                    .uri("/inter")
                    .header("accept-encoding", "gzip")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK, "{label}");
        assert_eq!(
            response
                .headers()
                .get(http::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("font/woff"),
            "{label}: woff asset must keep its font/woff MIME type"
        );
        assert_eq!(
            response.headers().get(http::header::CONTENT_ENCODING),
            None,
            "{label}: pre-compressed woff font must not be re-compressed"
        );
    }
}

/// The carve-out is deliberately narrow: raw SFNT fonts (`.ttf`/`.otf`) are
/// *not* pre-compressed and must keep being gzipped. Nothing else in the
/// repo defends this, so "tidying" the exclusion list into a `font/` prefix
/// match would silently stop compressing them — this is the test that says
/// no.
#[tokio::test]
async fn ssg_raw_sfnt_fonts_stay_compressible() {
    // Highly compressible padding, well past the size floor.
    let mut bytes = vec![0u8, 1, 0, 0];
    bytes.extend(std::iter::repeat_n(b'A', 4096));

    for (route, file, expected) in [
        ("/inter-ttf", "fonts/inter.ttf", "font/ttf"),
        ("/inter-otf", "fonts/inter.otf", "font/otf"),
    ] {
        let tmp = create_ssg_dist(&[(route, file, &bytes)]);
        let dist = tmp.path().join("dist");
        let router = try_build_router_with_static(
            Vec::new(),
            &compression_enabled_config(),
            test_state(),
            Some(&dist),
        )
        .expect("router builds");
        let response = router
            .oneshot(
                Request::builder()
                    .uri(route)
                    .header("accept-encoding", "gzip")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK, "{route}");
        assert_eq!(
            response
                .headers()
                .get(http::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some(expected),
            "{route} must keep its raw-font MIME type"
        );
        assert_eq!(
            response
                .headers()
                .get(http::header::CONTENT_ENCODING)
                .and_then(|v| v.to_str().ok()),
            Some("gzip"),
            "{route}: raw SFNT fonts are uncompressed data and must still be \
                 gzipped — only WOFF/WOFF2 embed their own compression"
        );
    }
}

/// Returns true if the predicate compresses a 4 KiB body of this type.
fn predicate_compresses(content_type: &str) -> bool {
    use tower_http::compression::predicate::Predicate;
    let response = http::Response::builder()
        .header(http::header::CONTENT_TYPE, content_type)
        .body(Body::from(vec![b'A'; 4096]))
        .unwrap();
    compression_predicate().should_compress(&response)
}

/// Media types are case-insensitive (RFC 9110 §8.3.1). The excluded types
/// must stay uncompressed in any case (#2416).
#[test]
fn compression_carve_outs_ignore_case() {
    for ct in [
        "Audio/MPEG",
        "VIDEO/mp4",
        "Application/Zip",
        "Application/Octet-Stream",
        "Font/WOFF2",
        "font/WOFF",
        "Font/Woff2; foo=bar",
        "audio/mpeg",
        "application/zip",
        "font/woff2",
    ] {
        assert!(!predicate_compresses(ct), "{ct} must stay uncompressed");
    }
}

/// Fonts that are not excluded (ttf, otf) and other types are still
/// compressed in any case. Near-miss prefixes (`application/zi`,
/// `Font/WOF`) are also compressed.
#[test]
fn compression_still_applies_to_other_types_in_any_case() {
    for ct in [
        "font/ttf",
        "Font/TTF",
        "font/otf",
        "text/html",
        "Text/HTML",
        "Application/JSON; charset=utf-8",
        "application/zi",
        "Font/WOF",
        "au",
    ] {
        assert!(predicate_compresses(ct), "{ct} must be compressed");
    }
}

/// Short and non-ASCII values must not panic or match.
#[test]
fn compression_exclusion_is_safe_on_short_and_non_ascii_input() {
    for ct in ["", "a", "au", "é", "audiö/x", "fönt/woff2"] {
        assert!(!is_compression_excluded(ct), "{ct:?} must not match");
    }
}

/// A manifest-backed asset served from a nested path with a multi-dot file
/// name (`assets/js/app.min.js`) resolves to the JavaScript MIME type. The
/// middleware derives the type from the file name alone, so neither the
/// intermediate directory components nor the extra `.min.` dot cause a
/// misparse.
#[tokio::test]
async fn ssg_nested_multidot_asset_resolves_js_mime() {
    let js = format!("console.log({:?});", "x".repeat(256));
    let tmp = create_ssg_dist(&[("/app.js", "assets/js/app.min.js", js.as_bytes())]);
    let dist = tmp.path().join("dist");

    let router = try_build_router_with_static(
        Vec::new(),
        &compression_enabled_config(),
        test_state(),
        Some(&dist),
    )
    .expect("router builds");
    let response = router
        .oneshot(
            Request::builder()
                .uri("/app.js")
                .header("accept-encoding", "gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/javascript; charset=utf-8"),
        "nested multi-dot JS asset must resolve to the JavaScript MIME type"
    );
    // JS is a compressible content type, so the layer must still gzip it.
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok()),
        Some("gzip"),
        "compressible JS asset must be gzip-compressed"
    );
}

/// An extensionless generated page route (`/about` ->
/// `about/index.html`, the shape `static_gen::url_to_file_path` produces)
/// keeps its `text/html; charset=utf-8` type and is gzip-compressed. This
/// pins the fallback: routes without a file extension must NOT regress to
/// octet-stream just because the served file is `index.html`.
#[tokio::test]
async fn ssg_generated_html_page_keeps_text_html_and_is_compressed() {
    let html = format!("<html><body>{}</body></html>", "About us. ".repeat(128));
    let tmp = create_ssg_dist(&[("/about", "about/index.html", html.as_bytes())]);
    let dist = tmp.path().join("dist");

    let router = try_build_router_with_static(
        Vec::new(),
        &compression_enabled_config(),
        test_state(),
        Some(&dist),
    )
    .expect("router builds");
    let response = router
        .oneshot(
            Request::builder()
                .uri("/about")
                .header("accept-encoding", "gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/html; charset=utf-8"),
        "extensionless generated page must stay text/html, not octet-stream"
    );
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok()),
        Some("gzip"),
        "generated HTML page must be gzip-compressed"
    );
}

/// A generated `.txt` route (`/robots.txt` -> `robots.txt/index.html`) is
/// served as `text/plain; charset=utf-8` — derived from the request
/// route's extension, not the on-disk `index.html` file name — and is
/// gzip-compressed. Reading the MIME off the served file would mislabel it
/// as text/html.
#[tokio::test]
async fn ssg_generated_txt_route_is_text_plain_and_compressed() {
    let body_text = format!("User-agent: *\nDisallow:\n{}", "# note\n".repeat(128));
    let tmp = create_ssg_dist(&[("/robots.txt", "robots.txt/index.html", body_text.as_bytes())]);
    let dist = tmp.path().join("dist");

    let router = try_build_router_with_static(
        Vec::new(),
        &compression_enabled_config(),
        test_state(),
        Some(&dist),
    )
    .expect("router builds");
    let response = router
        .oneshot(
            Request::builder()
                .uri("/robots.txt")
                .header("accept-encoding", "gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/plain; charset=utf-8"),
        "generated .txt route must be text/plain, derived from the route extension"
    );
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok()),
        Some("gzip"),
        "compressible text/plain route must be gzip-compressed"
    );
}

/// A generated `.xml` route (`/sitemap.xml` -> `sitemap.xml/index.html`) is
/// served as `application/xml`, derived from the request route's extension
/// rather than the served `index.html` file name.
#[tokio::test]
async fn ssg_generated_xml_route_is_xml_mime() {
    let xml = format!(
        "<?xml version=\"1.0\"?><urlset>{}</urlset>",
        "<url><loc>https://example.com/</loc></url>".repeat(64)
    );
    let tmp = create_ssg_dist(&[("/sitemap.xml", "sitemap.xml/index.html", xml.as_bytes())]);
    let dist = tmp.path().join("dist");

    let router = try_build_router_with_static(
        Vec::new(),
        &compression_enabled_config(),
        test_state(),
        Some(&dist),
    )
    .expect("router builds");
    let response = router
        .oneshot(
            Request::builder()
                .uri("/sitemap.xml")
                .header("accept-encoding", "gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/xml"),
        "generated .xml route must be application/xml, derived from the route extension"
    );
}

/// A generated HTML page whose slug merely *contains* a dot but ends in an
/// UNRECOGNIZED extension (`/posts/release.v1` -> `release.v1/index.html`)
/// stays `text/html; charset=utf-8` and is gzip-compressed. The `.v1`
/// pseudo-extension is not an asset type, so the MIME must come from the
/// served `index.html` — not be mislabeled octet-stream by a loose
/// `contains('.')` heuristic.
#[tokio::test]
async fn ssg_dotted_slug_generated_page_stays_html_and_compressed() {
    let html = format!(
        "<html><body>{}</body></html>",
        "Release notes. ".repeat(128)
    );
    let tmp = create_ssg_dist(&[(
        "/posts/release.v1",
        "release.v1/index.html",
        html.as_bytes(),
    )]);
    let dist = tmp.path().join("dist");

    let router = try_build_router_with_static(
        Vec::new(),
        &compression_enabled_config(),
        test_state(),
        Some(&dist),
    )
    .expect("router builds");
    let response = router
        .oneshot(
            Request::builder()
                .uri("/posts/release.v1")
                .header("accept-encoding", "gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/html; charset=utf-8"),
        "dotted-slug generated page must stay text/html, not octet-stream"
    );
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok()),
        Some("gzip"),
        "dotted-slug generated HTML page must be gzip-compressed"
    );
}

/// A generated HTML page whose slug contains an email-like dotted suffix
/// (`/users/alice@example.com` -> `alice@example.com/index.html`) stays
/// `text/html; charset=utf-8`. Neither `.com` nor the `@` makes it an
/// asset, so the MIME comes from the served `index.html`.
#[tokio::test]
async fn ssg_email_slug_generated_page_stays_html() {
    let html = format!("<html><body>{}</body></html>", "Profile. ".repeat(64));
    let tmp = create_ssg_dist(&[(
        "/users/alice@example.com",
        "alice@example.com/index.html",
        html.as_bytes(),
    )]);
    let dist = tmp.path().join("dist");

    let router = try_build_router_with_static(
        Vec::new(),
        &compression_enabled_config(),
        test_state(),
        Some(&dist),
    )
    .expect("router builds");
    let response = router
        .oneshot(
            Request::builder()
                .uri("/users/alice@example.com")
                .header("accept-encoding", "gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/html; charset=utf-8"),
        "email-like dotted-slug generated page must stay text/html"
    );
}

// ── #1832: the manifest's recorded Content-Type is authoritative ────────
//
// The tests above pin the derivation used when a manifest records no type (a `dist/` built
// before #1832, or a hand-written one). The tests below cover the recorded type.

/// A recorded `Content-Type` is served verbatim, even when the route
/// extension would have produced something else. `/feed.xml` would derive
/// `application/xml`; the manifest says `application/rss+xml`, and the
/// manifest wins.
#[tokio::test]
async fn ssg_recorded_content_type_overrides_route_extension() {
    let rss = format!(
        "<?xml version=\"1.0\"?><rss>{}</rss>",
        "<item><title>Post</title></item>".repeat(64)
    );
    let tmp = create_ssg_dist_with_types(&[(
        "/feed.xml",
        "feed.xml/index.html",
        rss.as_bytes(),
        Some("application/rss+xml"),
    )]);
    let dist = tmp.path().join("dist");

    let router = try_build_router_with_static(
        Vec::new(),
        &compression_enabled_config(),
        test_state(),
        Some(&dist),
    )
    .expect("router builds");
    let response = router
        .oneshot(
            Request::builder()
                .uri("/feed.xml")
                .header("accept-encoding", "gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/rss+xml"),
        "the manifest's recorded Content-Type must win over route-extension derivation"
    );
}

/// A type no extension in the asset table maps to (`text/calendar`) is
/// served from an extensionless route — impossible under the old
/// serve-time heuristic, which could only ever have said `text/html` here.
#[tokio::test]
async fn ssg_recorded_content_type_serves_type_outside_the_asset_table() {
    let ics = format!(
        "BEGIN:VCALENDAR\r\n{}END:VCALENDAR\r\n",
        "BEGIN:VEVENT\r\nSUMMARY:Standup\r\nEND:VEVENT\r\n".repeat(64)
    );
    let tmp = create_ssg_dist_with_types(&[(
        "/calendar",
        "calendar/index.html",
        ics.as_bytes(),
        Some("text/calendar; charset=utf-8"),
    )]);
    let dist = tmp.path().join("dist");

    let router = try_build_router_with_static(
        Vec::new(),
        &compression_enabled_config(),
        test_state(),
        Some(&dist),
    )
    .expect("router builds");
    let response = router
        .oneshot(
            Request::builder()
                .uri("/calendar")
                .header("accept-encoding", "gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/calendar; charset=utf-8"),
        "a recorded type outside the asset table must still be served"
    );
}

/// A recorded *binary* type on an extensionless route is honoured, and the
/// compression layer skips it — the recorded value drives transport
/// decisions exactly as a derived one does.
#[tokio::test]
async fn ssg_recorded_binary_content_type_is_not_compressed() {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend((0u32..1024).map(|i| i.wrapping_mul(2_654_435_761).to_le_bytes()[0]));
    let tmp =
        create_ssg_dist_with_types(&[("/badge", "badge/index.html", &bytes, Some("image/png"))]);
    let dist = tmp.path().join("dist");

    let router = try_build_router_with_static(
        Vec::new(),
        &compression_enabled_config(),
        test_state(),
        Some(&dist),
    )
    .expect("router builds");
    let response = router
        .oneshot(
            Request::builder()
                .uri("/badge")
                .header("accept-encoding", "gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("image/png"),
        "recorded binary type must be honoured on an extensionless route"
    );
    assert_eq!(
        response.headers().get(http::header::CONTENT_ENCODING),
        None,
        "a recorded binary type must suppress compression just like a derived one"
    );
}

/// A manifest whose recorded value cannot be a header (CRLF injection
/// attempt from a hand-edited or tampered `dist/`) must not panic the
/// request path and must not emit the injected header: the response falls
/// back to the derived type.
#[tokio::test]
async fn ssg_header_illegal_recorded_content_type_falls_back_without_panicking() {
    let html = format!("<html><body>{}</body></html>", "About us. ".repeat(128));
    let tmp = create_ssg_dist_with_types(&[(
        "/about",
        "about/index.html",
        html.as_bytes(),
        Some("text/html\r\nX-Injected: yes"),
    )]);
    let dist = tmp.path().join("dist");

    let router = try_build_router_with_static(
        Vec::new(),
        &compression_enabled_config(),
        test_state(),
        Some(&dist),
    )
    .expect("router builds");
    let response = router
        .oneshot(
            Request::builder()
                .uri("/about")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/html; charset=utf-8"),
        "a header-illegal recorded value must fall back to the derived type"
    );
    assert!(
        response.headers().get("x-injected").is_none(),
        "a CRLF in the manifest must never become a response header"
    );
}

/// M1 — issue evidence item 1 (fonts), on the *recorded* path. The route
/// is extensionless and the file is `index.html`, so both legacy clues say
/// `text/html` (compressible); only the recorded `font/woff2` stops the
/// compression layer from re-encoding an already-compressed font.
#[tokio::test]
async fn ssg_recorded_woff2_type_suppresses_compression() {
    let mut bytes = b"wOF2".to_vec();
    bytes.extend((0u32..1024).map(|i| i.wrapping_mul(2_654_435_761).to_le_bytes()[0]));
    let tmp =
        create_ssg_dist_with_types(&[("/inter", "inter/index.html", &bytes, Some("font/woff2"))]);
    let dist = tmp.path().join("dist");

    let router = try_build_router_with_static(
        Vec::new(),
        &compression_enabled_config(),
        test_state(),
        Some(&dist),
    )
    .expect("router builds");
    let response = router
        .oneshot(
            Request::builder()
                .uri("/inter")
                .header("accept-encoding", "gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("font/woff2"),
    );
    assert_eq!(
        response.headers().get(http::header::CONTENT_ENCODING),
        None,
        "a recorded pre-compressed font type must suppress compression that              the derived text/html would have allowed"
    );
}

/// M2 — the other direction: the recorded type *enables* compression that
/// the derivation would have refused. `/data` → `data.bin` derives
/// `application/octet-stream` (never compressed); the manifest says the
/// bytes are text, and they are compressed accordingly.
#[tokio::test]
async fn ssg_recorded_text_type_enables_compression_derivation_would_refuse() {
    let text = "log line ".repeat(256);
    let tmp = create_ssg_dist_with_types(&[(
        "/data",
        "data.bin",
        text.as_bytes(),
        Some("text/plain; charset=utf-8"),
    )]);
    let dist = tmp.path().join("dist");

    let router = try_build_router_with_static(
        Vec::new(),
        &compression_enabled_config(),
        test_state(),
        Some(&dist),
    )
    .expect("router builds");
    let response = router
        .oneshot(
            Request::builder()
                .uri("/data")
                .header("accept-encoding", "gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/plain; charset=utf-8"),
    );
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok()),
        Some("gzip"),
        "the recorded text type must enable compression the octet-stream              derivation would have refused"
    );
}

/// M3 — a manifest route whose file is missing on disk falls through to the
/// dynamic router. The recorded type must not leak onto that response: the
/// header belongs to a cache *hit*, not to a manifest entry.
#[tokio::test]
async fn ssg_manifest_route_with_missing_file_falls_through_to_dynamic_router() {
    async fn dynamic() -> impl axum::response::IntoResponse {
        (
            [(http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
            "<h1>dynamic</h1>".to_owned(),
        )
    }
    let route = Route {
        method: http::Method::GET,
        path: "/feed",
        handler: axum::routing::get(dynamic),
        name: "feed",
        api_doc: crate::openapi::ApiDoc {
            method: "GET",
            path: "/feed",
            operation_id: "feed",
            success_status: 200,
            ..Default::default()
        },
        api_version: None,
        sunset_opt_out: false,
        repository: None,
        idempotency: crate::route::RouteIdempotency::default(),
        timeout: crate::route::RouteTimeout::default(),
        criticality: crate::admission::Criticality::Default,
        seo: crate::seo::SeoRouteDefaults::EMPTY,
        group: None,
    };

    let tmp = create_ssg_dist_with_types(&[(
        "/feed",
        "feed/index.html",
        b"<rss/>",
        Some("application/rss+xml"),
    )]);
    let dist = tmp.path().join("dist");
    // The manifest still lists the route; the generated file is gone.
    std::fs::remove_file(dist.join("feed/index.html")).expect("remove generated file");

    let router = try_build_router_with_static(
        vec![route],
        &compression_enabled_config(),
        test_state(),
        Some(&dist),
    )
    .expect("router builds");
    let response = router
        .oneshot(Request::builder().uri("/feed").body(Body::empty()).unwrap())
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/html; charset=utf-8"),
        "a manifest miss on disk must serve the dynamic handler's own type,              not the recorded one"
    );
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(body.as_ref(), b"<h1>dynamic</h1>");
}

/// M7 — a trailing-slash request normalizes to the same manifest entry and
/// therefore carries the same recorded type. This is a case the old
/// heuristic got wrong: `/robots.txt/` has no recognized extension on its
/// final segment, so route-extension derivation fell through to
/// `index.html` and said `text/html`.
#[tokio::test]
async fn ssg_trailing_slash_request_serves_recorded_content_type() {
    let body_text = format!("User-agent: *\nDisallow:\n{}", "# note\n".repeat(64));
    let tmp = create_ssg_dist_with_types(&[(
        "/robots.txt",
        "robots.txt/index.html",
        body_text.as_bytes(),
        Some("text/plain; charset=utf-8"),
    )]);
    let dist = tmp.path().join("dist");

    let router = try_build_router_with_static(
        Vec::new(),
        &compression_enabled_config(),
        test_state(),
        Some(&dist),
    )
    .expect("router builds");
    let response = router
        .oneshot(
            Request::builder()
                .uri("/robots.txt/")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/plain; charset=utf-8"),
        "the normalized path drives both the manifest lookup and the header"
    );
}

/// A `HEAD` request on a recorded route carries the same recorded type as
/// the `GET`, with no body.
#[tokio::test]
async fn ssg_head_request_carries_recorded_content_type() {
    let tmp = create_ssg_dist_with_types(&[(
        "/feed",
        "feed/index.html",
        b"<rss/>",
        Some("application/rss+xml"),
    )]);
    let dist = tmp.path().join("dist");

    let router = try_build_router_with_static(
        Vec::new(),
        &compression_enabled_config(),
        test_state(),
        Some(&dist),
    )
    .expect("router builds");
    let response = router
        .oneshot(
            Request::builder()
                .method(http::Method::HEAD)
                .uri("/feed")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/rss+xml")
    );
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(body.is_empty(), "HEAD response must have an empty body");
}

/// End-to-end: a real `render_static_routes` build feeds the real serve
/// path. The three routes that each needed a serve-time heuristic
/// correction during #1819 — a generated `.txt`, a generated `.xml`, and a
/// dotted-slug HTML page — plus two the heuristic could never get right:
/// `/feed`, extensionless but RSS, and `/notes.txt`, whose handler declares
/// JSON in direct contradiction of its slug.
///
/// It asserts the recorded manifest values *and* the served headers.
/// Asserting only the headers would be weak: for the three #1819 routes the
/// old heuristic produced the same answer, so the header alone proves
/// nothing about recording. The manifest assertions are what the pre-#1832
/// code cannot satisfy at all, and `/notes.txt` is what no derivation from
/// the route or the file name could ever produce.
#[tokio::test]
#[allow(clippy::too_many_lines)] // five routes x (handler + build + serve assertions)
async fn ssg_generated_manifest_round_trips_content_types_end_to_end() {
    async fn robots() -> impl axum::response::IntoResponse {
        (
            [(http::header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            format!("User-agent: *\nDisallow:\n{}", "# note\n".repeat(128)),
        )
    }
    // Bodies are padded past the compression size floor, so `Content-Encoding` turns on the
    // recorded type alone.
    async fn sitemap() -> impl axum::response::IntoResponse {
        (
            [(http::header::CONTENT_TYPE, "application/xml")],
            format!(
                "<?xml version=\"1.0\"?><urlset>{}</urlset>",
                "<url><loc>https://example.com/</loc></url>".repeat(16)
            ),
        )
    }
    async fn release_notes() -> impl axum::response::IntoResponse {
        axum::response::Html(format!(
            "<html><body>{}</body></html>",
            "Release notes. ".repeat(128)
        ))
    }
    async fn feed() -> impl axum::response::IntoResponse {
        (
            [(http::header::CONTENT_TYPE, "application/rss+xml")],
            format!("<rss><channel>{}</channel></rss>", "<item/>".repeat(64)),
        )
    }
    // Slug says `.txt`, handler says JSON: only a recorded type can produce this.
    async fn notes() -> impl axum::response::IntoResponse {
        (
            [(http::header::CONTENT_TYPE, "application/json")],
            format!(
                r#"{{"notes":[{}]}}"#,
                r#""note","#.repeat(32).trim_end_matches(',')
            ),
        )
    }
    // A final segment with dots and an `@` that is plain HTML (#1819).
    async fn profile() -> impl axum::response::IntoResponse {
        axum::response::Html(format!(
            "<html><body>{}</body></html>",
            "Alice. ".repeat(128)
        ))
    }
    // Breaking change: an extensionless route returning a bare `String` is served as
    // `text/plain; charset=utf-8`, not the `text/html` that `about/index.html` suggests.
    async fn about() -> impl axum::response::IntoResponse {
        "About us. ".repeat(128)
    }

    fn meta(path: &'static str, name: &'static str) -> crate::static_gen::StaticRouteMeta {
        crate::static_gen::StaticRouteMeta {
            path,
            name,
            revalidate: None,
            params_fn: None,
            seo: crate::seo::SeoRouteDefaults::EMPTY,
            content_type: None,
        }
    }

    let build_router = axum::Router::new()
        .route("/robots.txt", axum::routing::get(robots))
        .route("/sitemap.xml", axum::routing::get(sitemap))
        .route("/posts/release.v1", axum::routing::get(release_notes))
        .route("/feed", axum::routing::get(feed))
        .route("/notes.txt", axum::routing::get(notes))
        .route("/users/alice@example.com", axum::routing::get(profile))
        .route("/about", axum::routing::get(about));

    let tmp = tempfile::tempdir().expect("tempdir");
    let dist = tmp.path().join("dist");
    crate::static_gen::render_static_routes(
        build_router,
        &[
            meta("/robots.txt", "robots"),
            meta("/sitemap.xml", "sitemap"),
            meta("/posts/release.v1", "release_notes"),
            meta("/feed", "feed"),
            meta("/notes.txt", "notes"),
            meta("/users/alice@example.com", "profile"),
            meta("/about", "about"),
        ],
        &dist,
    )
    .await
    .expect("static build succeeds");

    // Every page is stored as `<route>/index.html`, so the file name says nothing about type.
    for file in [
        "robots.txt/index.html",
        "sitemap.xml/index.html",
        "posts/release.v1/index.html",
        "feed/index.html",
        "notes.txt/index.html",
        "users/alice@example.com/index.html",
        "about/index.html",
    ] {
        assert!(dist.join(file).is_file(), "{file} must have been generated");
    }

    // (route, recorded and served type, compressible)
    let expected = [
        ("/robots.txt", "text/plain; charset=utf-8", true),
        ("/sitemap.xml", "application/xml", true),
        ("/posts/release.v1", "text/html; charset=utf-8", true),
        ("/feed", "application/rss+xml", true),
        ("/notes.txt", "application/json", true),
        ("/users/alice@example.com", "text/html; charset=utf-8", true),
        ("/about", "text/plain; charset=utf-8", true),
    ];

    // The build records each declared type; the header checks below depend on it.
    let manifest =
        crate::static_gen::StaticManifest::load(&dist.join("manifest.json")).expect("manifest");
    for (route, content_type, _) in expected {
        assert_eq!(
            manifest.routes[route].content_type.as_deref(),
            Some(content_type),
            "{route} must carry its declared type in the manifest"
        );
    }

    for (route, content_type, compressible) in expected {
        let router = try_build_router_with_static(
            Vec::new(),
            &compression_enabled_config(),
            test_state(),
            Some(&dist),
        )
        .expect("router builds");
        let response = router
            .oneshot(
                Request::builder()
                    .uri(route)
                    .header("accept-encoding", "gzip")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK, "{route}");
        assert_eq!(
            response
                .headers()
                .get(http::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some(content_type),
            "{route} must be served as the type its handler declared at build time"
        );
        assert_eq!(
            response
                .headers()
                .get(http::header::CONTENT_ENCODING)
                .and_then(|v| v.to_str().ok())
                == Some("gzip"),
            compressible,
            "{route}: the recorded type must drive compression negotiation"
        );
    }
}

/// A dynamic fallback route (not in the manifest) is compressed the same way
/// as SSG pages, confirming parity between static-first and dynamic
/// responses.
#[tokio::test]
async fn ssg_dynamic_fallback_route_is_gzip_compressed() {
    async fn dynamic() -> impl axum::response::IntoResponse {
        (
            [(http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
            format!(
                "<html><body>{}</body></html>",
                "dynamic content ".repeat(64)
            ),
        )
    }
    let route = Route {
        method: http::Method::GET,
        path: "/dynamic",
        handler: axum::routing::get(dynamic),
        name: "dynamic",
        api_doc: crate::openapi::ApiDoc {
            method: "GET",
            path: "/dynamic",
            operation_id: "dynamic",
            success_status: 200,
            ..Default::default()
        },
        api_version: None,
        sunset_opt_out: false,
        repository: None,
        idempotency: crate::route::RouteIdempotency::default(),
        timeout: crate::route::RouteTimeout::default(),
        criticality: crate::admission::Criticality::Default,
        seo: crate::seo::SeoRouteDefaults::EMPTY,
        group: None,
    };

    // Manifest does NOT contain /dynamic, so the request falls through to
    // the dynamic router.
    let tmp = create_ssg_dist(&[("/", "index.html", b"<h1>home</h1>")]);
    let dist = tmp.path().join("dist");

    let router = try_build_router_with_static(
        vec![route],
        &compression_enabled_config(),
        test_state(),
        Some(&dist),
    )
    .expect("router builds");
    let response = router
        .oneshot(
            Request::builder()
                .uri("/dynamic")
                .header("accept-encoding", "gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok()),
        Some("gzip"),
        "dynamic fallback route must be compressed just like SSG pages"
    );
}

fn create_static_dist(revalidate: Option<u64>) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let dist = dir.path().join("dist");
    std::fs::create_dir_all(dist.join("about")).expect("mkdir about");
    std::fs::write(dist.join("index.html"), b"<h1>Home</h1>").expect("write index");
    std::fs::write(dist.join("about/index.html"), b"<h1>About</h1>").expect("write about");

    let mut routes = std::collections::HashMap::new();
    routes.insert(
        "/".to_owned(),
        crate::static_gen::ManifestEntry::new("index.html".to_owned()),
    );
    routes.insert(
        "/about".to_owned(),
        crate::static_gen::ManifestEntry::new("about/index.html".to_owned())
            .with_revalidate(revalidate),
    );

    let manifest = crate::static_gen::StaticManifest {
        generated_at: "2026-05-18T00:00:00Z".to_owned(),
        autumn_version: "0.5.0".to_owned(),
        routes,
    };
    let json = serde_json::to_string(&manifest).expect("serialize manifest");
    std::fs::write(dist.join("manifest.json"), json).expect("write manifest");
    dir
}

#[tokio::test]
async fn static_serving_serves_get_request_inside_user_layers() {
    let tmp = create_static_dist(None);
    let dist = tmp.path().join("dist");
    let config = AutumnConfig::default();

    let router = try_build_router_with_static(Vec::new(), &config, test_state(), Some(&dist))
        .expect("router builds");

    let response = router
        .oneshot(
            Request::builder()
                .uri("/about")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(body.as_ref(), b"<h1>About</h1>");
}

#[tokio::test]
async fn static_serving_serves_head_request() {
    let tmp = create_static_dist(None);
    let dist = tmp.path().join("dist");
    let config = AutumnConfig::default();

    let router = try_build_router_with_static(Vec::new(), &config, test_state(), Some(&dist))
        .expect("router builds");

    let response = router
        .oneshot(
            Request::builder()
                .method("HEAD")
                .uri("/about")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(body.is_empty(), "HEAD response body should be empty");
}

#[tokio::test]
async fn a_markdown_head_of_a_static_page_mirrors_the_get() {
    let tmp = create_static_dist(None);
    let dist = tmp.path().join("dist");
    let config = AutumnConfig::default();
    let router = try_build_router_with_static(Vec::new(), &config, test_state(), Some(&dist))
        .expect("router builds");
    let send = |method: &str| {
        router.clone().oneshot(
            Request::builder()
                .method(method)
                .uri("/about")
                .header("accept", "text/markdown")
                .body(Body::empty())
                .unwrap(),
        )
    };
    let get = send("GET").await.unwrap();
    let head = send("HEAD").await.unwrap();
    let header = |res: &axum::response::Response, name: &str| {
        res.headers()
            .get(name)
            .map(|v| v.to_str().unwrap().to_owned())
    };
    assert!(
        header(&get, "content-type")
            .unwrap()
            .starts_with("text/markdown")
    );
    assert_eq!(header(&head, "content-type"), header(&get, "content-type"));
    assert_eq!(
        header(&head, "x-markdown-tokens"),
        header(&get, "x-markdown-tokens")
    );
    assert!(header(&head, "x-markdown-tokens").is_some());
    let head_length = header(&head, "content-length");
    let get_body = axum::body::to_bytes(get.into_body(), usize::MAX)
        .await
        .unwrap();
    // The `HEAD` names the length of the Markdown the `GET` sends.
    assert_eq!(head_length, Some(get_body.len().to_string()));
}

#[tokio::test]
async fn static_serving_normalizes_trailing_slash() {
    let tmp = create_static_dist(None);
    let dist = tmp.path().join("dist");
    let config = AutumnConfig::default();

    let router = try_build_router_with_static(Vec::new(), &config, test_state(), Some(&dist))
        .expect("router builds");

    let response = router
        .oneshot(
            Request::builder()
                .uri("/about/")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn static_serving_falls_through_for_unknown_route() {
    let tmp = create_static_dist(None);
    let dist = tmp.path().join("dist");
    let config = AutumnConfig::default();

    let router = try_build_router_with_static(Vec::new(), &config, test_state(), Some(&dist))
        .expect("router builds");

    let response = router
        .oneshot(
            Request::builder()
                .uri("/not-in-manifest")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn static_serving_skipped_when_no_manifest() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dist = tmp.path().join("dist");
    std::fs::create_dir_all(&dist).expect("mkdir dist");
    let config = AutumnConfig::default();

    let router = try_build_router_with_static(Vec::new(), &config, test_state(), Some(&dist))
        .expect("router builds even without manifest");

    let response = router
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn static_serving_with_isr_manifest_builds_successfully() {
    let tmp = create_static_dist(Some(3600));
    let dist = tmp.path().join("dist");
    let config = AutumnConfig::default();

    let router = try_build_router_with_static(Vec::new(), &config, test_state(), Some(&dist))
        .expect("router with ISR manifest should build");

    let response = router
        .oneshot(
            Request::builder()
                .uri("/about")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}
