use autumn_web::get;

/// A trivial Tower layer that passes through unchanged.
#[derive(Clone)]
struct PassthroughLayer;

impl<S> tower::Layer<S> for PassthroughLayer {
    type Service = S;
    fn layer(&self, inner: S) -> Self::Service {
        inner
    }
}

#[get("/hello")]
#[intercept(PassthroughLayer)]
async fn hello() -> &'static str {
    "hello"
}

#[get("/multi")]
#[intercept(PassthroughLayer)]
#[intercept(PassthroughLayer)]
async fn multi() -> &'static str {
    "multi"
}

/// A layer with an argument, named by a `const` so that `#[intercept]` can take it.
#[derive(Clone)]
struct LabelLayer(&'static str);

impl LabelLayer {
    const fn new(label: &'static str) -> Self {
        Self(label)
    }
}

impl<S> tower::Layer<S> for LabelLayer {
    type Service = S;
    fn layer(&self, inner: S) -> Self::Service {
        assert!(!self.0.is_empty());
        inner
    }
}

const REPORTS: LabelLayer = LabelLayer::new("reports");

#[get("/const")]
#[intercept(REPORTS)]
async fn from_a_const() -> &'static str {
    "const"
}

fn main() {}
