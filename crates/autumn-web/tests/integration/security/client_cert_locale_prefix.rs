//! A client-certificate requirement that a language prefix in the URL skips.
//!
//! **Attacker:** a client with no certificate that can reach the listener.
//! **Defender:** an app that serves public pages in several languages
//! (`[i18n] locale_prefix_enabled`) and machine-only routes from one process
//! (`[server.tls.client_auth] mode = "optional"` with `required_paths`), as
//! the TLS guide shows.
//! **Flag:** the answer of a route under `required_paths`.
//!
//! With locale prefixes on, the route `/internal/keys` is served at
//! `/en/internal/keys`. The requirement was matched against the request path
//! only, so it held on the bare path, which only redirects, and not on the
//! path that runs the handler.

use std::sync::Arc;

use autumn_web::config::{AutumnConfig, ClientAuthConfig, ClientAuthMode, KeyExchange, TlsConfig};
use autumn_web::i18n::I18nConfig;
use autumn_web::prelude::*;
use autumn_web::reexports::axum::body::Body;
use autumn_web::reexports::http::{Request, StatusCode};
use autumn_web::test::TestApp;
use autumn_web::tls::client_auth::ClientIdentity;
use tower::ServiceExt as _;

#[get("/")]
async fn home() -> &'static str {
    "home"
}

#[get("/internal/keys")]
async fn read_keys() -> &'static str {
    "machine-key-sentinel"
}

#[post("/internal/keys")]
async fn rotate_keys() -> &'static str {
    "machine-key-sentinel rotated"
}

#[get("/internal/{id}")]
async fn read_one(Path(id): Path<String>) -> String {
    format!("machine-key-sentinel {id}")
}

#[get("/internal-tools")]
async fn tools() -> &'static str {
    "tools"
}

fn router(exclude: &[&str]) -> autumn_web::reexports::axum::Router {
    let mut config = AutumnConfig {
        i18n: I18nConfig {
            default_locale: "en".to_owned(),
            supported_locales: vec!["en".to_owned(), "pt-BR".to_owned()],
            locale_prefix_enabled: true,
            locale_prefix_exclude: exclude.iter().map(|path| (*path).to_owned()).collect(),
            ..I18nConfig::default()
        },
        ..AutumnConfig::default()
    };
    config.server.tls = Some(TlsConfig {
        cert_path: Some("cert.pem".into()),
        key_path: Some("key.pem".into()),
        reload_interval_secs: 60,
        handshake_timeout_secs: 10,
        acme: None,
        key_exchange: KeyExchange::Hybrid,
        client_auth: Some(ClientAuthConfig {
            mode: ClientAuthMode::Optional,
            ca_bundle_path: Some("client-ca.pem".into()),
            crl_path: None,
            required_paths: vec!["/internal/".to_owned()],
            reload_interval_secs: 60,
        }),
    });
    TestApp::new()
        .config(config)
        .routes(routes![home, read_keys, rotate_keys, read_one, tools])
        .build()
        .into_router()
}

/// Sends one request. `certified` sets the identity that the TLS listener
/// sets for a verified client certificate.
async fn send(
    app: &autumn_web::reexports::axum::Router,
    method: &str,
    path: &str,
    certified: bool,
) -> (StatusCode, String) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::empty())
        .expect("request");
    if certified {
        request
            .extensions_mut()
            .insert(Arc::new(ClientIdentity::new_for_test(
                "svc-keys",
                Vec::new(),
            )));
    }
    let response = app.clone().oneshot(request).await.expect("infallible");
    let status = response.status();
    let body = autumn_web::reexports::axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .expect("body");
    (status, String::from_utf8_lossy(&body).into_owned())
}

#[tokio::test]
async fn a_locale_prefix_does_not_skip_the_client_certificate() {
    let app = router(&[]);
    let mut reached = Vec::new();
    for (method, path) in [
        ("GET", "/internal/keys"),
        ("GET", "/en/internal/keys"),
        ("GET", "/pt-BR/internal/keys"),
        ("POST", "/en/internal/keys"),
        ("GET", "/en/internal/7"),
        // Normalizes to `/en`, but the router sends it to `/internal/{id}`.
        ("GET", "/en/internal/%2e%2e"),
    ] {
        let (status, body) = send(&app, method, path, false).await;
        if status != StatusCode::FORBIDDEN || body.contains("machine-key-sentinel") {
            reached.push(format!("{method} {path} -> {status} {body}"));
        }
    }
    assert!(
        reached.is_empty(),
        "reached with no client certificate:\n{}",
        reached.join("\n")
    );
}

#[tokio::test]
async fn a_verified_client_and_the_public_pages_still_get_through() {
    let app = router(&[]);
    for (path, certified, expected) in [
        ("/en/internal/keys", true, "machine-key-sentinel"),
        ("/pt-BR/internal/7", true, "machine-key-sentinel 7"),
        ("/en", false, "home"),
        ("/en/internal-tools", false, "tools"),
    ] {
        let answer = send(&app, "GET", path, certified).await;
        assert_eq!(answer, (StatusCode::OK, expected.to_owned()), "{path}");
    }
}

#[tokio::test]
async fn a_route_kept_out_of_the_locales_still_needs_the_certificate() {
    let app = router(&["/internal"]);
    let (status, _) = send(&app, "GET", "/internal/keys", false).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let answer = send(&app, "GET", "/internal/keys", true).await;
    assert_eq!(answer, (StatusCode::OK, "machine-key-sentinel".to_owned()));
}
