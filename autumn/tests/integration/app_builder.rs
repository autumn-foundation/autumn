//!
//! Integration tests for the `AppBuilder`.
//!
use autumn_web::{get, routes};

#[get("/test")]
async fn test_handler() -> &'static str {
    "test"
}

#[get("/other")]
async fn other_handler() -> &'static str {
    "other"
}

#[test]
fn app_builder_accepts_routes() {
    let builder = autumn_web::app().routes(routes![test_handler]);
    let _ = builder;
}

#[test]
fn app_builder_multiple_route_calls() {
    let builder = autumn_web::app()
        .routes(routes![test_handler])
        .routes(routes![other_handler]);
    let _ = builder;
}

/// An app with no `.routes()` handlers whose service a plugin mounts with
/// `.merge()`, as a gRPC plugin does, serves that router and the framework
/// endpoints.
#[tokio::test]
async fn app_with_no_routes_serves_merged_router_and_health() {
    use autumn_web::reexports::axum::{Router, routing::post};

    let grpc = Router::new().route("/grpc.health.v1.Health/Check", post(|| async { "serving" }));
    let client = autumn_web::test::TestApp::new().merge(grpc).build();

    let response = client.post("/grpc.health.v1.Health/Check").send().await;
    response.assert_status(200);
    assert_eq!(response.text(), "serving");
    client.get("/health").send().await.assert_status(200);
}

/// An app with nothing registered at all (a worker) still serves `/health`.
#[tokio::test]
async fn app_with_nothing_registered_serves_health() {
    let client = autumn_web::test::TestApp::new().build();
    client.get("/health").send().await.assert_status(200);
    client.get("/test").send().await.assert_status(404);
}
