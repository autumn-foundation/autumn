//! Path collision checks between user, framework, `OpenAPI` and MCP routes.

use crate::app::ScopedGroup;
use crate::config::AutumnConfig;
use crate::middleware::dev;
use crate::route::Route;
use crate::state::AppState;
/// With `idempotency` off no layer is ever built, so `Identity` stands in.
#[cfg(not(feature = "idempotency"))]
use tower::layer::util::Identity as IdempotencyLayer;

use super::error::RouterBuildError;
use super::openapi_mount::join_nested_path;
#[cfg(feature = "openapi")]
use super::openapi_mount::validate_route_path;

/// Collect the exact `GET`/`WS` paths owned by the user's *typed* route table
/// (top-level routes plus scoped-group routes, after scope-prefix resolution).
///
/// Unlike [`collect_claimed_get_paths`], this deliberately excludes every
/// framework-mounted path: its sole purpose is to let the auto-mounted probe
/// endpoints ([`mount_probe_endpoints`]) detect when a *user* handler already
/// owns a probe path and yield to it, rather than panicking inside
/// `axum::Router::route` on an overlapping `GET` (issue #1971). A `WS` route is
/// a `GET` under the hood, so it claims the path too (mirroring
/// [`collect_claimed_get_paths`]). Opaque routers registered via
/// [`AppBuilder::merge`](crate::app::AppBuilder::merge) /
/// [`AppBuilder::nest`](crate::app::AppBuilder::nest) are not introspectable
/// and so are not covered here — the same limitation the OpenAPI/MCP collision
/// preflights carry.
pub(super) fn collect_user_get_paths(
    route_list: &[Route],
    scoped_groups: &[ScopedGroup],
) -> std::collections::HashSet<String> {
    let mut owned: std::collections::HashSet<String> = std::collections::HashSet::new();
    for route in route_list {
        if route.method == http::Method::GET || route.method.as_str() == "WS" {
            owned.insert(route.path.to_owned());
        }
    }
    for group in scoped_groups {
        for route in &group.routes {
            if route.method == http::Method::GET || route.method.as_str() == "WS" {
                owned.insert(join_nested_path(&group.prefix, route.path));
            }
        }
    }
    owned
}

/// Path namespaces the framework owns wholesale, rather than as individual
/// routes.
///
/// `/static` is always mounted — as `nest_service` over `ServeDir`, or as
/// `GET /static/{*path}` under `embed-assets` — and `/_autumn` holds the
/// inspector, job status, mail previews and the unsubscribe endpoint.
///
/// These need namespace treatment rather than an exact-path claim because the
/// paths under them are not enumerable route-by-route: `ServeDir` serves
/// whatever is on disk. A plugin nested here is not only a startup panic (a
/// declared route AT the prefix, or a catch-all, makes `Router::nest` refuse
/// the overlap) — a declared SUB-path mounts cleanly and then **shadows** the
/// framework, so an artifact declaring `/static/app.js` would serve script
/// from the host's own origin. That is the outcome this lane's response
/// content-type allowlist exists to prevent, arriving by a different door.
pub(super) const fn framework_namespaces() -> &'static [&'static str] {
    &["/static", "/_autumn"]
}

/// Whether `path` is inside `namespace` — the namespace itself, or anything
/// below it on a segment boundary. `/staticfoo` is NOT inside `/static`.
pub(super) fn path_is_under_namespace(path: &str, namespace: &str) -> bool {
    path == namespace
        || path
            .strip_prefix(namespace)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Every path a framework-mounted `GET` handler owns: probes, actuator, htmx
/// assets, framework CSS, dev live-reload and inspector, mail previews and
/// unsubscribe, the story gallery, and the tracked-job status route.
///
/// Split out of [`collect_claimed_get_paths`] so the declared-plugin-route
/// preflight can use it without the `openapi` feature and without duplicating
/// this list — the two must not drift, or a path one knows about becomes a
/// startup panic the other never sees.
pub(super) fn collect_framework_get_paths(
    config: &AutumnConfig,
) -> std::collections::HashSet<String> {
    let mut claimed: std::collections::HashSet<String> = std::collections::HashSet::new();
    // Everything claimed here merges before the late OpenAPI/MCP routers, so a
    // colliding mount path becomes a typed error instead of a `router.merge`
    // panic. Claim a path only under the condition that mounts it, or a plugin is
    // refused over a collision that cannot happen (#1971).
    if config.health.enabled {
        claimed.insert(config.health.path.clone());
        claimed.insert(config.health.live_path.clone());
        claimed.insert(config.health.ready_path.clone());
        claimed.insert(config.health.startup_path.clone());
    }
    // Some actuator paths are listed only for the startup-barrier allow-list
    // (#1627) and mount a mutating method (`/webhooks/replay` is a POST), so a
    // plugin GET there merges cleanly. `route_listing` subtracts them too; the
    // two must agree.
    let actuator_mutating = crate::actuator::actuator_mutating_routes(
        &config.actuator.prefix,
        config.actuator.sensitive,
    );
    let mutating_paths: std::collections::HashSet<&str> = actuator_mutating
        .iter()
        .map(|(_, path)| path.as_str())
        .collect();
    for path in crate::actuator::actuator_endpoint_paths(
        &config.actuator.prefix,
        crate::actuator::ActuatorExposure::of(&config.actuator),
    ) {
        if mutating_paths.contains(path.as_str()) {
            continue;
        }
        claimed.insert(path);
    }
    {
        // `framework_scripts` omits htmx when it is vendored via `autumn assets`,
        // since ServeDir serves the file then.
        for asset in crate::framework_scripts::framework_scripts() {
            claimed.insert(asset.plain_url().to_owned());
            claimed.insert(asset.url().to_owned());
        }
    }
    #[cfg(feature = "flash")]
    claimed.insert(crate::flash::FLASH_CSS_PATH.to_owned());
    #[cfg(feature = "maud")]
    claimed.insert(crate::ui::WIDGETS_CSS_PATH.to_owned());
    if dev::is_enabled_with_env(&crate::config::OsEnv) {
        claimed.insert(dev::LIVE_RELOAD_PATH.to_owned());
        claimed.insert(dev::LIVE_RELOAD_SCRIPT_PATH.to_owned());
    }
    if matches!(config.profile.as_deref(), Some("dev" | "development")) {
        // The index and its `/requests/{id}` detail route, which is not covered
        // by the `/_autumn` namespace when the inspector is mounted elsewhere.
        claimed.extend(crate::inspector::inspector_endpoint_paths(
            &config.dev.inspector_path,
        ));
    }
    if crate::devtools::is_mounted(config) {
        claimed.extend(crate::devtools::endpoint_paths());
    }
    #[cfg(feature = "mail")]
    if config
        .mail
        .preview_routes_enabled(config.profile.as_deref())
    {
        claimed.insert(crate::mail::MAIL_PREVIEW_PATH.to_owned());
        claimed.insert("/_autumn/mail/messages/{message_id}".to_owned());
        claimed.insert("/_autumn/mail/previews/{mailer}/{method}".to_owned());
    }
    #[cfg(feature = "maud")]
    if config.stories.enabled {
        for (path, _) in crate::stories::routes() {
            claimed.insert(path.to_owned());
        }
    }
    #[cfg(feature = "mail")]
    if config.mail.should_mount_unsubscribe_endpoint() {
        claimed.insert(crate::mail::UNSUBSCRIBE_PATH.to_owned());
    }
    // Reserved though it is a POST: an MCP mount (GET+POST) here would panic on merge.
    #[cfg(feature = "db")]
    if config.outbox.serves_inbox() {
        claimed.insert(crate::outbox::INBOX_PATH.to_owned());
    }
    #[cfg(feature = "job-tracking")]
    if config.jobs.tracking.route_enabled {
        claimed.insert(crate::job_tracking::JOB_STATUS_ROUTE_PATH.to_owned());
    }
    if config.security.csrf.enabled {
        claimed.insert(crate::security::csrf_route::CSRF_PATH.to_owned());
    }
    claimed
}

/// Gather every path that a `GET` (or `WS`, which mounts as a `GET`) handler
/// will already own by the time a late-merged sub-router (`OpenAPI` or MCP) is
/// added: user routes (top-level + scoped groups) plus framework-mounted `GET`s
/// (probes, actuator, htmx assets, dev live-reload, mail previews). Shared by
/// the `OpenAPI` and MCP mount-collision preflights so they stay in lockstep.
#[cfg(feature = "openapi")]
pub(super) fn collect_claimed_get_paths(
    route_list: &[Route],
    scoped_groups: &[ScopedGroup],
    config: &AutumnConfig,
) -> std::collections::HashSet<String> {
    let mut claimed: std::collections::HashSet<String> = std::collections::HashSet::new();
    for route in route_list {
        if route.method == http::Method::GET || route.method.as_str() == "WS" {
            claimed.insert(route.path.to_owned());
        }
    }
    for group in scoped_groups {
        for route in &group.routes {
            if route.method == http::Method::GET || route.method.as_str() == "WS" {
                claimed.insert(join_nested_path(&group.prefix, route.path));
            }
        }
    }
    claimed.extend(collect_framework_get_paths(config));
    claimed
}

/// Reject an MCP mount path that overlaps with a route already owning that
/// path. The MCP endpoint mounts `GET`+`POST` at `mount_path`; merging it would
/// panic in axum if a `GET` (any user/framework route) or `POST` (a user route)
/// already lives there. We surface a recoverable
/// [`RouterBuildError::McpPathCollision`] instead, reusing the same claimed-GET
/// gathering as the `OpenAPI` preflight so framework routes (health/probe,
/// actuator, htmx, dev) are covered too — e.g. `mount_mcp(config.health.path)`.
/// The configured `OpenAPI` JSON/UI/asset paths (which merge as `GET`s before
/// the MCP router) are checked as well.
#[cfg(feature = "mcp")]
pub fn reject_mcp_path_collisions(
    mount_path: &str,
    route_list: &[Route],
    scoped_groups: &[ScopedGroup],
    config: &AutumnConfig,
    openapi: Option<&crate::openapi::OpenApiConfig>,
    merge_routers: &[axum::Router<AppState>],
    nest_routers: &[(String, axum::Router<AppState>)],
) -> Result<(), RouterBuildError> {
    let mut claimed_get = collect_claimed_get_paths(route_list, scoped_groups, config);
    // The OpenAPI endpoints and UI assets merge as GETs before the MCP router.
    if let Some(openapi) = openapi {
        claimed_get.insert(openapi.openapi_json_path.clone());
        if let Some(ui_path) = &openapi.swagger_ui_path {
            claimed_get.insert(ui_path.clone());
            claimed_get.extend(crate::openapi::swagger_ui_asset_paths(ui_path));
        }
    }
    if claimed_get.contains(mount_path) {
        return Err(RouterBuildError::McpPathCollision {
            path: mount_path.to_owned(),
            method: "GET".to_owned(),
        });
    }
    // Only user routes can own a POST here; framework routes are GETs.
    let post_owns_path = route_list
        .iter()
        .any(|route| route.method == http::Method::POST && route.path == mount_path)
        || scoped_groups.iter().any(|group| {
            group.routes.iter().any(|route| {
                route.method == http::Method::POST
                    && join_nested_path(&group.prefix, route.path) == mount_path
            })
        });
    if post_owns_path {
        return Err(RouterBuildError::McpPathCollision {
            path: mount_path.to_owned(),
            method: "POST".to_owned(),
        });
    }
    // A nested router owns everything under its prefix, so a mount path at or
    // under one is shadowed or panics. `/static` is always nested.
    let nest_prefixes = nest_routers
        .iter()
        .map(|(prefix, _)| prefix.as_str())
        .chain(std::iter::once("/static"));
    for prefix in nest_prefixes {
        let prefix_slash = format!("{prefix}/");
        if mount_path == prefix || mount_path.starts_with(&prefix_slash) {
            return Err(RouterBuildError::McpPathCollision {
                path: mount_path.to_owned(),
                method: "nested router".to_owned(),
            });
        }
    }
    if !merge_routers.is_empty() {
        tracing::warn!(
            mcp_mount_path = %mount_path,
            merged_routers = merge_routers.len(),
            "MCP mount collision check skipped for AppBuilder::merge routers: \
             axum does not expose their route table, so an overlapping handler \
             will still panic at startup. Choose an MCP mount path that doesn't \
             overlap with any merged router's handlers."
        );
    }
    Ok(())
}

/// Reject `OpenAPI` mount paths that overlap with an existing `GET`
/// handler.
///
/// `axum::Router::merge` panics when the merged routers have method
/// handlers on the same path (e.g. two `GET` handlers on
/// `/openapi.json`). We surface that as a recoverable
/// [`RouterBuildError::OpenApiPathCollision`] so misconfiguration
/// produces an actionable error instead of a crash on startup.
///
/// We check against:
/// * user routes (top-level + scoped groups) that will be mounted
///   before the `OpenAPI` sub-router merges in,
/// * framework `GET`s: probes, actuator, htmx assets, and dev
///   live-reload when enabled,
/// * nest prefixes from [`AppBuilder::nest`](crate::app::AppBuilder::nest)
///   when the `OpenAPI` path falls under one.
///
/// Raw routers passed to [`AppBuilder::merge`](crate::app::AppBuilder::merge)
/// cannot be introspected — axum does not expose their route table.
/// We emit a `tracing::warn!` so operators know the check is
/// incomplete in that case.
#[cfg(feature = "openapi")]
pub fn reject_openapi_path_collisions(
    openapi_config: Option<&crate::openapi::OpenApiConfig>,
    route_list: &[Route],
    scoped_groups: &[ScopedGroup],
    merge_routers: &[axum::Router<AppState>],
    nest_routers: &[(String, axum::Router<AppState>)],
    config: &AutumnConfig,
) -> Result<(), RouterBuildError> {
    let Some(openapi) = openapi_config else {
        return Ok(());
    };

    let claimed = collect_claimed_get_paths(route_list, scoped_groups, config);

    check_openapi_path_against(
        "openapi_json_path",
        &openapi.openapi_json_path,
        &claimed,
        nest_routers,
    )?;
    if let Some(path) = &openapi.swagger_ui_path {
        check_openapi_path_against("swagger_ui_path", path, &claimed, nest_routers)?;
        let mut claimed_with_openapi = claimed;
        claimed_with_openapi.insert(openapi.openapi_json_path.clone());
        for asset_path in crate::openapi::swagger_ui_asset_paths(path) {
            check_openapi_path_against(
                "swagger_ui_path",
                &asset_path,
                &claimed_with_openapi,
                nest_routers,
            )?;
        }
    }

    if !merge_routers.is_empty() {
        tracing::warn!(
            openapi_json_path = %openapi.openapi_json_path,
            swagger_ui_path = ?openapi.swagger_ui_path,
            merged_routers = merge_routers.len(),
            "OpenAPI mount collision check skipped for AppBuilder::merge routers: \
             axum does not expose their route table, so overlapping GET handlers \
             will still panic at startup. Choose OpenAPI paths that don't overlap \
             with any merged router's handlers."
        );
    }

    Ok(())
}

/// Evaluate a single `OpenAPI` path against the claimed-path set plus
/// any nest prefixes. Returns an `OpenApiPathCollision` error on
/// collision.
#[cfg(feature = "openapi")]
pub(super) fn check_openapi_path_against(
    field: &'static str,
    path: &str,
    claimed: &std::collections::HashSet<String>,
    nest_routers: &[(String, axum::Router<AppState>)],
) -> Result<(), RouterBuildError> {
    if claimed.contains(path) {
        return Err(RouterBuildError::OpenApiPathCollision {
            field,
            path: path.to_owned(),
        });
    }
    // A path equal to a nest prefix panics on merge; one under it may be
    // shadowed by the nested router, so the spec endpoint silently vanishes.
    for (prefix, _) in nest_routers {
        let prefix_slash = format!("{prefix}/");
        if path == prefix || path.starts_with(&prefix_slash) {
            return Err(RouterBuildError::OpenApiPathCollision {
                field,
                path: path.to_owned(),
            });
        }
    }
    Ok(())
}

/// The HTTP method axum actually mounts a handler under — the effective verb the
/// duplicate preflight and the request-timeout table must both key on so the two
/// never drift.
///
/// `#[ws]` records the synthetic `WS` method, but the macro builds its handler
/// with `axum::routing::get` (plus `.connect` for HTTP/2) and
/// [`group_and_mount_routes`] merges it as a `GET` `MethodRouter`. So a `#[ws("/p")]` and a `#[get("/p")]` are the SAME mount as
/// far as axum is concerned and would panic on merge. Every other method mounts
/// under itself.
pub(super) fn effective_mount_method(method: &http::Method) -> http::Method {
    if method.as_str() == "WS" {
        http::Method::GET
    } else {
        method.clone()
    }
}

/// Probe whether two path templates conflict under matchit — the SAME engine
/// axum 0.8 routes through — by inserting both into a throwaway router. axum's
/// `Router::route` forwards each template to matchit verbatim (brace syntax:
/// `{param}` / `{*wild}`), so a matchit `Conflict` here is exactly the mount
/// panic `reject_duplicate_user_routes` is preventing. Used only on the error
/// path to name the specific prior template a conflicting insert collided with.
pub(super) fn paths_conflict_under_matchit(existing: &str, incoming: &str) -> bool {
    let mut probe: matchit::Router<()> = matchit::Router::new();
    // A malformed `existing` cannot be the conflict partner.
    if probe.insert(existing, ()).is_err() {
        return false;
    }
    matches!(
        probe.insert(incoming, ()),
        Err(matchit::InsertError::Conflict { .. })
    )
}

/// Refuse two routers nested at the same prefix.
///
/// `mount_raw_routers` gives every nested router a fallback before mounting it,
/// and axum cannot merge two method routers that both have one — so the second
/// nest at a prefix the first already owns panics with "Cannot merge two
/// `MethodRouter`s that both have a fallback" while the router is built.
///
/// No route-level check can see this: two sandboxed plugins sharing a prefix
/// while declaring *disjoint* routes collide nowhere in the route table. The
/// collision is between the mounts, so a prefix belongs to whoever nests first.
pub(super) fn reject_duplicate_nest_prefixes(
    nest_routers: &[(String, axum::Router<AppState>)],
    declared_routes: &[crate::route_listing::RouteInfo],
) -> Result<(), RouterBuildError> {
    let mut nested_at: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for (prefix, _) in nest_routers {
        if nested_at.insert(prefix.as_str()) {
            continue;
        }
        // A raw nested router is anonymous; only declared routes name an owner.
        let mut owners: Vec<&str> = declared_routes
            .iter()
            .filter(|declared| declared.path.starts_with(prefix.as_str()))
            .map(|declared| declared.handler.as_str())
            .collect();
        owners.sort_unstable();
        owners.dedup();
        let owners = if owners.is_empty() {
            "two undeclared nested routers".to_owned()
        } else {
            owners.join(", ")
        };
        return Err(RouterBuildError::DuplicateNestPrefix {
            prefix: prefix.clone(),
            owners,
        });
    }
    Ok(())
}

/// Does a declared route clash with a framework mount, as axum would see it?
///
/// The two halves are not symmetric, and conflating them is what this check
/// kept getting wrong in both directions:
///
/// * **The same exact path** merges across methods. `GET /health` and a
///   declared `POST /health` land in one `MethodRouter` and coexist, so this is
///   a clash only when the methods are the same.
/// * **A different template at the same shape** — `/_stories/{slug}` against a
///   declared `/_stories/{id}` — is a *matchit* conflict, and matchit sits
///   above method routing: axum refuses the second template whatever method it
///   carries. Gating this on GET let a declared `POST /_stories/{id}` through
///   to a startup panic.
pub(super) fn framework_route_clashes(
    framework_path: &str,
    framework_method: &str,
    declared_path: &str,
    declared_method: &str,
) -> bool {
    if framework_path == declared_path {
        return declared_method.eq_ignore_ascii_case(framework_method);
    }
    paths_conflict_under_matchit(framework_path, declared_path)
}

/// Fail-fast preflight for issue #1012: reject two user- or plugin-registered
/// routes that resolve to the same `(method, path)` before
/// [`group_and_mount_routes`] hands overlapping method routes to
/// [`axum::routing::MethodRouter::merge`] (which panics inside
/// `Router::route` at startup).
///
/// **Coverage** — mirrors `collect_route_infos`'s scope-prefix resolution so
/// duplicates across the same source, across sources (top-level +
/// scoped/plugin, plugin + plugin), and across `.scoped(...)` groups are
/// caught uniformly. `#[repository]`-generated API routes land in
/// `route_list` like any other route macro output, so they are covered
/// for free.
///
/// **Not covered — opaque routers**:
/// * [`AppBuilder::merge`](crate::app::AppBuilder::merge) — axum does not
///   expose the merged router's route table.
/// * [`AppBuilder::nest`](crate::app::AppBuilder::nest) — same limitation.
///
/// A non-empty opaque table emits a `tracing::warn!` (same pattern as the
/// existing `OpenAPI` and MCP merge-router warnings) so operators know the
/// preflight cannot see inside — an overlap involving one of those routers
/// will still surface as an axum startup panic.
///
/// The first pairwise collision wins: `existing` names the handler that
/// registered the path first (in the iteration order used by the actual
/// mount step), `incoming` names the duplicate that triggered the error.
/// Fail when a route declares an API version that was never registered.
///
/// Extracted from `build_router_pre_state`, which used to inline this as a
/// closure, so the no-boot dump modes can run the SAME rule. `autumn openapi
/// export` otherwise emitted a document for a versioned app that cannot start
/// (issue #802). One definition, both callers — a second copy would drift.
/// Validate the configured `OpenAPI` JSON and Swagger-UI mount paths.
///
/// Shared by `build_openapi_router` and the no-boot dump modes: a malformed
/// path (`"openapi.json"` with no leading slash) or two endpoints on the same
/// path make the serving router unbuildable, and an export that ignored that
/// would let `--check` pass for an app that cannot start (issue #802).
///
/// Gated on `openapi` like every item it touches: `OpenApiConfig`,
/// `validate_route_path` and `RouterBuildError::DuplicateOpenApiPath` are all
/// behind that feature, and extracting this out of `build_openapi_router` (which
/// sits inside the gated region) moved it out from under the gate.
#[cfg(feature = "openapi")]
pub fn validate_openapi_mount_paths(
    config: &crate::openapi::OpenApiConfig,
) -> Result<(), RouterBuildError> {
    validate_route_path("openapi_json_path", &config.openapi_json_path)?;
    if let Some(path) = &config.swagger_ui_path {
        validate_route_path("swagger_ui_path", path)?;
        // Two GET handlers on one path would panic in axum.
        if path == &config.openapi_json_path {
            return Err(RouterBuildError::DuplicateOpenApiPath { path: path.clone() });
        }
    }
    Ok(())
}

/// Validate the MCP mount path.
///
/// It must be one static endpoint: reject empty, non-absolute, doubled-slash and
/// dynamic (`{capture}` / `{*rest}`) paths, so MCP cannot shadow a path class and
/// the collision preflight reserves the exact URL it matches. Colon-prefixed
/// segments (`/:mcp`, axum 0.7 syntax) panic in axum 0.8's `Router::route`;
/// rejecting them here yields `InvalidMcpPath` instead of a crash.
///
/// Extracted from `build_router_pre_state`, which used to inline it, so the
/// no-boot dump modes can run the SAME rule rather than a second copy that would
/// drift (issue #802).
///
/// Gated on `mcp` like `RouterBuildError::InvalidMcpPath` itself.
#[cfg(feature = "mcp")]
pub fn validate_mcp_mount_path(path: &str) -> Result<(), RouterBuildError> {
    if path.is_empty()
        || !path.starts_with('/')
        || path.contains("//")
        || path.contains('{')
        || path.contains('*')
        || path.split('/').any(|segment| segment.starts_with(':'))
    {
        return Err(RouterBuildError::InvalidMcpPath {
            value: path.to_owned(),
        });
    }
    Ok(())
}

pub fn reject_unregistered_api_versions(
    route_list: &[Route],
    scoped_groups: &[ScopedGroup],
    registered_versions: &std::collections::HashSet<&str>,
) -> Result<(), RouterBuildError> {
    let check = |route: &Route| -> Result<(), RouterBuildError> {
        if let Some(version) = route
            .api_version
            .filter(|ver| !registered_versions.contains(*ver))
        {
            return Err(RouterBuildError::UnregisteredApiVersion {
                route_name: route.name.to_string(),
                version: version.to_string(),
            });
        }
        Ok(())
    };

    for route in route_list {
        check(route)?;
    }
    for group in scoped_groups {
        for route in &group.routes {
            check(route)?;
        }
    }
    Ok(())
}

/// Fail when two user- or plugin-registered routes share a `(method, path)`.
///
/// `pub` so the no-boot dump modes can run the SAME check the serving path
/// runs. `autumn openapi export` otherwise emitted a document in which the
/// later of two colliding operations silently overwrote the earlier — so
/// `--check` could pass on a contract for an app that cannot start at all
/// (issue #802). One function, both callers, no second copy to drift.
pub fn reject_duplicate_user_routes(
    route_list: &[Route],
    scoped_groups: &[ScopedGroup],
    merge_routers: &[axum::Router<AppState>],
    nest_routers: &[(String, axum::Router<AppState>)],
    declared_routes: &[crate::route_listing::RouteInfo],
    config: &AutumnConfig,
) -> Result<(), RouterBuildError> {
    // `(effective_method, exact_path)` -> first-seen handler, filled in mount
    // order (top-level routes, then scoped groups). axum merges one exact path
    // across distinct methods, so only a matching method is a duplicate.
    let mut claimed: std::collections::HashMap<(String, String), String> =
        std::collections::HashMap::new();

    // Method-independent shape conflicts (`/users/{id}` vs `/users/{slug}`,
    // `/u/{id}` vs `/u/{*rest}`) are left to matchit, the engine axum routes
    // through, so every capture and catch-all edge case follows axum's own rules.
    // `matchit_agrees_with_axum_route_conflicts` guards that parity.
    let mut shape_router: matchit::Router<String> = matchit::Router::new();
    // Distinct templates in insertion order, with their handler. matchit's
    // `Conflict { with }` names a merged node string, not necessarily one of
    // these templates, so the partner is found by re-probing this list.
    let mut inserted_shapes: Vec<(String, String)> = Vec::new();

    let mut record =
        |method: &http::Method, path: String, name: &str| -> Result<(), RouterBuildError> {
            let effective_method = effective_mount_method(method).to_string();

            // An identical template is a cross-method merge, left to the
            // `claimed` check; re-inserting it would self-conflict.
            let already_inserted = inserted_shapes.iter().any(|(p, _)| p == &path);
            if !already_inserted {
                match shape_router.insert(&path, name.to_owned()) {
                    Ok(()) => inserted_shapes.push((path.clone(), name.to_owned())),
                    Err(matchit::InsertError::Conflict { .. }) => {
                        let (existing_path, existing_name) = inserted_shapes
                            .iter()
                            .find(|(prior, _)| paths_conflict_under_matchit(prior, &path))
                            .cloned()
                            // A conflict with no single pairwise partner is not
                            // expected; attribute it to the first insert.
                            .unwrap_or_else(|| inserted_shapes[0].clone());
                        return Err(RouterBuildError::ConflictingRouteShape {
                            existing: existing_name,
                            existing_path,
                            incoming: name.to_owned(),
                            incoming_path: path,
                        });
                    }
                    // Malformed syntax is not a cross-route conflict; path
                    // validation and axum report it.
                    Err(_) => {}
                }
            }

            let key = (effective_method.clone(), path.clone());
            if let Some(existing) = claimed.get(&key) {
                return Err(RouterBuildError::DuplicateUserRoute {
                    method: effective_method,
                    path,
                    existing: existing.clone(),
                    incoming: name.to_owned(),
                });
            }
            claimed.insert(key, name.to_owned());
            Ok(())
        };

    for route in route_list {
        record(&route.method, route.path.to_owned(), route.name)?;
    }
    for group in scoped_groups {
        for route in &group.routes {
            record(
                &route.method,
                join_nested_path(&group.prefix, route.path),
                route.name,
            )?;
        }
    }

    // A `nest` mount is opaque, but declared plugin routes are what
    // `Router::nest` registers, so they go through the same checks: an overlap
    // would otherwise panic at boot. Recorded last, so the error names the plugin
    // as the incoming side.
    for declared in declared_routes {
        // An invalid method token could not be mounted either; not a collision.
        let Ok(method) = http::Method::from_bytes(declared.method.as_bytes()) else {
            continue;
        };
        record(&method, declared.path.clone(), &declared.handler)?;
    }

    reject_declared_framework_collisions(declared_routes, config)?;

    if !merge_routers.is_empty() {
        tracing::warn!(
            merged_routers = merge_routers.len(),
            "duplicate-route preflight (#1012) skipped for AppBuilder::merge routers: \
             axum does not expose their route table, so an overlapping handler on a \
             method+path Autumn already owns will still panic at startup. Keep merged \
             routers on disjoint paths from your `.routes()`/`.scoped()` registrations."
        );
    }
    reject_duplicate_nest_prefixes(nest_routers, declared_routes)?;

    if !nest_routers.is_empty() {
        tracing::warn!(
            nested_routers = nest_routers.len(),
            declared_routes = declared_routes.len(),
            "duplicate-route preflight (#1012) covers AppBuilder::nest routers only \
             through declare_plugin_routes: axum does not expose a nested router's \
             route table, so any handler it serves that was NOT declared can still \
             panic at startup if it overlaps a method+path Autumn already owns. \
             Declared routes — a sandboxed plugin declares its whole manifest — ARE \
             checked; for anything else keep nested routers on disjoint prefixes \
             from your `.routes()`/`.scoped()` registrations."
        );
    }

    Ok(())
}

/// Refuse a declared plugin route on a path the context mounts: the `OpenAPI`
/// JSON, Swagger UI and its assets (all GET), and the MCP endpoint (GET, POST
/// and OPTIONS). Same refusal as [`reject_declared_framework_collisions`].
///
/// Takes the mounts as inputs, so the router build and the no-boot export
/// preflight apply one rule.
#[cfg(feature = "openapi")]
pub fn reject_declared_routes_on_context_mounts(
    declared_routes: &[crate::route_listing::RouteInfo],
    openapi: Option<&crate::openapi::OpenApiConfig>,
    mcp_mount_path: Option<&str>,
) -> Result<(), RouterBuildError> {
    if declared_routes.is_empty() {
        return Ok(());
    }
    let mut mounts: Vec<(&'static str, String)> = Vec::new();
    if let Some(openapi) = openapi {
        mounts.push(("GET", openapi.openapi_json_path.clone()));
        if let Some(ui_path) = &openapi.swagger_ui_path {
            mounts.push(("GET", ui_path.clone()));
            mounts.extend(
                crate::openapi::swagger_ui_asset_paths(ui_path)
                    .into_iter()
                    .map(|path| ("GET", path)),
            );
        }
    }
    if let Some(path) = mcp_mount_path {
        for method in ["GET", "POST", "OPTIONS"] {
            mounts.push((method, path.to_owned()));
        }
    }
    for declared in declared_routes {
        // A `WS` upgrade is a GET as far as axum's method router is concerned.
        let method = if declared.method.eq_ignore_ascii_case("WS") {
            "GET"
        } else {
            declared.method.as_str()
        };
        if let Some((_, path)) = mounts
            .iter()
            .find(|(owned, path)| framework_route_clashes(path, owned, &declared.path, method))
        {
            return Err(RouterBuildError::DuplicateUserRoute {
                method: declared.method.clone(),
                path: declared.path.clone(),
                existing: format!("autumn framework route {path}"),
                incoming: declared.handler.clone(),
            });
        }
    }
    Ok(())
}

/// Refuse a declared plugin route that lands on something the framework
/// mounts.
///
/// Split out of [`reject_duplicate_user_routes`] because the framework's own
/// mounts are not in `route_list` — they are installed separately — so the
/// `record` oracle there cannot see them at all.
pub(super) fn reject_declared_framework_collisions(
    declared_routes: &[crate::route_listing::RouteInfo],
    config: &AutumnConfig,
) -> Result<(), RouterBuildError> {
    // Only GET clashes at a framework GET path in axum: a declared HEAD or POST there merges into
    // the same `MethodRouter`.
    //
    // Refuse rather than yield. A user route may take over a probe path (#1971), but a sandboxed
    // plugin is a different principal: handing it `/health`, which orchestrators read for
    // liveness, is worse than a loud refusal.
    let framework_get_paths = collect_framework_get_paths(config);
    // Mutating actuator mounts, with their real methods. `framework_get_paths` excludes them.
    let actuator_mutating_routes = crate::actuator::actuator_mutating_routes(
        &config.actuator.prefix,
        config.actuator.sensitive,
    );
    for declared in declared_routes {
        // `/static` and `/_autumn` are owned wholesale, for every method: a declared route beneath
        // them would either panic or shadow what the framework serves there.
        //
        // Exception: a `PluginAssets` file, mounted by the framework as a GET under
        // `/static/_plugins/<namespace>/` with the asset marker. Only `AppBuilder::plugin_assets`
        // attaches that marker (`declare_plugin_routes` strips it). Exempt entries still reach the
        // duplicate-route pass.
        if let Some(namespace) = framework_namespaces()
            .iter()
            .find(|namespace| path_is_under_namespace(&declared.path, namespace))
            && !crate::assets::plugin::is_framework_asset_route(declared)
        {
            return Err(RouterBuildError::DuplicateUserRoute {
                method: declared.method.clone(),
                path: declared.path.clone(),
                existing: format!("autumn framework namespace {namespace}"),
                incoming: declared.handler.clone(),
            });
        }
        // A `WS` upgrade is a GET as far as axum's method router is concerned.
        let effective_method = if declared.method.eq_ignore_ascii_case("GET")
            || declared.method.eq_ignore_ascii_case("WS")
        {
            "GET"
        } else {
            declared.method.as_str()
        };
        for (framework_method, framework_path) in &actuator_mutating_routes {
            if framework_route_clashes(
                framework_path,
                framework_method,
                &declared.path,
                effective_method,
            ) {
                return Err(RouterBuildError::DuplicateUserRoute {
                    method: declared.method.clone(),
                    path: declared.path.clone(),
                    existing: format!("autumn framework route {framework_path}"),
                    incoming: declared.handler.clone(),
                });
            }
        }
        // Compare through matchit, not string equality: a capture conflicts with a differently
        // named capture at the same position (`/_stories/{slug}` vs `/_stories/{id}`), and axum
        // panics on that regardless of method. Operator-configured paths can carry captures too.
        let collision = framework_get_paths.iter().find(|framework_path| {
            framework_route_clashes(framework_path, "GET", &declared.path, effective_method)
        });
        if let Some(framework_path) = collision {
            // Not `FrameworkRouteOverlap`: its fields are `&'static str`, and a plugin's handler
            // name is built at runtime.
            return Err(RouterBuildError::DuplicateUserRoute {
                method: declared.method.clone(),
                path: declared.path.clone(),
                // On a shape conflict the two paths differ, so name the framework template.
                existing: format!("autumn framework route {framework_path}"),
                incoming: declared.handler.clone(),
            });
        }
    }
    Ok(())
}
