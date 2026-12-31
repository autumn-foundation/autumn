//! The router build entry points and the pre-state assembly.

use std::sync::Arc;

use crate::app::ScopedGroup;
use crate::config::AutumnConfig;
#[cfg(feature = "maud")]
use crate::error_pages::SharedRenderer;
use crate::middleware::dev;
use crate::middleware::exception_filter::ExceptionFilter;
use crate::route::Route;
use crate::state::AppState;
/// With `idempotency` off no layer is ever built, so `Identity` stands in.
#[cfg(not(feature = "idempotency"))]
use tower::layer::util::Identity as IdempotencyLayer;

use super::aeo::build_aeo_site;
use super::collisions::{
    collect_user_get_paths, reject_duplicate_user_routes, reject_unregistered_api_versions,
};
#[cfg(feature = "openapi")]
use super::collisions::{reject_declared_routes_on_context_mounts, reject_openapi_path_collisions};
#[cfg(feature = "mcp")]
use super::collisions::{reject_mcp_path_collisions, validate_mcp_mount_path};
use super::error::RouterBuildError;
use super::guard_layers::build_load_shed_layer;
#[cfg(feature = "mcp")]
use super::guard_layers::build_maintenance_layer;
#[cfg(feature = "oauth2")]
use super::http_interceptor::HttpInterceptorLayer;
use super::idempotency_layers::{
    build_idempotency_layers, custom_layers_require_fail_closed_idempotency,
};
#[cfg(feature = "mcp")]
use super::ingress_layers::apply_rate_limit_middleware;
#[cfg(feature = "mcp")]
use super::ingress_layers::apply_trusted_proxies_middleware;
use super::ingress_layers::build_client_cert_requirement_layer;
use super::locale_prefix::mount_user_routes;
#[cfg(feature = "mcp")]
use super::middleware::apply_layers_in_registration_order;
use super::middleware::apply_middleware;
use super::mount::{
    mount_actuator_endpoints, mount_framework_routes, mount_probe_endpoints, mount_raw_routers,
    mount_scoped_groups,
};
#[cfg(feature = "openapi")]
use super::openapi_mount::build_openapi_router;
#[cfg(feature = "mcp")]
use super::openapi_mount::collect_openapi_docs;
use super::registered_layers::{ComposedRegisteredLayers, SharedServiceLayer};
use super::startup_barrier::apply_startup_barrier;
use super::static_render::{mounted_paths, routed_templates};
#[cfg(feature = "mcp")]
use super::timeout::apply_request_timeout_middleware;
use super::timeout::{build_route_criticality_table, build_route_timeout_table};
#[cfg(feature = "mcp")]
use super::trusted_host::TrustedHostPolicy;

/// Build the fully-configured Axum router from routes, config, and state.
///
/// Extracted from `AppBuilder::run` so the router construction logic is
/// testable without binding a real TCP listener.
///
/// # Panics
///
/// Panics when framework router assembly encounters invalid configuration.
/// Use [`try_build_router`] to handle configuration errors explicitly.
#[allow(dead_code)]
pub fn build_router(
    route_list: Vec<Route>,
    config: &AutumnConfig,
    state: AppState,
) -> axum::Router {
    try_build_router(route_list, config, state)
        .unwrap_or_else(|error| panic!("invalid router configuration: {error}"))
}

/// Checked variant of [`build_router`] that returns configuration errors
/// instead of panicking.
///
/// # Errors
///
/// Returns [`RouterBuildError`] when router assembly encounters invalid
/// framework configuration, such as an unusable session backend.
pub struct RouterContext {
    pub exception_filters: Vec<Arc<dyn ExceptionFilter>>,
    pub scoped_groups: Vec<ScopedGroup>,
    pub merge_routers: Vec<axum::Router<AppState>>,
    pub nest_routers: Vec<(String, axum::Router<AppState>)>,
    /// Route tables declared for otherwise-opaque `nest` mounts via
    /// [`AppBuilder::declare_plugin_routes`](crate::app::AppBuilder::declare_plugin_routes).
    ///
    /// A nested router is normally opaque — axum exposes no way to enumerate
    /// it — which is why the duplicate-route preflight has to skip it. A plugin
    /// that declares its routes hands over that table anyway, and for a
    /// sandboxed plugin the manifest *is* the table. Carrying it here lets
    /// [`reject_duplicate_user_routes`] check a declared mount against the
    /// application's own routes, so an artifact declaring a path the app
    /// already serves is a typed startup error instead of a panic inside
    /// `Router::nest`.
    pub declared_routes: Vec<crate::route_listing::RouteInfo>,
    /// Custom Tower layers registered via
    /// [`AppBuilder::layer`](crate::app::AppBuilder::layer). Applied inside
    /// [`RequestIdLayer`] and the session layer on the ingress path so user
    /// middleware observes the generated request ID and session context.
    ///
    /// **SSG/ISG mode trade-off**: when `dist_dir` is active, layers are
    /// moved outside the static-first middleware so they can process
    /// pre-rendered responses (e.g. compression).  As a side effect they also
    /// run *before* `RequestIdLayer`, session, `MetricsLayer`, and
    /// `ExceptionFilterLayer` for all requests (static and dynamic).  Layers
    /// that depend on extensions set by those framework layers — such as the
    /// request ID or session data — will not find them in SSG mode.
    pub custom_layers: Vec<crate::app::CustomLayerRegistration>,
    /// Pre-static gate layers registered via
    /// [`AppBuilder::static_gate`](crate::app::AppBuilder::static_gate).
    /// Applied as the **outermost** middleware — outside the session layer and
    /// ahead of the static-first middleware — so they can auth-gate / redirect
    /// a request before a cached SSG/ISG page is served. Unlike
    /// [`custom_layers`](Self::custom_layers), these always run in this
    /// outermost position in both static and fully-dynamic modes, and never
    /// see the session extension.
    pub static_gate_layers: Vec<crate::app::CustomLayerRegistration>,
    #[cfg(feature = "maud")]
    pub error_page_renderer: Option<SharedRenderer>,
    /// Custom session store installed via
    /// [`AppBuilder::with_session_store`](crate::app::AppBuilder::with_session_store).
    /// When `Some`, [`build_session_layer`](crate::session::build_session_layer)
    /// uses it directly and skips the config-driven backend selection.
    pub session_store: Option<Arc<dyn crate::session::BoxedSessionStore>>,
    /// `OpenAPI` generation configuration. When `Some`, the router mounts
    /// an `openapi.json` endpoint and (optionally) a Swagger UI page
    /// describing the application's routes.
    ///
    /// Gated behind the `openapi` feature.
    #[cfg(feature = "openapi")]
    pub openapi: Option<crate::openapi::OpenApiConfig>,
    /// MCP (Model Context Protocol) runtime config. When `Some`, the router
    /// mounts a Streamable-HTTP MCP endpoint that projects opted-in routes as
    /// agent-callable tools and dispatches `tools/call` through the real
    /// handler pipeline.
    ///
    /// Gated behind the `mcp` feature.
    #[cfg(feature = "mcp")]
    pub mcp: Option<crate::mcp::McpRuntime>,
    /// `WebMCP` settings (from `AppBuilder::mount_webmcp`). With `Some`, the
    /// router serves the tool list at `/_autumn/webmcp/tools.json`.
    #[cfg(feature = "webmcp")]
    pub webmcp: Option<crate::webmcp::WebMcpRuntime>,
}

/// Checked variant of [`build_router`] that returns configuration errors
/// instead of panicking.
///
/// # Errors
///
/// Returns [`RouterBuildError`] when router assembly encounters invalid
/// framework configuration, such as an unusable session backend.
pub fn try_build_router(
    route_list: Vec<Route>,
    config: &AutumnConfig,
    state: AppState,
) -> Result<axum::Router, RouterBuildError> {
    try_build_router_with_layers(route_list, config, state, Vec::new())
}

/// [`try_build_router`] plus caller-supplied app-wide Tower layers.
///
/// The layers are handed to the same [`RouterContext::custom_layers`] slot
/// that [`AppBuilder::layer`](crate::app::AppBuilder::layer) uses, so they
/// land in the identical stack position (inside `RequestId` and the session
/// layer, outside CSRF/CORS) and compose with the identical ordering
/// contract — the first registration is the outermost layer on ingress.
///
/// Exists for `SystemTest::layer` (feature `system-tests`, hence no intra-doc
/// link from this always-compiled module): a browser test that registers its
/// app's middleware must observe exactly the stack the real app serves,
/// otherwise the harness lies about what production does.
///
/// # Errors
///
/// Returns [`RouterBuildError`] when router assembly encounters invalid
/// framework configuration, such as an unusable session backend.
pub fn try_build_router_with_layers(
    route_list: Vec<Route>,
    config: &AutumnConfig,
    state: AppState,
    custom_layers: Vec<crate::app::CustomLayerRegistration>,
) -> Result<axum::Router, RouterBuildError> {
    let startup_barrier_state = state.clone();
    let router = try_build_router_inner(
        route_list,
        config,
        state,
        RouterContext {
            exception_filters: Vec::new(),
            scoped_groups: Vec::new(),
            merge_routers: Vec::new(),
            nest_routers: Vec::new(),
            declared_routes: Vec::new(),
            custom_layers,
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
        },
    )?;
    Ok(apply_startup_barrier(
        router,
        config,
        &startup_barrier_state,
    ))
}

/// Build a router that includes user-supplied raw Axum routers.
///
/// Like [`build_router`], but also merges and nests additional raw
/// Axum routers. This is primarily useful for integration testing;
/// in production, use [`AppBuilder::merge`](crate::app::AppBuilder::merge) and [`AppBuilder::nest`](crate::app::AppBuilder::nest).
///
/// # Panics
///
/// Panics when framework router assembly encounters invalid configuration.
/// Use [`try_build_router_merged`] to handle configuration errors explicitly.
#[allow(dead_code)]
pub fn build_router_merged(
    route_list: Vec<Route>,
    config: &AutumnConfig,
    state: AppState,
    merge_routers: Vec<axum::Router<AppState>>,
    nest_routers: Vec<(String, axum::Router<AppState>)>,
) -> axum::Router {
    try_build_router_merged(route_list, config, state, merge_routers, nest_routers)
        .unwrap_or_else(|error| panic!("invalid router configuration: {error}"))
}

/// Checked variant of [`build_router_merged`] that returns configuration
/// errors instead of panicking.
///
/// # Errors
///
/// Returns [`RouterBuildError`] when router assembly encounters invalid
/// framework configuration, such as an unusable session backend.
#[allow(dead_code)]
pub fn try_build_router_merged(
    route_list: Vec<Route>,
    config: &AutumnConfig,
    state: AppState,
    merge_routers: Vec<axum::Router<AppState>>,
    nest_routers: Vec<(String, axum::Router<AppState>)>,
) -> Result<axum::Router, RouterBuildError> {
    let startup_barrier_state = state.clone();
    let router = try_build_router_inner(
        route_list,
        config,
        state,
        RouterContext {
            exception_filters: Vec::new(),
            scoped_groups: Vec::new(),
            merge_routers,
            nest_routers,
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
        },
    )?;
    Ok(apply_startup_barrier(
        router,
        config,
        &startup_barrier_state,
    ))
}

pub fn try_build_router_inner(
    route_list: Vec<Route>,
    config: &AutumnConfig,
    state: AppState,
    ctx: RouterContext,
) -> Result<axum::Router, RouterBuildError> {
    // Fully-dynamic path: nothing wraps this router afterwards, so
    // `build_router_pre_state` applies the security headers itself and merges MCP
    // internally. `ctx.custom_layers` is not drained, so the MCP dispatch clone
    // already carries them and needs no extra layers.
    let (router, deferred_mcp) =
        build_router_pre_state(route_list, config, &state, ctx, None, false, Vec::new())?;
    debug_assert!(
        deferred_mcp.is_none(),
        "the fully-dynamic path always merges MCP internally"
    );
    Ok(router.with_state(state))
}

/// Build a probe-only router for the [`Worker`](crate::config::ProcessRole::Worker)
/// process role.
///
/// A worker replica runs job workers and the cron scheduler but serves no user
/// routes. It still binds the HTTP listener so orchestrators can supervise it,
/// exposing **only** the framework liveness/readiness/startup/health probes
/// (per `config.health.*`) and the actuator (`/actuator/*`, so `/actuator/jobs`
/// works). This mirrors how [`try_build_router_with_static_inner`] finalizes the
/// full router — same startup barrier and `with_state` — so probe/actuator
/// behavior is identical, only the user route table is absent.
///
/// # Errors
///
/// Returns [`RouterBuildError`] when the actuator prefix collides with a probe
/// path (the same guard the full build path applies).
pub fn try_build_probe_only_router(
    config: &AutumnConfig,
    state: AppState,
) -> Result<axum::Router, RouterBuildError> {
    let barrier_state = state.clone();
    // A worker replica serves no user routes, so nothing can shadow a probe.
    let no_user_routes = std::collections::HashSet::new();
    let (mounted_probe_paths, router) =
        mount_probe_endpoints(axum::Router::<AppState>::new(), config, &no_user_routes);
    let router = mount_actuator_endpoints(router, config, &mounted_probe_paths)?;
    let router = router.with_state(state);
    let router = apply_startup_barrier(router, config, &barrier_state);
    // This router skips `apply_middleware` but is served on the same (possibly
    // mTLS) listener, so apply the route-level client-cert requirement (#1640)
    // here too, or a `required_paths` prefix covering `/actuator/` would not
    // hold on a worker.
    if let Some(require_client_cert) = build_client_cert_requirement_layer(config) {
        return Ok(router.layer(require_client_cert));
    }
    Ok(router)
}

/// Prepared MCP exposure carried through `build_router_pre_state`: the mount
/// path, the derived tool catalog, and the optional whole-endpoint auth layer.
#[cfg(feature = "mcp")]
pub(super) type McpPrepared = (
    String,
    Vec<crate::mcp::McpToolInfo>,
    Option<crate::mcp::McpEndpointLayer>,
    crate::mcp::McpTaskConfig,
    Option<String>,
    crate::mcp::McpCatalog,
);

/// Like [`try_build_router_inner`] but returns `Router<AppState>` before
/// [`with_state`](axum::Router::with_state) is called.  Used by
/// [`try_build_router_with_static_inner`] so that user layers and the static
/// file middleware can be applied to the typed router before state is baked in.
#[allow(clippy::too_many_lines)]
// `mcp_dispatch_extra_layers` is unused without `mcp`; `needless_pass_by_value`
// is reported on the function, so the allow cannot sit on the parameter.
#[cfg_attr(not(feature = "mcp"), allow(clippy::needless_pass_by_value))]
pub(super) fn build_router_pre_state(
    route_list: Vec<Route>,
    config: &AutumnConfig,
    state: &AppState,
    #[cfg_attr(not(feature = "mcp"), allow(unused_mut))] mut ctx: RouterContext,
    // Set by the SSG path, which drains `ctx.custom_layers` before this call, so
    // the idempotency selector still sees whether the app registered layers.
    opaque_app_layers_override: Option<bool>,
    // SSG/ISG: the caller applies one `SecurityHeadersLayer` outside the
    // static-first middleware, so applying it here too would double it and break
    // CSP nonces. When false, it is applied below as the outermost layer.
    defer_security_headers: bool,
    // A clone of the app's custom layers, applied only to the MCP dispatch clone.
    // Empty in the fully-dynamic path, where `ctx.custom_layers` is already in
    // `router`. In static/ISR mode the caller drains `ctx.custom_layers` to apply
    // them outside the static-first middleware, so MCP dispatch needs this copy.
    #[cfg_attr(not(feature = "mcp"), allow(unused_variables))] mcp_dispatch_extra_layers: Vec<
        crate::app::CustomLayerRegistration,
    >,
) -> Result<
    (
        axum::Router<AppState>,
        // The `/mcp` router, held back for the caller when
        // `defer_security_headers` is true. `None` otherwise (merged here) or
        // when MCP is not configured.
        Option<axum::Router<AppState>>,
    ),
    RouterBuildError,
> {
    let versions = state.extension::<crate::app::RegisteredApiVersions>();
    let registered_versions: std::collections::HashSet<&str> = versions
        .as_ref()
        .map(|v| v.0.iter().map(|av| av.version.as_str()).collect())
        .unwrap_or_default();

    reject_unregistered_api_versions(&route_list, &ctx.scoped_groups, &registered_versions)?;

    // Before any mount, so a shared `(method, path)` is a typed error rather than a
    // `MethodRouter::merge` panic (#1012). Before the OpenAPI/MCP preflights, so
    // the error is always `DuplicateUserRoute`.
    reject_duplicate_user_routes(
        &route_list,
        &ctx.scoped_groups,
        &ctx.merge_routers,
        &ctx.nest_routers,
        &ctx.declared_routes,
        config,
    )?;

    // The OpenAPI and MCP mounts live on `ctx`, not on the config, so the
    // framework check inside the call above cannot see them.
    #[cfg(feature = "openapi")]
    reject_declared_routes_on_context_mounts(&ctx.declared_routes, ctx.openapi.as_ref(), {
        #[cfg(feature = "mcp")]
        {
            ctx.mcp.as_ref().map(|rt| rt.mount_path.as_str())
        }
        #[cfg(not(feature = "mcp"))]
        {
            None
        }
    })?;

    #[cfg(feature = "openapi")]
    reject_openapi_path_collisions(
        ctx.openapi.as_ref(),
        &route_list,
        &ctx.scoped_groups,
        &ctx.merge_routers,
        &ctx.nest_routers,
        config,
    )?;

    // Built before `mount_user_routes` consumes `route_list`.
    #[cfg(feature = "openapi")]
    let openapi_router = build_openapi_router(
        &route_list,
        &ctx.scoped_groups,
        ctx.openapi.as_ref(),
        &config.session.cookie_name,
        versions.as_ref().map_or(&[], |v| v.0.as_slice()),
    )?;

    // Prepared before `route_list` is consumed. A bad or colliding mount path is
    // a typed error here instead of an axum panic at merge time.
    #[cfg(feature = "mcp")]
    let mcp_prepared: Option<McpPrepared> = if let Some(rt) = ctx.mcp.take() {
        let path = rt.mount_path.as_str();
        validate_mcp_mount_path(path)?;
        reject_mcp_path_collisions(
            path,
            &route_list,
            &ctx.scoped_groups,
            config,
            ctx.openapi.as_ref(),
            &ctx.merge_routers,
            &ctx.nest_routers,
        )?;
        let docs = collect_openapi_docs(&route_list, &ctx.scoped_groups);
        // The OpenAPI config makes tool `inputSchema`s reuse the served spec's
        // component schemas.
        let tools = crate::mcp::derive_tools(&docs, rt.expose_all, ctx.openapi.as_ref());
        // Drop a tool with a meta-tool name before the AEO documents read
        // the list, so they match the served catalog.
        let tools = crate::mcp::drop_reserved_tools(tools, rt.catalog);
        Some((
            rt.mount_path,
            tools,
            rt.endpoint_layer,
            rt.tasks,
            rt.instructions,
            rt.catalog,
        ))
    } else {
        None
    };

    // WebMCP (#2619): derive the page tools with the `/mcp` derivation and keep
    // the list in state. The fallback serves it, so a user route wins. The AEO
    // site below reads the names so its script does not register them twice.
    #[cfg(feature = "webmcp")]
    if let Some(rt) = ctx.webmcp.take() {
        let docs = collect_openapi_docs(&route_list, &ctx.scoped_groups);
        crate::webmcp::install(state, &docs, rt, ctx.openapi.as_ref(), config);
    } else {
        crate::webmcp::install_empty(state, config);
    }

    // Agent readiness (AEO): snapshot the app before `route_list` is consumed. The
    // fallback serves the documents and the response layer reads the same
    // snapshot (see `crate::aeo`).
    #[cfg(feature = "openapi")]
    let aeo_openapi = ctx.openapi.as_ref();
    #[cfg(not(feature = "openapi"))]
    let aeo_openapi: Option<&()> = None;
    #[cfg(feature = "mcp")]
    let aeo_mcp = mcp_prepared.as_ref();
    #[cfg(not(feature = "mcp"))]
    let aeo_mcp: Option<&()> = None;
    if config.aeo.enabled
        && ctx.nest_routers.iter().any(|(prefix, _)| {
            let prefix = prefix.trim_end_matches('/');
            prefix.is_empty() || prefix == "/.well-known"
        })
    {
        tracing::warn!(
            "aeo: a router nested at /.well-known answers every path under it; the \
             generated /.well-known documents (agent skills, ARD, server card) are hidden"
        );
    }
    state.insert_extension(build_aeo_site(
        config,
        state,
        &route_list,
        &ctx.scoped_groups,
        !ctx.merge_routers.is_empty(),
        aeo_openapi,
        aeo_mcp,
    ));
    if config.aeo.enabled && !config.aeo.paid_routes.is_empty() {
        state.insert_extension(crate::aeo::commerce::RoutedTemplates {
            mounted: routed_templates(&route_list, &ctx.scoped_groups, config),
            nested: route_list
                .iter()
                .filter(|r| mounted_paths(r.path, config) != [r.path])
                .map(|r| r.path.to_owned())
                .collect(),
        });
    }

    let route_timeouts = build_route_timeout_table(&route_list, &ctx.scoped_groups, config);
    let criticality_layer = crate::middleware::criticality::CriticalityLayer::from_table(
        build_route_criticality_table(&route_list, &ctx.scoped_groups, config),
        config.server.admission.trust_criticality_header,
    );

    let idempotency_layers = build_idempotency_layers(config, state)?;
    // An auth/tenant layer in either `.layer(..)` or `.static_gate(..)` forces
    // fail-closed idempotent replay, so a cached mutation is never replayed to a
    // different principal sending the same Idempotency-Key.
    let opaque_app_layers_present = opaque_app_layers_override.unwrap_or_else(|| {
        custom_layers_require_fail_closed_idempotency(&ctx.custom_layers)
            || custom_layers_require_fail_closed_idempotency(&ctx.static_gate_layers)
    });
    // Probes yield to a user `GET` at the same path instead of panicking on the
    // overlap (#1971).
    let user_get_paths = collect_user_get_paths(&route_list, &ctx.scoped_groups);

    let mut router = mount_user_routes(
        route_list,
        &ctx.scoped_groups,
        &ctx.declared_routes,
        idempotency_layers.as_ref(),
        opaque_app_layers_present,
        state,
        config,
    )?;

    let dev_reload_enabled = dev::is_enabled_with_env(&crate::config::OsEnv);

    router = mount_framework_routes(router, config, dev_reload_enabled);

    let (mounted_probe_paths, router_with_probes) =
        mount_probe_endpoints(router, config, &user_get_paths);
    router = router_with_probes;

    router = mount_actuator_endpoints(router, config, &mounted_probe_paths)?;

    #[cfg(feature = "openapi")]
    if let Some(openapi_router) = openapi_router {
        router = router.merge(openapi_router);
    }

    // `/static/*` comes from the binary when an embedded tree is registered, else
    // from the project's `static/` directory (which keeps dev hot-reload working).
    // Fingerprinted assets get an immutable one-year `Cache-Control`.
    #[cfg(feature = "embed-assets")]
    let embedded_static = crate::assets::embedded_static_dir().is_some();
    #[cfg(not(feature = "embed-assets"))]
    let embedded_static = false;

    if embedded_static {
        #[cfg(feature = "embed-assets")]
        {
            router = router.route(
                "/static/{*path}",
                axum::routing::get(crate::assets::serve_embedded),
            );
        }
    } else {
        let env = crate::config::OsEnv;
        let static_dir = crate::app::project_dir("static", &env);
        router = router.nest_service("/static", tower_http::services::ServeDir::new(&static_dir));
    }
    router = router.layer(crate::assets::AssetCacheControlLayer);

    router = mount_scoped_groups(
        router,
        ctx.scoped_groups,
        idempotency_layers.as_ref(),
        state,
    );

    router = mount_raw_routers(
        router,
        ctx.merge_routers,
        ctx.nest_routers,
        idempotency_layers.as_ref(),
    );

    // The origin half of the `EdgeAssets` seam: an `#[edge]` page links the
    // asset URLs this process gives. A process default, not a layer: every
    // route gets it (also scoped, merged and nested ones), at no cost per
    // request.
    #[cfg(feature = "edge")]
    autumn_edge::ui::EdgeAssets::install_origin_default(autumn_edge::ui::EdgeAssets::new(
        std::sync::Arc::new(crate::assets::Fingerprinted),
    ));

    // Gate layers go on last, after the MCP dispatch clone is taken, so a
    // `tools/call` replay never traverses the page-cache gate. Empty in the
    // SSG/ISG path, whose caller already drained them.
    let static_gate_layers = std::mem::take(&mut ctx.static_gate_layers);

    // Cloned (it shares an `Arc` in-flight counter) onto the `/mcp` envelope too,
    // so both ingress surfaces admit against one ceiling.
    let load_shed_layer = build_load_shed_layer(config, state);
    #[cfg(feature = "mcp")]
    let mcp_load_shed_layer = load_shed_layer.clone();

    router = apply_middleware(
        router,
        config,
        state,
        ctx.exception_filters,
        ctx.custom_layers,
        #[cfg(feature = "maud")]
        ctx.error_page_renderer,
        ctx.session_store,
        route_timeouts,
        criticality_layer,
        load_shed_layer,
        defer_security_headers,
    )?;

    if dev_reload_enabled {
        // Tuple order is outermost first, so `inject_live_reload` wraps
        // `disable_static_cache` (#2193).
        router = router.layer((
            axum::middleware::from_fn(dev::inject_live_reload),
            axum::middleware::from_fn(dev::disable_static_cache),
        ));
    }

    let is_dev_profile = crate::config::profile_is_dev(config.profile.as_deref());
    if is_dev_profile {
        // A route_layer, so `MatchedPath` is already set for the dev error overlay.
        router = router.route_layer(axum::middleware::from_fn(
            crate::middleware::dev::capture_matched_path_middleware,
        ));
    }
    if is_dev_profile {
        let buf = crate::inspector::InspectorBuffer::new(config.dev.inspector_capacity);
        let inspector_path = config.dev.inspector_path.clone();
        let threshold = config.dev.inspector_n_plus_one_threshold;

        // Merged after `apply_middleware`, so the inspector UI does not inherit
        // the mTLS route requirement (#1640); apply it here.
        let mut inspector = crate::inspector::inspector_router(buf.clone(), &inspector_path);
        if let Some(require_client_cert) = build_client_cert_requirement_layer(config) {
            inspector = inspector.layer(require_client_cert);
        }
        router = router.merge(inspector);
        tracing::debug!(
            path = %inspector_path,
            "Mounted dev request inspector"
        );

        // Outermost so it records every route; it skips its own path prefix.
        let layer = crate::inspector::InspectorLayer::new(buf, threshold, inspector_path)
            .with_session_cookie_name(config.session.cookie_name.clone());
        router = router.layer(layer);
    }
    // The devtools protocol. `DevProof::mint` is the only way in: the `dev`
    // profile, a debug build and `[dev] devtools = true`.
    if let Some(proof) = crate::devtools::DevProof::mint(config) {
        let mounted = crate::devtools::mount(proof, config, state);
        // Merged after `apply_middleware` like the inspector, so the app's CORS
        // and session layers do not wrap it; the mTLS requirement still does.
        let mut devtools = mounted.router;
        if let Some(require_client_cert) = build_client_cert_requirement_layer(config) {
            devtools = devtools.layer(require_client_cert);
        }
        router = router.merge(devtools);
        // Outermost of all, so it sees `X-Request-Id` and the error metadata
        // on every response, the inspector's included.
        router = router.layer(mounted.layer);
    }

    #[cfg(feature = "oauth2")]
    let http_interceptor = HttpInterceptorLayer::new(state.clone());
    #[cfg(not(feature = "oauth2"))]
    let http_interceptor = tower::layer::util::Identity::new();

    // The event-bus context makes a free `events::publish` in a handler dispatch
    // against this app, not the process-global bus, so parallel in-process apps
    // stay isolated. Tuple order is outermost first (#2193).
    let event_context = (
        crate::events::EventAppContextLayer::new(state.clone()),
        http_interceptor,
        // Below it is the merged stack as one erased `Route`. A clone from a
        // level above stops here, so a request clones that stack fewer times.
        SharedServiceLayer,
    );
    // The MCP dispatch clone goes between the event context and the security
    // headers. Without it, one `Router::layer` call applies both.
    #[cfg(feature = "mcp")]
    let takes_dispatch_clone = mcp_prepared.is_some();
    #[cfg(not(feature = "mcp"))]
    let takes_dispatch_clone = false;
    let headers_with_context = !defer_security_headers && !takes_dispatch_clone;
    let (router, static_gate_layers) = if headers_with_context {
        let router = apply_security_headers(router, config, static_gate_layers, event_context);
        (router, Vec::new())
    } else {
        (router.layer(event_context), static_gate_layers)
    };

    // MCP mounts last: `tools/call` dispatches into a clone of the assembled
    // router, so it traverses the same routes and middleware as an HTTP request,
    // and the clone is taken before the MCP route exists, so it cannot recurse.
    //
    // The clone has no `static_gate` layers: a page-cache gate redirects
    // browsers, which means nothing to JSON-RPC. MCP auth belongs in route
    // guards, `#[secured]` or the session, which the clone does traverse.
    //
    // `AppBuilder::layer` layers can carry real auth, so the clone must run them.
    // In static/ISR mode the caller drains them to apply outside the static-first
    // middleware, so `mcp_dispatch_extra_layers` carries a copy for the clone
    // alone. In that mode `mcp_router` is also handed back unmerged: merged here,
    // the caller's reapplied layers would wrap the live `/mcp` envelope as well
    // and run twice per `tools/call`.
    #[cfg(feature = "mcp")]
    let (router, deferred_mcp_router) =
        if let Some((mount_path, tools, endpoint_layer, tasks, instructions, catalog)) =
            mcp_prepared
        {
            // `SecurityHeadersLayer` is applied after this clone, but it also
            // injects `CspNonce`, so a replayed handler using that extractor would
            // 500 without it: re-attach it to the clone only. `serve_mcp` discards
            // the replay's response headers, so nothing is duplicated.
            let dispatch = apply_layers_in_registration_order(
                router.clone(),
                mcp_dispatch_extra_layers,
                "Custom (MCP dispatch parity, static/ISR mode)",
            )
            .layer(crate::security::SecurityHeadersLayer::from_config(
                &config.security.headers,
            ))
            .with_state(state.clone());
            // Other tenancy sources key off headers/Host that dispatch already
            // forwards; a custom tenant header must be named.
            let tenant_header = (config.tenancy.enabled && config.tenancy.source == "header")
                .then(|| config.tenancy.header_name.clone());
            let wiring = crate::mcp::McpWiring {
                cors: config.cors.clone(),
                // Gates the same-origin shortcut against DNS rebinding.
                trusted_hosts: TrustedHostPolicy::from_config_with_state(config, state),
                tenant_header,
                csrf_header: config.security.csrf.token_header.to_ascii_lowercase(),
                // When the envelope is rate-limited (below), the replay is exempt
                // from the dispatch limiter so a call is counted once.
                envelope_rate_limited: config.security.rate_limit.enabled,
                // `dispatch` already carries the shared load-shed layer, so when the
                // envelope does too the replay is exempt and counted once.
                envelope_load_shed: mcp_load_shed_layer.is_some(),
                // The agent-authority audit path (#1691) reaches the `AuditLogger`
                // and the entropy seam through state.
                state: state.clone(),
                // Part of the credentials a task request is bound to.
                session_cookie: config.session.cookie_name.clone(),
                tasks,
                instructions,
                catalog,
                // Seals the `requestState` of an `InputRequiredResult`. With no
                // configured secret the key is random per process, so a retry
                // that reaches another replica asks for the input again.
                signing_keys: std::sync::Arc::new(crate::security::config::resolve_signing_keys(
                    &config.security.signing_secret,
                )),
            };
            let mut mcp_router =
                crate::mcp::build_mcp_router(&mount_path, tools, dispatch, wiring, endpoint_layer);
            // The `/mcp` router merges after `apply_middleware`, so the envelope
            // gets its own copy of each ingress layer below. The `tools/call`
            // replay already passes through them on the dispatch clone.
            //
            // Maintenance mode. Inner to `TrustedProxiesLayer`, so the maintenance
            // IP allow-list reads the proxy-resolved client, not a raw spoofable
            // `X-Forwarded-For`.
            mcp_router = mcp_router.layer(build_maintenance_layer(config, state));
            // mTLS route requirement (#1640), for a `required_paths` prefix that
            // covers the MCP mount.
            if let Some(require_client_cert) = build_client_cert_requirement_layer(config) {
                mcp_router = mcp_router.layer(require_client_cert);
            }
            // Load shedding (#1006), sharing the direct routes' in-flight counter.
            if let Some(load_shed) = mcp_load_shed_layer {
                // The envelope does not know the tool yet, so it admits as
                // `critical`. The replay then claims a slot at the tool route's own
                // class (#3068, #3186), so a `default` or `sheddable` tool is still
                // shed at its share. The marker links the replay to this admission.
                mcp_router = mcp_router
                    .layer(load_shed)
                    .layer(axum::Extension(crate::middleware::LoadShedEnvelope))
                    .layer(axum::Extension(crate::admission::Criticality::Critical));
            }
            // The endpoint's same-origin / DNS-rebinding check needs the
            // proxy-resolved `Host`, or it 403s a same-origin browser behind a
            // TLS-terminating proxy.
            mcp_router = apply_trusted_proxies_middleware(mcp_router, config);
            // Without this, axum's default 2 MiB limit, not the app's configured
            // one, governs the `tools/call` body.
            mcp_router = mcp_router.layer(axum::extract::DefaultBodyLimit::max(
                config.security.upload.max_request_size_bytes,
            ));
            // Throttles `secure_mcp` auth rejections, which never reach the dispatch
            // limiter. A `tools/call` is counted here and replayed with
            // `RateLimitExempt`, so it is counted once.
            //
            // Known limitation: with `key_strategy = AuthenticatedPrincipal` and
            // session auth, the envelope keys on the IP fallback (the session layer
            // does not wrap this router) and the replay is exempt, so a
            // session-authenticated MCP call misses its per-user bucket.
            mcp_router = apply_rate_limit_middleware(mcp_router, config, state);
            // The global inbound deadline bounds the whole envelope, including a
            // stalled Redis rate-limit decision and the dispatch replay. Outer to the
            // rate limiter, as in the main stack, and inner to security headers and
            // CORS so a timeout 503 stays CORS-readable. The mount path is fixed, so
            // the override table is empty.
            //
            // Known limitation: a tool whose route sets `timeout = "off"` or a longer
            // `timeout_ms` is still capped at the global default over MCP.
            // `mirror_cors = false`: the 503 already exits through the outer CORS
            // layer from `apply_mcp_cors_layer`.
            mcp_router = apply_request_timeout_middleware(
                mcp_router,
                config,
                state,
                std::sync::Arc::new(std::collections::HashMap::new()),
                false,
            );
            // The replay's headers are discarded when `serve_mcp` rebuilds the
            // JSON-RPC response, so the envelope needs its own security headers.
            mcp_router = mcp_router.layer(crate::security::SecurityHeadersLayer::from_config(
                &config.security.headers,
            ));
            // Outermost, so 401/403, 413 and 429 responses produced before
            // `serve_mcp` runs stay readable by an allowlisted browser.
            mcp_router = crate::mcp::apply_mcp_cors_layer(mcp_router, &config.cors);
            // SSG/ISG: the caller merges `mcp_router` after reapplying custom
            // layers, so the live envelope never runs them (see above).
            if defer_security_headers {
                (router, Some(mcp_router))
            } else {
                (router.merge(mcp_router), None)
            }
        } else {
            (router, None)
        };
    #[cfg(not(feature = "mcp"))]
    let deferred_mcp_router: Option<axum::Router<AppState>> = None;

    // Applied after the MCP dispatch clone, so the gate stays out of `tools/call`.
    // One application keeps CSP nonces consistent. In the SSG/ISG path the caller
    // applies both, so this is a no-op.
    let router = if defer_security_headers || headers_with_context {
        router
    } else {
        apply_security_headers(
            router,
            config,
            static_gate_layers,
            tower::layer::util::Identity::new(),
        )
    };

    Ok((router, deferred_mcp_router))
}

/// Apply the security headers, the pre-static gates and `inner` in one
/// `Router::layer` call.
///
/// Security headers go outermost, so a gate redirect or 401 still carries them.
fn apply_security_headers<L>(
    router: axum::Router<AppState>,
    config: &AutumnConfig,
    static_gate_layers: Vec<crate::app::CustomLayerRegistration>,
    inner: L,
) -> axum::Router<AppState>
where
    L: tower::Layer<axum::routing::Route> + Clone + Send + Sync + 'static,
    L::Service: tower::Service<
            axum::extract::Request,
            Response = axum::response::Response,
            Error = std::convert::Infallible,
        > + Clone
        + Send
        + Sync
        + 'static,
    <L::Service as tower::Service<axum::extract::Request>>::Future: Send + 'static,
{
    let headers = crate::security::SecurityHeadersLayer::from_config(&config.security.headers);
    if static_gate_layers.is_empty() {
        return router.layer((headers, inner));
    }
    tracing::debug!(
        count = static_gate_layers.len(),
        "Pre-static gate Tower layers applied"
    );
    // Tuple order is outermost first: security headers wrap the gates.
    router.layer((
        headers,
        ComposedRegisteredLayers::new(static_gate_layers),
        inner,
    ))
}
