//! Router construction and configuration.
//!
//! This module handles assembling the final [`axum::Router`] from the various
//! components configured in [`AppBuilder`](crate::app::AppBuilder), including
//! user routes, static files, middleware, error pages, and framework endpoints
//! like actuators and probes.

// autumn-determinism-gate: production code in this module must read time and
// mint identifiers through the framework's injected seams (ClockSource /
// Entropy), never `Instant::now()` / `Timestamp::now()` / `SystemTime::now()` /
// `Uuid::new_v4()` directly. See CONTRIBUTING.md "Determinism seam gate"
// (issue #1797). Justify exceptions with
// #[allow(clippy::disallowed_methods, reason = "…")] at the narrowest scope.
#![cfg_attr(not(test), deny(clippy::disallowed_methods))]

#[cfg(test)]
use std::sync::Arc;

#[cfg(test)]
use crate::config::AutumnConfig;
#[cfg(test)]
use crate::middleware::RequestIdLayer;
#[cfg(test)]
use crate::route::Route;
#[cfg(test)]
use crate::state::AppState;
#[cfg(test)]
use axum::response::IntoResponse;
#[cfg(test)]
use http::StatusCode;
/// With `idempotency` off no layer is ever built, so `Identity` stands in.
#[cfg(not(feature = "idempotency"))]
use tower::layer::util::Identity as IdempotencyLayer;

pub const DEFAULT_FAVICON_PATH: &str = "/favicon.ico";

mod aeo;
mod build;
mod collisions;
mod compression;
mod cors;
mod error;
mod framework_assets;
mod guard_layers;
mod http_interceptor;
mod idempotency_layers;
mod ingress_layers;
mod locale_prefix;
mod middleware;
mod mount;
mod openapi_mount;
mod registered_layers;
mod startup_barrier;
mod static_render;
mod timeout;
mod trusted_host;
mod versioning;

#[cfg(test)]
use self::aeo::build_aeo_site;
#[cfg(test)]
use self::collisions::collect_framework_get_paths;
#[cfg(test)]
use self::idempotency_layers::custom_layers_require_fail_closed_idempotency;
#[cfg(test)]
#[cfg(feature = "openapi")]
use self::openapi_mount::build_openapi_router;
#[cfg(test)]
use self::registered_layers::ComposedRegisteredLayers;
#[cfg(test)]
use self::static_render::static_page_routes;

#[cfg(test)]
pub use self::build::build_router;
#[cfg(feature = "system-tests")]
pub use self::build::try_build_router_with_layers;
pub use self::build::{RouterContext, try_build_probe_only_router, try_build_router_inner};
#[cfg(feature = "openapi")]
pub use self::collisions::reject_duplicate_user_routes;
#[cfg(feature = "openapi")]
pub use self::collisions::reject_unregistered_api_versions;
#[cfg(feature = "openapi")]
pub use self::collisions::{
    reject_declared_routes_on_context_mounts, reject_openapi_path_collisions,
    validate_openapi_mount_paths,
};
#[cfg(feature = "mcp")]
pub use self::collisions::{reject_mcp_path_collisions, validate_mcp_mount_path};
pub use self::cors::mirror_cors_headers;
pub use self::error::RouterBuildError;
#[cfg(all(feature = "oauth2", test))]
pub use self::http_interceptor::HttpInterceptorService;
#[cfg(feature = "i18n")]
pub use self::locale_prefix::{matches_locale_exclude_prefix, validated_locale_prefix_locales};
pub use self::openapi_mount::join_nested_path;
#[cfg(feature = "openapi")]
pub use self::openapi_mount::{collect_openapi_docs, extract_path_params};
#[cfg(test)]
pub use self::startup_barrier::StartupBarrierLayer;
#[cfg(test)]
pub use self::startup_barrier::StartupBarrierService;
#[cfg(test)]
pub use self::startup_barrier::StartupBarrierState;
pub use self::startup_barrier::path_matches_route_prefix;
#[cfg(test)]
pub use self::static_render::build_router_with_static;
#[cfg(test)]
pub use self::static_render::try_build_router_with_static_inner;
pub use self::static_render::{
    partition_custom_layers_for_static_render, try_build_router_with_static_pages,
};
#[cfg(test)]
pub use self::timeout::RequestTimeoutService;
pub use self::timeout::{RequestDeadlineCancelled, RouteAttrTable};
#[cfg(feature = "iroh")]
pub use self::trusted_host::TransportVerifiedHost;
#[cfg(feature = "mcp")]
pub use self::trusted_host::TrustedHostPolicy;
#[cfg(test)]
pub use self::trusted_host::TrustedHostService;
#[cfg(any(fuzzing, feature = "mcp", feature = "iroh"))]
pub use self::trusted_host::extract_host_without_port;
#[cfg(feature = "mcp")]
pub use self::trusted_host::transport_verified_host;
pub use self::versioning::{RouteVersionMetadata, check_sunset};

#[cfg(test)]
mod tests;

#[cfg(all(test, feature = "htmx"))]
mod framework_scripts_tests;
#[cfg(test)]
mod trusted_host_tests;

#[cfg(test)]
mod proptests;
