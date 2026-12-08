//! Locale-prefix routing for user routes.

use crate::app::ScopedGroup;
use crate::config::AutumnConfig;
use crate::route::Route;
use crate::state::AppState;
/// With `idempotency` off no layer is ever built, so `Identity` stands in.
#[cfg(not(feature = "idempotency"))]
use tower::layer::util::Identity as IdempotencyLayer;

#[cfg(feature = "i18n")]
use super::collisions::effective_mount_method;
#[cfg(feature = "i18n")]
use super::collisions::paths_conflict_under_matchit;
use super::error::RouterBuildError;
use super::idempotency_layers::BuiltIdempotencyLayers;
use super::mount::group_and_mount_routes;
#[cfg(feature = "i18n")]
use super::openapi_mount::join_nested_path;

/// Mount the user route table, applying locale-prefixed routing (issue
/// #1251) when [`I18nConfig::locale_prefix_enabled`](crate::i18n::I18nConfig::locale_prefix_enabled)
/// is enabled. Delegates straight to [`group_and_mount_routes`] otherwise, so
/// apps that don't opt in see no behavior change.
#[cfg(feature = "i18n")]
pub(super) fn mount_user_routes(
    route_list: Vec<Route>,
    scoped_groups: &[ScopedGroup],
    declared_routes: &[crate::route_listing::RouteInfo],
    idempotency_layers: Option<&BuiltIdempotencyLayers>,
    opaque_app_layers_present: bool,
    state: &AppState,
    config: &AutumnConfig,
) -> Result<axum::Router<AppState>, RouterBuildError> {
    if !config.i18n.locale_prefix_enabled {
        return Ok(group_and_mount_routes(
            route_list,
            idempotency_layers,
            opaque_app_layers_present,
            state,
        ));
    }

    let (included, excluded) = partition_routes_for_locale_prefix(
        route_list,
        &config.i18n.locale_prefix_exclude,
        &config.i18n.locale_prefix_exclude_exact,
    );

    let included_path_methods = route_list_path_methods(&included);
    let excluded_path_methods = route_list_path_methods(&excluded);
    let scoped_path_methods = scoped_group_path_methods(scoped_groups);
    let framework_path_methods = framework_probe_path_methods(config);
    let declared_path_methods = declared_path_methods(declared_routes);

    let valid_locales = validated_locale_prefix_locales(&config.i18n);

    if let Some(err) = detect_locale_prefix_path_collision(
        &included_path_methods,
        &excluded_path_methods,
        &scoped_path_methods,
        &framework_path_methods,
        &declared_path_methods,
        &valid_locales,
    ) {
        return Err(err);
    }

    let path_method_filters = path_method_filters(&included_path_methods);

    let content_router = group_and_mount_routes(
        included,
        idempotency_layers,
        opaque_app_layers_present,
        state,
    );
    let excluded_router = group_and_mount_routes(
        excluded,
        idempotency_layers,
        opaque_app_layers_present,
        state,
    );
    Ok(apply_locale_prefix_routing(
        excluded_router,
        &content_router,
        &path_method_filters,
        &config.i18n,
        &valid_locales,
    ))
}

// Never returns `Err`; it keeps the `i18n` variant's signature so the call site needs no
// cfg branch.
#[cfg(not(feature = "i18n"))]
#[allow(clippy::unnecessary_wraps)]
pub(super) fn mount_user_routes(
    route_list: Vec<Route>,
    _scoped_groups: &[ScopedGroup],
    _declared_routes: &[crate::route_listing::RouteInfo],
    idempotency_layers: Option<&BuiltIdempotencyLayers>,
    opaque_app_layers_present: bool,
    state: &AppState,
    _config: &AutumnConfig,
) -> Result<axum::Router<AppState>, RouterBuildError> {
    Ok(group_and_mount_routes(
        route_list,
        idempotency_layers,
        opaque_app_layers_present,
        state,
    ))
}

/// Splits `route_list` into `(included, excluded)` for locale-prefix
/// mounting: `excluded` routes either match a configured
/// [`I18nConfig::locale_prefix_exclude`](crate::i18n::I18nConfig::locale_prefix_exclude)
/// prefix (e.g. hand-written `/api/*` routes) or a literal
/// [`I18nConfig::locale_prefix_exclude_exact`](crate::i18n::I18nConfig::locale_prefix_exclude_exact)
/// path (auto-populated from `#[static_get]` routes), and mount unprefixed,
/// exactly as they would with locale-prefix routing off. `included` routes
/// get nested under every supported locale plus a bare-path redirect.
///
/// The two lists are matched differently on purpose: a prefix exclusion like
/// `/api` also swallows `/api/users`, which is the point for a hand-excluded
/// namespace, but the exact list must NOT do that — excluding a static route
/// like `/posts` must not also swallow an unrelated dynamic sibling route
/// like `/posts/{slug}` (Codex review).
#[cfg(feature = "i18n")]
pub(super) fn partition_routes_for_locale_prefix(
    route_list: Vec<Route>,
    exclude_prefixes: &[String],
    exclude_exact: &[String],
) -> (Vec<Route>, Vec<Route>) {
    let mut included = Vec::new();
    let mut excluded = Vec::new();
    for route in route_list {
        if exclude_exact.iter().any(|p| p == route.path)
            || matches_locale_exclude_prefix(route.path, exclude_prefixes)
        {
            excluded.push(route);
        } else {
            included.push(route);
        }
    }
    (included, excluded)
}

/// `true` when `path` equals one of `prefixes` or starts with `{prefix}/`.
/// A trailing `/*` (or `/`) on a configured prefix is stripped before
/// comparing, so `"/api"` and `"/api/*"` are equivalent — except a bare `"/"`
/// (e.g. a `#[static_get("/")]` route added via
/// `exclude_static_routes_from_locale_prefix`), which is kept as-is and
/// matched exactly: stripping its trailing slash would normalize it to an
/// empty prefix, which the empty-prefix guard below then silently rejects,
/// so `"/"` would never actually get excluded (Codex review).
///
/// `pub` (the `router` module itself is `pub(crate)`, so this is already
/// crate-private) so `tenancy::strip_locale_prefix_for_tenancy` can reuse the
/// same exclusion semantics rather than a third divergent copy (`seo.rs`
/// keeps its own, feature-independent copy to avoid a hard dependency on
/// `i18n`-gated router internals; `tenancy.rs`'s caller is already
/// `i18n`-gated, so reuse here doesn't add one).
#[cfg(feature = "i18n")]
pub fn matches_locale_exclude_prefix(path: &str, prefixes: &[String]) -> bool {
    prefixes.iter().any(|raw| {
        let prefix = raw.strip_suffix("/*").unwrap_or(raw.as_str());
        let prefix = if prefix == "/" {
            prefix
        } else {
            prefix.strip_suffix('/').unwrap_or(prefix)
        };
        !prefix.is_empty() && (path == prefix || path.starts_with(&format!("{prefix}/")))
    })
}

/// `true` when `locale` is safe to use as a literal [`Router::nest`](axum::Router::nest)
/// segment AND as a literal path segment in the generated redirect target
/// (`/{locale}{path}`): non-empty (an empty string would nest at `"/"`,
/// which axum panics on — nesting at the root isn't supported) and free of
/// characters axum's route syntax interprets specially — `/` (would
/// silently nest an extra sub-path instead of one opaque segment), `{`/`}`
/// (path-parameter capture syntax), `*` (wildcard capture), and a leading
/// `:` (axum 0.7 capture syntax — axum 0.8's `Router::route` panics on it
/// during assembly via `validate_v07_paths`, the same restriction
/// `InvalidMcpPath` above already guards against) — plus `?`/`#` and
/// whitespace, which axum accepts as a literal nest string but which a
/// client parses as a query/fragment delimiter, silently truncating the
/// redirect target (`/en?x/foo` parses as path `/en` + query `x/foo`)
/// (Codex review).
#[cfg(feature = "i18n")]
pub(super) fn is_valid_locale_segment(locale: &str) -> bool {
    !locale.is_empty()
        && !locale.starts_with(':')
        && !locale.contains(['/', '{', '}', '*', '?', '#'])
        && !locale.chars().any(char::is_whitespace)
}

/// The subset of `i18n.supported_locales` that's actually valid and unique —
/// i.e. exactly the locales [`apply_locale_prefix_routing`] nests (invalid
/// entries are dropped by [`is_valid_locale_segment`], duplicates by
/// order-preserving dedup). Negotiation data (`LocaleRoutingConfig`, the
/// default-locale fallback) must be built from this validated list rather
/// than the raw config — otherwise a request could negotiate to a locale
/// that was silently skipped and has no nest, trading a config typo's
/// build-time no-op for a runtime 404 (Codex review).
#[cfg(feature = "i18n")]
pub fn validated_locale_prefix_locales(i18n: &crate::i18n::I18nConfig) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    i18n.supported_locales
        .iter()
        .filter(|locale| is_valid_locale_segment(locale) && seen.insert(locale.as_str()))
        .cloned()
        .collect()
}

/// Maps an HTTP method to the [`axum::routing::MethodFilter`] bit it
/// corresponds to. Falls back to `GET` for anything unrecognized — in
/// practice only the synthetic `WS` method, which callers must run through
/// [`effective_mount_method`] first (converting it to `GET`) anyway; this
/// catch-all just avoids ever silently dropping a method were that
/// invariant somehow violated.
#[cfg(feature = "i18n")]
pub(super) fn method_filter_for(method: &http::Method) -> axum::routing::MethodFilter {
    use axum::routing::MethodFilter;
    match method.as_str() {
        "POST" => MethodFilter::POST,
        "PUT" => MethodFilter::PUT,
        "DELETE" => MethodFilter::DELETE,
        "PATCH" => MethodFilter::PATCH,
        "HEAD" => MethodFilter::HEAD,
        "OPTIONS" => MethodFilter::OPTIONS,
        "TRACE" => MethodFilter::TRACE,
        "CONNECT" => MethodFilter::CONNECT,
        _ => MethodFilter::GET,
    }
}

/// The same map as [`route_list_path_methods`], for routes a plugin *declared*
/// rather than routes the application built.
///
/// The locale-prefix check compares generated paths against everything already
/// mounted, and a sandboxed plugin's manifest is a mount like any other — it
/// was simply not among the things being compared.
#[cfg(feature = "i18n")]
pub(super) fn declared_path_methods(
    declared: &[crate::route_listing::RouteInfo],
) -> std::collections::HashMap<String, Vec<http::Method>> {
    let mut map: std::collections::HashMap<String, Vec<http::Method>> =
        std::collections::HashMap::new();
    for route in declared {
        let Ok(parsed) = http::Method::from_bytes(route.method.as_bytes()) else {
            // `WS` is not an HTTP method; it mounts as a GET.
            if route.method.eq_ignore_ascii_case("WS") {
                let methods = map.entry(route.path.clone()).or_default();
                if !methods.contains(&http::Method::GET) {
                    methods.push(http::Method::GET);
                }
                if !methods.contains(&http::Method::HEAD) {
                    methods.push(http::Method::HEAD);
                }
            }
            continue;
        };
        let effective = effective_mount_method(&parsed);
        let methods = map.entry(route.path.clone()).or_default();
        if !methods.contains(&effective) {
            methods.push(effective.clone());
        }
        if effective == http::Method::GET && !methods.contains(&http::Method::HEAD) {
            methods.push(http::Method::HEAD);
        }
    }
    map
}

/// For each DISTINCT path in `routes`, the effective HTTP methods actually
/// registered there — `WS`→`GET` via [`effective_mount_method`], and
/// `GET`→`+HEAD` (axum also serves `HEAD` through a `#[get]` handler),
/// mirroring exactly what [`build_route_timeout_table`] already does for
/// the same reason.
#[cfg(feature = "i18n")]
pub(super) fn route_list_path_methods(
    routes: &[Route],
) -> std::collections::HashMap<String, Vec<http::Method>> {
    let mut map: std::collections::HashMap<String, Vec<http::Method>> =
        std::collections::HashMap::new();
    for route in routes {
        let effective = effective_mount_method(&route.method);
        let methods = map.entry(route.path.to_owned()).or_default();
        if !methods.contains(&effective) {
            methods.push(effective.clone());
        }
        if effective == http::Method::GET && !methods.contains(&http::Method::HEAD) {
            methods.push(http::Method::HEAD);
        }
        if route.method.as_str() == "WS" && !methods.contains(&http::Method::CONNECT) {
            methods.push(http::Method::CONNECT);
        }
    }
    map
}

/// The same per-path method collection as [`route_list_path_methods`], but
/// for routes mounted via `AppBuilder::scoped()` — resolved to their final
/// `{prefix}{path}` mount point via [`join_nested_path`] (the same helper
/// [`build_route_timeout_table`] uses), since a scoped group's routes are
/// never part of `route_list` and so are otherwise invisible to locale-prefix
/// collision detection even though they mount onto the SAME router
/// (`mount_scoped_groups`, after this module returns) and can collide with a
/// generated locale path just as easily as a top-level route (Codex review).
#[cfg(feature = "i18n")]
pub(super) fn scoped_group_path_methods(
    scoped_groups: &[ScopedGroup],
) -> std::collections::HashMap<String, Vec<http::Method>> {
    let mut map: std::collections::HashMap<String, Vec<http::Method>> =
        std::collections::HashMap::new();
    for group in scoped_groups {
        for route in &group.routes {
            let resolved = join_nested_path(&group.prefix, route.path);
            let effective = effective_mount_method(&route.method);
            let methods = map.entry(resolved).or_default();
            if !methods.contains(&effective) {
                methods.push(effective.clone());
            }
            if effective == http::Method::GET && !methods.contains(&http::Method::HEAD) {
                methods.push(http::Method::HEAD);
            }
            if route.method.as_str() == "WS" && !methods.contains(&http::Method::CONNECT) {
                methods.push(http::Method::CONNECT);
            }
        }
    }
    map
}

/// Health/liveness/readiness/startup probe paths reserved by the framework
/// (`mount_probe_endpoints`, mounted well after this module returns) — all
/// `GET` (+`HEAD`), and only when `config.health.enabled` (matching
/// `mount_probe_endpoints`'s own off-switch: when probes are disabled, none
/// of these paths are reserved). Included in locale-prefix collision
/// detection so a probe path that happens to equal a generated locale path
/// is caught before axum panics on the later overlapping mount (Codex
/// review).
///
/// Actuator/OpenAPI/MCP mount paths are a similar, currently-undetected risk
/// (see the reply on this finding), but aren't included here: unlike the
/// probe paths, threading `OpenApiConfig`/the MCP mount path into this
/// function requires plumbing well beyond `AutumnConfig` alone.
#[cfg(feature = "i18n")]
pub(super) fn framework_probe_path_methods(
    config: &AutumnConfig,
) -> std::collections::HashMap<String, Vec<http::Method>> {
    let mut map = std::collections::HashMap::new();
    if !config.health.enabled {
        return map;
    }
    for path in [
        &config.health.path,
        &config.health.live_path,
        &config.health.ready_path,
        &config.health.startup_path,
    ] {
        if path.is_empty() {
            continue;
        }
        map.entry(path.clone())
            .or_insert_with(|| vec![http::Method::GET, http::Method::HEAD]);
    }
    map
}

/// Combines a path's registered methods into the single [`axum::routing::MethodFilter`]
/// the bare-path redirect must claim there.
#[cfg(feature = "i18n")]
pub(super) fn path_method_filter(methods: &[http::Method]) -> axum::routing::MethodFilter {
    methods
        .iter()
        .map(method_filter_for)
        .reduce(axum::routing::MethodFilter::or)
        .unwrap_or(axum::routing::MethodFilter::GET)
}

/// For each locale-prefix-included path, the [`axum::routing::MethodFilter`]
/// the bare-path redirect must claim there — so it claims precisely what the
/// nested content will serve.
///
/// Claiming every method via `axum::routing::any` (the prior behavior)
/// would otherwise reserve, say, GET at `/health` for the redirect even
/// when only `POST /health` is a real included route — colliding with the
/// framework's own auto-mounted `GET /health` probe, which mounts later
/// (`mount_probe_endpoints`, well after this function returns) and has no
/// visibility into methods the redirect already claimed (Codex review).
#[cfg(feature = "i18n")]
pub(super) fn path_method_filters(
    included_path_methods: &std::collections::HashMap<String, Vec<http::Method>>,
) -> Vec<(String, axum::routing::MethodFilter)> {
    let mut result: Vec<_> = included_path_methods
        .iter()
        .map(|(path, methods)| (path.clone(), path_method_filter(methods)))
        .collect();
    result.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
    result
}

/// Detects a route path that collides with a path locale-prefix nesting will
/// itself generate — e.g. an app defines both `/foo` and `/en/foo` while
/// `en` is a supported locale: the bare-path redirect (mounted at every
/// locale-prefix-eligible path, claiming only the methods actually
/// registered there — see [`path_method_filters`]) already owns some methods
/// at `/en/foo`, so nesting `/foo`'s content under `/en` collides if those
/// methods overlap, and axum panics on the overlapping route at
/// router-construction time. Checked against `included`, `excluded`
/// (mounted verbatim at the top level), `scoped` (mounted later via
/// `mount_scoped_groups`, but onto the same router), and `framework` (the
/// health/live/ready/startup probes, mounted later still via
/// `mount_probe_endpoints`) so any pre-existing route is caught regardless
/// of how it was registered (Codex review).
///
/// Two DIFFERENT kinds of collision are distinguished, matching
/// `reject_duplicate_user_routes`'s established model:
///   - An EXACT path match is only a real conflict if the methods overlap —
///     axum legally merges the SAME path template across DIFFERENT methods
///     (`GET /foo` generating `GET /en/foo` must coexist with an existing
///     `POST /en/foo`).
///   - A DIFFERENT template that [`paths_conflict_under_matchit`] flags is a
///     conflict regardless of method: two templates with different capture
///     *names* at the same position (e.g. `/en/users/{id}` generated from
///     `/users/{id}`, vs. an existing `/en/users/{slug}`) can never coexist,
///     because matchit's tree rejects the shape clash before axum even gets
///     to method-router merging.
#[cfg(feature = "i18n")]
pub(super) fn detect_locale_prefix_path_collision(
    included: &std::collections::HashMap<String, Vec<http::Method>>,
    excluded: &std::collections::HashMap<String, Vec<http::Method>>,
    scoped: &std::collections::HashMap<String, Vec<http::Method>>,
    framework: &std::collections::HashMap<String, Vec<http::Method>>,
    declared: &std::collections::HashMap<String, Vec<http::Method>>,
    valid_locales: &[String],
) -> Option<RouterBuildError> {
    let all_other_paths: Vec<&String> = excluded
        .keys()
        .chain(scoped.keys())
        .chain(framework.keys())
        .chain(declared.keys())
        .chain(included.keys())
        .collect();

    for locale in valid_locales {
        for (path, methods) in included {
            let generated = if path == "/" {
                format!("/{locale}")
            } else {
                format!("/{locale}{path}")
            };

            let exact_conflict = excluded
                .get(&generated)
                .into_iter()
                .chain(scoped.get(&generated))
                .chain(framework.get(&generated))
                .chain(declared.get(&generated))
                .chain(included.get(&generated))
                .any(|other_methods| methods.iter().any(|m| other_methods.contains(m)));

            let shape_conflict = all_other_paths
                .iter()
                .any(|p| **p != generated && paths_conflict_under_matchit(p, &generated));

            if exact_conflict || shape_conflict {
                return Some(RouterBuildError::LocalePrefixPathCollision {
                    locale: locale.clone(),
                    path: path.clone(),
                    generated,
                });
            }
        }
    }
    None
}

/// Builds the locale-prefixed router: `excluded_router` (and a bare-path
/// redirect for every `path_method_filters` entry, claiming only the exact
/// methods registered there — see [`path_method_filters`](fn@path_method_filters))
/// mount at the top level; `content_router` is cloned and nested once per entry in
/// `valid_locales` (see [`validated_locale_prefix_locales`] — already
/// deduped and filtered to safe `Router::nest` segments).
///
/// Cloning `content_router` — a cheap, `Arc`-backed `axum::Router` — rather
/// than the underlying [`Route`] list is what lets every locale share one
/// router build: no route definition is duplicated by hand or in code.
///
/// When `valid_locales` is empty (a degenerate config — locale-prefix
/// routing on with nothing valid to prefix with), no nest is created and the
/// bare-path redirect is skipped too: redirecting to an unnested
/// `/{default_locale}/...` target that structurally can't exist would just
/// swap a direct 404 for a 308-then-404 round trip.
#[cfg(feature = "i18n")]
pub(super) fn apply_locale_prefix_routing(
    excluded_router: axum::Router<AppState>,
    content_router: &axum::Router<AppState>,
    path_method_filters: &[(String, axum::routing::MethodFilter)],
    i18n: &crate::i18n::I18nConfig,
    valid_locales: &[String],
) -> axum::Router<AppState> {
    let mut router = excluded_router;

    if !path_method_filters.is_empty() && !valid_locales.is_empty() {
        let mut redirect_router = axum::Router::<AppState>::new();
        for (path, filter) in path_method_filters {
            redirect_router = redirect_router.route(
                path,
                axum::routing::on(*filter, locale_prefix_redirect_handler),
            );
        }
        router = router.merge(redirect_router);
    }

    // Content resolution (#1384) must see the URL prefix, which only this nest knows; the app-wide
    // locale layer would negotiate `/es/posts` from `Accept-Language` alone.
    //
    // The layer refines the app-wide scope instead of rebuilding it. That chain comes from the
    // loaded `Bundle`, possibly built from a different `I18nConfig`; rebuilding here could resolve
    // `#[translatable]` content and `Locale::t` down different chains. The config chain is used
    // only when no bundle exists.
    let prefix_chain = i18n.resolved_fallback_chain();
    for locale in valid_locales {
        let nested = content_router
            .clone()
            .fallback(crate::middleware::error_page_filter::fallback_404_handler)
            .layer(crate::i18n::LocalePrefixScopeLayer::new(
                locale.clone(),
                prefix_chain.clone(),
                &i18n.default_locale,
            ))
            .layer(axum::Extension(crate::i18n::UriPrefixedLocale(
                locale.clone(),
            )));
        router = router.nest(&format!("/{locale}"), nested);
    }

    // Negotiation data for the `Locale` extractor (#1251), also for apps that enable
    // `locale_prefix_enabled` without `.i18n()`/`.i18n_auto()`. It stays authoritative for
    // negotiation even with a `Bundle` installed, because the reachable locale segments come from
    // `I18nConfig`; a `Bundle` governs `t()`/`t_with()` only.
    //
    // A `default_locale` with no nest would make the bare-path redirect 308 into a 404, so fall
    // back to the first mounted locale.
    let effective_default_locale = if valid_locales.contains(&i18n.default_locale) {
        i18n.default_locale.clone()
    } else {
        valid_locales
            .first()
            .cloned()
            .unwrap_or_else(|| i18n.default_locale.clone())
    };
    router.layer(axum::Extension(crate::i18n::LocaleRoutingConfig {
        supported_locales: valid_locales.to_vec(),
        default_locale: effective_default_locale,
    }))
}

/// Fallback handler mounted at every locale-prefix-eligible bare path:
/// 308-redirects to the negotiated locale's prefixed path, preserving the
/// query string. Reuses the unmodified [`Locale`](crate::i18n::Locale)
/// extractor (no [`UriPrefixedLocale`](crate::i18n::UriPrefixedLocale) is set
/// this far outside any locale nest) so the redirect target matches exactly
/// what the request would have resolved to anyway.
///
/// **Known limitation** (Codex review): a mutating form `POSTing` directly to
/// its bare, unprefixed path with a `[SubmitTokenLayer](crate::security::SubmitTokenLayer)`-protected
/// `_submit_token` hits this 308 *before* reaching the real handler.
/// `SubmitTokenLayer` caches 3xx responses so a replayed submit returns the
/// first response verbatim — it has no way to distinguish this redirect
/// from a handler-issued one it's deliberately designed to cache, so it
/// records this 308 against the token. The browser then re-POSTs the same
/// body (with the same token) to the now-current, already-prefixed URL,
/// where the token replays the *cached 308* instead of reaching the
/// handler. Closing this fully would mean teaching `SubmitTokenLayer` to
/// recognize and skip caching this specific redirect — out of scope here.
/// Forms should POST to the current (already locale-prefixed) path — e.g.
/// via [`widgets::localized_path`](crate::widgets::localized_path) or a
/// relative `action` — rather than a hardcoded bare path, which this
/// framework's own `locale_switcher` already does for links.
#[cfg(feature = "i18n")]
pub(super) async fn locale_prefix_redirect_handler(
    locale: crate::i18n::Locale,
    uri: axum::http::Uri,
) -> axum::response::Redirect {
    let path = uri.path();
    // `nest(prefix, ..)` serves the inner `"/"` route at the bare `prefix`; `prefix/` 404s.
    let mut target = if path == "/" {
        format!("/{}", locale.tag())
    } else {
        format!("/{}{path}", locale.tag())
    };
    if let Some(query) = uri.query() {
        target.push('?');
        target.push_str(query);
    }
    axum::response::Redirect::permanent(&target)
}
