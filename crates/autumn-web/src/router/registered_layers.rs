//! Composed user layers, the shared service and body normalization.

use std::sync::Arc;

/// With `idempotency` off no layer is ever built, so `Identity` stands in.
#[cfg(not(feature = "idempotency"))]
use tower::layer::util::Identity as IdempotencyLayer;

/// A run of user-registered layers ([`AppBuilder::layer`](crate::app::AppBuilder::layer),
/// [`AppBuilder::static_gate`](crate::app::AppBuilder::static_gate), plugin
/// layers) composed into a SINGLE `tower::Layer`, so an arbitrary number of
/// registrations costs one application instead of one per registration.
///
/// # Why this type exists
///
/// A `tower-layer` tuple needs every member's type at compile time; a `Vec` of
/// registrations does not have that. Erasing each registration to
/// [`ErasedAppLayer`](crate::app::ErasedAppLayer) at registration time makes
/// them homogeneous, and this type folds the homogeneous run by hand. The
/// result is one `Layer` that can sit inside `apply_middleware`'s single merged
/// tuple, so operator layers no longer deepen the framework's per-request
/// clone cascade (#2198) — the framework's overhead becomes a constant instead
/// of a function of how many layers an operator or plugin attached.
///
/// The fold costs exactly one boxing adapter for the whole run (the
/// `ErasedAppService::new` seed), regardless of how many layers it contains.
/// Its runtime cost is one `Box::pin` per request.
///
/// The seed holds the services below it in a [`SharedService`]. Thus a clone
/// of the seed, which each outer `Route` level makes on each request, is one
/// small box and one reference count. The services below the seed are cloned
/// one time for each call (#2830).
///
/// # Why an EMPTY run is still composed in `apply_middleware`
///
/// It is not dead weight there: it is the type boundary that makes the single
/// merged application compile in reasonable time. `tower::util::option_layer`
/// yields `Either<L::Service, S>`, in which the inner service type `S` appears
/// TWICE — so a chain of *n* conditional layers with no erasure between them
/// expands to a type of size `O(2ⁿ)`, and rustc proves `Router::layer`'s
/// `Send`/`Sync`/`Clone` obligations over that expansion. The ingress stack has
/// twelve `option_layer`s. Split at this slot they are 5 above and 7 below
/// (`2⁵ + 2⁷`); merged into one un-erased chain they are `2¹²`, which took
/// rustc over twenty minutes to check `apply_middleware` alone. Dropping this
/// boundary "to save a box when no layer is registered" brings that back.
///
/// `apply_layers_in_registration_order` (the SSG/ISG path) does the opposite
/// and skips an empty run: there the run is applied on its own `Router::layer`
/// call, so there is no long chain to break and the box would buy nothing.
#[derive(Clone)]
pub(super) struct ComposedRegisteredLayers(Vec<crate::app::ErasedAppLayer>);

impl ComposedRegisteredLayers {
    /// Compose a run of registrations, preserving their registration order.
    pub(super) fn new(registrations: Vec<crate::app::CustomLayerRegistration>) -> Self {
        Self(registrations.into_iter().map(|reg| reg.layer).collect())
    }
}

impl<S> tower::Layer<S> for ComposedRegisteredLayers
where
    S: tower::Service<
            axum::extract::Request,
            Response = axum::response::Response,
            Error = std::convert::Infallible,
        > + Clone
        + Send
        + Sync
        + 'static,
    S::Future: Send + 'static,
{
    type Service = crate::app::ErasedAppService;

    fn layer(&self, inner: S) -> Self::Service {
        // The first registered layer must end up outermost, as with `tower::ServiceBuilder`. Each
        // `layer(svc)` wraps outward, so fold in reverse. Getting this backwards still compiles
        // (every layer is `Request -> Response`, `Error = Infallible`); only behavioural tests
        // catch it.
        let mut svc = crate::app::ErasedAppService::new(SharedService::new(inner));
        for registered in self.0.iter().rev() {
            svc = registered.layer(svc);
        }
        svc
    }
}

/// A service behind an `Arc`. A clone is one reference count.
///
/// Each outer `Route` level clones all the services below it on each request
/// (issue #2830). This type stops that deep clone. A call clones the service
/// one time and drives the clone with `Oneshot`, as `axum::routing::Route`
/// does. The future has a name, so the call adds no box.
pub(super) struct SharedService<S>(Arc<S>);

/// Puts a [`SharedService`] on top of the service below it.
#[derive(Clone, Copy)]
pub(super) struct SharedServiceLayer;

impl<S> tower::Layer<S> for SharedServiceLayer {
    type Service = SharedService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        SharedService::new(inner)
    }
}

impl<S> SharedService<S> {
    fn new(inner: S) -> Self {
        Self(Arc::new(inner))
    }
}

impl<S> Clone for SharedService<S> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<S, Req> tower::Service<Req> for SharedService<S>
where
    S: tower::Service<Req> + Clone,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = tower::util::Oneshot<S, Req>;

    /// Always ready. The clone that `call` makes is made ready in its
    /// `Oneshot`, as in `axum::routing::Route`.
    fn poll_ready(
        &mut self,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: Req) -> Self::Future {
        tower::util::Oneshot::new(S::clone(&self.0), req)
    }
}

/// Re-normalize a group's response body back to `axum::body::Body`.
///
/// Every `Router::layer` call ends in `Route::new`, which maps the produced
/// service's response through `IntoResponse::into_response` — so each of the
/// separate `.layer()` calls this file used to make silently converted a
/// group's exotic response body (e.g. `LogContextLayer`'s `LogContextBody`)
/// back to `axum::body::Body` at the group boundary. Collapsing those calls
/// into one merged tuple removes those implicit conversions, so a boundary
/// between a body-rewrapping group and a member that demands
/// `Response<axum::body::Body>` needs this explicit equivalent.
///
/// It costs nothing measurable: no box, no service clone on call, and the
/// mapping is a fn pointer applied to the response future's output.
///
/// Deliberately a UNIT struct rather than a generic constructor returning
/// `tower::util::MapResponseLayer<fn(Response<B>) -> Response>`: an inference
/// variable for `B` sitting in the middle of the merged tuple makes rustc
/// re-normalize the whole nested `Layer`/`Service` projection chain and pushes
/// this function's type-check into the tens of minutes. With a unit struct,
/// `B` is a projection out of the inner service and never an inference
/// variable at the call site.
#[derive(Clone, Copy)]
pub(super) struct NormalizeBodyLayer;

impl<S> tower::Layer<S> for NormalizeBodyLayer {
    type Service = NormalizeBody<S>;

    fn layer(&self, inner: S) -> Self::Service {
        NormalizeBody(inner)
    }
}

/// Service half of [`NormalizeBodyLayer`].
#[derive(Clone, Copy)]
pub(super) struct NormalizeBody<S>(S);

/// Free function (not a closure) so it can be named as a `fn` pointer in
/// `NormalizeBody::Future`, keeping the future un-boxed.
pub(super) fn into_response_result<B, E>(
    result: Result<http::Response<B>, E>,
) -> Result<axum::response::Response, E>
where
    http::Response<B>: axum::response::IntoResponse,
{
    result.map(axum::response::IntoResponse::into_response)
}

impl<S, B> tower::Service<axum::extract::Request> for NormalizeBody<S>
where
    S: tower::Service<axum::extract::Request, Response = http::Response<B>>,
    http::Response<B>: axum::response::IntoResponse,
{
    type Response = axum::response::Response;
    type Error = S::Error;
    type Future = futures::future::Map<
        S::Future,
        fn(Result<http::Response<B>, S::Error>) -> Result<axum::response::Response, S::Error>,
    >;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.0.poll_ready(cx)
    }

    fn call(&mut self, req: axum::extract::Request) -> Self::Future {
        futures::FutureExt::map(
            self.0.call(req),
            into_response_result::<B, S::Error> as fn(_) -> _,
        )
    }
}
