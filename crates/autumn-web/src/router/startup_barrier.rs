//! The startup barrier layer.

use std::sync::Arc;

use crate::config::AutumnConfig;
use crate::state::AppState;
use axum::response::IntoResponse;
use http::{Request, StatusCode};
/// With `idempotency` off no layer is ever built, so `Identity` stands in.
#[cfg(not(feature = "idempotency"))]
use tower::layer::util::Identity as IdempotencyLayer;

use super::guard_layers::probe_bypass_paths;

#[derive(Clone)]
pub struct StartupBarrierState {
    app_state: AppState,
    // Exact-match probe paths, shared with `TrustedHostPolicy` and the maintenance/load-shed gates.
    probe_paths: Vec<String>,
    actuator_paths: Vec<String>,
    actuator_subtree_paths: Vec<String>,
}

impl StartupBarrierState {
    pub(super) fn from_config(config: &AutumnConfig, app_state: &AppState) -> Self {
        let actuator_subtree_paths = if config.actuator.sensitive {
            vec![crate::actuator::actuator_route_path(
                &config.actuator.prefix,
                "/loggers",
            )]
        } else {
            Vec::new()
        };

        Self {
            app_state: app_state.clone(),
            probe_paths: probe_bypass_paths(config),
            actuator_paths: crate::actuator::actuator_endpoint_paths(
                &config.actuator.prefix,
                crate::actuator::ActuatorExposure::of(&config.actuator),
            ),
            actuator_subtree_paths,
        }
    }

    pub(super) fn allows_path(&self, path: &str) -> bool {
        self.probe_paths.iter().any(|allowed| path == allowed)
            || self.actuator_paths.iter().any(|allowed| path == allowed)
            || self
                .actuator_subtree_paths
                .iter()
                .any(|allowed| path_matches_route_prefix(path, allowed))
    }
}

pub(super) fn apply_startup_barrier(
    router: axum::Router,
    config: &AutumnConfig,
    state: &AppState,
) -> axum::Router {
    let barrier_state = StartupBarrierState::from_config(config, state);

    // These are the outermost layers on every production build path. They go in one tuple with a
    // single `Router::layer` call: separate calls would nest one `BoxCloneSyncService` level each
    // around every route, and axum deep-clones that nest on each request (#2193).
    //
    // Tuple order is OUTERMOST FIRST, the opposite of consecutive `Router::layer` calls.
    //
    // Trace context sits here, not in `apply_middleware`, so startup 503s and static hits (which
    // never reach the inner router) still propagate `traceparent`. It is outside the access-log
    // fallback so the access event is emitted while the trace context is current.
    #[cfg(feature = "telemetry-otlp")]
    let trace_context = crate::middleware::TraceContextLayer;
    #[cfg(not(feature = "telemetry-otlp"))]
    let trace_context = tower::layer::util::Identity::new();

    // Server-Timing fallback (#1348) for short-circuit paths the primary `ServerTimingLayer` never
    // sees (startup barrier, static-first, session layer, late MCP merge). It appends only when
    // the `ServerTimingEmitted` marker is missing, so every response carries one `total`.
    let server_timing_fallback = crate::config::server_timing_enabled(config)
        .then(|| crate::middleware::ServerTimingLayer::fallback(true));

    // Access-log fallback (#999): emits only for responses without the `AccessLogEmitted` marker,
    // so startup 503s, static hits, session-store outage 503s and MCP requests get one access line.
    // Those paths never ran `RequestIdLayer`, so the request id comes from the response, if any.
    let access_log_fallback = config.log.access_log.then(|| {
        crate::middleware::AccessLogLayer::fallback(config.log.access_log_exclude.clone())
    });

    // Cost fallback (#1720): records only responses without the primary `CostLayer`'s marker, so a
    // request counts once. Inside the Server-Timing fallback, as the primary is.
    let cost_fallback = config
        .cost
        .enabled
        .then(|| state.extension::<crate::cost::CostAccountant>())
        .flatten()
        .map(|accountant| {
            crate::middleware::CostLayer::fallback(
                (*accountant).clone(),
                crate::config::server_timing_enabled(config),
            )
        });

    router.layer((
        trace_context,
        tower::util::option_layer(server_timing_fallback),
        tower::util::option_layer(cost_fallback),
        tower::util::option_layer(access_log_fallback),
        StartupBarrierLayer::new(barrier_state),
    ))
}

/// Tower [`Layer`](tower::Layer) for the startup readiness barrier: requests are refused with
/// `503 Service is still starting up` until the app reports startup complete,
/// except on the paths the barrier lets through (probes, actuator).
///
/// A hand-rolled service rather than an `axum::middleware::from_fn`: this is the
/// outermost layer inside the `Router`, so `from_fn`'s per-request `Box::pin`
/// captured the entire downstream continuation and its `self.inner.clone()`
/// deep-cloned the whole erased stack — on every request, for a check that
/// passes on every request after the first few seconds of process life
/// (issue #2214).
///
/// The state is held behind an `Arc` because the produced service is cloned on
/// the request path — once per traversal of the stack above it — and
/// `StartupBarrierState` owns an `AppState` plus three `Vec<String>` path lists.
/// Holding it by value would deep-copy all three on every one of those clones,
/// which is the cost #2193 removed elsewhere in this stack.
#[derive(Clone)]
pub struct StartupBarrierLayer {
    state: Arc<StartupBarrierState>,
}

impl StartupBarrierLayer {
    pub(crate) fn new(state: StartupBarrierState) -> Self {
        Self {
            state: Arc::new(state),
        }
    }
}

impl<S> tower::Layer<S> for StartupBarrierLayer {
    type Service = StartupBarrierService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        StartupBarrierService {
            inner,
            state: Arc::clone(&self.state),
        }
    }
}

/// Tower [`Service`](tower::Service) produced by [`StartupBarrierLayer`].
#[derive(Clone)]
pub struct StartupBarrierService<S> {
    inner: S,
    state: Arc<StartupBarrierState>,
}

impl<S, ReqBody> tower::Service<Request<ReqBody>> for StartupBarrierService<S>
where
    S: tower::Service<Request<ReqBody>, Response = axum::response::Response>,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = crate::middleware::short_circuit::ShortCircuitFuture<S::Future>;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request<ReqBody>) -> Self::Future {
        use crate::middleware::short_circuit::ShortCircuitFuture;
        // The startup flag comes first: it answers every request after startup,
        // and the build mode is read from the process environment.
        if self.state.app_state.probes().is_startup_complete()
            || crate::app::is_static_build_mode()
            || self.state.allows_path(req.uri().path())
        {
            ShortCircuitFuture::forward(self.inner.call(req))
        } else {
            ShortCircuitFuture::short_circuit(
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Service is still starting up",
                )
                    .into_response(),
            )
        }
    }
}

pub fn path_matches_route_prefix(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}
