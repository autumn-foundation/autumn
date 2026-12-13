//! Idempotency layer choice per route, its store and its layers.

#[cfg(feature = "i18n")]
use std::sync::Arc;
#[cfg(feature = "idempotency")]
use std::time::Duration;

use crate::config::AutumnConfig;
#[cfg(feature = "idempotency")]
use crate::idempotency::{IdempotencyLayer, IdempotencyStore, MemoryIdempotencyStore};
use crate::route::Route;
use crate::state::AppState;
/// With `idempotency` off no layer is ever built, so `Identity` stands in.
#[cfg(not(feature = "idempotency"))]
use tower::layer::util::Identity as IdempotencyLayer;

use super::error::RouterBuildError;

/// The idempotency layer to mount on `route`, or `None` for a route that
/// opted out with `idempotent = false` ([`RouteIdempotency::Off`]).
///
/// [`RouteIdempotency::Off`]: crate::route::RouteIdempotency::Off
pub(super) const fn idempotency_layer_for_route<'a>(
    route: &Route,
    layers: &'a BuiltIdempotencyLayers,
    opaque_app_layers_present: bool,
) -> Option<&'a IdempotencyLayer> {
    if matches!(route.idempotency, crate::route::RouteIdempotency::Off) {
        None
    } else if opaque_app_layers_present {
        Some(&layers.manual)
    } else if route_uses_generated_replay_stop(route) {
        Some(&layers.route)
    } else {
        Some(&layers.manual)
    }
}

pub(super) const fn route_uses_generated_replay_stop(route: &Route) -> bool {
    matches!(
        route.idempotency,
        crate::route::RouteIdempotency::ReplayThroughInner
    )
}

pub(super) fn custom_layers_require_fail_closed_idempotency(
    custom_layers: &[crate::app::CustomLayerRegistration],
) -> bool {
    custom_layers
        .iter()
        .any(|registered| !is_idempotency_transparent_app_layer(registered))
}

pub(super) fn is_idempotency_transparent_app_layer(
    registered: &crate::app::CustomLayerRegistration,
) -> bool {
    registered
        .type_name
        .starts_with("autumn_web::session::SessionLayer<")
        || registered
            .type_name
            .starts_with("autumn::session::SessionLayer<")
        || registered.type_id
            == std::any::TypeId::of::<crate::session::SessionLayer<crate::session::MemoryStore>>()
        || is_i18n_bundle_extension_layer(registered.type_id)
        || is_edge_fallthrough_sentinel_strip_layer(registered.type_id)
        || is_require_api_token_layer(registered.type_id)
}

/// [`RequireApiToken`](crate::auth::RequireApiToken) registered directly via
/// `AppBuilder::layer` or `static_gate`.
///
/// It rejects a missing or revoked token before the idempotency layer runs,
/// and the principal it verifies is part of the idempotency storage key (the
/// `bearer-principal` component), so two token principals never share a cache
/// slot. That is the property the fail-closed path exists to provide, so
/// forcing it here only turned every same-client retry into a `409`. Matched
/// by `TypeId`: a `ServiceBuilder` stack that wraps it is a different type and
/// stays opaque.
pub(super) fn is_require_api_token_layer(type_id: std::any::TypeId) -> bool {
    type_id == std::any::TypeId::of::<crate::auth::RequireApiToken>()
}

/// The origin-only layer that strips the edge lane's internal fallthrough
/// sentinel header (issue #2244, `autumn::app::StripEdgeFallthroughSentinelLayer`).
///
/// It only ever removes one framework-owned response header — it never reads
/// or branches on caller identity, session, or tenant — so it cannot change
/// which cached response an idempotency replay serves. `app()` registers it
/// through the ordinary `AppBuilder::layer` path (like any other custom
/// layer), which is why it needs this same-shaped allowance as
/// `SessionLayer` and the i18n bundle extension: otherwise every app built
/// with the `edge` feature on would force fail-closed idempotency, whether
/// or not it ever calls `with_edge_kv`.
///
/// Matched by `TypeId`, not a name: a bespoke crate-private type, unlike a
/// name (even a function's), cannot collide with a user's own middleware.
#[cfg(feature = "edge")]
pub(super) fn is_edge_fallthrough_sentinel_strip_layer(type_id: std::any::TypeId) -> bool {
    type_id == std::any::TypeId::of::<crate::app::StripEdgeFallthroughSentinelLayer>()
}

#[cfg(not(feature = "edge"))]
pub(super) const fn is_edge_fallthrough_sentinel_strip_layer(_type_id: std::any::TypeId) -> bool {
    false
}

#[cfg(feature = "i18n")]
pub(super) fn is_i18n_bundle_extension_layer(type_id: std::any::TypeId) -> bool {
    type_id == std::any::TypeId::of::<axum::Extension<Arc<crate::i18n::Bundle>>>()
}

#[cfg(not(feature = "i18n"))]
pub(super) const fn is_i18n_bundle_extension_layer(_type_id: std::any::TypeId) -> bool {
    false
}

#[cfg(feature = "idempotency")]
/// Build the store for `backend`. `label` names the config section in errors.
pub(super) fn build_idempotency_store(
    backend: crate::config::IdempotencyBackend,
    config: &AutumnConfig,
    state: &AppState,
    ttl: Duration,
    label: &str,
) -> Result<std::sync::Arc<dyn IdempotencyStore>, RouterBuildError> {
    #[cfg(not(feature = "db"))]
    let _ = state;
    match backend {
        crate::config::IdempotencyBackend::Memory => {
            Ok(std::sync::Arc::new(MemoryIdempotencyStore::new(ttl)))
        }
        #[cfg(feature = "redis")]
        crate::config::IdempotencyBackend::Redis => {
            crate::idempotency::RedisIdempotencyStore::from_config(&config.idempotency)
                .map(|store| std::sync::Arc::new(store) as std::sync::Arc<dyn IdempotencyStore>)
                .map_err(RouterBuildError::InvalidIdempotencyBackend)
        }
        #[cfg(not(feature = "redis"))]
        crate::config::IdempotencyBackend::Redis => {
            let _ = config;
            Err(RouterBuildError::InvalidIdempotencyBackend(format!(
                "{label} backend 'redis' requires the autumn-web 'redis' feature \
                 flag; rebuild with --features redis or switch to backend = \"memory\""
            )))
        }
        #[cfg(feature = "db")]
        crate::config::IdempotencyBackend::Database => state.pool().map_or_else(
            || {
                Err(RouterBuildError::InvalidIdempotencyBackend(format!(
                    "{label} backend 'database' requires a configured database; \
                     set [database] url or switch to backend = \"memory\""
                )))
            },
            |pool| {
                Ok(std::sync::Arc::new(
                    crate::idempotency::DbIdempotencyStore::new(pool.clone(), ttl)
                        .with_legal_holds(state),
                ) as std::sync::Arc<dyn IdempotencyStore>)
            },
        ),
        #[cfg(not(feature = "db"))]
        crate::config::IdempotencyBackend::Database => {
            Err(RouterBuildError::InvalidIdempotencyBackend(format!(
                "{label} backend 'database' requires the autumn-web 'db' feature"
            )))
        }
    }
}

#[cfg(feature = "idempotency")]
/// Tell the operator when a request can outlive its in-flight lock. Then a
/// retry can run the handler while the first request still runs. Only a
/// handler that uses `IdempotencyTx::commit` on the database store is fenced.
pub(super) fn warn_on_short_in_flight_ttl(config: &AutumnConfig) {
    let in_flight_secs = config.idempotency.in_flight_ttl_secs;
    match config.server.timeouts.request_timeout_ms {
        None => tracing::info!(
            in_flight_ttl_secs = in_flight_secs,
            "no request timeout is set; an idempotent request that runs longer than \
             idempotency.in_flight_ttl_secs can run twice"
        ),
        Some(timeout_ms) if in_flight_secs.saturating_mul(1000) < timeout_ms => tracing::warn!(
            in_flight_ttl_secs = in_flight_secs,
            request_timeout_ms = timeout_ms,
            "idempotency.in_flight_ttl_secs is shorter than the request timeout; \
             a retry can run while the first request still runs"
        ),
        Some(_) => {}
    }
}

/// The lowest and highest `Retry-After` seconds on a timeout `503`.
pub(super) const TIMEOUT_RETRY_AFTER_SECS: std::ops::RangeInclusive<u64> = 1..=3;

/// A `Retry-After` value for a timeout `503`, from `entropy`. Each value in
/// [`TIMEOUT_RETRY_AFTER_SECS`] has about the same chance.
pub(super) fn timeout_retry_after_secs(entropy: &dyn crate::entropy::Entropy) -> u64 {
    let (low, high) = TIMEOUT_RETRY_AFTER_SECS.into_inner();
    low + entropy.next_u64() % (high - low + 1)
}

pub(super) struct BuiltIdempotencyLayers {
    route: IdempotencyLayer,
    pub(super) manual: IdempotencyLayer,
}

#[cfg(feature = "idempotency")]
pub(super) fn build_idempotency_layers(
    config: &AutumnConfig,
    state: &AppState,
) -> Result<Option<BuiltIdempotencyLayers>, RouterBuildError> {
    if !config.idempotency.enabled.unwrap_or(false) {
        return Ok(None);
    }

    let ttl = Duration::from_secs(config.idempotency.ttl_secs);
    let in_flight_ttl = Duration::from_secs(config.idempotency.in_flight_ttl_secs);
    let store = build_idempotency_store(
        config.idempotency.backend,
        config,
        state,
        ttl,
        "idempotency",
    )?;
    warn_on_short_in_flight_ttl(config);

    tracing::debug!(
        backend = ?config.idempotency.backend,
        ttl_secs = config.idempotency.ttl_secs,
        in_flight_ttl_secs = config.idempotency.in_flight_ttl_secs,
        "Idempotency-key middleware enabled"
    );

    let base = IdempotencyLayer::new(store)
        .with_ttl(ttl)
        .with_in_flight_ttl(in_flight_ttl)
        .with_metrics(state.metrics.clone())
        .with_entropy(state.entropy_arc());

    Ok(Some(BuiltIdempotencyLayers {
        route: base.clone().replay_through_inner(),
        manual: base.fail_closed_on_replay(),
    }))
}

#[cfg(not(feature = "idempotency"))]
#[allow(clippy::unnecessary_wraps)]
pub(super) fn build_idempotency_layers(
    _config: &AutumnConfig,
    _state: &AppState,
) -> Result<Option<BuiltIdempotencyLayers>, RouterBuildError> {
    Ok(None)
}
