//! Route, layer and plugin registration on `AppBuilder`.

use std::any::TypeId;
use std::future::Future;
use std::sync::Arc;

#[cfg(feature = "maud")]
use crate::error_pages::ErrorPageRenderer;
use crate::middleware::exception_filter::ExceptionFilter;
use crate::route::Route;
use crate::state::AppState;

#[cfg(feature = "upgrade")]
use super::boot::install_live_state;
use super::is_framework_owned_layer;
use super::{AppBuilder, CustomLayerRegistration, IntoAppLayer, ScopedGroup};

impl AppBuilder {
    /// Register a collection of routes with the application.
    ///
    /// Can be called multiple times -- routes are combined additively.
    /// Use the [`routes!`](crate::routes) macro to collect annotated
    /// handlers into the expected `Vec<Route>`.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// # use autumn_web::prelude::*;
    /// # #[get("/users")] async fn list_users() -> &'static str { "" }
    /// # #[get("/posts")] async fn list_posts() -> &'static str { "" }
    /// # #[autumn_web::main]
    /// # async fn main() {
    /// autumn_web::app()
    ///     .routes(routes![list_users])
    ///     .routes(routes![list_posts])
    ///     .run()
    ///     .await;
    /// # }
    /// ```
    #[must_use]
    pub fn routes(mut self, routes: Vec<Route>) -> Self {
        let source = self
            .current_plugin
            .as_ref()
            .map_or(crate::route_listing::RouteSource::User, |name| {
                crate::route_listing::RouteSource::Plugin(name.clone())
            });
        for _ in &routes {
            self.route_sources.push(source.clone());
        }
        let routes = self.stamp_group(routes);
        self.routes.extend(routes);
        self
    }

    /// Register routes in the route group `group` (#3544).
    ///
    /// A `[roles.<name>] mount = [...]` list selects groups. A route that
    /// names its own group (`#[get("/x", group = "...")]`) keeps it.
    ///
    /// ```rust,no_run
    /// # use autumn_web::prelude::*;
    /// # #[get("/")] async fn landing() -> &'static str { "" }
    /// # #[get("/desk")] async fn desk() -> &'static str { "" }
    /// # #[autumn_web::main]
    /// # async fn main() {
    /// autumn_web::app()
    ///     .routes_in("marketing", routes![landing])
    ///     .routes_in("service", routes![desk])
    ///     .run()
    ///     .await;
    /// # }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if `group` is blank.
    #[must_use]
    #[track_caller]
    pub fn routes_in(self, group: impl Into<crate::route::RouteGroup>, routes: Vec<Route>) -> Self {
        let routes = crate::route_group::put_in_group(&group.into(), routes);
        self.routes(routes)
    }

    /// Give each route without a group the group of the running plugin.
    fn stamp_group(&self, routes: Vec<Route>) -> Vec<Route> {
        match self.current_group.as_ref() {
            Some(group) => crate::route_group::put_in_group(group, routes),
            None => routes,
        }
    }

    /// The route group of a raw router added now: the running plugin's
    /// group, else [`RouteGroup::DEFAULT`](crate::RouteGroup::DEFAULT).
    fn current_route_group(&self) -> crate::route::RouteGroup {
        self.current_group.clone().unwrap_or_default()
    }

    /// Keep only the routes of the groups `role` mounts (#3544).
    ///
    /// Framework routes are not in these lists, so every role keeps them.
    /// Plugin asset routers are shared too. A role without `mount`, or a role
    /// that serves no HTTP, keeps everything: a worker builds the probe-only
    /// router anyway.
    ///
    /// # Errors
    ///
    /// Returns [`UnknownMountGroup`](crate::route_group::UnknownMountGroup)
    /// when `mount` names a group that no route is in.
    #[cfg(any(test, feature = "graph"))]
    pub(crate) fn retain_mounted_groups(
        &mut self,
        role: &crate::config::Role,
    ) -> Result<(), crate::route_group::UnknownMountGroup> {
        crate::route_group::MountTargets {
            routes: &mut self.routes,
            route_sources: &mut self.route_sources,
            scoped_groups: &mut self.scoped_groups,
            merge_routers: &mut self.merge_routers,
            merge_router_groups: &mut self.merge_router_groups,
            nest_routers: &mut self.nest_routers,
            nest_router_groups: &mut self.nest_router_groups,
            declared_routes: &mut self.declared_routes,
        }
        .retain(role)
    }

    /// Register scheduled background tasks with the application.
    ///
    /// Tasks run alongside the HTTP server and are stopped during
    /// graceful shutdown. Use the [`tasks!`](crate::tasks) macro
    /// to collect `#[scheduled]` handlers.
    #[must_use]
    pub fn tasks(mut self, tasks: Vec<crate::task::TaskInfo>) -> Self {
        self.tasks.extend(tasks);
        self
    }

    /// Register one-off operational tasks runnable with `autumn task <name>`.
    ///
    /// Use the [`one_off_tasks!`](crate::one_off_tasks) macro to collect
    /// `#[task]` handlers.
    #[must_use]
    pub fn one_off_tasks(mut self, tasks: Vec<crate::task::OneOffTaskInfo>) -> Self {
        self.one_off_tasks.extend(tasks);
        self
    }

    /// Register ad-hoc background jobs with the application.
    #[must_use]
    pub fn jobs(mut self, jobs: Vec<crate::job::JobInfo>) -> Self {
        self.jobs.extend(jobs);
        self
    }

    /// Register event listeners with the application.
    ///
    /// Collect them with `listeners![..]`. Durable listeners are wired onto the
    /// job runtime automatically (no separate `jobs![..]` entry needed); sync
    /// listeners run in-request when their event is published. Decoupled from
    /// emitters: adding a listener never touches the code that publishes.
    #[must_use]
    pub fn listeners(mut self, listeners: Vec<crate::events::ListenerInfo>) -> Self {
        self.listeners.extend(listeners);
        self
    }

    /// Set the outbox handler of `topic` (issue #3062).
    ///
    /// The relay calls it for each message written with
    /// [`Outbox::write`](crate::outbox::Outbox::write) on `topic`. It runs
    /// only when `outbox.enabled = true`. A message can arrive more than
    /// once; drop copies with [`Inbox::seen`](crate::outbox::Inbox::seen).
    ///
    /// # Panics
    ///
    /// Panics when `topic` is empty or starts with `autumn.` (reserved).
    #[cfg(feature = "db")]
    #[must_use]
    pub fn outbox_handler<F, Fut>(mut self, topic: impl Into<String>, handler: F) -> Self
    where
        F: Fn(AppState, crate::outbox::OutboxMessage) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = crate::AutumnResult<()>> + Send + 'static,
    {
        self.outbox_handlers.insert(topic, handler);
        self
    }

    /// Register static route metadata for build-time rendering.
    ///
    /// Use the [`static_routes!`](crate::static_routes) macro to collect
    /// `#[static_get]` handlers' metadata.
    #[must_use]
    pub fn static_routes(mut self, metas: Vec<crate::static_gen::StaticRouteMeta>) -> Self {
        self.static_metas.extend(metas);
        self
    }

    /// Register a [`SitemapSource`](crate::seo::SitemapSource) for dynamic sitemap entries.
    ///
    /// When called at least once, the framework automatically serves `/sitemap.xml` and
    /// `/robots.txt`. Dynamic sources (e.g. blog posts from a database) produce entries
    /// collected at request time.
    ///
    /// Combine with `[seo] base_url` in `autumn.toml` to auto-inject the `Sitemap:`
    /// directive in `robots.txt` and compute canonical URLs.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use autumn_web::prelude::*;
    /// use autumn_web::seo::{SitemapEntry, SitemapSource};
    /// use std::pin::Pin;
    /// use std::future::Future;
    ///
    /// struct PostsSitemap;
    ///
    /// impl SitemapSource for PostsSitemap {
    ///     fn entries(&self) -> Pin<Box<dyn Future<Output = Vec<SitemapEntry>> + Send>> {
    ///         Box::pin(async {
    ///             vec![SitemapEntry::new("https://example.com/posts/hello")]
    ///         })
    ///     }
    /// }
    ///
    /// # #[autumn_web::main]
    /// # async fn main() {
    /// # #[get("/")] async fn index() -> &'static str { "" }
    /// autumn_web::app()
    ///     .routes(routes![index])
    ///     .seo_source(PostsSitemap)
    ///     .run()
    ///     .await;
    /// # }
    /// ```
    #[must_use]
    pub fn seo_source<S: crate::seo::SitemapSource + 'static>(mut self, source: S) -> Self {
        self.seo_sources.push(Arc::new(source));
        self
    }

    /// Publish an agent skill at `/.well-known/agent-skills/<name>/SKILL.md`
    /// and list it in `/.well-known/agent-skills/index.json`.
    ///
    /// A skill with the name `site-guide` replaces the generated one. A second
    /// skill with a name already registered is ignored.
    ///
    /// ```rust,no_run
    /// use autumn_web::aeo::AgentSkill;
    ///
    /// # #[autumn_web::main]
    /// # async fn main() {
    /// let skill = AgentSkill::new("refunds", "Draft a refund for an order.", "# Refunds\n")
    ///     .expect("valid skill");
    /// autumn_web::app().agent_skill(skill).run().await;
    /// # }
    /// ```
    #[must_use]
    pub fn agent_skill(mut self, skill: crate::aeo::AgentSkill) -> Self {
        self.agent_skills.push(skill);
        self
    }

    /// Serve a UCP business profile at `/.well-known/ucp`.
    #[must_use]
    pub fn ucp_profile(mut self, profile: crate::aeo::commerce::UcpProfile) -> Self {
        self.commerce_docs.ucp = Some(profile);
        self
    }

    /// Serve an ACP discovery document at `/.well-known/acp.json`.
    #[must_use]
    pub fn acp_discovery(mut self, document: crate::aeo::commerce::AcpDiscovery) -> Self {
        self.commerce_docs.acp = Some(document);
        self
    }

    /// Enable `OpenAPI` (Swagger) spec auto-generation.
    ///
    /// When called, the framework inspects every registered route's
    /// [`ApiDoc`](crate::openapi::ApiDoc) metadata — inferred at compile
    /// time from the route path, HTTP method, extractor types, and any
    /// [`#[api_doc(...)]`](crate::api_doc) overrides — and serves an
    /// `OpenAPI` 3.1 JSON document at `OpenApiConfig::openapi_json_path`
    /// (default `/openapi.json`). If
    /// `OpenApiConfig::swagger_ui_path` is set (default `/swagger-ui`),
    /// a Swagger UI HTML page is served there too.
    ///
    /// Routes marked `#[api_doc(hidden)]` are excluded.
    ///
    /// Narrative guide: `docs/guide/openapi.md`.
    ///
    /// **Gated behind the `openapi` Cargo feature.** Add
    /// `features = ["openapi"]` to your `autumn-web` dependency to
    /// enable it; the default build excludes the runtime spec types
    /// and endpoints to keep the binary small.
    ///
    /// # Examples
    ///
    /// Zero-config:
    ///
    /// ```rust,ignore
    /// use autumn_web::prelude::*;
    /// use autumn_web::openapi::OpenApiConfig;
    ///
    /// # #[get("/hello")] async fn hello() -> &'static str { "hi" }
    /// # #[autumn_web::main]
    /// # async fn main() {
    /// autumn_web::app()
    ///     .routes(routes![hello])
    ///     .openapi(OpenApiConfig::new("My API", "1.0.0"))
    ///     .run()
    ///     .await;
    /// # }
    /// ```
    ///
    /// With custom paths:
    ///
    /// ```rust,ignore
    /// use autumn_web::openapi::OpenApiConfig;
    ///
    /// let config = OpenApiConfig::new("My API", "1.0.0")
    ///     .description("Full product API")
    ///     .openapi_json_path("/openapi.json")
    ///     .swagger_ui_path(Some("/docs".to_owned()));
    /// ```
    #[cfg(feature = "openapi")]
    #[must_use]
    pub fn openapi(mut self, config: crate::openapi::OpenApiConfig) -> Self {
        self.openapi = Some(config);
        self
    }

    /// Mount a Model Context Protocol (MCP) endpoint at `path` (e.g. `/mcp`).
    ///
    /// Projects opted-in routes — those tagged `#[api_doc(mcp)]` — as
    /// agent-callable MCP tools over Streamable HTTP, handling `initialize`,
    /// `tools/list`, and `tools/call`. A tool's `name`, `description`, and
    /// `inputSchema` are derived from the handler's existing
    /// [`ApiDoc`](crate::openapi::ApiDoc), so the tool catalog cannot drift
    /// from the handler's typed contract. `tools/call` dispatches through the
    /// real handler pipeline, so `#[secured]`, authorization, rate limits, and
    /// validation apply identically to agent and HTTP calls.
    ///
    /// Opt-in is per-endpoint; nothing is exposed implicitly. Use
    /// [`expose_all_as_mcp`](Self::expose_all_as_mcp) for the whole-API hatch.
    ///
    /// Only **JSON** endpoints are projected: a route is eligible when it
    /// returns `Json<T>` (the structural signal for a JSON response). The
    /// generated tool's `body` input is derived solely from a `Json<T>`
    /// request extractor, so a handler that returns `Json<T>` but reads its
    /// body via `Form<T>`, `Multipart`, `Bytes`, or `String` should **not** be
    /// opted in — the tool would carry no body input and replay an empty
    /// request. Use JSON request bodies for endpoints exposed as MCP tools.
    ///
    /// `tools/call` replays through the same pipeline as a direct HTTP request,
    /// so `#[secured]`, route guards, rate limits, and validation apply
    /// identically. One caveat applies only in **static/ISR mode** (an app with
    /// a `dist` manifest): a global [`layer`](Self::layer) is applied outside
    /// the static-first middleware and is therefore *not* traversed by MCP
    /// `tools/call` replays. Prefer `#[secured]` or route-level guards (which do
    /// apply) for MCP-exposed handlers in that mode.
    ///
    /// Requires the `mcp` Cargo feature.
    ///
    /// ```rust,ignore
    /// autumn_web::app()
    ///     .routes(routes![list_todos, create_todo])
    ///     .mount_mcp("/mcp")
    ///     .run()
    ///     .await;
    /// ```
    #[cfg(feature = "mcp")]
    #[must_use]
    pub fn mount_mcp(mut self, path: impl Into<String>) -> Self {
        let path = path.into();
        if let Some(rt) = self.mcp.as_mut() {
            rt.mount_path = path;
        } else {
            self.mcp = Some(crate::mcp::McpRuntime::new(path));
        }
        self
    }

    /// Whole-API escape hatch: expose **every** eligible read (`GET`) endpoint
    /// as an MCP tool without per-endpoint tags.
    ///
    /// This is an explicit, separate opt-in — never the default. It still
    /// honors per-endpoint exclusions (`#[api_doc(mcp = false)]`) and the
    /// JSON-only rule, and **mutating verbs (`POST`/`PUT`/`PATCH`/`DELETE`)
    /// still require an explicit `#[api_doc(mcp)]` opt-in** even under the
    /// hatch.
    ///
    /// On its own this mounts the endpoint at the default `/mcp`; chain
    /// [`mount_mcp`](Self::mount_mcp) to serve it at a different path.
    ///
    /// Requires the `mcp` Cargo feature.
    #[cfg(feature = "mcp")]
    #[must_use]
    pub fn expose_all_as_mcp(mut self) -> Self {
        if let Some(rt) = self.mcp.as_mut() {
            rt.expose_all = true;
        } else {
            let mut rt = crate::mcp::McpRuntime::new("/mcp");
            rt.expose_all = true;
            self.mcp = Some(rt);
        }
        self
    }

    /// Set the limits for MCP task tools (`#[api_doc(mcp, task)]`): TTL,
    /// poll interval, store size and per-caller quota. See
    /// [`McpTaskConfig`](crate::mcp::McpTaskConfig).
    ///
    /// If no MCP endpoint is set, this call mounts it at `/mcp`. Call
    /// [`mount_mcp`](Self::mount_mcp) to use a different path.
    ///
    /// Requires the `mcp` Cargo feature.
    #[cfg(feature = "mcp")]
    #[must_use]
    pub fn mcp_tasks(mut self, config: crate::mcp::McpTaskConfig) -> Self {
        self.mcp
            .get_or_insert_with(|| crate::mcp::McpRuntime::new("/mcp"))
            .tasks = config;
        self
    }

    /// Set the MCP server instructions.
    ///
    /// `initialize` and `server/discover` return the text. A client can put
    /// it in the model's system prompt. Say what the server does and when to
    /// search for its tools. Do not repeat the tool descriptions.
    ///
    /// If no MCP endpoint is set, this call mounts it at `/mcp`. Call
    /// [`mount_mcp`](Self::mount_mcp) to use a different path.
    ///
    /// Requires the `mcp` Cargo feature.
    #[cfg(feature = "mcp")]
    #[must_use]
    pub fn mcp_instructions(mut self, text: impl Into<String>) -> Self {
        self.mcp
            .get_or_insert_with(|| crate::mcp::McpRuntime::new("/mcp"))
            .instructions = Some(text.into());
        self
    }

    /// Select how `tools/list` presents the MCP tool catalog.
    ///
    /// [`McpCatalog::Full`](crate::mcp::McpCatalog::Full), the default,
    /// lists every tool.
    /// [`McpCatalog::Progressive`](crate::mcp::McpCatalog::Progressive)
    /// lists the core tools (`#[api_doc(mcp, core)]`) and two meta-tools:
    /// `search_tools` finds a tool, and `call_tool` runs it. Use it when the
    /// catalog is too large to send in full.
    ///
    /// If no MCP endpoint is set, this call mounts it at `/mcp`. Call
    /// [`mount_mcp`](Self::mount_mcp) to use a different path.
    ///
    /// Requires the `mcp` Cargo feature.
    #[cfg(feature = "mcp")]
    #[must_use]
    pub fn mcp_catalog(mut self, catalog: crate::mcp::McpCatalog) -> Self {
        self.mcp
            .get_or_insert_with(|| crate::mcp::McpRuntime::new("/mcp"))
            .catalog = catalog;
        self
    }

    /// Gate the **entire** MCP endpoint — the catalog (`initialize`/
    /// `tools/list`) as well as tool dispatch — behind a tower `layer`.
    ///
    /// The `/mcp` envelope is otherwise reachable without the app's global
    /// middleware. Pass an auth layer (e.g.
    /// [`RequireApiToken`](crate::auth::RequireApiToken)) here to require a
    /// credential for the whole endpoint, the way you'd protect a normal
    /// route group. Combine with [`mount_mcp`](Self::mount_mcp); the MCP
    /// transport's spec-required `Origin` validation (sourced from your CORS
    /// `allowed_origins`) always applies regardless of this layer.
    ///
    /// Requires the `mcp` Cargo feature.
    #[cfg(feature = "mcp")]
    #[must_use]
    pub fn secure_mcp<L>(mut self, layer: L) -> Self
    where
        L: tower::Layer<axum::routing::Route> + Clone + Send + Sync + 'static,
        L::Service: tower::Service<
                axum::http::Request<axum::body::Body>,
                Response = axum::http::Response<axum::body::Body>,
                Error = std::convert::Infallible,
            > + Clone
            + Send
            + Sync
            + 'static,
        <L::Service as tower::Service<axum::http::Request<axum::body::Body>>>::Future:
            Send + 'static,
    {
        let applier: crate::mcp::McpEndpointLayer = Box::new(move |router| router.layer(layer));
        if let Some(rt) = self.mcp.as_mut() {
            rt.endpoint_layer = Some(applier);
        } else {
            let mut rt = crate::mcp::McpRuntime::new("/mcp");
            rt.endpoint_layer = Some(applier);
            self.mcp = Some(rt);
        }
        self
    }

    /// Serve the `WebMCP` tool list, so the page script
    /// (`asset_url("js/autumn-webmcp.js")`) can register the routes tagged
    /// `#[api_doc(webmcp)]` with the browser agent.
    ///
    /// Each tool comes from the same derivation as `/mcp`: the same
    /// eligibility rule, names and `inputSchema`. A tool call is a
    /// same-origin `fetch` with the user's session cookie and CSRF token, so
    /// the full route pipeline runs. `/mcp` does not have to be mounted.
    ///
    /// `#[api_doc(mcp)]` does not imply `WebMCP`. See `docs/guide/webmcp.md`.
    ///
    /// Requires the `webmcp` Cargo feature.
    ///
    /// ```rust,ignore
    /// autumn_web::app()
    ///     .routes(routes![list_todos, add_todo])
    ///     .mount_webmcp()
    ///     .run()
    ///     .await;
    /// ```
    #[cfg(feature = "webmcp")]
    #[must_use]
    pub fn mount_webmcp(mut self) -> Self {
        self.webmcp.get_or_insert_with(Default::default);
        self
    }

    /// Whole-API hatch for `WebMCP`: each eligible `GET` route is a tool
    /// with no `#[api_doc(webmcp)]` tag. A write still needs the tag, and
    /// `#[api_doc(webmcp = false)]` still wins. Also mounts the tool list.
    ///
    /// Requires the `webmcp` Cargo feature.
    #[cfg(feature = "webmcp")]
    #[must_use]
    pub fn expose_all_as_webmcp(mut self) -> Self {
        self.webmcp.get_or_insert_with(Default::default).expose_all = true;
        self
    }

    /// Register a global exception filter.
    ///
    /// Exception filters intercept error responses produced by
    /// [`AutumnError`](crate::AutumnError) before they are sent to the
    /// client. Filters run in registration order.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use autumn_web::middleware::{ExceptionFilter, AutumnErrorInfo};
    /// use axum::response::Response;
    ///
    /// struct LogFilter;
    /// impl ExceptionFilter for LogFilter {
    ///     fn filter(&self, error: &AutumnErrorInfo, response: Response) -> Response {
    ///         eprintln!("Error: {}", error.message);
    ///         response
    ///     }
    /// }
    ///
    /// # use autumn_web::prelude::*;
    /// # #[get("/")] async fn index() -> &'static str { "" }
    /// # #[autumn_web::main]
    /// # async fn main() {
    /// autumn_web::app()
    ///     .exception_filter(LogFilter)
    ///     .routes(routes![index])
    ///     .run()
    ///     .await;
    /// # }
    /// ```
    #[must_use]
    pub fn exception_filter(mut self, filter: impl ExceptionFilter) -> Self {
        self.exception_filters.push(Arc::new(filter));
        self
    }

    /// Register a custom error page renderer.
    ///
    /// The renderer replaces the built-in default error pages (404, 422, 500,
    /// and generic errors). Implement [`ErrorPageRenderer`] to provide your
    /// own branded error pages.
    ///
    /// Only one renderer can be active. Calling this method multiple times
    /// replaces the previous renderer.
    ///
    /// Requires the `maud` feature.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use autumn_web::error_pages::{ErrorPageRenderer, ErrorContext};
    /// use maud::{Markup, html};
    ///
    /// struct MyErrors;
    ///
    /// impl ErrorPageRenderer for MyErrors {
    ///     fn render_error(&self, ctx: &ErrorContext) -> Markup {
    ///         html! {
    ///             h1 { (ctx.status.as_u16()) " - Custom error page" }
    ///         }
    ///     }
    /// }
    ///
    /// # use autumn_web::prelude::*;
    /// # #[get("/")] async fn index() -> &'static str { "" }
    /// # #[autumn_web::main]
    /// # async fn main() {
    /// autumn_web::app()
    ///     .error_pages(MyErrors)
    ///     .routes(routes![index])
    ///     .run()
    ///     .await;
    /// # }
    /// ```
    #[must_use]
    #[cfg(feature = "maud")]
    pub fn error_pages(mut self, renderer: impl ErrorPageRenderer) -> Self {
        self.error_page_renderer = Some(Arc::new(renderer));
        self
    }

    /// Register a group of routes with a shared path prefix and middleware.
    ///
    /// The `layer` is applied only to routes within this group, not to the
    /// rest of the application. The routes are mounted under `prefix`.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use autumn_web::prelude::*;
    /// use autumn_web::middleware::RequestIdLayer; // any Tower Layer
    ///
    /// # #[get("/")]  async fn index() -> &'static str { "" }
    /// # #[get("/users")] async fn list_users() -> &'static str { "" }
    /// # #[autumn_web::main]
    /// # async fn main() {
    /// autumn_web::app()
    ///     .routes(routes![index])
    ///     .scoped("/api", RequestIdLayer::default(), routes![list_users])
    ///     .run()
    ///     .await;
    /// # }
    /// ```
    #[must_use]
    pub fn scoped<L>(self, prefix: &str, layer: L, routes: Vec<Route>) -> Self
    where
        L: tower::Layer<axum::routing::Route> + Clone + Send + Sync + 'static,
        L::Service: tower::Service<
                axum::http::Request<axum::body::Body>,
                Response = axum::http::Response<axum::body::Body>,
                Error = std::convert::Infallible,
            > + Clone
            + Send
            + Sync
            + 'static,
        <L::Service as tower::Service<axum::http::Request<axum::body::Body>>>::Future:
            Send + 'static,
    {
        self.push_scoped_group(prefix, layer, routes, false)
    }

    /// Like [`scoped`](Self::scoped). Also declares that `layer` authenticates
    /// every route in the group.
    ///
    /// Use it when a layer is the guard, such as `RequireApiToken`. Do not use
    /// it with a layer that does not authenticate. That hides routes from the
    /// default-deny audit.
    /// `autumn routes audit` then lists each otherwise unclassified route in
    /// the group as `gated`, with `provenance: "declared"`. A route that has
    /// its own `#[public]` or `#[secured]` keeps that classification.
    ///
    /// The audit cannot check the claim. If the layer does not authenticate,
    /// the manifest is wrong.
    #[must_use]
    pub fn scoped_guarded<L>(self, prefix: &str, layer: L, routes: Vec<Route>) -> Self
    where
        L: tower::Layer<axum::routing::Route> + Clone + Send + Sync + 'static,
        L::Service: tower::Service<
                axum::http::Request<axum::body::Body>,
                Response = axum::http::Response<axum::body::Body>,
                Error = std::convert::Infallible,
            > + Clone
            + Send
            + Sync
            + 'static,
        <L::Service as tower::Service<axum::http::Request<axum::body::Body>>>::Future:
            Send + 'static,
    {
        self.push_scoped_group(prefix, layer, routes, true)
    }

    fn push_scoped_group<L>(
        mut self,
        prefix: &str,
        layer: L,
        routes: Vec<Route>,
        layer_guarded: bool,
    ) -> Self
    where
        L: tower::Layer<axum::routing::Route> + Clone + Send + Sync + 'static,
        L::Service: tower::Service<
                axum::http::Request<axum::body::Body>,
                Response = axum::http::Response<axum::body::Body>,
                Error = std::convert::Infallible,
            > + Clone
            + Send
            + Sync
            + 'static,
        <L::Service as tower::Service<axum::http::Request<axum::body::Body>>>::Future:
            Send + 'static,
    {
        let source = self
            .current_plugin
            .as_ref()
            .map_or(crate::route_listing::RouteSource::User, |name| {
                crate::route_listing::RouteSource::Plugin(name.clone())
            });
        let routes = self.stamp_group(routes);
        self.scoped_groups.push(ScopedGroup {
            prefix: prefix.to_owned(),
            routes,
            source,
            layer_guarded,
            apply_layer: Box::new(move |router| router.layer(layer)),
        });
        self
    }

    /// Apply a custom [`tower::Layer`] to the entire application.
    ///
    /// This is the escape hatch for integrating any middleware from the
    /// Tower / Tower-HTTP ecosystem (timeouts, rate limiting, bespoke
    /// tracing, request signing, etc.) without forking the framework.
    ///
    /// The generic bound is [`IntoAppLayer`], a sealed trait with a blanket
    /// impl for every `tower::Layer` that meets axum's service requirements
    /// — in practice this means any standard Tower layer whose service
    /// produces `Infallible` errors. If your layer produces real errors
    /// (like `TimeoutLayer`'s `BoxError`), wrap it with
    /// [`axum::error_handling::HandleErrorLayer`] before passing it here.
    ///
    /// # Ordering
    ///
    /// User layers are applied **inside** Autumn's request-ID layer on the
    /// ingress path, which means your middleware always sees the generated
    /// `RequestId` in the request extensions. The full stack (outermost to
    /// innermost on ingress) is:
    ///
    /// `Metrics -> ExceptionFilter -> ErrorPageContext -> Session ->`
    /// `SecurityHeaders -> RequestId -> [user layers, registration order]`
    /// `-> CSRF -> CORS -> route handler`
    ///
    /// When `.layer()` is called multiple times, the **first** call becomes
    /// the outermost user layer on ingress (matching `tower::ServiceBuilder`
    /// semantics): the layer from the first `.layer(...)` call sees the
    /// request first on the way in and the response last on the way out.
    ///
    /// # Scope
    ///
    /// This layer applies **globally** to every route in the app, including
    /// routes added later by plugins, routes mounted via `.merge` / `.nest`,
    /// and the built-in `404` fallback. Use [`AppBuilder::scoped`] when you
    /// need middleware scoped to a group of routes.
    ///
    /// Shared state (pools, metrics registries, rate-limit stores, etc.)
    /// should be wrapped in `Arc` so the layer can satisfy the
    /// `Clone + Send + Sync + 'static` bounds without moving the state.
    ///
    /// See [the middleware guide](https://github.com/autumn-foundation/autumn/blob/trunk/docs/guide/middleware.md)
    /// for ready-made recipes.
    ///
    /// # Examples
    ///
    /// Adding a Tower timeout layer in one line (Tower's `TimeoutLayer`
    /// returns `BoxError`, so it must be paired with `HandleErrorLayer` to
    /// satisfy axum's `Infallible` error requirement):
    ///
    /// ```rust,no_run
    /// use std::time::Duration;
    /// use autumn_web::prelude::*;
    /// use axum::{error_handling::HandleErrorLayer, http::StatusCode};
    /// use tower::{ServiceBuilder, timeout::TimeoutLayer};
    ///
    /// # #[get("/")] async fn index() -> &'static str { "ok" }
    /// # #[autumn_web::main]
    /// # async fn main() {
    /// autumn_web::app()
    ///     .routes(routes![index])
    ///     .layer(
    ///         ServiceBuilder::new()
    ///             .layer(HandleErrorLayer::new(|_| async {
    ///                 StatusCode::REQUEST_TIMEOUT
    ///             }))
    ///             .layer(TimeoutLayer::new(Duration::from_secs(5))),
    ///     )
    ///     .run()
    ///     .await;
    /// # }
    /// ```
    #[must_use]
    pub fn layer<L: IntoAppLayer>(mut self, layer: L) -> Self {
        self.custom_layers.push(CustomLayerRegistration {
            type_id: TypeId::of::<L>(),
            type_name: std::any::type_name::<L>(),
            layer: layer.erase(),
        });
        self
    }

    /// Returns `true` when a custom layer of type `L` has already been
    /// registered via [`AppBuilder::layer`].
    ///
    /// Intended for plugin pre-flight validation before the app is started.
    #[must_use]
    pub fn has_layer<L: 'static>(&self) -> bool {
        let layer_type = TypeId::of::<L>();
        self.custom_layers
            .iter()
            .any(|registered| registered.type_id == layer_type)
    }

    /// Enable the HTTP idempotency-key middleware for this application.
    ///
    /// Mutating requests (`POST`, `PUT`, `PATCH`, `DELETE`) that carry an
    /// `Idempotency-Key` header are deduplicated: the first response is cached
    /// and replayed byte-for-byte on subsequent identical requests.
    /// Session-mutating responses are cached after the outer session middleware
    /// has finalized `Set-Cookie`, so retries can observe the successful
    /// mutation without re-entering the handler.
    ///
    /// Raw Axum routers registered with [`merge`](Self::merge) or
    /// [`nest`](Self::nest) are opaque to Autumn. They are protected from
    /// duplicate mutating retries by failing closed on cache hits; install
    /// idempotency and replay-stop layers inside those routers when raw routes
    /// need successful cached-response replay after their own route-local
    /// checks.
    ///
    /// The cache is scoped to the caller: the cookie-backed session, the
    /// resolved tenant, and for a token client the principal
    /// [`RequireApiToken`](crate::auth::RequireApiToken) verified (or, with no
    /// verified principal and no session, a digest of the raw `Authorization`
    /// header). A route that dedupes by its own key can opt out with
    /// `#[post("/x", idempotent = false)]`.
    ///
    /// The storage backend and TTL are taken from the `[idempotency]` block in
    /// `autumn.toml` (defaulting to in-process memory with a 24 h TTL).
    /// For multi-replica deployments set `backend = "redis"` and configure
    /// `[idempotency.redis]`.
    ///
    /// # Startup validation
    ///
    /// In production (`AUTUMN_PROFILE=production`) the memory backend is
    /// rejected unless `allow_memory_in_production = true` is set explicitly.
    #[must_use]
    pub const fn idempotent(mut self) -> Self {
        self.idempotency_enabled = true;
        self
    }

    /// Returns the registered custom layer types in registration order.
    ///
    /// This includes only user-installed layers from
    /// [`AppBuilder::layer`], not framework-managed middleware — even one
    /// installed through this same `custom_layers` vector internally, such
    /// as the `edge` feature's own sentinel-strip layer, which this filters
    /// back out.
    #[must_use]
    pub fn get_layer_types(&self) -> Vec<TypeId> {
        self.custom_layers
            .iter()
            .map(|registered| registered.type_id)
            .filter(|type_id| !is_framework_owned_layer(*type_id))
            .collect()
    }

    /// Register a Tower layer that runs **before** the static file middleware
    /// and the static cache lookup — Autumn's equivalent of Next.js *Edge
    /// Middleware*.
    ///
    /// Cached SSG/ISG pages are served by the static-first middleware before
    /// the inner router (session, auth) is ever reached, so framework auth
    /// layers cannot gate pre-rendered responses. A `static_gate` layer runs
    /// outermost — outside the session layer and ahead of the static cache —
    /// so it can redirect or reject a request before a cached page is served.
    ///
    /// This is the right place for auth gating that protects pre-rendered
    /// routes: redirect unauthenticated visitors to a login page while leaving
    /// the cached HTML free of user-specific content. Personalised content
    /// still requires a fully dynamic route or client-side fetching.
    ///
    /// # Position and limitations
    ///
    /// * Runs as the **outermost** user middleware in *both* SSG/ISG and
    ///   fully-dynamic modes, so the same gate behaves identically regardless
    ///   of whether static generation is active.
    /// * Has access to request **headers and cookies**, but **NOT** the
    ///   session [`Extension`](axum::Extension) — the session layer runs inside
    ///   it. Verify a signed/JWT session cookie directly (e.g. with the same
    ///   signing key configured for the session) rather than relying on
    ///   session-populated extensions.
    /// * Like [`layer`](Self::layer), it applies globally to every route.
    /// * **Page-cache gate, not API auth.** The gate guards GET/HEAD page
    ///   serving and acts by issuing a browser redirect/reject. It is **not**
    ///   applied to MCP `tools/call` dispatch (a JSON-RPC call, where a redirect
    ///   is meaningless) in *either* mode: the gate is applied after the MCP
    ///   dispatch clone is taken. Gate MCP tools and JSON APIs with route-level
    ///   guards / `#[secured]` / session auth, which always traverse the
    ///   dispatch path. A well-behaved gate should therefore no-op on non-GET
    ///   requests (such as the `/mcp` JSON-RPC POST transport).
    /// * Short-circuit responses (the redirect/reject) are wrapped by the
    ///   framework's security-header layer, so they still carry HSTS/CSP, etc.
    /// * Because the gate runs **outside** the request stack (it must run before
    ///   session and the static cache), a gate short-circuit does **not** pass
    ///   through trusted-host validation or the per-request timeout — same as any
    ///   middleware registered with [`layer`](Self::layer) that runs before
    ///   those framework layers. Keep gate work bounded (prefer local
    ///   cookie/JWT checks over unbounded remote calls), and rely on the
    ///   framework's trusted-host policy for the routes the gate forwards to.
    ///
    /// Layers are wrapped in registration order with the first-registered gate
    /// outermost, matching [`tower::ServiceBuilder`] semantics.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use autumn_web::prelude::*;
    /// use axum::{
    ///     extract::Request,
    ///     http::{header, Method, StatusCode},
    ///     middleware::Next,
    ///     response::Response,
    /// };
    ///
    /// async fn require_auth(req: Request, next: Next) -> Response {
    ///     // Only gate page navigation. Pass non-GET/HEAD requests (JSON APIs,
    ///     // form POSTs, the `/mcp` JSON-RPC transport, CORS preflights) straight
    ///     // through so a browser redirect never turns them into a 302.
    ///     let is_page = matches!(req.method(), &Method::GET | &Method::HEAD);
    ///     // Inspect a signed session cookie directly — no session Extension
    ///     // is available this far out in the stack.
    ///     if !is_page || req.headers().contains_key("x-authed") {
    ///         next.run(req).await
    ///     } else {
    ///         Response::builder()
    ///             .status(StatusCode::FOUND)
    ///             .header(header::LOCATION, "/login")
    ///             .body(axum::body::Body::empty())
    ///             .unwrap()
    ///     }
    /// }
    ///
    /// # #[get("/")] async fn index() -> &'static str { "ok" }
    /// # #[autumn_web::main]
    /// # async fn main() {
    /// autumn_web::app()
    ///     .routes(routes![index])
    ///     .static_gate(axum::middleware::from_fn(require_auth))
    ///     .run()
    ///     .await;
    /// # }
    /// ```
    #[must_use]
    pub fn static_gate<L: IntoAppLayer>(mut self, layer: L) -> Self {
        self.static_gate_layers.push(CustomLayerRegistration {
            type_id: TypeId::of::<L>(),
            type_name: std::any::type_name::<L>(),
            layer: layer.erase(),
        });
        self
    }

    /// Returns `true` when a pre-static gate layer of type `L` has already
    /// been registered via [`AppBuilder::static_gate`].
    ///
    /// Intended for plugin pre-flight validation before the app is started.
    #[must_use]
    pub fn has_static_gate<L: 'static>(&self) -> bool {
        let layer_type = TypeId::of::<L>();
        self.static_gate_layers
            .iter()
            .any(|registered| registered.type_id == layer_type)
    }

    /// Returns the registered pre-static gate layer types in registration
    /// order.
    ///
    /// This includes only user-installed gates from
    /// [`AppBuilder::static_gate`], not regular layers or framework
    /// middleware.
    #[must_use]
    pub fn get_static_gate_types(&self) -> Vec<TypeId> {
        self.static_gate_layers
            .iter()
            .map(|registered| registered.type_id)
            .collect()
    }

    /// Merge a raw Axum router into the application.
    ///
    /// This is an escape hatch for when Autumn's route macros are not
    /// sufficient -- for example, when integrating a third-party Axum
    /// middleware crate or mounting a hand-built WebSocket handler.
    ///
    /// The merged router shares the same [`AppState`] (database pool,
    /// config, etc.) and Autumn's global middleware (request IDs,
    /// security headers, session management) applies to its routes.
    /// When `.idempotent()` is enabled, retries that hit an existing raw-route
    /// idempotency record fail closed instead of rerunning the raw handler or
    /// replaying around opaque route-local checks. Install idempotency and
    /// replay-stop layers inside the raw router when successful replay is
    /// required.
    ///
    /// Merged routes are added **after** Autumn's annotated routes.
    /// If both define the same method+path pair, Axum treats that as an
    /// overlap and router construction will fail.
    ///
    /// Can be called multiple times -- routers are accumulated.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use autumn_web::prelude::*;
    /// use autumn_web::AppState;
    ///
    /// #[get("/")]
    /// async fn index() -> &'static str { "hi" }
    ///
    /// #[autumn_web::main]
    /// async fn main() {
    ///     let raw = axum::Router::<AppState>::new()
    ///         .route("/ws", axum::routing::get(|| async { "websocket" }));
    ///
    ///     autumn_web::app()
    ///         .routes(routes![index])
    ///         .merge(raw)
    ///         .run()
    ///         .await;
    /// }
    /// ```
    #[must_use]
    pub fn merge(mut self, router: axum::Router<AppState>) -> Self {
        let group = self.current_route_group();
        self.merge_routers.push(router);
        self.merge_router_groups.push(Some(group));
        self
    }

    /// Mount a raw Axum router under a path prefix.
    ///
    /// This is an escape hatch similar to [`merge`](Self::merge), but the
    /// router's routes are nested under the given `path` prefix. Useful
    /// for mounting a self-contained API version or third-party router.
    ///
    /// The nested router shares the same [`AppState`] and Autumn's global
    /// middleware applies to its routes. When `.idempotent()` is enabled,
    /// retries that hit an existing raw-route idempotency record fail closed
    /// instead of rerunning the raw handler or replaying around opaque
    /// route-local checks. Install idempotency and replay-stop layers inside
    /// the raw router when successful replay is required.
    ///
    /// Can be called multiple times with different prefixes.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use autumn_web::prelude::*;
    /// use autumn_web::AppState;
    ///
    /// #[get("/")]
    /// async fn index() -> &'static str { "hi" }
    ///
    /// #[autumn_web::main]
    /// async fn main() {
    ///     let v2 = axum::Router::<AppState>::new()
    ///         .route("/users", axum::routing::get(|| async { "v2 users" }));
    ///
    ///     autumn_web::app()
    ///         .routes(routes![index])
    ///         .nest("/api/v2", v2)
    ///         .run()
    ///         .await;
    /// }
    /// ```
    #[must_use]
    pub fn nest(self, path: &str, router: axum::Router<AppState>) -> Self {
        let group = self.current_route_group();
        self.nest_in(path, router, Some(group))
    }

    /// [`nest`](Self::nest) with an explicit route group. `None`: shared,
    /// mounted on every role.
    fn nest_in(
        mut self,
        path: &str,
        router: axum::Router<AppState>,
        group: Option<crate::route::RouteGroup>,
    ) -> Self {
        self.nest_routers.push((path.to_owned(), router));
        self.nest_router_groups.push(group);
        self
    }

    /// Explicitly register route metadata for listing via `autumn routes`.
    ///
    /// Plugins that mount routes via [`AppBuilder::nest`] (which is opaque to
    /// the route listing) can call this method so that `autumn routes --format json`
    /// shows their routes with the correct plugin attribution.
    ///
    /// Routes are automatically attributed to the current plugin when called from
    /// within a plugin's `build()` method. The `source` field of each supplied
    /// `RouteInfo` is overwritten with that attribution.
    /// A `RouteInfo` without a `group` gets the plugin route group, else
    /// `app` (#3544). A role mount filters declared routes by that group.
    ///
    /// Declaring routes also makes a [`nest`](Self::nest) mount *coverage-clean*
    /// for `autumn routes audit`: a nested router is normally opaque and counts
    /// as an omitted, unprovable router that hard-fails the gate, but when at
    /// least one declared route's path falls under the nest's prefix, the mount
    /// is treated as enumerable and no longer counts. So the documented
    /// `app.nest(prefix, router).declare_plugin_routes(routes)` pattern — with
    /// `routes` covering everything the raw router serves under `prefix` — passes
    /// the audit. A bare `nest`/`merge` with no covering declaration stays
    /// opaque and still fails closed.
    #[must_use]
    pub fn declare_plugin_routes(
        mut self,
        routes: impl IntoIterator<Item = crate::route_listing::RouteInfo>,
    ) -> Self {
        let source = self.current_route_source();
        let group = self.current_route_group();
        for mut route in routes {
            route.source = source.clone();
            route.group.get_or_insert_with(|| group.as_str().to_owned());
            // The asset-bundle marker is the framework's to set: only routes
            // `plugin_assets` generated may carry it, because the conformance
            // checks exempt a route that does.
            route
                .middleware
                .retain(|label| label != crate::assets::PLUGIN_ASSETS_ROUTE_MARKER);
            self.declared_routes.push(route);
        }
        self
    }

    /// The `RouteSource` a route declared right now is attributed to: the
    /// plugin whose `build` is running, or the user.
    fn current_route_source(&self) -> crate::route_listing::RouteSource {
        self.current_plugin
            .as_deref()
            .map_or(crate::route_listing::RouteSource::User, |name| {
                crate::route_listing::RouteSource::Plugin(name.to_owned())
            })
    }

    /// Serve a [`PluginAssets`](crate::assets::PluginAssets) bundle: files
    /// compiled into a crate, with content-hashed URLs.
    ///
    /// Call this from [`Plugin::build`](crate::plugin::Plugin::build). The
    /// bundle is mounted under `/static/_plugins/<namespace>/`, each file at
    /// its plain URL (`must-revalidate`) and its fingerprinted URL (`immutable`
    /// for a year), and its routes are declared for `autumn routes` as public
    /// static files. After this,
    /// [`asset_url("_plugins/<namespace>/<file>")`](crate::assets::asset_url)
    /// returns the fingerprinted URL.
    ///
    /// ```rust,ignore
    /// use autumn_web::assets::PluginAssets;
    ///
    /// pub static ASSETS: PluginAssets = autumn_web::plugin_assets!("motion");
    ///
    /// impl Plugin for MotionPlugin {
    ///     fn build(self, app: AppBuilder) -> AppBuilder {
    ///         app.plugin_assets(&ASSETS)
    ///     }
    /// }
    /// ```
    ///
    /// Installing the same bundle twice is a no-op.
    ///
    /// # Panics
    ///
    /// Panics if a *different* bundle with the same namespace is already
    /// installed. The two would fight over the same URLs.
    #[must_use]
    pub fn plugin_assets(mut self, assets: &'static crate::assets::PluginAssets) -> Self {
        if let Some(existing) = self
            .plugin_asset_bundles
            .iter()
            .find(|installed| installed.namespace() == assets.namespace())
        {
            assert!(
                std::ptr::eq(*existing, assets),
                "two different PluginAssets bundles use the namespace `{}`; each bundle needs \
                 its own namespace because it becomes the URL path {}",
                assets.namespace(),
                assets.mount_path(),
            );
            return self;
        }
        self.plugin_asset_bundles.push(assets);
        crate::assets::plugin::register(assets);
        if assets.iter().next().is_none() {
            tracing::warn!(
                namespace = assets.namespace(),
                "PluginAssets bundle has no files; nothing to serve"
            );
            return self;
        }
        // Declared directly rather than through `declare_plugin_routes`, which
        // strips the asset-bundle marker these routes carry.
        let source = self.current_route_source();
        for mut route in assets.route_infos() {
            route.source = source.clone();
            // Shared: a page in any group can load these files.
            route.group = None;
            self.declared_routes.push(route);
        }
        let mount = assets.mount_path();
        self.nest_in(&mount, assets.nested_router(), None)
    }

    /// The route manifest this builder would dump for `autumn routes` —
    /// enumerable routes plus everything declared via
    /// [`declare_plugin_routes`](Self::declare_plugin_routes).
    ///
    /// This is the seam a plugin author's conformance test needs: it runs the
    /// same collection the `AUTUMN_DUMP_ROUTES` path runs, in-process, so
    /// `autumn_web::plugin_conformance::run_conformance` can be pointed at a
    /// host app built in a test without compiling and executing a binary.
    ///
    /// Framework-owned routes (probes, actuator, docs) are **not** included:
    /// they depend on the loaded configuration, and a conformance run is about
    /// what the plugin contributes.
    ///
    /// # Errors
    ///
    /// Returns [`RouterBuildError::UnregisteredApiVersion`](crate::RouterBuildError::UnregisteredApiVersion)
    /// if a route names an API version this builder has not registered — the
    /// same refusal `autumn routes` reports.
    pub fn plugin_route_infos(
        &self,
    ) -> Result<Vec<crate::route_listing::RouteInfo>, crate::RouterBuildError> {
        let mut infos = crate::route_listing::collect_route_infos(
            &self.routes,
            &self.route_sources,
            &self.scoped_groups,
            &self.api_versions,
        )?;
        infos.extend(self.declared_routes.iter().cloned());
        Ok(infos)
    }

    /// Register an async startup hook that runs after [`AppState`] exists and
    /// before the server begins accepting requests.
    ///
    /// Every role runs every startup hook. Do not start a loop here. Use
    /// [`background_task`](Self::background_task). The framework starts a
    /// background task only on the roles that run its capability. One
    /// exception: an engine plugin calls `fleet::install_replication` here,
    /// and it starts the loop of the fleet replica.
    #[must_use]
    pub fn on_startup<F, Fut>(mut self, hook: F) -> Self
    where
        F: Fn(AppState) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = crate::AutumnResult<()>> + Send + 'static,
    {
        self.startup_hooks
            .push(Box::new(move |state| Box::pin(hook(state))));
        self
    }

    /// Register a background task that runs until shutdown (#3545).
    ///
    /// The framework starts it after the startup hooks, only on a role that
    /// runs `capability`: a built-in [`Capability`](crate::Capability) or a
    /// [`PluginCapability`](crate::background::PluginCapability). `run` gets
    /// a child of the server shutdown token. The graceful drain waits for it.
    ///
    /// ```rust,no_run
    /// # use autumn_web::app::AppBuilder;
    /// use autumn_web::Capability;
    ///
    /// # fn wire(app: AppBuilder) -> AppBuilder {
    /// app.background_task("media.room_reaper", Capability::Maintenance, |state, shutdown| async move {
    ///     shutdown.cancelled().await;
    ///     let _ = state;
    ///     Ok(())
    /// })
    /// # }
    /// ```
    ///
    /// See [`crate::background`] for the rules. For queues or an explicit
    /// switch, use [`background`](Self::background).
    ///
    /// # Panics
    ///
    /// Panics if the task name is invalid or registered already. Panics if
    /// the plugin capability name is invalid, or has another parent.
    #[track_caller]
    #[must_use]
    pub fn background_task<F, Fut>(
        self,
        name: impl Into<std::borrow::Cow<'static, str>>,
        capability: impl Into<crate::background::BackgroundCapability>,
        run: F,
    ) -> Self
    where
        F: Fn(AppState, tokio_util::sync::CancellationToken) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = crate::AutumnResult<()>> + Send + 'static,
    {
        self.background(crate::background::BackgroundTask::new(
            name, capability, run,
        ))
    }

    /// Register a [`BackgroundTask`](crate::background::BackgroundTask)
    /// (#3545). This is the full form of
    /// [`background_task`](Self::background_task): the task can also name
    /// its queues and an explicit switch.
    ///
    /// # Panics
    ///
    /// As [`background_task`](Self::background_task).
    #[must_use]
    pub fn background(mut self, task: crate::background::BackgroundTask) -> Self {
        let task = task.registered_by_plugin(self.current_plugin.clone());
        self.background.add_task(task);
        self
    }

    /// Declare a plugin capability that no background task uses (#3545).
    ///
    /// A task declares its own capability, so most plugins do not call this.
    /// Call it when the plugin gates other code with
    /// [`Role::runs_plugin`](crate::Role::runs_plugin), so that
    /// `[roles.<name>] capabilities` can name it.
    ///
    /// # Panics
    ///
    /// If the name is invalid, or the name is declared with another parent.
    #[must_use]
    pub fn plugin_capability(mut self, capability: crate::background::PluginCapability) -> Self {
        self.background.add_capability(capability);
        self
    }

    /// Register a synchronous initializer that mutates [`AppState`] after
    /// framework-managed extensions are installed and before job workers start.
    #[must_use]
    pub fn state_initializer<F>(mut self, initializer: F) -> Self
    where
        F: FnOnce(&AppState) + Send + 'static,
    {
        self.state_initializers.push(Box::new(initializer));
        self
    }

    /// Serve plugins that `mounts` mounts while the app runs (issue #2433).
    ///
    /// Keep a clone of `mounts`. Call `mount` and `unmount` on it at any time,
    /// with no restart. The configured actuator and probe paths are reserved.
    /// See [`PluginMounts`](crate::plugin_sandbox::PluginMounts).
    #[cfg(feature = "plugin-sandbox")]
    #[must_use]
    pub fn plugin_mounts(self, mounts: crate::plugin_sandbox::PluginMounts) -> Self {
        self.state_initializer(move |state| {
            mounts.reserve(crate::plugin_sandbox::framework_prefixes(&state.config()));
            state.insert_extension(mounts);
        })
    }

    #[cfg(feature = "upgrade")]
    /// Designate a block of typed in-memory state to survive an in-place
    /// upgrade (issue #1674).
    ///
    /// On `SIGUSR2` the block is snapshotted, frozen against further writes,
    /// and handed to the successor build along with the listening socket; the
    /// successor installs it before it serves its first request. On an ordinary
    /// cold start `initial` is used.
    ///
    /// Reach the block from a handler with
    /// [`AppState::live_state`](crate::AppState::live_state). Use
    /// [`with_live_state_from`](Self::with_live_state_from) when the new build
    /// changed the shape.
    ///
    /// One block per app: designating a second is a startup error, because
    /// silently carrying only one of them is exactly the data loss this feature
    /// exists to prevent.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use autumn_web::prelude::*;
    /// use autumn_web::upgrade::LiveState;
    /// use serde::{Deserialize, Serialize};
    ///
    /// #[derive(Default, Serialize, Deserialize)]
    /// struct Stats { hits: u64 }
    /// impl LiveState for Stats { const VERSION: u32 = 1; }
    ///
    /// # #[get("/")] async fn index() -> &'static str { "ok" }
    /// # #[autumn_web::main]
    /// # async fn main() {
    /// autumn_web::app()
    ///     .routes(routes![index])
    ///     .with_live_state(Stats::default())
    ///     .run()
    ///     .await;
    /// # }
    /// ```
    #[must_use]
    pub fn with_live_state<T>(self, initial: T) -> Self
    where
        T: crate::upgrade::LiveState,
    {
        self.state_initializer(move |state| {
            install_live_state(state, initial, crate::upgrade::decode::<T>);
        })
    }

    #[cfg(feature = "upgrade")]
    /// Designate a live-state block whose shape changed since the previous
    /// build, carrying an `Old` snapshot across through the
    /// [`state_migration!`](crate::state_migration) declared for it.
    ///
    /// A snapshot at `T`'s own version is adopted directly; one at `Old`'s
    /// version is migrated; anything else refuses to start, which aborts the
    /// upgrade and leaves the previous build serving.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use autumn_web::prelude::*;
    /// use autumn_web::state_migration;
    /// use autumn_web::upgrade::LiveState;
    /// use serde::{Deserialize, Serialize};
    ///
    /// #[derive(Serialize, Deserialize)]
    /// struct StatsV1 { hits: u64 }
    /// #[derive(Default, Serialize, Deserialize)]
    /// struct Stats { hits: u64, upgrades: u64 }
    /// impl LiveState for StatsV1 { const VERSION: u32 = 1; }
    /// impl LiveState for Stats { const VERSION: u32 = 2; }
    ///
    /// state_migration! {
    ///     from StatsV1 as old => Stats {
    ///         hits: old.hits,
    ///         upgrades: 1,
    ///     }
    /// }
    ///
    /// # #[get("/")] async fn index() -> &'static str { "ok" }
    /// # #[autumn_web::main]
    /// # async fn main() {
    /// autumn_web::app()
    ///     .routes(routes![index])
    ///     .with_live_state_from::<StatsV1, _>(Stats::default())
    ///     .run()
    ///     .await;
    /// # }
    /// ```
    #[must_use]
    pub fn with_live_state_from<Old, T>(self, initial: T) -> Self
    where
        Old: crate::upgrade::LiveState,
        T: crate::upgrade::MigrateFrom<Old>,
    {
        self.state_initializer(move |state| {
            install_live_state(state, initial, crate::upgrade::decode_migrating::<Old, T>);
        })
    }
}
