//! The router with static-file-first serving.

use std::sync::Arc;

use crate::app::ScopedGroup;
use crate::config::AutumnConfig;
use crate::route::Route;
use crate::state::AppState;
/// With `idempotency` off no layer is ever built, so `Identity` stands in.
#[cfg(not(feature = "idempotency"))]
use tower::layer::util::Identity as IdempotencyLayer;

use super::aeo::aeo_x402_layer;
use super::build::{RouterContext, build_router_pre_state, try_build_router_inner};
use super::compression::apply_compression_middleware;
use super::error::RouterBuildError;
use super::guard_layers::{build_shadow_layer, install_outer_fault_injection};
use super::idempotency_layers::custom_layers_require_fail_closed_idempotency;
use super::ingress_layers::build_client_cert_requirement_layer;
#[cfg(feature = "i18n")]
use super::locale_prefix::{matches_locale_exclude_prefix, validated_locale_prefix_locales};
use super::middleware::apply_layers_in_registration_order;
use super::openapi_mount::join_nested_path;
use super::startup_barrier::apply_startup_barrier;

/// Build the router with optional static-file-first serving.
///
/// If `dist_dir` is `Some` and contains a valid `manifest.json`, the
/// returned router intercepts GET/HEAD requests whose path appears in
/// the manifest and serves pre-built HTML directly — before the dynamic
/// router runs.  This matches Next.js SSG/ISR semantics where static
/// pages always win over dynamic handlers.
///
/// Requests not in the manifest (including non-GET/HEAD methods) fall
/// through to the dynamic router unchanged.
///
/// When `dist_dir` is `None` or the manifest is missing, the returned
/// router is identical to [`build_router`].
///
/// This function is public primarily for integration testing.
///
/// # Panics
///
/// Panics when framework router assembly encounters invalid configuration.
/// Use [`try_build_router_with_static`] to handle configuration errors
/// explicitly.
#[allow(dead_code)]
pub fn build_router_with_static(
    route_list: Vec<Route>,
    config: &AutumnConfig,
    state: AppState,
    dist_dir: Option<&std::path::Path>,
) -> axum::Router {
    try_build_router_with_static(route_list, config, state, dist_dir)
        .unwrap_or_else(|error| panic!("invalid router configuration: {error}"))
}

/// Checked variant of [`build_router_with_static`] that returns configuration
/// errors instead of panicking.
///
/// # Errors
///
/// Returns [`RouterBuildError`] when router assembly encounters invalid
/// framework configuration, such as an unusable session backend.
#[allow(dead_code)]
pub fn try_build_router_with_static(
    route_list: Vec<Route>,
    config: &AutumnConfig,
    state: AppState,
    dist_dir: Option<&std::path::Path>,
) -> Result<axum::Router, RouterBuildError> {
    try_build_router_with_static_inner(
        route_list,
        config,
        state,
        dist_dir,
        RouterContext {
            exception_filters: Vec::new(),
            scoped_groups: Vec::new(),
            merge_routers: Vec::new(),
            nest_routers: Vec::new(),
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
    )
}

/// Partition `custom_layers` for the static render path (#2405).
///
/// Returns `(session_scoped, drained)`:
/// - `session_scoped`: layers that must stay on the inner (pre-layer) router —
///   the i18n ambient-locale layer, which reads the session and therefore
///   cannot run outside the static-first middleware (see #1384), and the i18n
///   bundle `Extension`, which `Locale::from_request_parts` reads the bundle
///   from exclusively. The build drops the drained set outright, so draining
///   the bundle would make translated `#[static_get]` handlers write
///   translation keys into `dist`. The extension inserts no headers and
///   rewrites nothing, so keeping it does not disturb the recorded
///   `Content-Type`.
/// - `drained`: everything else — the user layers the SSG serve path applies
///   outside the static-first middleware, to the cached response, at request
///   time.
///
/// Both the static build (`App::run_build_mode`) and ISR regeneration render
/// through the pre-layer router, so the recorded `Content-Type` and the body
/// on disk are the handler's own. Recording the post-layer output instead
/// double-applies the layers — once at generation, once per request — and,
/// because ISR's type guard sees the pre-layer response, refuses every
/// regeneration for an app with a `Content-Type`-rewriting layer, freezing
/// the route until the next build.
#[cfg(feature = "i18n")]
pub fn partition_custom_layers_for_static_render(
    custom_layers: Vec<crate::app::CustomLayerRegistration>,
) -> (
    Vec<crate::app::CustomLayerRegistration>,
    Vec<crate::app::CustomLayerRegistration>,
) {
    // The ambient-locale layer reads the signed session, and drained layers run outside
    // `SessionLayer` (#1384): a locale saved by `set_locale_in_session` would be invisible and
    // content would resolve from `Accept-Language`. The bundle `Extension` is the only source
    // `Locale::from_request_parts` reads the bundle from; without it `t()` writes raw keys into
    // the pre-rendered output. `partition` is stable, so the Extension stays outermost.
    let keep_type_ids = [
        std::any::TypeId::of::<crate::i18n::AmbientLocaleLayer>(),
        std::any::TypeId::of::<axum::Extension<Arc<crate::i18n::Bundle>>>(),
    ];
    custom_layers
        .into_iter()
        .partition(|r| keep_type_ids.contains(&r.type_id))
}

/// The same partition with the `i18n` feature off: nothing is session-scoped,
/// so every custom layer drains.
#[cfg(not(feature = "i18n"))]
pub const fn partition_custom_layers_for_static_render(
    custom_layers: Vec<crate::app::CustomLayerRegistration>,
) -> (
    Vec<crate::app::CustomLayerRegistration>,
    Vec<crate::app::CustomLayerRegistration>,
) {
    (Vec::new(), custom_layers)
}

/// For each pre-rendered page, the `GET` route template axum would match
/// it to, located with the router's own matcher. A page inside a locale nest
/// gets its nest prefix, as axum's `MatchedPath` does. `None` when no route
/// matches (a hand-written manifest entry).
pub(super) fn static_page_routes<'a>(
    pages: impl Iterator<Item = &'a String>,
    route_list: &[Route],
    scoped_groups: &[ScopedGroup],
    config: &AutumnConfig,
) -> std::collections::HashMap<String, Option<String>> {
    // Every `GET` route at the path it is mounted at, so the matcher picks
    // the route axum would: a localized route under each locale nest, an
    // excluded one and a scoped group's at their bare path.
    let mut mounted: Vec<String> = Vec::new();
    for route in route_list.iter().filter(|r| r.method == http::Method::GET) {
        mounted.extend(mounted_paths(route.path, config));
    }
    mounted.extend(scoped_groups.iter().flat_map(|g| {
        g.routes
            .iter()
            .filter(|r| r.method == http::Method::GET)
            .map(|r| join_nested_path(&g.prefix, r.path))
    }));
    let mut matcher: matchit::Router<String> = matchit::Router::new();
    for path in mounted {
        // A conflict is the router's to report; the first one stays.
        let _ = matcher.insert(path.clone(), path);
    }
    pages
        .map(|page| {
            let route = matcher.at(page).ok().map(|hit| hit.value.clone());
            (page.clone(), route)
        })
        .collect()
}

/// Every route template the app mounts, for any method, as `MatchedPath`
/// names it. x402 reads it to tell `/report` from `/report/`.
pub(super) fn routed_templates(
    route_list: &[Route],
    scoped_groups: &[ScopedGroup],
    config: &AutumnConfig,
) -> Vec<String> {
    let mut mounted: Vec<String> = route_list
        .iter()
        .flat_map(|r| mounted_paths(r.path, config))
        .collect();
    mounted.extend(
        scoped_groups
            .iter()
            .flat_map(|g| g.routes.iter().map(|r| join_nested_path(&g.prefix, r.path))),
    );
    mounted.sort_unstable();
    mounted.dedup();
    mounted
}

/// Where a top-level route is mounted, as `MatchedPath` reports it: under
/// each locale nest when locale-prefix routing nests it, else as written.
#[cfg_attr(not(feature = "i18n"), allow(clippy::unnecessary_wraps))]
pub(super) fn mounted_paths(path: &str, config: &AutumnConfig) -> Vec<String> {
    #[cfg(feature = "i18n")]
    {
        let i18n = &config.i18n;
        let excluded = i18n.locale_prefix_exclude_exact.iter().any(|p| p == path)
            || matches_locale_exclude_prefix(path, &i18n.locale_prefix_exclude);
        if i18n.locale_prefix_enabled && !excluded {
            return validated_locale_prefix_locales(i18n)
                .iter()
                .map(|locale| join_nested_path(&format!("/{locale}"), path))
                .collect();
        }
    }
    #[cfg(not(feature = "i18n"))]
    let _ = config;
    vec![path.to_owned()]
}

pub fn try_build_router_with_static_inner(
    route_list: Vec<Route>,
    config: &AutumnConfig,
    state: AppState,
    dist_dir: Option<&std::path::Path>,
    ctx: RouterContext,
) -> Result<axum::Router, RouterBuildError> {
    try_build_router_with_static_pages(route_list, config, state, dist_dir, ctx, None)
}

/// [`try_build_router_with_static_inner`] that serves only the pre-rendered
/// pages whose URL path `keep_page` admits (#3544). `None` serves every page.
#[allow(clippy::too_many_lines)]
pub fn try_build_router_with_static_pages(
    route_list: Vec<Route>,
    config: &AutumnConfig,
    state: AppState,
    dist_dir: Option<&std::path::Path>,
    mut ctx: RouterContext,
    keep_page: Option<&dyn Fn(&str) -> bool>,
) -> Result<axum::Router, RouterBuildError> {
    let startup_barrier_state = state.clone();

    let Some(dist) = dist_dir else {
        let app_router = try_build_router_inner(route_list, config, state, ctx)?;
        return Ok(apply_startup_barrier(
            app_router,
            config,
            &startup_barrier_state,
        ));
    };

    let Some(layer) = crate::static_gen::StaticFileLayer::new(dist) else {
        tracing::debug!(
            dist = %dist.display(),
            "No valid manifest.json in dist dir; skipping static file layer"
        );
        let app_router = try_build_router_inner(route_list, config, state, ctx)?;
        return Ok(apply_startup_barrier(
            app_router,
            config,
            &startup_barrier_state,
        ));
    };
    let layer = match keep_page {
        Some(keep) => layer.retain_routes(keep),
        None => layer,
    };

    for (route, entry) in &layer.manifest().routes {
        tracing::debug!(
            route = %route,
            file = %entry.file,
            revalidate = ?entry.revalidate,
            "Static route"
        );
    }

    // User layers and static gates run outside the static-first middleware and outside session, so
    // user layers (e.g. compression) process pre-rendered responses, static serving survives a
    // session-backend outage, and ISR regeneration (inner router only) saves raw HTML.
    //
    // Known limitation: `request_timeout_ms` is applied inside `inner_router`, inner to
    // `RequestId`, so it does not bound these outer layers or the static cache lookup; a hung async
    // `static_gate` or custom layer is unbounded here. Moving the timer out would lose
    // `X-Request-Id` on the timeout 503, double-time dynamic misses and put a global deadline on
    // cached hits. Bound such work with a layer-level or server/proxy read timeout instead.
    //
    // Compute the idempotency flag before draining, or `build_router_pre_state` sees no opaque
    // layers. Static gates count: idempotency keys exclude `Authorization`, so a gate doing
    // stateless auth needs fail-closed replay, or a second principal with the same key and body
    // could receive the first principal's cached mutation.
    let opaque_present = Some(
        custom_layers_require_fail_closed_idempotency(&ctx.custom_layers)
            || custom_layers_require_fail_closed_idempotency(&ctx.static_gate_layers),
    );
    let custom_layers = std::mem::take(&mut ctx.custom_layers);

    // Session-scoped layers (ambient locale, i18n bundle) stay on the inner router, inside
    // `session_layer`. See [`partition_custom_layers_for_static_render`].
    let (session_scoped, custom_layers) = partition_custom_layers_for_static_render(custom_layers);
    ctx.custom_layers = session_scoped;

    // Static gates are applied outside the static-first middleware so they run before a cached page
    // is served. Left in `ctx`, `build_router_pre_state` would apply them inside it.
    let static_gate_layers = std::mem::take(&mut ctx.static_gate_layers);

    // `true` below: the single `SecurityHeadersLayer` is applied outside the static-first
    // middleware, so the inner router must not apply its own.
    //
    // The MCP dispatch clone is taken inside `build_router_pre_state`, before the drained
    // `custom_layers` are reapplied below, so it gets its own copy: a `tools/call` replay must pass
    // the same `AppBuilder::layer` checks as a direct call. `static_gate` is excluded from MCP
    // dispatch on every path.
    //
    // Known limitation: this calls `Layer::layer()` twice. A layer that allocates its state inside
    // `layer()` (e.g. `tower::limit::ConcurrencyLimitLayer`) gets two instances, so direct and MCP
    // traffic are limited separately. Both alternatives are worse: dispatching downstream of the
    // static-first middleware could answer a `tools/call` from a cached page, and applying custom
    // layers inside it would stop them processing cached responses. A layer that shares its state
    // behind an `Arc` is unaffected.
    #[cfg(feature = "mcp")]
    let mcp_dispatch_extra_layers = custom_layers.clone();
    #[cfg(not(feature = "mcp"))]
    let mcp_dispatch_extra_layers = Vec::new();
    let static_paths = Arc::new(static_page_routes(
        layer.manifest().routes.keys(),
        &route_list,
        &ctx.scoped_groups,
        config,
    ));
    let (inner_router, deferred_mcp_router) = build_router_pre_state(
        route_list,
        config,
        &state,
        ctx,
        opaque_present,
        true,
        mcp_dispatch_extra_layers,
    )?;
    // After `build_router_pre_state`, which records the routes x402 reads.
    let (priced_static, unrouted_static) =
        crate::aeo::commerce::priced_static_pages(config, &state, &static_paths);
    if !unrouted_static.is_empty() {
        tracing::warn!(
            pages = ?unrouted_static.keys().collect::<Vec<_>>(),
            "aeo: x402 prices pre-rendered pages no route renders; they are served from \
             the manifest, before rate limiting, bot protection, load shedding and CORS"
        );
    }
    let priced_static = Arc::new(priced_static);

    // ISR regeneration renders through the inner router, without user layers, so the saved file is
    // raw HTML and user layers still apply at request time.
    let has_isr = layer
        .manifest()
        .routes
        .values()
        .any(|e| e.revalidate.is_some());
    let layer = if has_isr {
        // ISR regeneration drives the inner router directly, so it never reaches the outer
        // `SecurityHeadersLayer`, which also injects `CspNonce`. Without it a `CspNonce` handler
        // would 500 and the stale file would never refresh. Only the body is persisted, so these
        // response headers never reach a live request.
        let regen_router = inner_router
            .clone()
            .layer(crate::security::SecurityHeadersLayer::from_config(
                &config.security.headers,
            ))
            .with_state(state.clone());
        layer.with_router(regen_router)
    } else {
        layer
    };
    let layer = Arc::new(layer);

    // Serve manifest GET/HEAD hits from disk before the dynamic router and session layer, so static
    // pages survive a session-backend outage. `resolve_entry` starts ISR regeneration for a stale
    // page and still serves the stale copy.
    let static_layer = layer;
    let mut router: axum::Router<AppState> = inner_router.layer(axum::middleware::from_fn(
        move |req: axum::extract::Request, next: axum::middleware::Next| {
            let static_layer = static_layer.clone();
            let priced_static = Arc::clone(&priced_static);
            async move {
                let is_get = req.method() == http::Method::GET;
                let is_head = req.method() == http::Method::HEAD;
                // A Markdown `HEAD` keeps the page bytes, already read here,
                // so the negotiation layer converts them as for `GET` and
                // sets the Markdown's length and token count. The server
                // sends no `HEAD` body either way.
                let head_for_markdown =
                    is_head && crate::aeo::negotiate::prefers_markdown(req.headers());
                if is_get || is_head {
                    let path = req.uri().path();
                    let normalized = if path.len() > 1 && path.ends_with('/') {
                        &path[..path.len() - 1]
                    } else {
                        path
                    };
                    // A page x402 prices renders through the router, so the
                    // ingress limits and CORS run before the facilitator call.
                    if priced_static.contains(normalized) {
                        return next.run(req).await;
                    }
                    if let Some(hit) = static_layer.resolve_entry(normalized)
                        && let Ok(contents) = tokio::fs::read(&hit.file_path).await
                    {
                        // The manifest records the Content-Type at generation time (#1832). It is a
                        // `HeaderValue`, so the builder below cannot fail on manifest content.
                        // Compression, applied outside, negotiates by it, so it must be accurate.
                        // A `HEAD` carries the length the `GET` would send, so Markdown
                        // negotiation outside can tell whether that body fits.
                        let len = contents.len();
                        let empty_head = is_head && !head_for_markdown;
                        let body = if empty_head {
                            axum::body::Body::empty()
                        } else {
                            axum::body::Body::from(contents)
                        };
                        let mut response = http::Response::builder()
                            .status(http::StatusCode::OK)
                            .header(http::header::CONTENT_TYPE, hit.content_type);
                        if empty_head {
                            response = response.header(http::header::CONTENT_LENGTH, len);
                        }
                        return response.body(body).expect("infallible response builder");
                    }
                }
                next.run(req).await
            }
        },
    ));

    // User layers wrap the static middleware so they also process cached pages (e.g. compression).
    router = apply_layers_in_registration_order(
        router,
        custom_layers,
        "Custom (outside static middleware)",
    );

    // Fault injection (#3071) goes outside the static-first middleware, like shadow mirroring
    // below, because a pre-rendered page never reaches the inner router. It goes before the MCP
    // merge so it does not wrap the `/mcp` envelope; replays go through the inner layers.
    router = install_outer_fault_injection(router, config, &state);

    // Merge `/mcp` outside `custom_layers`: its dispatch clone already carries them, so merging it
    // inside would run each custom layer twice per `tools/call`. `mcp_router` has its own security
    // headers, rate limit, timeout and CORS, so its position relative to the outer wraps below
    // does not matter.
    if let Some(mcp_router) = deferred_mcp_router {
        router = router.merge(mcp_router);
    }

    // Shadow mirroring (#1653), the AEO response layer and x402 go outside the static-first
    // middleware and inside compression, as on the dynamic path (`apply_middleware` defers shadow
    // here via `defer_shadow`). The inner router never sees a cached page, so a shadow run there
    // would skip every pre-rendered page, and those pages must still be negotiated and charged.
    // One `Router::layer` call keeps the SSG path one box level deep (#2193). The inner x402 copy
    // skips a request this one already handled.
    router = router.layer((
        tower::util::option_layer(build_shadow_layer(config, &state)),
        tower::util::option_layer(
            state
                .extension::<crate::aeo::AeoSite>()
                .and_then(|site| site.layer()),
        ),
        // Only for the priced pages no route renders: the static-first
        // middleware leaves every routed priced page to the router, whose copy
        // prices the route axum matched behind the ingress limits.
        aeo_x402_layer(config, &state, Some(Arc::new(unrouted_static))),
    ));

    // Compression wraps the static-first middleware so pre-rendered pages are compressed too.
    router = apply_compression_middleware(router, config);

    // Static gates wrap the static-first middleware so they can redirect or reject before a cached
    // page is served, and sit inside `SecurityHeadersLayer` so their short-circuit responses still
    // carry the security headers.
    router = apply_layers_in_registration_order(
        router,
        static_gate_layers,
        "Pre-static gate (outside static middleware)",
    );

    // mTLS route requirement (#1640), applied a second time: the static-first middleware answers a
    // manifest hit without reaching the copy inside `inner_router`, so a cached page under a
    // `required_paths` prefix would reach an uncertified client. On a rejection this outer copy
    // short-circuits, so the counter moves once. Inside `SecurityHeadersLayer`, so the 403 carries
    // the usual headers.
    if let Some(require_client_cert) = build_client_cert_requirement_layer(config) {
        router = router.layer(require_client_cert);
    }

    // Security headers go outermost so they cover cached pages and gate short-circuits. This is
    // the only application on this path (`defer_security_headers` is true above); a second would
    // break CSP nonces.
    let router = router.layer(crate::security::SecurityHeadersLayer::from_config(
        &config.security.headers,
    ));

    Ok(apply_startup_barrier(
        router.with_state(state),
        config,
        &startup_barrier_state,
    ))
}
