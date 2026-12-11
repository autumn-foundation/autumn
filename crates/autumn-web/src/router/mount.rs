//! Mounting of user, framework, probe, actuator, scoped and raw routes.

use crate::app::ScopedGroup;
use crate::config::AutumnConfig;
use crate::middleware::dev;
use crate::route::Route;
use crate::state::AppState;
/// With `idempotency` off no layer is ever built, so `Identity` stands in.
#[cfg(not(feature = "idempotency"))]
use tower::layer::util::Identity as IdempotencyLayer;

use super::error::RouterBuildError;
#[cfg(feature = "flash")]
use super::framework_assets::flash_css_handler;
use super::framework_assets::framework_scripts_router;
#[cfg(feature = "maud")]
use super::framework_assets::widgets_css_handler;
use super::idempotency_layers::{BuiltIdempotencyLayers, idempotency_layer_for_route};
use super::versioning::{RouteVersionMetadata, api_versioning_middleware};

/// Attach a route's declared SEO defaults (#1182) as a request extension so the
/// [`SeoMeta`](crate::seo::SeoMeta) extractor can hand the handler a
/// pre-populated builder.
///
/// Attaching them here — rather than inside the route macro — keeps the layer
/// clear of the macro-ordering dance with the signature-rewriting guards
/// (`#[secured]`, `#[throttle]`, `#[step_up]`, `#[authorize]`), and means
/// static pre-rendering picks them up for free, since it drives this same
/// router.
///
/// Called from **both** mounting paths — [`group_and_mount_routes`] and
/// [`mount_scoped_groups`] — because a scoped route is just as entitled to its
/// declared defaults, and the extractor's infallibility means a miss would show
/// up as silently absent meta tags rather than an error.
///
/// Routes that never declared `seo(...)` skip the layer entirely and pay
/// nothing per request. The layer is applied to the route's own
/// `MethodRouter`, so sibling verbs mounted on the same path do not inherit it.
pub(super) fn attach_seo_defaults(
    handler: axum::routing::MethodRouter<AppState>,
    seo: crate::seo::SeoRouteDefaults,
) -> axum::routing::MethodRouter<AppState> {
    if seo.is_empty() {
        return handler;
    }
    handler.layer(axum::Extension(seo))
}

pub(super) fn group_and_mount_routes(
    route_list: Vec<Route>,
    idempotency_layers: Option<&BuiltIdempotencyLayers>,
    opaque_app_layers_present: bool,
    state: &AppState,
) -> axum::Router<AppState> {
    // Merge every method on one path into one MethodRouter: axum panics if `.route()` is called
    // twice with the same path.
    let mut grouped: indexmap::IndexMap<&str, axum::routing::MethodRouter<AppState>> =
        indexmap::IndexMap::new();
    for route in &route_list {
        tracing::debug!(
            method = %route.method,
            path = route.path,
            name = route.name,
            "Mounted route"
        );
    }
    for route in route_list {
        let selected_layer = idempotency_layers.and_then(|layers| {
            idempotency_layer_for_route(&route, layers, opaque_app_layers_present)
        });
        let mut handler = route.handler;
        if let Some(layer) = selected_layer {
            handler = handler.layer(layer.clone());
        }
        handler = attach_seo_defaults(handler, route.seo);
        if let Some(version) = route.api_version {
            handler = handler.layer(axum::middleware::from_fn_with_state(
                state.clone(),
                api_versioning_middleware,
            ));
            handler = handler.layer(axum::Extension(RouteVersionMetadata {
                version: version.to_string(),
                sunset_opt_out: route.sunset_opt_out,
                secured: route.api_doc.secured,
                required_roles: route.api_doc.required_roles,
                has_policy: route.api_doc.has_policy,
            }));
        }
        grouped
            .entry(route.path)
            .and_modify(|existing| {
                *existing = std::mem::take(existing).merge(handler.clone());
            })
            .or_insert(handler);
    }

    let mut router = axum::Router::new();
    for (path, method_router) in grouped {
        router = router.route(path, method_router);
    }
    router
}

#[allow(clippy::cognitive_complexity, clippy::too_many_lines)]
pub(super) fn mount_framework_routes(
    mut router: axum::Router<AppState>,
    config: &AutumnConfig,
    dev_reload_enabled: bool,
) -> axum::Router<AppState> {
    // Framework scripts, each at a plain and a content-hashed path. The later
    // `AssetCacheControlLayer` caches hashed paths `immutable`; plain paths revalidate.
    // The htmx scripts are in the bundle only with the `htmx` feature.
    {
        // A vendored htmx (`autumn assets add htmx@…`) is left out of `framework_scripts` so
        // ServeDir serves the pinned file: explicit routes beat `nest_service`.
        #[cfg(feature = "htmx")]
        if crate::assets::htmx_is_vendored() {
            tracing::debug!(
                path = crate::htmx::HTMX_JS_PATH,
                "htmx vendored via `autumn assets`; built-in handler skipped, ServeDir serves it"
            );
        }
        router = router.merge(framework_scripts_router());
        for asset in crate::framework_scripts::framework_scripts() {
            tracing::debug!(
                method = "GET",
                path = asset.plain_url(),
                fingerprinted = asset.url(),
                "Mounted route"
            );
        }
    }

    // A same-origin stylesheet, not inline styles, so `Flash::render` works under a strict
    // `style-src 'self'` CSP.
    #[cfg(feature = "flash")]
    {
        router = router.route(
            crate::flash::FLASH_CSS_PATH,
            axum::routing::get(flash_css_handler),
        );
        tracing::debug!(
            method = "GET",
            path = crate::flash::FLASH_CSS_PATH,
            name = "autumn flash stylesheet",
            "Mounted route"
        );
    }

    // Styles every `autumn-*` widget class, so widgets render without app CSS (#1215).
    #[cfg(feature = "maud")]
    {
        router = router.route(
            crate::ui::WIDGETS_CSS_PATH,
            axum::routing::get(widgets_css_handler),
        );
        tracing::debug!(
            method = "GET",
            path = crate::ui::WIDGETS_CSS_PATH,
            name = "autumn widget stylesheet",
            "Mounted route"
        );
    }

    if dev_reload_enabled {
        router = router.route(
            dev::LIVE_RELOAD_PATH,
            axum::routing::get(dev::live_reload_state_handler),
        );
        router = router.route(
            dev::LIVE_RELOAD_SCRIPT_PATH,
            axum::routing::get(dev::live_reload_script_handler),
        );
        tracing::debug!(
            state_path = dev::LIVE_RELOAD_PATH,
            script_path = dev::LIVE_RELOAD_SCRIPT_PATH,
            "Mounted dev live reload endpoints"
        );
    }

    #[cfg(feature = "mail")]
    if config
        .mail
        .preview_routes_enabled(config.profile.as_deref())
    {
        router = router.merge(crate::mail::mail_preview_router(
            config.mail.file_dir.clone(),
        ));
        tracing::debug!(
            path = crate::mail::MAIL_PREVIEW_PATH,
            "Mounted dev mail preview endpoints"
        );
    }

    // Widget story gallery (#1526): off by default, opt-in in any profile.
    #[cfg(feature = "maud")]
    if config.stories.enabled {
        router = router.merge(crate::stories::story_router());
        tracing::debug!(
            path = crate::stories::STORIES_PATH,
            "Mounted story gallery endpoints"
        );
    }

    // RFC 8058 one-click unsubscribe. Opt-in, so JSON-only apps get no HTML endpoint they did not
    // ask for.
    #[cfg(feature = "mail")]
    if config.mail.should_mount_unsubscribe_endpoint() {
        router = router.merge(crate::mail::unsubscribe_router());
        tracing::debug!(
            path = crate::mail::UNSUBSCRIBE_PATH,
            "Mounted default unsubscribe endpoint"
        );
    }

    // The outbox inbox: other services POST signed messages here.
    #[cfg(feature = "db")]
    if config.outbox.serves_inbox() {
        router = router.merge(crate::outbox::inbox_router());
        tracing::debug!(
            path = crate::outbox::INBOX_PATH,
            "Mounted the outbox inbox endpoint"
        );
    }

    // The CSRF token for a page that has none, such as an edge page.
    if config.security.csrf.enabled {
        router = router.merge(crate::security::csrf_route::router());
        tracing::debug!(
            path = crate::security::csrf_route::CSRF_PATH,
            "Mounted the CSRF token endpoint"
        );
    }

    #[cfg(feature = "job-tracking")]
    if config.jobs.tracking.route_enabled {
        router = router.merge(crate::job_tracking::status_router());
        tracing::debug!(
            path = crate::job_tracking::JOB_STATUS_ROUTE_PATH,
            "Mounted tracked-job status endpoint"
        );
    }

    router
}

pub(super) fn mount_probe_endpoints<S>(
    mut router: axum::Router<S>,
    config: &AutumnConfig,
    user_get_paths: &std::collections::HashSet<String>,
) -> (std::collections::HashSet<String>, axum::Router<S>)
where
    S: Clone + Send + Sync + 'static,
    AppState: axum::extract::FromRef<S>,
{
    // A user route on a probe path wins: a second `GET` would panic at startup with an
    // "Overlapping method route" message that names none of the user's code (#1971).
    let mut mounted_probe_paths = std::collections::HashSet::new();

    // With probes off, the empty set tells the actuator overlap guard no probe path is claimed.
    if !config.health.enabled {
        tracing::info!("health.enabled = false; built-in probe endpoints are not auto-mounted");
        return (mounted_probe_paths, router);
    }

    let mut mount_probe = |mut router: axum::Router<S>,
                           path: &str,
                           label: &'static str,
                           handler: axum::routing::MethodRouter<S>|
     -> axum::Router<S> {
        if user_get_paths.contains(path) {
            tracing::info!(
                probe = label,
                path,
                "a user route already owns this path; the built-in probe was \
                 not auto-mounted (the user handler wins)"
            );
            // Still record the ceded path: `mount_actuator_endpoints` keys its overlap guard off
            // this set, and an actuator at prefix "/" would otherwise merge its own `GET /health`
            // onto the user's and panic instead of returning `FrameworkRouteOverlap`.
            mounted_probe_paths.insert(path.to_owned());
            return router;
        }
        if mounted_probe_paths.insert(path.to_owned()) {
            router = router.route(path, handler);
        }
        router
    };

    router = mount_probe(
        router,
        &config.health.live_path,
        "liveness",
        axum::routing::get(crate::probe::live_handler::<AppState>),
    );
    router = mount_probe(
        router,
        &config.health.ready_path,
        "readiness",
        axum::routing::get(crate::probe::ready_handler::<AppState>),
    );
    router = mount_probe(
        router,
        &config.health.startup_path,
        "startup",
        axum::routing::get(crate::probe::startup_handler::<AppState>),
    );
    router = mount_probe(
        router,
        &config.health.path,
        "health",
        axum::routing::get(crate::health::handler::<AppState>),
    );
    tracing::debug!(
        health = %config.health.path,
        live = %config.health.live_path,
        ready = %config.health.ready_path,
        startup = %config.health.startup_path,
        "Mounted probe endpoints"
    );

    (mounted_probe_paths, router)
}

pub(super) fn mount_actuator_endpoints(
    mut router: axum::Router<AppState>,
    config: &AutumnConfig,
    mounted_probe_paths: &std::collections::HashSet<String>,
) -> Result<axum::Router<AppState>, RouterBuildError> {
    let exposure = crate::actuator::ActuatorExposure::of(&config.actuator);
    let actuator_paths =
        crate::actuator::actuator_endpoint_paths(&config.actuator.prefix, exposure);
    if let Some(path) = actuator_paths
        .iter()
        .find(|path| mounted_probe_paths.contains(path.as_str()))
    {
        return Err(RouterBuildError::FrameworkRouteOverlap {
            path: path.clone(),
            existing: "probe endpoint",
            incoming: "actuator endpoint",
        });
    }
    router = router.merge(crate::actuator::actuator_router_with_prefix(
        &config.actuator.prefix,
        exposure,
    ));
    tracing::debug!(
        sensitive = exposure.sensitive,
        prometheus = exposure.prometheus,
        prefix = %config.actuator.prefix,
        "Mounted actuator endpoints"
    );
    if !exposure.prometheus {
        tracing::info!(
            config_key = "actuator.prometheus",
            "Prometheus scrape endpoint is disabled; app metrics recorded through autumn_web::metrics are still collected, and still visible as JSON under the `app` key of the actuator's metrics endpoint — only the Prometheus scrape format is gated. Set actuator.prometheus = true to expose it"
        );
    }
    Ok(router)
}

pub(super) fn mount_scoped_groups(
    mut router: axum::Router<AppState>,
    scoped_groups: Vec<ScopedGroup>,
    idempotency_layers: Option<&BuiltIdempotencyLayers>,
    state: &AppState,
) -> axum::Router<AppState> {
    for group in scoped_groups {
        let mut sub_router = axum::Router::new();
        for route in group.routes {
            tracing::debug!(
                method = %route.method,
                path = route.path,
                name = route.name,
                scope = %group.prefix,
                "Mounted scoped route"
            );
            // The group's layer is opaque: the idempotency key cannot know whether it authorizes
            // or resolves tenant state, so cached hits fail closed (`layers.manual`).
            let selected_layer = idempotency_layers
                .filter(|_| !matches!(route.idempotency, crate::route::RouteIdempotency::Off))
                .map(|layers| &layers.manual);
            let seo = route.seo;
            let mut handler = route.handler;
            if let Some(layer) = selected_layer {
                handler = handler.layer(layer.clone());
            }
            handler = attach_seo_defaults(handler, seo);
            if let Some(version) = route.api_version {
                handler = handler.layer(axum::middleware::from_fn_with_state(
                    state.clone(),
                    api_versioning_middleware,
                ));
                handler = handler.layer(axum::Extension(RouteVersionMetadata {
                    version: version.to_string(),
                    sunset_opt_out: route.sunset_opt_out,
                    secured: route.api_doc.secured,
                    required_roles: route.api_doc.required_roles,
                    has_policy: route.api_doc.has_policy,
                }));
            }
            sub_router = sub_router.route(route.path, handler);
        }
        sub_router = (group.apply_layer)(sub_router);
        router = router.nest(&group.prefix, sub_router);
    }
    router
}

pub(super) fn mount_raw_routers(
    mut router: axum::Router<AppState>,
    merge_routers: Vec<axum::Router<AppState>>,
    nest_routers: Vec<(String, axum::Router<AppState>)>,
    idempotency_layers: Option<&BuiltIdempotencyLayers>,
) -> axum::Router<AppState> {
    // Merged after annotated routes so annotated routes take precedence.
    for raw_router in merge_routers {
        tracing::debug!("Merged raw Axum router");
        let raw_router = if let Some(layers) = idempotency_layers {
            raw_router.layer(layers.manual.clone())
        } else {
            raw_router
        };
        router = router.merge(raw_router);
    }

    for (prefix, raw_router) in nest_routers {
        tracing::debug!(prefix = %prefix, "Nested raw Axum router");
        // Set the fallback before nesting so unmatched paths under this prefix still pass
        // through global middleware.
        let nested_router =
            raw_router.fallback(crate::middleware::error_page_filter::fallback_404_handler);
        let nested_router = if let Some(layers) = idempotency_layers {
            nested_router.layer(layers.manual.clone())
        } else {
            nested_router
        };
        router = router.nest(&prefix, nested_router);
    }
    router
}
