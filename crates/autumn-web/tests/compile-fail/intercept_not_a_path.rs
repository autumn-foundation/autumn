// `#[intercept]` takes one path to a layer. Any other argument used to be
// dropped without an error: the route compiled, and a layer that refuses
// requests let every one of them through.
#![allow(unused_imports)]

use autumn_web::get;

#[derive(Clone)]
struct ApiKeyLayer(&'static str);

impl ApiKeyLayer {
    const fn new(key: &'static str) -> Self {
        Self(key)
    }
}

#[derive(Clone)]
struct AuditLayer;

#[get("/call")]
#[intercept(ApiKeyLayer::new("partner-key"))]
async fn call() -> &'static str {
    "partners only"
}

#[get("/list")]
#[intercept(AuditLayer, AuditLayer)]
async fn list() -> &'static str {
    "partners only"
}

#[get("/bare")]
#[intercept]
async fn bare() -> &'static str {
    "partners only"
}

fn main() {}
