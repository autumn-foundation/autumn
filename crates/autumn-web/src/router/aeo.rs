//! The answer-engine site: home routes and its facts.

use crate::app::ScopedGroup;
use crate::config::AutumnConfig;
use crate::route::Route;
use crate::state::AppState;
/// With `idempotency` off no layer is ever built, so `Identity` stands in.
#[cfg(not(feature = "idempotency"))]
use tower::layer::util::Identity as IdempotencyLayer;

#[cfg(feature = "mcp")]
use super::build::McpPrepared;
#[cfg(feature = "i18n")]
use super::locale_prefix::validated_locale_prefix_locales;
use super::openapi_mount::join_nested_path;

/// The x402 layer, or a no-op when no route is priced.
#[cfg(feature = "http-client")]
pub(super) fn aeo_x402_layer(
    config: &AutumnConfig,
    state: &AppState,
    static_paths: crate::aeo::commerce::StaticPaths,
) -> tower::util::Either<crate::aeo::commerce::X402Layer, tower::layer::util::Identity> {
    tower::util::option_layer(
        crate::aeo::commerce::X402Layer::shared(config, state).map(|layer| match static_paths {
            Some(paths) => layer.for_static_pages(paths),
            None => layer,
        }),
    )
}

/// Without `http-client`, priced routes fail closed (`503`).
#[cfg(not(feature = "http-client"))]
pub(super) fn aeo_x402_layer(
    config: &AutumnConfig,
    state: &AppState,
    static_paths: crate::aeo::commerce::StaticPaths,
) -> tower::util::Either<crate::aeo::commerce::X402Unavailable, tower::layer::util::Identity> {
    tower::util::option_layer(
        crate::aeo::commerce::X402Unavailable::from_config(config, state).map(|layer| {
            match static_paths {
                Some(paths) => layer.for_static_pages(paths),
                None => layer,
            }
        }),
    )
}

/// The `GET /` routes the route table and scoped groups declare.
/// Each is `Some(noindex)` when that home exists.
pub(super) struct HomeRoutes {
    /// A `routes![...]` home, mounted inside the locale nests.
    routed: Option<bool>,
    /// A scoped-group home, mounted outside them.
    scoped: Option<bool>,
}

impl HomeRoutes {
    fn find(route_list: &[Route], scoped_groups: &[ScopedGroup]) -> Self {
        let routed: Vec<&Route> = route_list
            .iter()
            .filter(|r| r.method == http::Method::GET && r.path == "/")
            .collect();
        let scoped: Vec<&Route> = scoped_groups
            .iter()
            .flat_map(|g| {
                g.routes.iter().filter(|r| {
                    r.method == http::Method::GET && join_nested_path(&g.prefix, r.path) == "/"
                })
            })
            .collect();
        let home = |routes: &[&Route]| {
            (!routes.is_empty()).then(|| {
                routes.iter().any(|r| {
                    r.seo
                        .robots
                        .is_some_and(crate::seo::robots_directive_is_noindex)
                })
            })
        };
        Self {
            routed: home(&routed),
            scoped: home(&scoped),
        }
    }
}

/// Build the AEO site snapshot from the route registry, the `OpenAPI` config,
/// and the MCP tool catalog.
#[cfg_attr(
    not(all(feature = "openapi", feature = "mcp")),
    allow(clippy::needless_pass_by_value, unused_variables)
)]
pub(super) fn build_aeo_site<O: AeoOpenApiFacts, M: AeoMcpFacts>(
    config: &AutumnConfig,
    state: &AppState,
    route_list: &[Route],
    scoped_groups: &[ScopedGroup],
    merged_routers: bool,
    openapi: Option<&O>,
    mcp: Option<&M>,
) -> crate::aeo::AeoSite {
    use crate::aeo::documents::{PageFacts, SiteFacts};

    let page = |path: String, seo: crate::seo::SeoRouteDefaults| {
        let title = seo.title?;
        let indexable = !seo
            .robots
            .is_some_and(crate::seo::robots_directive_is_noindex);
        (indexable && !path.contains('{') && !path.contains('*')).then(|| PageFacts {
            path,
            title: title.to_owned(),
            description: seo.description.map(str::to_owned),
        })
    };
    let pages: Vec<PageFacts> = route_list
        .iter()
        .filter(|r| r.method == http::Method::GET)
        .filter_map(|r| page(r.path.to_owned(), r.seo))
        .collect();
    // With locale-prefixed routing the bare paths only redirect, so list the
    // localized pages, as the `[seo]` sitemap does. Scoped groups mount outside
    // the locale nests and keep their paths.
    #[cfg(feature = "i18n")]
    let locales = if config.i18n.locale_prefix_enabled {
        // Only locales that get a nest, so every listed URL is reachable.
        validated_locale_prefix_locales(&config.i18n)
    } else {
        Vec::new()
    };
    #[cfg(feature = "i18n")]
    let localize = |pages: Vec<PageFacts>| {
        crate::aeo::localize_pages(
            pages,
            &locales,
            &config.i18n.locale_prefix_exclude,
            &config.i18n.locale_prefix_exclude_exact,
        )
    };
    #[cfg(not(feature = "i18n"))]
    let localize = |pages: Vec<PageFacts>| pages;
    let mut pages = localize(pages);
    // `/`, or `/{locale}` for each locale when `/` is localized.
    let home_paths: Vec<String> = localize(vec![PageFacts {
        path: "/".to_owned(),
        ..PageFacts::default()
    }])
    .into_iter()
    .map(|p| p.path)
    .collect();
    for group in scoped_groups {
        pages.extend(
            group
                .routes
                .iter()
                .filter(|r| r.method == http::Method::GET)
                .filter_map(|r| page(join_nested_path(&group.prefix, r.path), r.seo)),
        );
    }
    pages.sort_by(|a, b| a.path.cmp(&b.path));
    pages.dedup_by(|a, b| a.path == b.path);

    let home = HomeRoutes::find(route_list, scoped_groups);
    // An API-only app lists no home page rather than a `404`. A merged router is
    // opaque and may serve `/`, so with one the home page is assumed to exist.
    let has_home = merged_routers || home.routed.is_some() || home.scoped.is_some();
    // Only a `routes![...]` home is localized; a scoped-group or merged-router
    // home answers at `/`. Each home's `noindex` drops only that page.
    let mut noindex_homes = Vec::new();
    if home.routed == Some(true) {
        noindex_homes.clone_from(&home_paths);
    }
    if home.scoped == Some(true) {
        noindex_homes.push("/".to_owned());
    }
    let mut home_paths = if home.routed.is_some() {
        home_paths
    } else {
        Vec::new()
    };
    if home.routed.is_none() || home.scoped.is_some() {
        home_paths.push("/".to_owned());
    }
    home_paths.dedup();
    let mut facts = SiteFacts {
        pages,
        home_paths,
        noindex_homes,
        no_home: !has_home,
        health_path: config.health.enabled.then(|| config.health.path.clone()),
        skills: state
            .extension::<crate::aeo::RegisteredAgentSkills>()
            .map(|s| s.0.clone())
            .unwrap_or_default(),
        commerce: state
            .extension::<crate::aeo::RegisteredCommerceDocs>()
            .map(|c| (*c).clone())
            .unwrap_or_default(),
        ..SiteFacts::default()
    };
    #[cfg(feature = "webmcp")]
    if let Some(manifest) = state.extension::<crate::webmcp::WebMcpManifest>() {
        facts.webmcp_projected = manifest.names().to_vec();
    }
    if let Some(api) = openapi {
        api.fill(&mut facts);
    }
    if let Some(mcp) = mcp {
        mcp.fill(&mut facts);
    }
    crate::aeo::AeoSite::new(config, facts)
}

/// Copies what AEO needs from the `OpenAPI` config. A trait so
/// [`build_aeo_site`] compiles without the `openapi` feature.
pub(super) trait AeoOpenApiFacts {
    fn fill(&self, facts: &mut crate::aeo::documents::SiteFacts);
}

impl AeoOpenApiFacts for () {
    fn fill(&self, _: &mut crate::aeo::documents::SiteFacts) {}
}

#[cfg(feature = "openapi")]
impl AeoOpenApiFacts for crate::openapi::OpenApiConfig {
    fn fill(&self, facts: &mut crate::aeo::documents::SiteFacts) {
        facts.name = Some(self.title.clone()).filter(|t| !t.trim().is_empty());
        facts.description.clone_from(&self.description);
        facts.openapi = Some(crate::aeo::documents::OpenApiFacts {
            json_path: self.openapi_json_path.clone(),
            docs_path: self.swagger_ui_path.clone(),
            version: self.version.clone(),
        });
    }
}

/// Copies what AEO needs from the prepared MCP endpoint.
pub(super) trait AeoMcpFacts {
    fn fill(&self, facts: &mut crate::aeo::documents::SiteFacts);
}

impl AeoMcpFacts for () {
    fn fill(&self, _: &mut crate::aeo::documents::SiteFacts) {}
}

#[cfg(feature = "mcp")]
impl AeoMcpFacts for McpPrepared {
    fn fill(&self, facts: &mut crate::aeo::documents::SiteFacts) {
        let (path, tools, endpoint_layer, ..) = self;
        // A gated endpoint (`secure_mcp`) keeps its tool list private.
        let public_tools = endpoint_layer.is_none();
        let tools = if public_tools {
            tools
                .iter()
                .map(|t| crate::aeo::documents::ToolFacts {
                    name: t.name().to_owned(),
                    description: t.description().map(str::to_owned),
                    input_schema: t.input_schema().clone(),
                    annotations: t.annotations().clone(),
                })
                .collect()
        } else {
            Vec::new()
        };
        facts.mcp = Some(crate::aeo::documents::McpFacts {
            path: path.clone(),
            tools,
            public_tools,
        });
    }
}
