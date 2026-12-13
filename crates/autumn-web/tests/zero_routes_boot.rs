//! `run()` boots an app that registers no `.routes()` handlers.
//!
//! A worker, or an app whose services a plugin mounts with `.merge()` (a gRPC
//! plugin), has no `#[get]` handlers. `run()` must still start, serve the
//! framework endpoints, and serve the merged router.
//!
//! Its own binary: `run()` installs process-wide state (tracing, metrics,
//! signal handlers) that would leak into other tests in a shared process.

use std::time::Duration;

use autumn_web::config::{AutumnConfig, ConfigError, ConfigLoader};
use autumn_web::reexports::axum::{Router, routing::post};

/// Hands `run()` a config bound to a fixed loopback port.
struct PortLoader(u16);

impl ConfigLoader for PortLoader {
    async fn load(&self) -> Result<AutumnConfig, ConfigError> {
        let mut config = AutumnConfig::default();
        "127.0.0.1".clone_into(&mut config.server.host);
        config.server.port = self.0;
        Ok(config)
    }
}

/// A loopback port nothing is listening on right now.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .map(|addr| addr.port())
        .expect("bind an ephemeral loopback port")
}

/// Polls `/health` until the server answers, then checks both endpoints.
async fn probe(port: u16) {
    let client = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{port}");

    let mut health = None;
    for _ in 0..300 {
        if let Ok(response) = client.get(format!("{base}/health")).send().await {
            health = Some(response);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let health = health.expect("the zero-route app never started serving /health");
    assert_eq!(health.status(), 200, "/health on a zero-route app");

    let grpc = client
        .post(format!("{base}/grpc.health.v1.Health/Check"))
        .send()
        .await
        .expect("POST the merged route");
    assert_eq!(grpc.status(), 200, "the merged router is served");
    assert_eq!(grpc.text().await.expect("body"), "serving");
}

#[tokio::test]
async fn run_serves_an_app_with_no_routes() {
    let port = free_port();
    let grpc = Router::new().route("/grpc.health.v1.Health/Check", post(|| async { "serving" }));
    let app = autumn_web::app()
        .with_config_loader(PortLoader(port))
        .merge(grpc);

    // `run()` serves until shutdown, so it must not finish first. Dropping it
    // once the probe passes stops the server.
    tokio::select! {
        () = Box::pin(app.run()) => panic!("run() returned before the probe finished"),
        () = probe(port) => {}
    }
}
